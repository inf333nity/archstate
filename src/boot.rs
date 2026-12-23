use anyhow::{Context, Result, bail};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const DEFAULT_ENTRIES_DIR: &str = "/boot/loader/entries";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootPatchReport {
    pub path: PathBuf,
    pub changed: bool,
    pub old_options: Option<String>,
    pub new_options: Option<String>,
}

/// Idempotently append missing kernel parameters to the `options` line of a systemd-boot entry.
/// Returns `Some(updated_content)` if changes are needed, or `None` if all params are already present
/// (or if `params` is empty).
pub fn patch_boot_entry_content(content: &str, params: &[String]) -> Option<String> {
    if params.is_empty() {
        return None;
    }

    let has_trailing_newline = content.ends_with('\n');
    let mut lines: Vec<String> = content.lines().map(ToOwned::to_owned).collect();
    let mut changed = false;

    for line in &mut lines {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed
            .strip_prefix("options")
            .filter(|r| r.starts_with(char::is_whitespace) || r.is_empty())
        {
            let existing: Vec<&str> = rest.split_whitespace().collect();
            let missing: Vec<&str> = params
                .iter()
                .map(String::as_str)
                .filter(|p| !p.is_empty() && !existing.contains(p))
                .collect();

            if !missing.is_empty() {
                if line.ends_with(char::is_whitespace) {
                    line.push_str(&missing.join(" "));
                } else {
                    line.push(' ');
                    line.push_str(&missing.join(" "));
                }
                changed = true;
            }
            break;
        }
    }

    if !changed {
        return None;
    }

    let mut out = lines.join("\n");
    if has_trailing_newline {
        out.push('\n');
    }
    Some(out)
}

fn extract_options_line(content: &str) -> Option<String> {
    content.lines().find_map(|line| {
        let trimmed = line.trim_start();
        if trimmed
            .strip_prefix("options")
            .is_some_and(|r| r.starts_with(char::is_whitespace) || r.is_empty())
        {
            Some(line.to_string())
        } else {
            None
        }
    })
}

/// Patch all `*.conf` files in `entries_dir` with missing `[kernel_params].params`.
/// Never overwrites entries wholesale; creates a `.bak` backup before modifying.
pub fn apply_kernel_params(
    entries_dir: &Path,
    params: &[String],
    dry_run: bool,
    use_sudo: bool,
) -> Result<Vec<BootPatchReport>> {
    if params.is_empty() {
        return Ok(Vec::new());
    }

    let mut conf_files = list_conf_files(entries_dir, use_sudo)?;
    conf_files.sort();

    let mut reports = Vec::new();
    for path in conf_files {
        let content = read_entry_file(&path, use_sudo)?;
        let old_options = extract_options_line(&content);

        if let Some(updated) = patch_boot_entry_content(&content, params) {
            let new_options = extract_options_line(&updated);
            if dry_run {
                println!("[dry-run] Would patch boot entry {}", path.display());
                if let (Some(old), Some(new)) = (&old_options, &new_options) {
                    println!("  - {old}");
                    println!("  + {new}");
                }
            } else {
                write_entry_with_backup(&path, &updated, use_sudo)?;
                println!(
                    "Patched boot entry {} (backup saved to {}.bak)",
                    path.display(),
                    path.display()
                );
            }
            reports.push(BootPatchReport {
                path,
                changed: true,
                old_options,
                new_options,
            });
        } else {
            if dry_run {
                println!(
                    "[dry-run] Boot entry {} already contains all kernel params",
                    path.display()
                );
            }
            reports.push(BootPatchReport {
                path,
                changed: false,
                old_options,
                new_options: None,
            });
        }
    }

    Ok(reports)
}

fn list_conf_files(entries_dir: &Path, use_sudo: bool) -> Result<Vec<PathBuf>> {
    match fs::read_dir(entries_dir) {
        Ok(rd) => {
            let mut files = Vec::new();
            for entry in rd {
                let entry = entry?;
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("conf") {
                    files.push(path);
                }
            }
            Ok(files)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) if e.kind() == ErrorKind::PermissionDenied && use_sudo => {
            let output = Command::new("sudo")
                .args([
                    "find",
                    &entries_dir.to_string_lossy(),
                    "-maxdepth",
                    "1",
                    "-type",
                    "f",
                    "-name",
                    "*.conf",
                ])
                .output()
                .context("Failed to list boot entries via sudo")?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                bail!(
                    "Failed to list {}: {}",
                    entries_dir.display(),
                    stderr.trim()
                );
            }
            let stdout = String::from_utf8(output.stdout)?;
            Ok(stdout
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(PathBuf::from)
                .collect())
        }
        Err(e) => Err(e).with_context(|| format!("Failed to read {}", entries_dir.display())),
    }
}

