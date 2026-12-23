use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Component, Path};

pub const MANIFEST_FILE: &str = "manifest.toml";

pub const DEFAULT_MANIFEST_TEMPLATE: &str = r#"[settings]
# Optional AUR helper ("paru" or "yay"). Auto-installed if set; omit to skip AUR packages.
aur_helper = "paru"

[packages]
ignore = [
  # "nvidia-*",
]

[home]
paths = [
  ".config/hypr",
  ".config/nvim",
  ".zshrc",
]

[secrets]
paths = [
  ".ssh",
  ".gnupg",
]

[system]
paths = [
  "/etc/sudoers.d/pwfeedback",
  "/etc/sddm.conf.d",
  "/etc/systemd/zram-generator.conf",
  "/etc/dkms/framework.conf",
  "/boot/loader/loader.conf",
]

[kernel_params]
params = [
  "quiet",
  "splash",
  "zswap.enabled=0",
]

[services]
enable = [
  "sddm",
  "NetworkManager",
  "bluetooth",
]
# Optional user systemd units (units in ~/.config/systemd/user/ are also discovered automatically)
user_enable = []

[audit]
ignore = [
  "/etc/NetworkManager/system-connections/*",
]
"#;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Manifest {
    #[serde(default)]
    pub settings: Settings,
    #[serde(default)]
    pub packages: PackagesConfig,
    #[serde(default)]
    pub home: PathList,
    #[serde(default)]
    pub secrets: PathList,
    #[serde(default)]
    pub system: PathList,
    #[serde(default)]
    pub kernel_params: KernelParams,
    #[serde(default)]
    pub services: Services,
    #[serde(default)]
    pub audit: AuditConfig,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Settings {
    #[serde(default)]
    pub aur_helper: Option<String>,
}

impl Settings {
    /// Return the configured AUR helper if set and non-empty.
    pub fn aur_helper(&self) -> Option<&str> {
        self.aur_helper
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PackagesConfig {
    #[serde(default)]
    pub ignore: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PathList {
    #[serde(default)]
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct KernelParams {
    #[serde(default)]
    pub params: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Services {
    #[serde(default)]
    pub enable: Vec<String>,
    #[serde(default)]
    pub user_enable: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuditConfig {
    #[serde(default)]
    pub ignore: Vec<String>,
}

impl Manifest {
    /// Parse a manifest from TOML text and validate its paths.
    pub fn from_toml_str(content: &str) -> Result<Self> {
        let manifest: Self = toml::from_str(content).context("Failed to parse manifest.toml")?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Load and validate `manifest.toml` from the given repository directory.
    pub fn load_from_repo(repo: &Path) -> Result<Self> {
        let path = repo.join(MANIFEST_FILE);
        let content = fs::read_to_string(&path)
            .with_context(|| format!("Failed to read {}", path.display()))?;
        Self::from_toml_str(&content)
    }

    /// Validate path constraints to prevent path traversal and misconfiguration.
    pub fn validate(&self) -> Result<()> {
        for p in &self.home.paths {
            validate_relative_path(p, "[home].paths")?;
        }
        for p in &self.secrets.paths {
            validate_relative_path(p, "[secrets].paths")?;
        }
        for p in &self.system.paths {
            validate_absolute_path(p, "[system].paths")?;
        }
        Ok(())
    }
}

fn validate_relative_path(raw: &str, section: &str) -> Result<()> {
    let p = Path::new(raw);
    if raw.trim().is_empty() {
        bail!("Empty path in {section}");
    }
    if p.is_absolute() {
        bail!("Path '{raw}' in {section} must be relative to $HOME");
    }
    for comp in p.components() {
        if matches!(comp, Component::ParentDir) {
            bail!("Path '{raw}' in {section} must not contain '..'");
        }
    }
    Ok(())
}

fn validate_absolute_path(raw: &str, section: &str) -> Result<()> {
    let p = Path::new(raw);
    if raw.trim().is_empty() {
        bail!("Empty path in {section}");
    }
    if !p.is_absolute() {
        bail!("Path '{raw}' in {section} must be an absolute path");
    }
    for comp in p.components() {
        if matches!(comp, Component::ParentDir) {
            bail!("Path '{raw}' in {section} must not contain '..'");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_default_template() {
        let m = Manifest::from_toml_str(DEFAULT_MANIFEST_TEMPLATE).unwrap();
        assert_eq!(m.settings.aur_helper(), Some("paru"));
        assert!(m.packages.ignore.is_empty());
        assert_eq!(m.home.paths, vec![".config/hypr", ".config/nvim", ".zshrc"]);
        assert_eq!(m.secrets.paths, vec![".ssh", ".gnupg"]);
        assert!(
            m.system
                .paths
                .contains(&"/etc/sudoers.d/pwfeedback".to_string())
        );
        assert_eq!(
            m.kernel_params.params,
            vec!["quiet", "splash", "zswap.enabled=0"]
        );
        assert_eq!(
            m.services.enable,
            vec!["sddm", "NetworkManager", "bluetooth"]
        );
        assert_eq!(
            m.audit.ignore,
            vec!["/etc/NetworkManager/system-connections/*"]
        );
    }

    #[test]
    fn parse_minimal_manifest_uses_defaults() {
        let m = Manifest::from_toml_str("").unwrap();
        assert_eq!(m.settings.aur_helper(), None);
        assert!(m.packages.ignore.is_empty());
        assert!(m.home.paths.is_empty());
        assert!(m.secrets.paths.is_empty());
        assert!(m.system.paths.is_empty());

        let blank_helper = r#"
[settings]
aur_helper = "   "

[packages]
ignore = ["nvidia-*", "linux-lts"]
"#;
        let m2 = Manifest::from_toml_str(blank_helper).unwrap();
        assert_eq!(m2.settings.aur_helper(), None);
        assert_eq!(m2.packages.ignore, vec!["nvidia-*", "linux-lts"]);
    }

    #[test]
    fn reject_invalid_paths() {
        let bad_home = r#"
[home]
paths = ["/etc/passwd"]
"#;
        assert!(Manifest::from_toml_str(bad_home).is_err());

        let traversal = r#"
[secrets]
paths = ["../outside"]
"#;
        assert!(Manifest::from_toml_str(traversal).is_err());

        let bad_system = r#"
[system]
paths = ["etc/fstab"]
"#;
        assert!(Manifest::from_toml_str(bad_system).is_err());
    }
}
