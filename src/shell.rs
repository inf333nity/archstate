use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const SHELL_STATE_FILE: &str = "shell.toml";
const ETC_SHELLS_PATH: &str = "/etc/shells";

const KNOWN_SHELL_NAMES: &[&str] = &[
    "bash", "zsh", "fish", "nu", "dash", "ash", "ksh", "mksh", "tcsh", "csh", "elvish", "xonsh",
    "ion", "pwsh", "sh",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ShellState {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
}

/// Detect the shell from which this process was launched by walking parent processes
/// in `/proc` and matching against `/etc/shells` (falling back to `$SHELL`).
pub fn detect_current_shell() -> Result<String> {
    let valid_shells = read_etc_shells(Path::new(ETC_SHELLS_PATH));

    if let Some(shell) = detect_shell_from_proc(&valid_shells) {
        return Ok(shell);
    }

    if let Ok(env_shell) = std::env::var("SHELL") {
        let trimmed = env_shell.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }

    bail!("Could not detect current shell from parent processes or $SHELL")
}

fn read_etc_shells(path: &Path) -> Vec<String> {
    let Ok(content) = fs::read_to_string(path) else {
        return Vec::new();
    };
    parse_etc_shells(&content)
}

pub fn parse_etc_shells(content: &str) -> Vec<String> {
    content
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(ToOwned::to_owned)
        .collect()
}

fn detect_shell_from_proc(valid_shells: &[String]) -> Option<String> {
    let mut pid = std::os::unix::process::parent_id();
    for _ in 0..8 {
        if pid <= 1 {
            break;
        }
        if let Ok(exe) = fs::read_link(format!("/proc/{pid}/exe"))
            && let Some(matched) = match_shell_executable(&exe, valid_shells)
        {
            return Some(matched);
        }
        match read_ppid_from_proc(pid) {
            Some(ppid) if ppid != pid => pid = ppid,
            _ => break,
        }
    }
    None
}

fn read_ppid_from_proc(pid: u32) -> Option<u32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_ppid_from_stat(&stat)
}

pub fn parse_ppid_from_stat(stat: &str) -> Option<u32> {
    // Format: `<pid> (<comm>) <state> <ppid> ...`
    // `<comm>` may contain spaces or parentheses, so split at the last `)`.
    let after_comm = stat.rsplit_once(')')?.1;
    let mut fields = after_comm.split_whitespace();
    let _state = fields.next()?;
    let ppid_str = fields.next()?;
    ppid_str.parse::<u32>().ok()
}

/// Match an executable path against `/etc/shells` entries or known shell basenames.
pub fn match_shell_executable(exe: &Path, valid_shells: &[String]) -> Option<String> {
    let exe_str = exe.to_string_lossy();
    // Strip " (deleted)" suffix that Linux may append to /proc/<pid>/exe after package upgrade
    let cleaned = exe_str.strip_suffix(" (deleted)").unwrap_or(&exe_str);
    let cleaned_path = Path::new(cleaned);
    let exe_canon = fs::canonicalize(cleaned_path).ok();
    let exe_name = cleaned_path.file_name().and_then(|n| n.to_str())?;

    // 1. Exact match in /etc/shells
    if let Some(found) = valid_shells.iter().find(|s| s.as_str() == cleaned) {
        return Some(found.clone());
    }

    // 2. Canonical path match in /etc/shells (handles /bin vs /usr/bin symlink on Arch)
    if let Some(ref canon) = exe_canon
        && let Some(found) = valid_shells
            .iter()
            .find(|s| fs::canonicalize(s).ok().as_ref() == Some(canon))
    {
        return Some(found.clone());
    }

    // 3. Basename match in /etc/shells (prefer /usr/bin/*)
    let matching_by_name: Vec<&String> = valid_shells
        .iter()
        .filter(|s| Path::new(s).file_name().and_then(|n| n.to_str()) == Some(exe_name))
        .collect();
    if let Some(usr_bin) = matching_by_name.iter().find(|s| s.starts_with("/usr/bin/")) {
        return Some((*usr_bin).clone());
    }
    if let Some(first) = matching_by_name.first() {
        return Some((*first).clone());
    }

    // 4. Known shell binary name even if /etc/shells is missing/incomplete
    if KNOWN_SHELL_NAMES.contains(&exe_name) {
        return Some(cleaned.to_string());
    }

    None
}

/// Infer the Arch package name owning `shell_path` via `pacman -Qoq`, falling back to basename mapping.
pub fn infer_shell_package(shell_path: &str, query_pacman: bool) -> Option<String> {
    if query_pacman
        && let Ok(output) = Command::new("pacman").args(["-Qoq", shell_path]).output()
        && output.status.success()
    {
        let stdout = String::from_utf8_lossy(&output.stdout);
        if let Some(pkg) = stdout.lines().map(str::trim).find(|l| !l.is_empty()) {
            return Some(pkg.to_string());
        }
    }

    let name = Path::new(shell_path).file_name()?.to_str()?;
    let mapped = match name {
        "nu" => "nushell",
        "pwsh" => "powershell",
        "sh" => "bash",
        other => other,
    };
    Some(mapped.to_string())
}