fn read_entry_file(path: &Path, use_sudo: bool) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(c) => Ok(c),
        Err(e) if e.kind() == ErrorKind::PermissionDenied && use_sudo => {
            let output = Command::new("sudo")
                .arg("cat")
                .arg(path)
                .output()
                .with_context(|| format!("Failed to read {} via sudo", path.display()))?;
            if !output.status.success() {
                bail!("sudo cat {} failed", path.display());
            }
            Ok(String::from_utf8(output.stdout)?)
        }
        Err(e) => Err(e).with_context(|| format!("Failed to read {}", path.display())),
    }
}

fn write_entry_with_backup(path: &Path, updated: &str, use_sudo: bool) -> Result<()> {
    let backup = PathBuf::from(format!("{}.bak", path.display()));
    if use_sudo {
        let cp_status = Command::new("sudo")
            .args(["cp", "-a"])
            .arg(path)
            .arg(&backup)
            .status()
            .with_context(|| format!("Failed to create backup {}", backup.display()))?;
        if !cp_status.success() {
            bail!("Failed to create backup {}", backup.display());
        }

        let mut child = Command::new("sudo")
            .arg("tee")
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .with_context(|| format!("Failed to write {} via sudo tee", path.display()))?;
        if let Some(mut stdin) = child.stdin.take() {
            use std::io::Write;
            stdin.write_all(updated.as_bytes())?;
        }
        let status = child.wait()?;
        if !status.success() {
            bail!("sudo tee {} failed", path.display());
        }
    } else {
        fs::copy(path, &backup)
            .with_context(|| format!("Failed to create backup {}", backup.display()))?;
        fs::write(path, updated).with_context(|| format!("Failed to write {}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn idempotent_boot_entry_patching() {
        let original = "\
title   Arch Linux
linux   /vmlinuz-linux
initrd  /initramfs-linux.img
options root=PARTUUID=1234-5678 rw quiet
";
        let params = vec![
            "quiet".to_string(),
            "splash".to_string(),
            "zswap.enabled=0".to_string(),
        ];

        let patched = patch_boot_entry_content(original, &params).unwrap();
        assert!(
            patched.contains("options root=PARTUUID=1234-5678 rw quiet splash zswap.enabled=0")
        );
        assert!(patched.contains("title   Arch Linux"));
        assert!(patched.contains("initrd  /initramfs-linux.img"));

        // Running again must be a no-op (idempotent)
        assert!(patch_boot_entry_content(&patched, &params).is_none());
    }

    #[test]
    fn apply_kernel_params_creates_backup_and_is_idempotent() {
        let dir = TempDir::new().unwrap();
        let entry = dir.path().join("arch.conf");
        let original = "title Arch\noptions root=PARTUUID=abcd rw\n";
        fs::write(&entry, original).unwrap();

        let params = vec!["quiet".to_string(), "zswap.enabled=0".to_string()];

        // Dry run does not modify file or create .bak
        let dry_reports = apply_kernel_params(dir.path(), &params, true, false).unwrap();
        assert_eq!(dry_reports.len(), 1);
        assert!(dry_reports[0].changed);
        assert_eq!(fs::read_to_string(&entry).unwrap(), original);
        assert!(!dir.path().join("arch.conf.bak").exists());

        // Real apply creates .bak and patches entry
        let reports = apply_kernel_params(dir.path(), &params, false, false).unwrap();
        assert_eq!(reports.len(), 1);
        assert!(reports[0].changed);
        assert_eq!(
            fs::read_to_string(dir.path().join("arch.conf.bak")).unwrap(),
            original
        );
        assert_eq!(
            fs::read_to_string(&entry).unwrap(),
            "title Arch\noptions root=PARTUUID=abcd rw quiet zswap.enabled=0\n"
        );

        // Second apply reports no change
        let second = apply_kernel_params(dir.path(), &params, false, false).unwrap();
        assert_eq!(second.len(), 1);
        assert!(!second[0].changed);
    }
}
