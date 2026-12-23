use crate::manifest::Manifest;
use anyhow::{Context, Result, bail};
use globset::{Glob, GlobSet, GlobSetBuilder};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use walkdir::WalkDir;

const BUILTIN_NOISE_EXACT: &[&str] = &[
    "/etc/ld.so.cache",
    "/etc/udev/hwdb.bin",
    "/etc/machine-id",
    "/etc/adjtime",
    "/etc/resolv.conf",
    "/etc/fstab",
    "/etc/crypttab",
    "/etc/mtab",
];

const BUILTIN_NOISE_GLOBS: &[&str] = &[
    "/etc/passwd*",
    "/etc/shadow*",
    "/etc/group*",
    "/etc/gshadow*",
    "/etc/subuid*",
    "/etc/subgid*",
    "/etc/ssl/**",
    "/etc/ca-certificates/**",
    "/etc/pacman.d/gnupg/**",
    "*-",
    "*.pacnew",
    "*.pacsave",
];

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AuditReport {
    pub modified_configs: Vec<PathBuf>,
    pub unowned_etc_files: Vec<PathBuf>,
}

impl AuditReport {
    pub fn is_clean(&self) -> bool {
        self.modified_configs.is_empty() && self.unowned_etc_files.is_empty()
    }
}

pub struct AuditFilter {
    exact_noise: HashSet<PathBuf>,
    ignore_globs: GlobSet,
    manifest_system_paths: Vec<PathBuf>,
}

impl AuditFilter {
    pub fn new(manifest_system_paths: &[String], user_ignore: &[String]) -> Result<Self> {
        let exact_noise: HashSet<PathBuf> = BUILTIN_NOISE_EXACT.iter().map(PathBuf::from).collect();

        let mut builder = GlobSetBuilder::new();
        for pat in BUILTIN_NOISE_GLOBS {
            builder.add(Glob::new(pat).with_context(|| format!("Invalid built-in glob: {pat}"))?);
        }
        for pat in user_ignore {
            builder.add(
                Glob::new(pat).with_context(|| format!("Invalid [audit].ignore glob: {pat}"))?,
            );
        }
        let ignore_globs = builder.build().context("Failed to compile audit globset")?;

        let manifest_system_paths: Vec<PathBuf> =
            manifest_system_paths.iter().map(PathBuf::from).collect();

        Ok(Self {
            exact_noise,
            ignore_globs,
            manifest_system_paths,
        })
    }

    /// Returns `true` if `path` should be excluded (noise, user ignore, or covered by `[system].paths`).
    pub fn is_excluded(&self, path: &Path) -> bool {
        if self.exact_noise.contains(path) {
            return true;
        }
        if self.ignore_globs.is_match(path) {
            return true;
        }
        self.is_covered_by_manifest(path)
    }

    /// Component-aware check so `/etc/sddm.conf.d` covers `/etc/sddm.conf.d/autologin.conf`
    /// and deeper nested files, but does NOT match `/etc/sddm.conf.d_other`.
    pub fn is_covered_by_manifest(&self, path: &Path) -> bool {
        self.manifest_system_paths
            .iter()
            .any(|covered| path == covered || path.starts_with(covered))
    }
}

