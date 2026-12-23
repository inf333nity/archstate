use anyhow::{Context, Result, bail};
use globset::{Glob, GlobSet, GlobSetBuilder};
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

pub const PACMAN_LIST_REL: &str = "packages/pacman.txt";
pub const AUR_LIST_REL: &str = "packages/aur.txt";

/// Build a compiled `GlobSet` from `[packages].ignore` patterns.
fn build_ignore_set(patterns: &[String]) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pat in patterns {
        let trimmed = pat.trim();
        if trimmed.is_empty() {
            continue;
        }
        let glob = Glob::new(trimmed)
            .with_context(|| format!("Invalid glob pattern in [packages].ignore: '{trimmed}'"))?;
        builder.add(glob);
    }
    builder
        .build()
        .context("Failed to compile [packages].ignore patterns")
}

/// Split `packages` into `(kept, ignored)` according to `[packages].ignore` glob patterns.
pub fn filter_ignored_packages(
    packages: Vec<String>,
    ignore_patterns: &[String],
) -> Result<(Vec<String>, Vec<String>)> {
    if ignore_patterns.is_empty() {
        return Ok((packages, Vec::new()));
    }
    let set = build_ignore_set(ignore_patterns)?;
    let mut kept = Vec::with_capacity(packages.len());
    let mut ignored = Vec::new();
    for pkg in packages {
        if set.is_match(&pkg) {
            ignored.push(pkg);
        } else {
            kept.push(pkg);
        }
    }
    Ok((kept, ignored))
}

/// Query explicitly installed native (`pacman -Qqen`) and foreign/AUR (`pacman -Qqem`) packages,
/// filter out `[packages].ignore`, sort them, and write to `packages/pacman.txt` and `packages/aur.txt`.
pub fn save_packages(repo: &Path, ignore_patterns: &[String]) -> Result<(usize, usize)> {
    let native_raw = query_pacman_list(&["-Qqen"])?;
    let foreign_raw = query_pacman_list(&["-Qqem"])?;

    let (native, native_ignored) = filter_ignored_packages(native_raw, ignore_patterns)?;
    let (foreign, foreign_ignored) = filter_ignored_packages(foreign_raw, ignore_patterns)?;

    let total_ignored = native_ignored.len() + foreign_ignored.len();
    if total_ignored > 0 {
        println!("Ignored {total_ignored} package(s) matching [packages].ignore.");
    }

    let packages_dir = repo.join("packages");
    fs::create_dir_all(&packages_dir)
        .with_context(|| format!("Failed to create {}", packages_dir.display()))?;

    write_package_list(&repo.join(PACMAN_LIST_REL), &native)?;
    write_package_list(&repo.join(AUR_LIST_REL), &foreign)?;

    Ok((native.len(), foreign.len()))
}

fn query_pacman_list(args: &[&str]) -> Result<Vec<String>> {
    let output = Command::new("pacman")
        .args(args)
        .output()
        .with_context(|| format!("Failed to run `pacman {}`", args.join(" ")))?;

    // Note: `pacman -Qqem` exits with status 1 when there are 0 foreign packages.
    if !output.status.success() && !output.stderr.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("pacman {} failed: {}", args.join(" "), stderr.trim());
    }

    let stdout = String::from_utf8(output.stdout).context("Invalid UTF-8 from pacman")?;
    let mut pkgs: Vec<String> = stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    pkgs.sort();
    pkgs.dedup();
    Ok(pkgs)
}

pub fn write_package_list(path: &Path, packages: &[String]) -> Result<()> {
    let mut content = packages.join("\n");
    if !content.is_empty() {
        content.push('\n');
    }
    fs::write(path, content).with_context(|| format!("Failed to write {}", path.display()))
}

pub fn read_package_list(path: &Path) -> Result<Vec<String>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let content =
        fs::read_to_string(path).with_context(|| format!("Failed to read {}", path.display()))?;
    let pkgs = content
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(ToOwned::to_owned)
        .collect();
    Ok(pkgs)
}

/// Synchronize pacman package databases before installing packages.
pub fn sync_package_databases() -> Result<()> {
    println!("Synchronizing package databases (sudo pacman -Syu --noconfirm --ask=4)...");
    let status = Command::new("sudo")
        .args(["pacman", "-Syu", "--noconfirm", "--ask=4"])
        .status()
        .context("Failed to run `sudo pacman -Syu`")?;
    if status.success() {
        return Ok(());
    }

    eprintln!(
        "Warning: `sudo pacman -Syu` exited with {status}; falling back to `sudo pacman -Sy --noconfirm`."
    );
    let sy_status = Command::new("sudo")
        .args(["pacman", "-Sy", "--noconfirm"])
        .status()
        .context("Failed to run `sudo pacman -Sy`")?;
    if !sy_status.success() {
        bail!("Failed to synchronize pacman databases (`sudo pacman -Sy` exited with {sy_status})");
    }
    Ok(())
}

