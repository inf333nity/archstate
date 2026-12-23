use anyhow::{Context, Result, bail};
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use walkdir::WalkDir;

pub const ZRAM_GENERATOR_CONF: &str = "/etc/systemd/zram-generator.conf";

#[derive(Debug, Default)]
pub struct SystemApplyReport {
    pub zram_restored: bool,
}

/// Ensure a directory has owner read/write/execute bits (`0o700`) so entries inside it
/// can be created, replaced, or removed.
fn ensure_dir_writable(dir: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(dir)?;
    if meta.is_dir() {
        let mode = meta.permissions().mode();
        if mode & 0o700 != 0o700 {
            fs::set_permissions(dir, fs::Permissions::from_mode(mode | 0o700))?;
        }
    }
    Ok(())
}

/// Remove a file, symlink, or directory tree if it exists.
pub fn remove_path_if_exists(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.is_dir() {
                if let Err(err) = fs::remove_dir_all(path) {
                    if err.kind() == ErrorKind::PermissionDenied {
                        for entry in WalkDir::new(path).follow_links(false).into_iter().flatten() {
                            if entry.file_type().is_dir() {
                                let _ = ensure_dir_writable(entry.path());
                            }
                        }
                        fs::remove_dir_all(path).with_context(|| {
                            format!("Failed to remove directory {}", path.display())
                        })?;
                    } else {
                        return Err(err).with_context(|| {
                            format!("Failed to remove directory {}", path.display())
                        });
                    }
                }
            } else {
                fs::remove_file(path)
                    .with_context(|| format!("Failed to remove file {}", path.display()))?;
            }
            Ok(())
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("Failed to inspect {}", path.display())),
    }
}

/// Copy a file, symlink, or directory tree from `src` to `dst`, preserving permissions and symlinks.
pub fn copy_entry_recursive(src: &Path, dst: &Path) -> Result<()> {
    let meta =
        fs::symlink_metadata(src).with_context(|| format!("Failed to stat {}", src.display()))?;

    if meta.file_type().is_symlink() {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        remove_path_if_exists(dst)?;
        let target = fs::read_link(src)?;
        symlink(&target, dst).with_context(|| {
            format!(
                "Failed to create symlink {} -> {}",
                dst.display(),
                target.display()
            )
        })?;
        return Ok(());
    }

    if meta.is_file() {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        // Unlink existing destination first so overwriting read-only (0444) files
        // or currently executing binaries (ETXTBSY) succeeds cleanly.
        remove_path_if_exists(dst)?;
        fs::copy(src, dst)
            .with_context(|| format!("Failed to copy {} to {}", src.display(), dst.display()))?;
        fs::set_permissions(dst, meta.permissions())?;
        return Ok(());
    }

    if meta.is_dir() {
        if let Ok(dst_meta) = fs::symlink_metadata(dst)
            && !dst_meta.is_dir()
        {
            remove_path_if_exists(dst)?;
        }
        fs::create_dir_all(dst)?;
        ensure_dir_writable(dst)?;

        let mut dir_perms: Vec<(PathBuf, fs::Permissions)> =
            vec![(dst.to_path_buf(), meta.permissions())];

        for entry in WalkDir::new(src).min_depth(1).follow_links(false) {
            let entry = entry?;
            let rel = entry.path().strip_prefix(src)?;
            let target_path = dst.join(rel);
            let ft = entry.file_type();

            if ft.is_symlink() {
                if let Some(parent) = target_path.parent() {
                    fs::create_dir_all(parent)?;
                }
                remove_path_if_exists(&target_path)?;
                let link_target = fs::read_link(entry.path())?;
                symlink(&link_target, &target_path)?;
            } else if ft.is_dir() {
                if let Ok(target_meta) = fs::symlink_metadata(&target_path)
                    && !target_meta.is_dir()
                {
                    remove_path_if_exists(&target_path)?;
                }
                fs::create_dir_all(&target_path)?;
                ensure_dir_writable(&target_path)?;
                dir_perms.push((target_path, entry.metadata()?.permissions()));
            } else if ft.is_file() {
                if let Some(parent) = target_path.parent() {
                    fs::create_dir_all(parent)?;
                }
                remove_path_if_exists(&target_path)?;
                fs::copy(entry.path(), &target_path).with_context(|| {
                    format!(
                        "Failed to copy {} to {}",
                        entry.path().display(),
                        target_path.display()
                    )
                })?;
                fs::set_permissions(&target_path, entry.metadata()?.permissions())?;
            }
        }

        // Apply directory permissions deepest-first so read-only directories
        // do not block creating or modifying files inside them.
        for (dir, perms) in dir_perms.into_iter().rev() {
            fs::set_permissions(&dir, perms)
                .with_context(|| format!("Failed to set permissions on {}", dir.display()))?;
        }
        return Ok(());
    }

    Ok(())
}