/// Detect and persist the current shell into `<repo>/shell.toml`.
pub fn save_shell(
    repo: &Path,
    override_shell: Option<&str>,
    query_pacman: bool,
) -> Result<ShellState> {
    let path = match override_shell {
        Some(s) => s.to_string(),
        None => detect_current_shell()?,
    };
    let package = infer_shell_package(&path, query_pacman);
    let state = ShellState { path, package };

    let toml_str = toml::to_string_pretty(&state).context("Failed to serialize shell.toml")?;
    let dest = repo.join(SHELL_STATE_FILE);
    fs::write(&dest, toml_str).with_context(|| format!("Failed to write {}", dest.display()))?;
    Ok(state)
}

/// Load `<repo>/shell.toml` if present.
pub fn load_shell(repo: &Path) -> Result<Option<ShellState>> {
    let path = repo.join(SHELL_STATE_FILE);
    if !path.exists() {
        return Ok(None);
    }
    let content =
        fs::read_to_string(&path).with_context(|| format!("Failed to read {}", path.display()))?;
    let state: ShellState =
        toml::from_str(&content).with_context(|| format!("Failed to parse {}", path.display()))?;
    Ok(Some(state))
}

/// Install the saved shell (if missing) and set it as the user's default login shell.
pub fn apply_shell(
    repo: &Path,
    aur_helper: Option<&str>,
    dry_run: bool,
    skip_packages: bool,
    run_system_commands: bool,
) -> Result<()> {
    let Some(state) = load_shell(repo)? else {
        return Ok(());
    };

    let shell_name = Path::new(&state.path)
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow::anyhow!("Invalid saved shell path: '{}'", state.path))?;
    let pkg_name = state.package.as_deref().unwrap_or(shell_name);

    if dry_run {
        let installed = shell_binary_exists(&state.path, shell_name);
        if installed {
            println!(
                "[dry-run] [shell] Shell '{}' (package '{pkg_name}') is already installed",
                state.path
            );
            println!(
                "[dry-run] [shell] Would set default login shell to '{}'",
                state.path
            );
        } else if skip_packages {
            println!(
                "[dry-run] [shell] Shell '{}' (package '{pkg_name}') is not installed (would skip install and chsh due to --skip-packages)",
                state.path
            );
        } else {
            println!(
                "[dry-run] [shell] Would install shell package '{pkg_name}': sudo pacman -S --needed --noconfirm {pkg_name}"
            );
            println!(
                "[dry-run] [shell] Would set default login shell to '{}'",
                state.path
            );
        }
        return Ok(());
    }

    if !run_system_commands {
        return Ok(());
    }

    // 1. Ensure the shell binary/package is installed
    if !shell_binary_exists(&state.path, shell_name) {
        if skip_packages {
            eprintln!(
                "Warning: saved shell '{}' (package '{pkg_name}') is not installed and --skip-packages was passed; skipping default shell change.",
                state.path
            );
            return Ok(());
        }
        install_shell_package(pkg_name, aur_helper)?;
    }

    // 2. Resolve the target shell path as listed in /etc/shells
    let target_shell = resolve_target_shell_path(&state.path, shell_name)?;

    // 3. Check current login shell and run `sudo chsh -s` if different
    let username = current_username()?;
    if let Some(current_login) = get_user_login_shell(&username)
        && shells_equivalent(&current_login, &target_shell)
    {
        println!("Default shell for '{username}' is already '{current_login}'.");
        return Ok(());
    }

    let status = Command::new("sudo")
        .args(["chsh", "-s", &target_shell, &username])
        .status()
        .with_context(|| format!("Failed to run `sudo chsh -s {target_shell} {username}`"))?;
    if !status.success() {
        bail!("`sudo chsh -s {target_shell} {username}` failed");
    }

    println!("Set default login shell for '{username}' to '{target_shell}'.");
    Ok(())
}