/// Ensure the configured AUR helper (e.g. `paru` or `yay`) is installed, installing it automatically
/// from official/configured pacman repos if available or building it from AUR via `makepkg`.
pub fn ensure_aur_helper(aur_helper: &str) -> Result<()> {
    if command_exists(aur_helper) {
        return Ok(());
    }

    println!("AUR helper '{aur_helper}' not found; installing automatically...");

    // 1. Check if the helper package exists directly in configured pacman repositories (e.g. CachyOS).
    let in_pacman = Command::new("pacman")
        .args(["-Si", aur_helper])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    if in_pacman {
        println!("Installing '{aur_helper}' from pacman repositories...");
        let status = Command::new("sudo")
            .args([
                "pacman",
                "-S",
                "--needed",
                "--noconfirm",
                "--ask=4",
                aur_helper,
            ])
            .status()
            .with_context(|| format!("Failed to install '{aur_helper}' via pacman"))?;
        if status.success() && command_exists(aur_helper) {
            println!("Installed AUR helper '{aur_helper}' via pacman.");
            return Ok(());
        }
    }

    // 2. Fallback: build from AUR using git + makepkg.
    println!("Installing build prerequisites (base-devel, git) for '{aur_helper}'...");
    let deps_status = Command::new("sudo")
        .args([
            "pacman",
            "-S",
            "--needed",
            "--noconfirm",
            "base-devel",
            "git",
        ])
        .status()
        .context("Failed to install base-devel and git")?;
    if !deps_status.success() {
        bail!("Failed to install base-devel and git required to build '{aur_helper}'");
    }

    let build_dir = std::env::temp_dir().join(format!(
        "archstate-aur-{}-{}",
        aur_helper,
        std::process::id()
    ));
    if build_dir.exists() {
        let _ = fs::remove_dir_all(&build_dir);
    }

    let repo_url = format!("https://aur.archlinux.org/{aur_helper}.git");
    println!("Cloning {repo_url}...");
    let clone_status = Command::new("git")
        .args(["clone", "--depth", "1", &repo_url])
        .arg(&build_dir)
        .status()
        .with_context(|| format!("Failed to run `git clone {repo_url}`"))?;
    if !clone_status.success() {
        let _ = fs::remove_dir_all(&build_dir);
        bail!(
            "Failed to clone AUR repository for '{aur_helper}' ({repo_url}). \
             Ensure '{aur_helper}' is a valid AUR package name."
        );
    }

    println!("Building and installing '{aur_helper}' via makepkg...");
    let makepkg_status = Command::new("makepkg")
        .args(["-si", "--noconfirm"])
        .current_dir(&build_dir)
        .status()
        .with_context(|| format!("Failed to run `makepkg -si` for '{aur_helper}'"))?;

    let _ = fs::remove_dir_all(&build_dir);

    if !makepkg_status.success() || !command_exists(aur_helper) {
        bail!("Failed to build/install AUR helper '{aur_helper}' via makepkg");
    }

    println!("Installed AUR helper '{aur_helper}' from AUR.");
    Ok(())
}