/// Sync `[home].paths` from `home_dir` into `repo/files/home/`, clearing stale copies first.
pub fn save_home_paths(repo: &Path, home_dir: &Path, paths: &[String]) -> Result<()> {
    let base_dst = repo.join("files/home");
    for rel in paths {
        let src = home_dir.join(rel);
        let dst = base_dst.join(rel);

        remove_path_if_exists(&dst)?;

        if fs::symlink_metadata(&src).is_err() {
            eprintln!(
                "Warning: home path does not exist, skipping: {}",
                src.display()
            );
            continue;
        }
        copy_entry_recursive(&src, &dst)
            .with_context(|| format!("Failed to save home path '{rel}'"))?;
    }
    Ok(())
}

/// Sync `[system].paths` from `root_dir` into `repo/files/system/`, clearing stale copies first.
/// Falls back to `sudo` when reading root-only files (e.g., `/etc/sudoers.d/*`) and chowns the
/// repo copy back to the current user.
pub fn save_system_paths(
    repo: &Path,
    root_dir: &Path,
    paths: &[String],
    allow_sudo: bool,
) -> Result<()> {
    let base_dst = repo.join("files/system");
    for abs in paths {
        let rel = abs.trim_start_matches('/');
        let src = root_dir.join(rel);
        let dst = base_dst.join(rel);

        remove_path_if_exists(&dst)?;

        match copy_entry_recursive(&src, &dst) {
            Ok(()) => {}
            Err(err) => {
                if allow_sudo && is_permission_error(&err) {
                    copy_system_to_repo_via_sudo(&src, &dst)?;
                } else if is_not_found_error(&err) {
                    // On Linux, stat() on a file inside a 0750 root-only dir (like /etc/sudoers.d)
                    // may return PermissionDenied, which is handled above. Genuine NotFound is skipped.
                    eprintln!(
                        "Warning: system path does not exist, skipping: {}",
                        src.display()
                    );
                } else {
                    return Err(err).with_context(|| format!("Failed to save system path '{abs}'"));
                }
            }
        }
    }
    Ok(())
}

fn is_permission_error(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io_err| io_err.kind() == ErrorKind::PermissionDenied)
            || cause
                .downcast_ref::<walkdir::Error>()
                .and_then(|we| we.io_error())
                .is_some_and(|io_err| io_err.kind() == ErrorKind::PermissionDenied)
    })
}

fn is_not_found_error(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io_err| io_err.kind() == ErrorKind::NotFound)
    })
}

fn current_uid_gid() -> Result<(String, String)> {
    let uid = String::from_utf8(Command::new("id").arg("-u").output()?.stdout)?
        .trim()
        .to_string();
    let gid = String::from_utf8(Command::new("id").arg("-g").output()?.stdout)?
        .trim()
        .to_string();
    Ok((uid, gid))
}

fn copy_system_to_repo_via_sudo(src: &Path, dst: &Path) -> Result<()> {
    // Check if source exists as root first
    let exists = Command::new("sudo")
        .args(["test", "-e"])
        .arg(src)
        .status()
        .with_context(|| format!("Failed to check {} via sudo", src.display()))?;
    if !exists.success() {
        eprintln!(
            "Warning: system path does not exist, skipping: {}",
            src.display()
        );
        return Ok(());
    }

    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }

    let cp_status = Command::new("sudo")
        .args(["cp", "-a"])
        .arg(src)
        .arg(dst)
        .status()
        .with_context(|| format!("Failed to copy {} via sudo", src.display()))?;
    if !cp_status.success() {
        bail!("sudo cp -a {} {} failed", src.display(), dst.display());
    }

    let (uid, gid) = current_uid_gid()?;
    let owner = format!("{uid}:{gid}");
    let chown_status = Command::new("sudo")
        .args(["chown", "-R", &owner])
        .arg(dst)
        .status()
        .with_context(|| format!("Failed to chown {} to {owner}", dst.display()))?;
    if !chown_status.success() {
        bail!("sudo chown -R {owner} {} failed", dst.display());
    }

    // Ensure owner can read/write the copied files in the repo (e.g., 0440 sudoers files)
    let chmod_status = Command::new("chmod")
        .args(["-R", "u+rwX"])
        .arg(dst)
        .status()?;
    if !chmod_status.success() {
        bail!("chmod -R u+rwX {} failed", dst.display());
    }

    Ok(())
}