/// Stage A parser: parse `LC_ALL=C pacman -Qii` output for lines containing `[modified]`.
/// Extracts the penultimate whitespace-separated token (equivalent to `awk '/\[modified\]/ {print $(NF - 1)}'`).
pub fn parse_pacman_qii_modified(output: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for line in output.lines() {
        if line.contains("[modified]") {
            let tokens: Vec<&str> = line.split_whitespace().collect();
            if tokens.len() >= 2 {
                let candidate = tokens[tokens.len() - 2];
                paths.push(PathBuf::from(candidate));
            }
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

/// Parse `pacman -Qlq` output and collect all file paths under `/etc/`.
pub fn parse_pacman_qlq_etc(output: &str) -> HashSet<PathBuf> {
    output
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("/etc/"))
        .map(|l| PathBuf::from(l.trim_end_matches('/')))
        .collect()
}

/// Stage B helper: walk `etc_dir` collecting only regular files (excluding symlinks)
/// not present in `owned_files`.
/// `virtual_prefix` allows mapping a temporary test directory back to `/etc` when comparing.
pub fn find_unowned_etc_files(
    etc_dir: &Path,
    virtual_prefix: &Path,
    owned_files: &HashSet<PathBuf>,
) -> Vec<PathBuf> {
    let mut unowned = Vec::new();
    for entry in WalkDir::new(etc_dir)
        .follow_links(false)
        .into_iter()
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = match entry.path().strip_prefix(etc_dir) {
            Ok(r) => r,
            Err(_) => continue,
        };
        let logical_path = virtual_prefix.join(rel);
        if !owned_files.contains(&logical_path) {
            unowned.push(logical_path);
        }
    }
    unowned.sort();
    unowned.dedup();
    unowned
}

/// Filter Stage A and Stage B raw paths using `AuditFilter`.
pub fn build_audit_report(
    raw_modified: Vec<PathBuf>,
    raw_unowned: Vec<PathBuf>,
    filter: &AuditFilter,
) -> AuditReport {
    let mut modified_configs: Vec<PathBuf> = raw_modified
        .into_iter()
        .filter(|p| !filter.is_excluded(p))
        .collect();
    modified_configs.sort();
    modified_configs.dedup();

    let mut unowned_etc_files: Vec<PathBuf> = raw_unowned
        .into_iter()
        .filter(|p| !filter.is_excluded(p))
        .collect();
    unowned_etc_files.sort();
    unowned_etc_files.dedup();

    AuditReport {
        modified_configs,
        unowned_etc_files,
    }
}

/// Run the full two-stage audit on the live Arch Linux system.
pub fn run_audit(manifest: &Manifest) -> Result<AuditReport> {
    let filter = AuditFilter::new(&manifest.system.paths, &manifest.audit.ignore)?;

    // Stage A: LC_ALL=C sudo pacman -Qii
    let qii_output = Command::new("sudo")
        .env("LC_ALL", "C")
        .args(["pacman", "-Qii"])
        .output()
        .context("Failed to execute `LC_ALL=C sudo pacman -Qii`")?;
    if !qii_output.status.success() {
        let stderr = String::from_utf8_lossy(&qii_output.stderr);
        bail!("`sudo pacman -Qii` failed: {}", stderr.trim());
    }
    let qii_stdout = String::from_utf8_lossy(&qii_output.stdout);
    let raw_modified = parse_pacman_qii_modified(&qii_stdout);

    // Stage B: pacman -Qlq vs regular files in /etc
    let qlq_output = Command::new("pacman")
        .args(["-Qlq"])
        .output()
        .context("Failed to execute `pacman -Qlq`")?;
    if !qlq_output.status.success() {
        let stderr = String::from_utf8_lossy(&qlq_output.stderr);
        bail!("`pacman -Qlq` failed: {}", stderr.trim());
    }
    let qlq_stdout = String::from_utf8_lossy(&qlq_output.stdout);
    let owned_etc = parse_pacman_qlq_etc(&qlq_stdout);

    let etc_path = Path::new("/etc");
    let raw_unowned = find_unowned_etc_files(etc_path, etc_path, &owned_etc);

    Ok(build_audit_report(raw_modified, raw_unowned, &filter))
}

pub fn print_audit_report(report: &AuditReport) {
    println!("Modified package configs not in manifest:");
    if report.modified_configs.is_empty() {
        println!("  (none)");
    } else {
        for p in &report.modified_configs {
            println!("  {}", p.display());
        }
    }

    println!();
    println!("Unowned files in /etc not in manifest:");
    if report.unowned_etc_files.is_empty() {
        println!("  (none)");
    } else {
        for p in &report.unowned_etc_files {
            println!("  {}", p.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    #[test]
    fn parse_pacman_qii_extracts_modified_paths() {
        let sample = r#"
Name            : pacman
Version         : 7.0.0-1
Backup Files    :
MODIFIED        /etc/pacman.conf
(none)
Name            : systemd
Backup Files    :
UNMODIFIED      /etc/systemd/journald.conf
[modified]      /etc/systemd/logind.conf        [modified]
                /etc/makepkg.conf [modified]
                /etc/hosts [unmodified]
                /etc/dkms/framework.conf [modified]
"#;
        let parsed = parse_pacman_qii_modified(sample);
        assert_eq!(
            parsed,
            vec![
                PathBuf::from("/etc/dkms/framework.conf"),
                PathBuf::from("/etc/makepkg.conf"),
                PathBuf::from("/etc/systemd/logind.conf"),
            ]
        );
    }

    #[test]
    fn filter_excludes_noise_globs_and_nested_manifest_dirs() {
        let system_paths = vec![
            "/etc/sddm.conf.d".to_string(),
            "/etc/dkms/framework.conf".to_string(),
        ];
        let ignore = vec!["/etc/NetworkManager/system-connections/*".to_string()];
        let filter = AuditFilter::new(&system_paths, &ignore).unwrap();

        // Covered by manifest (exact & nested)
        assert!(filter.is_excluded(Path::new("/etc/dkms/framework.conf")));
        assert!(filter.is_excluded(Path::new("/etc/sddm.conf.d")));
        assert!(filter.is_excluded(Path::new("/etc/sddm.conf.d/autologin.conf")));
        assert!(filter.is_excluded(Path::new("/etc/sddm.conf.d/sub/extra.conf")));
        // Prefix trap: must NOT match sibling directory with similar prefix
        assert!(!filter.is_excluded(Path::new("/etc/sddm.conf.d_other/foo.conf")));

        // Built-in noise
        assert!(filter.is_excluded(Path::new("/etc/ld.so.cache")));
        assert!(filter.is_excluded(Path::new("/etc/fstab")));
        assert!(filter.is_excluded(Path::new("/etc/shadow-")));
        assert!(filter.is_excluded(Path::new("/etc/passwd.pacnew")));
        assert!(filter.is_excluded(Path::new("/etc/foo.pacsave")));
        assert!(filter.is_excluded(Path::new("/etc/ssl/certs/ca-certificates.crt")));
        assert!(filter.is_excluded(Path::new("/etc/pacman.d/gnupg/pubring.gpg")));

        // User ignore
        assert!(filter.is_excluded(Path::new(
            "/etc/NetworkManager/system-connections/HomeWifi.nmconnection"
        )));

        // Genuine untracked config
        assert!(!filter.is_excluded(Path::new("/etc/sysctl.d/99-custom.conf")));
    }

    #[test]
    fn unowned_etc_skips_symlinks_and_owned_files() {
        let tmp = TempDir::new().unwrap();
        let etc = tmp.path().join("etc");
        fs::create_dir_all(etc.join("systemd/system/multi-user.target.wants")).unwrap();
        fs::create_dir_all(etc.join("sysctl.d")).unwrap();

        fs::write(etc.join("owned.conf"), "owned").unwrap();
        fs::write(etc.join("sysctl.d/99-custom.conf"), "vm.swappiness=10").unwrap();
        symlink(
            "/usr/lib/systemd/system/NetworkManager.service",
            etc.join("systemd/system/multi-user.target.wants/NetworkManager.service"),
        )
        .unwrap();

        let owned: HashSet<PathBuf> = [PathBuf::from("/etc/owned.conf")].into_iter().collect();
        let unowned = find_unowned_etc_files(&etc, Path::new("/etc"), &owned);
        assert_eq!(unowned, vec![PathBuf::from("/etc/sysctl.d/99-custom.conf")]);
    }
}