/// Install pacman and AUR packages from the repository, honoring `[packages].ignore`,
/// syncing databases first, auto-installing `aur_helper` when configured, skipping nonexistent
/// packages, and resolving conflicts automatically.
pub fn apply_packages(
    repo: &Path,
    aur_helper: Option<&str>,
    ignore_patterns: &[String],
    dry_run: bool,
) -> Result<()> {
    let native_raw = read_package_list(&repo.join(PACMAN_LIST_REL))?;
    let aur_raw = read_package_list(&repo.join(AUR_LIST_REL))?;

    let (native, native_ignored) = filter_ignored_packages(native_raw, ignore_patterns)?;
    let (aur, aur_ignored) = filter_ignored_packages(aur_raw, ignore_patterns)?;

    let total_ignored = native_ignored.len() + aur_ignored.len();

    if dry_run {
        if total_ignored > 0 {
            println!("[dry-run] Ignoring {total_ignored} package(s) matching [packages].ignore");
        }
        if !native.is_empty() || (!aur.is_empty() && aur_helper.is_some()) {
            println!(
                "[dry-run] Would sync package databases: sudo pacman -Syu --noconfirm --ask=4"
            );
        }
        println!(
            "[dry-run] Pacman packages ({}): {}",
            native.len(),
            if native.is_empty() {
                "none".to_string()
            } else {
                format!(
                    "sudo pacman -S --needed --noconfirm --ask=4 ({} pkgs, skipping missing/conflicting)",
                    native.len()
                )
            }
        );
        match aur_helper {
            Some(helper) => {
                if !aur.is_empty() && !command_exists(helper) {
                    println!(
                        "[dry-run] Would auto-install AUR helper '{helper}' (via pacman or AUR makepkg)"
                    );
                }
                println!(
                    "[dry-run] AUR packages ({}): {}",
                    aur.len(),
                    if aur.is_empty() {
                        "none".to_string()
                    } else {
                        format!(
                            "{helper} -S --needed --noconfirm --ask=4 ({} pkgs, skipping missing/conflicting)",
                            aur.len()
                        )
                    }
                );
            }
            None => {
                if aur.is_empty() {
                    println!("[dry-run] AUR packages (0): none (aur_helper not configured)");
                } else {
                    println!(
                        "[dry-run] Skipping {} AUR package(s) (aur_helper is not configured in manifest.toml)",
                        aur.len()
                    );
                }
            }
        }
        return Ok(());
    }

    if total_ignored > 0 {
        println!("Skipping {total_ignored} package(s) matching [packages].ignore.");
    }

    let will_install_aur = !aur.is_empty() && aur_helper.is_some();
    if !native.is_empty() || will_install_aur {
        sync_package_databases()?;
    }

    if !native.is_empty() {
        let existing_native = filter_existing_pacman_packages(&native);
        if !existing_native.is_empty() {
            install_pacman_packages(&existing_native)?;
        }
    }

    if !aur.is_empty() {
        match aur_helper {
            Some(helper) => {
                ensure_aur_helper(helper)?;
                let existing_aur = filter_existing_aur_packages(helper, &aur);
                if !existing_aur.is_empty() {
                    install_aur_packages(helper, &existing_aur)?;
                }
            }
            None => {
                println!(
                    "Skipping {} AUR package(s) because `aur_helper` is not set in manifest.toml.",
                    aur.len()
                );
            }
        }
    }

    Ok(())
}

/// Filter out native packages that do not exist in any synced pacman repository.
fn filter_existing_pacman_packages(packages: &[String]) -> Vec<String> {
    let available = query_available_pacman_targets();
    let mut existing = Vec::with_capacity(packages.len());
    let mut missing = Vec::new();

    for pkg in packages {
        let known = match &available {
            Some(set) if set.contains(pkg) => true,
            Some(_) => pacman_target_resolves(pkg),
            None => true, // If we couldn't query the DB, don't drop anything here
        };
        if known {
            existing.push(pkg.clone());
        } else {
            missing.push(pkg.clone());
        }
    }

    for pkg in &missing {
        eprintln!("Warning: pacman package '{pkg}' not found in repositories, skipping.");
    }

    existing
}

fn query_available_pacman_targets() -> Option<HashSet<String>> {
    let pkgs_out = Command::new("pacman").arg("-Ssq").output().ok()?;
    if !pkgs_out.status.success() {
        return None;
    }
    let mut set: HashSet<String> = String::from_utf8_lossy(&pkgs_out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToOwned::to_owned)
        .collect();

    if let Ok(groups_out) = Command::new("pacman").arg("-Sgq").output()
        && groups_out.status.success()
    {
        for line in String::from_utf8_lossy(&groups_out.stdout).lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                set.insert(trimmed.to_string());
            }
        }
    }

    Some(set)
}