/// Restore `[home].paths` from `repo/files/home/` into `home_dir`.
pub fn apply_home_paths(
    repo: &Path,
    home_dir: &Path,
    paths: &[String],
    dry_run: bool,
) -> Result<()> {
    let base_src = repo.join("files/home");
    for rel in paths {
        let src = base_src.join(rel);
        let dst = home_dir.join(rel);

        if fs::symlink_metadata(&src).is_err() {
            println!("Skipping missing repo home path: {}", src.display());
            continue;
        }

        if dry_run {
            print_dry_run_diff(&src, &dst, "home")?;
        } else {
            copy_entry_recursive(&src, &dst)
                .with_context(|| format!("Failed to restore home path '{rel}'"))?;
            println!("Restored home path: {}", dst.display());
        }
    }
    Ok(())
}

/// Restore `[system].paths` from `repo/files/system/` into `root_dir` (`/` in production).
/// Applies atomic `visudo -cf` validation for `/etc/sudoers.d/*`.
pub fn apply_system_paths(
    repo: &Path,
    root_dir: &Path,
    paths: &[String],
    dry_run: bool,
    use_sudo: bool,
) -> Result<SystemApplyReport> {
    let base_src = repo.join("files/system");
    let mut report = SystemApplyReport::default();

    for abs in paths {
        let rel = abs.trim_start_matches('/');
        let src = base_src.join(rel);
        let dst = root_dir.join(rel);

        if fs::symlink_metadata(&src).is_err() {
            println!("Skipping missing repo system path: {}", src.display());
            continue;
        }

        if abs == ZRAM_GENERATOR_CONF {
            report.zram_restored = true;
        }

        if is_sudoers_dropin(abs) {
            if dry_run {
                println!(
                    "[dry-run] Would safely install sudoers file {} (chown root:root, chmod 0440, visudo -cf, atomic mv)",
                    dst.display()
                );
                print_dry_run_diff(&src, &dst, "system/sudoers")?;
            } else {
                install_sudoers_safely(&src, &dst, use_sudo)?;
                println!("Safely installed sudoers file: {}", dst.display());
            }
            continue;
        }

        if dry_run {
            print_dry_run_diff(&src, &dst, "system")?;
        } else if use_sudo {
            install_system_via_sudo(&src, &dst)?;
            println!("Restored system path: {}", dst.display());
        } else {
            copy_entry_recursive(&src, &dst)?;
            println!("Restored system path: {}", dst.display());
        }
    }

    Ok(report)
}

pub fn is_sudoers_dropin(abs_path: &str) -> bool {
    let p = Path::new(abs_path);
    p.starts_with("/etc/sudoers.d") && p != Path::new("/etc/sudoers.d")
}

