use clap::{Parser, Subcommand};
use std::path::PathBuf;

/// Declarative whitelist-based Arch Linux state backup and restore CLI.
#[derive(Debug, Parser)]
#[command(name = "archstate", version, about)]
pub struct Cli {
    /// Path to the state repository (defaults to ~/.archstate)
    #[arg(long, global = true, value_name = "PATH")]
    pub repo: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Initialize a new state repository with directory layout, .gitignore, manifest.toml, and git repo
    Init,

    /// Save packages, whitelisted home/system files, and encrypted secrets to the repository
    Save {
        /// Stage, commit (if changed), and push the repository
        #[arg(long)]
        push: bool,

        /// Skip encrypting and saving secrets
        #[arg(long)]
        skip_secrets: bool,
    },

    /// Apply saved state from the repository onto the system
    Apply {
        /// Print the plan and diffs without modifying the system
        #[arg(long)]
        dry_run: bool,

        /// Skip installing pacman and AUR packages
        #[arg(long)]
        skip_packages: bool,

        /// Skip decrypting and restoring secrets
        #[arg(long)]
        skip_secrets: bool,
    },

    /// Audit /etc for modified package configs and unowned files not covered by manifest.toml
    Audit,
}

impl Cli {
    /// Resolve the repository path from `--repo` or default to `~/.archstate`.
    pub fn repo_path(&self) -> anyhow::Result<PathBuf> {
        if let Some(ref p) = self.repo {
            return Ok(p.clone());
        }
        let home = dirs::home_dir()
            .ok_or_else(|| anyhow::anyhow!("Could not determine home directory"))?;
        Ok(home.join(".archstate"))
    }
}