fn shell_binary_exists(shell_path: &str, shell_name: &str) -> bool {
    if Path::new(shell_path).is_file() {
        return true;
    }
    Command::new("which")
        .arg(shell_name)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn install_shell_package(pkg_name: &str, aur_helper: Option<&str>) -> Result<()> {
    println!("Installing shell package '{pkg_name}' via pacman...");
    let pacman_status = Command::new("sudo")
        .args([
            "pacman",
            "-S",
            "--needed",
            "--noconfirm",
            "--ask=4",
            pkg_name,
        ])
        .status()
        .with_context(|| format!("Failed to run pacman to install '{pkg_name}'"))?;
    if pacman_status.success() {
        return Ok(());
    }

    // Fallback to AUR helper if configured
    if let Some(helper) = aur_helper {
        if crate::packages::ensure_aur_helper(helper).is_ok() {
            println!("Trying to install shell package '{pkg_name}' via {helper}...");
            let aur_status = Command::new(helper)
                .args(["-S", "--needed", "--noconfirm", "--ask=4", pkg_name])
                .status()
                .with_context(|| format!("Failed to run {helper} to install '{pkg_name}'"))?;
            if aur_status.success() {
                return Ok(());
            }
        }
        bail!("Failed to install shell package '{pkg_name}' via pacman (and {helper})");
    }

    bail!("Failed to install shell package '{pkg_name}' via pacman (no aur_helper configured)")
}

fn resolve_target_shell_path(saved_path: &str, shell_name: &str) -> Result<String> {
    let valid_shells = read_etc_shells(Path::new(ETC_SHELLS_PATH));

    if Path::new(saved_path).is_file() {
        if let Some(matched) = match_shell_executable(Path::new(saved_path), &valid_shells) {
            return Ok(matched);
        }
        return Ok(saved_path.to_string());
    }

    if let Ok(output) = Command::new("which").arg(shell_name).output()
        && output.status.success()
    {
        let found = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !found.is_empty() {
            if let Some(matched) = match_shell_executable(Path::new(&found), &valid_shells) {
                return Ok(matched);
            }
            return Ok(found);
        }
    }

    bail!("Shell binary '{saved_path}' ({shell_name}) not found after installation")
}

fn current_username() -> Result<String> {
    if let Ok(output) = Command::new("id").arg("-un").output()
        && output.status.success()
    {
        let name = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !name.is_empty() {
            return Ok(name);
        }
    }
    if let Ok(user) = std::env::var("USER")
        && !user.trim().is_empty()
    {
        return Ok(user);
    }
    bail!("Could not determine current username")
}

fn get_user_login_shell(username: &str) -> Option<String> {
    let output = Command::new("getent")
        .args(["passwd", username])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&output.stdout);
    let shell = line.trim().rsplit(':').next()?.trim();
    if shell.is_empty() {
        None
    } else {
        Some(shell.to_string())
    }
}

pub fn shells_equivalent(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if let (Ok(ca), Ok(cb)) = (fs::canonicalize(a), fs::canonicalize(b))
        && ca == cb
    {
        return true;
    }
    let name_a = PathBuf::from(a);
    let name_b = PathBuf::from(b);
    match (name_a.file_name(), name_b.file_name()) {
        (Some(na), Some(nb)) if na == nb => {
            // Treat /bin/<x> and /usr/bin/<x> as equivalent even in environments where canonicalize fails
            let a_std = a.starts_with("/bin/") || a.starts_with("/usr/bin/");
            let b_std = b.starts_with("/bin/") || b.starts_with("/usr/bin/");
            a_std && b_std
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn parse_proc_stat_handles_spaces_and_parens_in_comm() {
        let stat = "12345 (my (weird) shell) S 6789 12345 12345 0 -1";
        assert_eq!(parse_ppid_from_stat(stat), Some(6789));
    }

    #[test]
    fn match_shell_executable_prefers_etc_shells_and_known_names() {
        let etc_shells = parse_etc_shells(
            "# /etc/shells\n\
             /bin/sh\n\
             /bin/bash\n\
             /usr/bin/fish\n\
             /usr/bin/zsh\n",
        );

        assert_eq!(
            match_shell_executable(Path::new("/usr/bin/fish"), &etc_shells),
            Some("/usr/bin/fish".to_string())
        );
        assert_eq!(
            match_shell_executable(Path::new("/bin/fish"), &etc_shells),
            Some("/usr/bin/fish".to_string())
        );
        assert_eq!(
            match_shell_executable(Path::new("/usr/bin/zsh (deleted)"), &etc_shells),
            Some("/usr/bin/zsh".to_string())
        );
        assert_eq!(
            match_shell_executable(Path::new("/usr/bin/cargo"), &etc_shells),
            None
        );
    }

    #[test]
    fn infer_shell_package_maps_known_binaries() {
        assert_eq!(
            infer_shell_package("/usr/bin/fish", false),
            Some("fish".to_string())
        );
        assert_eq!(
            infer_shell_package("/usr/bin/nu", false),
            Some("nushell".to_string())
        );
        assert_eq!(
            infer_shell_package("/usr/bin/zsh", false),
            Some("zsh".to_string())
        );
    }

    #[test]
    fn save_and_load_shell_roundtrip() {
        let tmp = TempDir::new().unwrap();
        let saved = save_shell(tmp.path(), Some("/usr/bin/fish"), false).unwrap();
        assert_eq!(saved.path, "/usr/bin/fish");
        assert_eq!(saved.package.as_deref(), Some("fish"));

        let loaded = load_shell(tmp.path()).unwrap().unwrap();
        assert_eq!(loaded, saved);
    }

    #[test]
    fn shells_equivalent_handles_bin_and_usr_bin() {
        assert!(shells_equivalent("/usr/bin/fish", "/bin/fish"));
        assert!(shells_equivalent("/usr/bin/zsh", "/usr/bin/zsh"));
        assert!(!shells_equivalent("/usr/bin/fish", "/usr/bin/bash"));
    }
}