fn install_sudoers_safely(src: &Path, dst: &Path, use_sudo: bool) -> Result<()> {
    if !src.is_file() {
        bail!("Sudoers path {} must be a regular file", src.display());
    }
    let file_name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow::anyhow!("Invalid sudoers destination {}", dst.display()))?;
    let tmp_path = PathBuf::from(format!(
        "/tmp/archstate-sudoers-{}-{}.tmp",
        std::process::id(),
        file_name
    ));

    if !use_sudo {
        // Non-sudo fallback for isolated unit tests
        copy_entry_recursive(src, dst)?;
        return Ok(());
    }

    // 1. Copy to temporary file
    let cp_status = Command::new("sudo")
        .args(["cp"])
        .arg(src)
        .arg(&tmp_path)
        .status()
        .context("Failed to copy sudoers file to temp path")?;
    if !cp_status.success() {
        bail!("sudo cp to {} failed", tmp_path.display());
    }

    // Helper closure to clean up temp file on error
    let cleanup = |p: &Path| {
        let _ = Command::new("sudo").args(["rm", "-f"]).arg(p).status();
    };

    // 2. chown root:root && chmod 0440
    let chown_ok = Command::new("sudo")
        .args(["chown", "root:root"])
        .arg(&tmp_path)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let chmod_ok = Command::new("sudo")
        .args(["chmod", "0440"])
        .arg(&tmp_path)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !chown_ok || !chmod_ok {
        cleanup(&tmp_path);
        bail!("Failed to set root:root 0440 on temporary sudoers file");
    }

    // 3. Validate with sudo visudo -cf <tmp>
    let visudo_output = Command::new("sudo")
        .args(["visudo", "-cf"])
        .arg(&tmp_path)
        .output()
        .context("Failed to run `sudo visudo -cf`")?;
    if !visudo_output.status.success() {
        cleanup(&tmp_path);
        let stderr = String::from_utf8_lossy(&visudo_output.stderr);
        bail!(
            "visudo validation failed for {}: {}",
            dst.display(),
            stderr.trim()
        );
    }

    // 4. Atomic move into destination
    if let Some(parent) = dst.parent() {
        let mkdir_status = Command::new("sudo")
            .args(["mkdir", "-p"])
            .arg(parent)
            .status()?;
        if !mkdir_status.success() {
            cleanup(&tmp_path);
            bail!("Failed to create directory {}", parent.display());
        }
    }
    let mv_status = Command::new("sudo")
        .args(["mv", "-f"])
        .arg(&tmp_path)
        .arg(dst)
        .status()
        .context("Failed to move validated sudoers file into place")?;
    if !mv_status.success() {
        cleanup(&tmp_path);
        bail!("sudo mv {} {} failed", tmp_path.display(), dst.display());
    }

    Ok(())
}

fn install_system_via_sudo(src: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        let mkdir_status = Command::new("sudo")
            .args(["mkdir", "-p"])
            .arg(parent)
            .status()?;
        if !mkdir_status.success() {
            bail!("sudo mkdir -p {} failed", parent.display());
        }
    }

    let meta = fs::symlink_metadata(src)?;
    if meta.is_dir() {
        let mkdir_dst = Command::new("sudo")
            .args(["mkdir", "-p"])
            .arg(dst)
            .status()?;
        if !mkdir_dst.success() {
            bail!("sudo mkdir -p {} failed", dst.display());
        }
        // Copy contents of directory into dst
        let src_with_dot = format!("{}/.", src.display());
        let cp_status = Command::new("sudo")
            .args(["cp", "-a", &src_with_dot])
            .arg(dst)
            .status()?;
        if !cp_status.success() {
            bail!("sudo cp -a {src_with_dot} {} failed", dst.display());
        }
    } else {
        let cp_status = Command::new("sudo")
            .args(["cp", "-a"])
            .arg(src)
            .arg(dst)
            .status()?;
        if !cp_status.success() {
            bail!("sudo cp -a {} {} failed", src.display(), dst.display());
        }
    }

    let chown_status = Command::new("sudo")
        .args(["chown", "-R", "root:root"])
        .arg(dst)
        .status()?;
    if !chown_status.success() {
        bail!("sudo chown -R root:root {} failed", dst.display());
    }

    Ok(())
}

/// Enable configured systemd services and trigger zram generator if `zram-generator.conf` was restored.
pub fn apply_services(services: &[String], zram_restored: bool, dry_run: bool) -> Result<()> {
    if !services.is_empty() {
        if dry_run {
            println!(
                "[dry-run] Would run: sudo systemctl enable {}",
                services.join(" ")
            );
        } else {
            let status = Command::new("sudo")
                .arg("systemctl")
                .arg("enable")
                .args(services)
                .status()
                .context("Failed to run `sudo systemctl enable`")?;
            if !status.success() {
                bail!("`sudo systemctl enable {}` failed", services.join(" "));
            }
            println!("Enabled services: {}", services.join(", "));
        }
    }

    if zram_restored {
        if dry_run {
            println!(
                "[dry-run] Would run: sudo systemctl daemon-reload && sudo systemctl start systemd-zram-setup@zram0.service"
            );
        } else {
            let reload = Command::new("sudo")
                .args(["systemctl", "daemon-reload"])
                .status()
                .context("Failed to run `sudo systemctl daemon-reload`")?;
            if !reload.success() {
                bail!("`sudo systemctl daemon-reload` failed");
            }
            let start = Command::new("sudo")
                .args(["systemctl", "start", "systemd-zram-setup@zram0.service"])
                .status()
                .context("Failed to start systemd-zram-setup@zram0.service")?;
            if !start.success() {
                bail!("`sudo systemctl start systemd-zram-setup@zram0.service` failed");
            }
            println!("Reloaded systemd and started systemd-zram-setup@zram0.service");
        }
    }

    Ok(())
}