fn pacman_target_resolves(pkg: &str) -> bool {
    Command::new("pacman")
        .args(["-Sddp", pkg])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Filter out AUR packages that cannot be found via `<aur_helper> -Si`.
fn filter_existing_aur_packages(aur_helper: &str, packages: &[String]) -> Vec<String> {
    let Ok(output) = Command::new(aur_helper)
        .env("LC_ALL", "C")
        .arg("-Si")
        .args(packages)
        .output()
    else {
        return packages.to_vec();
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let found = parse_si_package_names(&stdout);

    // If stdout had nothing and stderr does not indicate missing packages, avoid falsely skipping all.
    if found.is_empty()
        && !stderr.contains("not found")
        && !stderr.contains("could not find")
        && !stderr.contains("No packages")
    {
        return packages.to_vec();
    }

    let mut existing = Vec::with_capacity(packages.len());
    for pkg in packages {
        if found.contains(pkg) {
            existing.push(pkg.clone());
        } else {
            eprintln!("Warning: AUR package '{pkg}' not found, skipping.");
        }
    }
    existing
}

/// Parse `Name : <pkg>` lines from `LC_ALL=C pacman/paru/yay -Si` output.
pub fn parse_si_package_names(stdout: &str) -> HashSet<String> {
    let mut names = HashSet::new();
    for line in stdout.lines() {
        if let Some((key, val)) = line.split_once(':')
            && key.trim() == "Name"
        {
            let name = val.trim();
            if !name.is_empty() {
                names.insert(name.to_string());
            }
        }
    }
    names
}

fn query_installed_packages() -> HashSet<String> {
    let Ok(output) = Command::new("pacman").arg("-Qq").output() else {
        return HashSet::new();
    };
    if !output.status.success() {
        return HashSet::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn install_pacman_packages(packages: &[String]) -> Result<()> {
    println!(
        "Installing {} native package(s) via pacman...",
        packages.len()
    );

    let batch_ok = Command::new("sudo")
        .args(["pacman", "-S", "--needed", "--noconfirm", "--ask=4"])
        .args(packages)
        .status()
        .context("Failed to run `sudo pacman -S`")?
        .success();

    if batch_ok {
        return Ok(());
    }

    eprintln!(
        "Warning: batch pacman installation failed (possible package conflict); retrying per-package..."
    );

    let installed = query_installed_packages();
    let mut failed = Vec::new();

    for pkg in packages {
        if installed.contains(pkg) {
            continue;
        }
        let ok = Command::new("sudo")
            .args(["pacman", "-S", "--needed", "--noconfirm", "--ask=4", pkg])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            eprintln!("Warning: failed to install pacman package '{pkg}', skipping.");
            failed.push(pkg.as_str());
        }
    }

    if !failed.is_empty() {
        eprintln!(
            "Warning: skipped {} pacman package(s) due to conflicts/errors: {}",
            failed.len(),
            failed.join(", ")
        );
    }

    Ok(())
}

fn install_aur_packages(aur_helper: &str, packages: &[String]) -> Result<()> {
    println!(
        "Installing {} AUR package(s) via {aur_helper}...",
        packages.len()
    );

    let batch_ok = Command::new(aur_helper)
        .args(["-S", "--needed", "--noconfirm", "--ask=4"])
        .args(packages)
        .status()
        .with_context(|| format!("Failed to run `{aur_helper} -S`"))?
        .success();

    if batch_ok {
        return Ok(());
    }

    eprintln!(
        "Warning: batch {aur_helper} installation failed (possible conflict or build error); retrying per-package..."
    );

    let installed = query_installed_packages();
    let mut failed = Vec::new();

    for pkg in packages {
        if installed.contains(pkg) {
            continue;
        }
        let ok = Command::new(aur_helper)
            .args(["-S", "--needed", "--noconfirm", "--ask=4", pkg])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            eprintln!("Warning: failed to install AUR package '{pkg}', skipping.");
            failed.push(pkg.as_str());
        }
    }

    if !failed.is_empty() {
        eprintln!(
            "Warning: skipped {} AUR package(s) due to conflicts/errors: {}",
            failed.len(),
            failed.join(", ")
        );
    }

    Ok(())
}

pub fn command_exists(program: &str) -> bool {
    Command::new("which")
        .arg(program)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_ignored_packages_supports_exact_and_glob_patterns() {
        let pkgs = vec![
            "bash".to_string(),
            "nvidia-dkms".to_string(),
            "nvidia-utils".to_string(),
            "paru-debug".to_string(),
            "neovim".to_string(),
        ];
        let ignore = vec![
            "nvidia-*".to_string(),
            "*-debug".to_string(),
            "bash".to_string(),
        ];

        let (kept, ignored) = filter_ignored_packages(pkgs, &ignore).unwrap();
        assert_eq!(kept, vec!["neovim"]);
        assert_eq!(
            ignored,
            vec!["bash", "nvidia-dkms", "nvidia-utils", "paru-debug"]
        );
    }

    #[test]
    fn parse_si_package_names_extracts_names() {
        let sample = "\
Repository      : aur
Name            : paru
Version         : 2.0.4-1

Repository      : aur
Name            : visual-studio-code-bin
Version         : 1.95.0-1
";
        let names = parse_si_package_names(sample);
        assert!(names.contains("paru"));
        assert!(names.contains("visual-studio-code-bin"));
        assert_eq!(names.len(), 2);
    }
}