/// Discover activatable user systemd units inside a `~/.config/systemd/user` directory.
/// Collects top-level `*.service`, `*.timer`, `*.socket`, `*.path` units and instances inside
/// `*.wants/` / `*.requires/`, skipping template units (`*@.*`) and `.service` units paired
/// with a `.timer` of the same stem.
pub fn discover_user_systemd_units(user_systemd_dir: &Path) -> Vec<String> {
    if !user_systemd_dir.is_dir() {
        return Vec::new();
    }

    let mut candidates: BTreeSet<String> = BTreeSet::new();
    let mut timer_stems: HashSet<String> = HashSet::new();

    if let Ok(entries) = fs::read_dir(user_systemd_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };

            if meta.is_dir() {
                if (name.ends_with(".wants") || name.ends_with(".requires"))
                    && let Ok(sub_entries) = fs::read_dir(&path)
                {
                    for sub in sub_entries.flatten() {
                        if let Some(sub_name) = sub.file_name().to_str()
                            && is_activatable_unit_name(sub_name)
                        {
                            if let Some(stem) = sub_name.strip_suffix(".timer") {
                                timer_stems.insert(stem.to_string());
                            }
                            candidates.insert(sub_name.to_string());
                        }
                    }
                }
            } else if is_activatable_unit_name(name) {
                if let Some(stem) = name.strip_suffix(".timer") {
                    timer_stems.insert(stem.to_string());
                }
                candidates.insert(name.to_string());
            }
        }
    }

    candidates
        .into_iter()
        .filter(|unit| {
            // Skip `<name>.service` when `<name>.timer` exists so we enable/start the timer instead.
            if let Some(stem) = unit.strip_suffix(".service") {
                !timer_stems.contains(stem)
            } else {
                true
            }
        })
        .collect()
}

fn is_activatable_unit_name(name: &str) -> bool {
    let valid_ext = [".service", ".timer", ".socket", ".path"]
        .iter()
        .find_map(|ext| name.strip_suffix(ext));
    match valid_ext {
        // Skip template units like `foo@.service` (stem ends with '@')
        Some(stem) => !stem.is_empty() && !stem.ends_with('@'),
        None => false,
    }
}

fn unit_has_install_section(user_systemd_dir: &Path, unit_name: &str) -> bool {
    let unit_path = user_systemd_dir.join(unit_name);
    if !unit_path.is_file() {
        // Might be a system-installed user unit in /usr/lib/systemd/user; try enabling it.
        return true;
    }
    fs::read_to_string(&unit_path)
        .map(|content| content.lines().any(|l| l.trim() == "[Install]"))
        .unwrap_or(false)
}

fn build_user_systemctl_command() -> Command {
    let mut cmd = Command::new("systemctl");
    cmd.arg("--user");

    // Ensure XDG_RUNTIME_DIR / DBUS_SESSION_BUS_ADDRESS are populated when running over SSH/TTY.
    if std::env::var_os("XDG_RUNTIME_DIR").is_none()
        && let Ok((uid, _)) = current_uid_gid()
    {
        let runtime_dir = PathBuf::from(format!("/run/user/{uid}"));
        if runtime_dir.is_dir() {
            cmd.env("XDG_RUNTIME_DIR", &runtime_dir);
            if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
                let bus = runtime_dir.join("bus");
                if bus.exists() {
                    cmd.env(
                        "DBUS_SESSION_BUS_ADDRESS",
                        format!("unix:path={}", bus.display()),
                    );
                }
            }
        }
    }

    cmd
}

/// Reload `systemd --user`, enable and start user units discovered in `~/.config/systemd/user`
/// as well as any units explicitly listed in `[services].user_enable`.
pub fn apply_user_services(
    repo: &Path,
    home_dir: &Path,
    explicit_units: &[String],
    dry_run: bool,
    run_system_commands: bool,
) -> Result<()> {
    let home_user_dir = home_dir.join(".config/systemd/user");
    let repo_user_dir = repo.join("files/home/.config/systemd/user");

    let mut units: BTreeSet<String> = explicit_units
        .iter()
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty())
        .collect();

    if dry_run {
        for u in discover_user_systemd_units(&repo_user_dir) {
            units.insert(u);
        }
    }
    for u in discover_user_systemd_units(&home_user_dir) {
        units.insert(u);
    }

    let has_user_systemd_dir = home_user_dir.is_dir() || (dry_run && repo_user_dir.is_dir());

    if !has_user_systemd_dir && units.is_empty() {
        return Ok(());
    }

    let unit_list: Vec<String> = units.into_iter().collect();

    if dry_run {
        println!("[dry-run] Would run: systemctl --user daemon-reload");
        if !unit_list.is_empty() {
            println!(
                "[dry-run] Would enable and start user systemd unit(s): {}",
                unit_list.join(", ")
            );
        }
        return Ok(());
    }

    if !run_system_commands {
        return Ok(());
    }

    let reload_status = build_user_systemctl_command().arg("daemon-reload").status();
    match reload_status {
        Ok(s) if s.success() => {
            println!("Reloaded user systemd daemon.");
        }
        Ok(s) => {
            eprintln!(
                "Warning: `systemctl --user daemon-reload` exited with {s} (user systemd session may be unavailable); skipping user unit activation."
            );
            return Ok(());
        }
        Err(e) => {
            eprintln!(
                "Warning: failed to run `systemctl --user daemon-reload`: {e}; skipping user unit activation."
            );
            return Ok(());
        }
    }

    for unit in &unit_list {
        let should_enable = unit_has_install_section(&home_user_dir, unit);
        if should_enable {
            let enable_ok = build_user_systemctl_command()
                .args(["enable", unit])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if enable_ok {
                println!("Enabled user unit: {unit}");
            } else {
                eprintln!("Warning: could not enable user unit '{unit}'.");
            }
        }

        let start_ok = build_user_systemctl_command()
            .args(["start", unit])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if start_ok {
            println!("Started user unit: {unit}");
        } else {
            eprintln!(
                "Warning: could not start user unit '{unit}' right now (it may require an active graphical session)."
            );
        }
    }

    Ok(())
}

fn print_dry_run_diff(src: &Path, dst: &Path, label: &str) -> Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if meta.is_file() {
        print_single_file_diff(src, dst, label)?;
    } else if meta.is_dir() {
        for entry in WalkDir::new(src).follow_links(false) {
            let entry = entry?;
            if entry.file_type().is_file() {
                let rel = entry.path().strip_prefix(src)?;
                print_single_file_diff(entry.path(), &dst.join(rel), label)?;
            }
        }
    } else if meta.file_type().is_symlink() {
        println!("[dry-run] [{label}] symlink -> {}", dst.display());
    }
    Ok(())
}

fn print_single_file_diff(src: &Path, dst: &Path, label: &str) -> Result<()> {
    let src_bytes = fs::read(src)?;
    match fs::read(dst) {
        Ok(dst_bytes) => {
            if src_bytes == dst_bytes {
                println!("[dry-run] [{label}] unchanged: {}", dst.display());
            } else {
                println!("[dry-run] [{label}] modified:  {}", dst.display());
                if let (Ok(old_str), Ok(new_str)) = (
                    std::str::from_utf8(&dst_bytes),
                    std::str::from_utf8(&src_bytes),
                ) {
                    let old_lines: Vec<&str> = old_str.lines().collect();
                    let new_lines: Vec<&str> = new_str.lines().collect();
                    for line in &old_lines {
                        if !new_lines.contains(line) {
                            println!("    - {line}");
                        }
                    }
                    for line in &new_lines {
                        if !old_lines.contains(line) {
                            println!("    + {line}");
                        }
                    }
                }
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            println!("[dry-run] [{label}] new file:  {}", dst.display());
        }
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            println!(
                "[dry-run] [{label}] would overwrite (unreadable without sudo): {}",
                dst.display()
            );
        }
        Err(e) => {
            println!(
                "[dry-run] [{label}] would copy to {} (inspect error: {e})",
                dst.display()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn copy_entry_recursive_overwrites_readonly_files_and_dirs() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("src/yazi");
        let dst = tmp.path().join("dst/yazi");

        let plugin_dir = src.join("plugins/full-border.yazi");
        fs::create_dir_all(&plugin_dir).unwrap();
        let license = plugin_dir.join("LICENSE");
        fs::write(&license, "MIT v1").unwrap();
        fs::set_permissions(&license, fs::Permissions::from_mode(0o444)).unwrap();
        fs::set_permissions(&plugin_dir, fs::Permissions::from_mode(0o555)).unwrap();

        // First copy creates read-only files & directory
        copy_entry_recursive(&src, &dst).unwrap();
        let dst_plugin = dst.join("plugins/full-border.yazi");
        let dst_license = dst_plugin.join("LICENSE");
        assert_eq!(fs::read_to_string(&dst_license).unwrap(), "MIT v1");
        assert_eq!(
            fs::metadata(&dst_license).unwrap().permissions().mode() & 0o777,
            0o444
        );
        assert_eq!(
            fs::metadata(&dst_plugin).unwrap().permissions().mode() & 0o777,
            0o555
        );

        // Update source and re-apply over existing read-only destination
        fs::set_permissions(&plugin_dir, fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_file(&license).unwrap();
        fs::write(&license, "MIT v2").unwrap();
        fs::set_permissions(&license, fs::Permissions::from_mode(0o444)).unwrap();
        fs::set_permissions(&plugin_dir, fs::Permissions::from_mode(0o555)).unwrap();

        copy_entry_recursive(&src, &dst).unwrap();
        assert_eq!(fs::read_to_string(&dst_license).unwrap(), "MIT v2");
        assert_eq!(
            fs::metadata(&dst_license).unwrap().permissions().mode() & 0o777,
            0o444
        );
        assert_eq!(
            fs::metadata(&dst_plugin).unwrap().permissions().mode() & 0o777,
            0o555
        );

        // Cleanup via remove_path_if_exists must succeed even with 0555 dirs
        remove_path_if_exists(&dst).unwrap();
        assert!(!dst.exists());
        // Restore src permissions so TempDir cleanup succeeds
        remove_path_if_exists(&src).unwrap();
    }

    #[test]
    fn discover_user_systemd_units_filters_templates_and_timer_services() {
        let tmp = TempDir::new().unwrap();
        let user_dir = tmp.path().join(".config/systemd/user");
        fs::create_dir_all(user_dir.join("default.target.wants")).unwrap();
        fs::create_dir_all(user_dir.join("myapp.service.d")).unwrap();

        // Regular service
        fs::write(
            user_dir.join("myapp.service"),
            "[Unit]\nDescription=App\n[Install]\nWantedBy=default.target\n",
        )
        .unwrap();
        // Drop-in override (must not be discovered as a unit)
        fs::write(
            user_dir.join("myapp.service.d/override.conf"),
            "[Service]\n",
        )
        .unwrap();
        // Template unit (must be skipped)
        fs::write(user_dir.join("worker@.service"), "[Unit]\n").unwrap();
        // Instantiated unit inside *.wants (must be discovered)
        symlink(
            user_dir.join("worker@.service"),
            user_dir.join("default.target.wants/worker@1.service"),
        )
        .unwrap();
        // Timer + paired service (only .timer should be returned)
        fs::write(user_dir.join("backup.timer"), "[Timer]\nOnCalendar=daily\n").unwrap();
        fs::write(
            user_dir.join("backup.service"),
            "[Service]\nExecStart=/bin/true\n",
        )
        .unwrap();

        let units = discover_user_systemd_units(&user_dir);
        assert_eq!(
            units,
            vec!["backup.timer", "myapp.service", "worker@1.service"]
        );
        assert!(unit_has_install_section(&user_dir, "myapp.service"));
        assert!(!unit_has_install_section(&user_dir, "backup.service"));
    }
}
