pub mod audit;
pub mod boot;
pub mod cli;
pub mod crypto;
pub mod manifest;
pub mod packages;
pub mod shell;
pub mod system;

use anyhow::{Context, Result, bail};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::manifest::{DEFAULT_MANIFEST_TEMPLATE, MANIFEST_FILE, Manifest};

const DEFAULT_GITIGNORE: &str = "\
*.tmp
*.bak
.DS_Store
";

/// Initialize a new archstate repository at `repo`.
pub fn cmd_init(repo: &Path) -> Result<()> {
    for subdir in ["packages", "files/home", "files/system", "secrets"] {
        fs::create_dir_all(repo.join(subdir))
            .with_context(|| format!("Failed to create {}/{subdir}", repo.display()))?;
    }

    let gitignore_path = repo.join(".gitignore");
    if !gitignore_path.exists() {
        fs::write(&gitignore_path, DEFAULT_GITIGNORE)
            .with_context(|| format!("Failed to write {}", gitignore_path.display()))?;
    }

    let manifest_path = repo.join(MANIFEST_FILE);
    if !manifest_path.exists() {
        fs::write(&manifest_path, DEFAULT_MANIFEST_TEMPLATE)
            .with_context(|| format!("Failed to write {}", manifest_path.display()))?;
    }

    if !repo.join(".git").exists() {
        match Command::new("git").arg("init").current_dir(repo).status() {
            Ok(status) if status.success() => {}
            Ok(status) => bail!("`git init` failed in {} with {status}", repo.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("Warning: `git` not found in PATH, skipping `git init`.");
            }
            Err(e) => return Err(e).context("Failed to execute `git init`"),
        }
    }

    println!("Initialized archstate repository at {}", repo.display());
    Ok(())
}

/// Environment overrides used for isolated end-to-end testing (production uses real paths & sudo).
pub struct RuntimeEnv {
    pub home_dir: PathBuf,
    pub root_dir: PathBuf,
    pub boot_entries_dir: PathBuf,
    pub use_sudo: bool,
    pub run_system_commands: bool,
    pub secret_passphrase: Option<String>,
    pub detected_shell: Option<String>,
}

impl RuntimeEnv {
    pub fn host() -> Result<Self> {
        let home_dir = dirs::home_dir()
            .ok_or_else(|| anyhow::anyhow!("Could not determine home directory"))?;
        Ok(Self {
            home_dir,
            root_dir: PathBuf::from("/"),
            boot_entries_dir: PathBuf::from(boot::DEFAULT_ENTRIES_DIR),
            use_sudo: true,
            run_system_commands: true,
            secret_passphrase: None,
            detected_shell: None,
        })
    }
}

/// Execute `archstate save`.
pub fn cmd_save(repo: &Path, push: bool, skip_secrets: bool, env: &RuntimeEnv) -> Result<()> {
    let manifest = Manifest::load_from_repo(repo)?;

    if env.run_system_commands {
        let (native_count, aur_count) = packages::save_packages(repo, &manifest.packages.ignore)?;
        println!("Saved package lists: {native_count} native, {aur_count} AUR.");
    }

    let saved_shell =
        shell::save_shell(repo, env.detected_shell.as_deref(), env.run_system_commands)?;
    println!(
        "Saved shell: {} (package: {}).",
        saved_shell.path,
        saved_shell.package.as_deref().unwrap_or("unknown")
    );

    system::save_home_paths(repo, &env.home_dir, &manifest.home.paths)?;
    system::save_system_paths(repo, &env.root_dir, &manifest.system.paths, env.use_sudo)?;
    println!("Synced home and system files into repository.");

    if !skip_secrets && !manifest.secrets.paths.is_empty() {
        let passphrase = match &env.secret_passphrase {
            Some(p) => p.clone(),
            None => crypto::prompt_passphrase_confirm()?,
        };
        let secrets_dir = repo.join("secrets");
        fs::create_dir_all(&secrets_dir)?;

        for rel in &manifest.secrets.paths {
            let src = env.home_dir.join(rel);
            if !src.exists() {
                eprintln!(
                    "Warning: secret path does not exist, skipping: {}",
                    src.display()
                );
                continue;
            }
            let archive_name = crypto::secret_archive_filename(rel);
            let dest = secrets_dir.join(&archive_name);
            crypto::encrypt_secret_path(&env.home_dir, rel, &dest, &passphrase)?;
            println!("Encrypted secret '{rel}' -> secrets/{archive_name}");
        }
    }

    if env.run_system_commands {
        println!("\nRunning audit for untracked /etc changes...");
        match audit::run_audit(&manifest) {
            Ok(report) => {
                if report.is_clean() {
                    println!("Audit clean: no untracked /etc changes found.");
                } else {
                    eprintln!("Warning: untracked changes detected in /etc:");
                    audit::print_audit_report(&report);
                }
            }
            Err(e) => {
                eprintln!("Warning: audit check could not complete: {e}");
            }
        }
    }

    if push {
        git_commit_and_push(repo)?;
    }

    Ok(())
}

fn git_commit_and_push(repo: &Path) -> Result<()> {
    let add_status = Command::new("git")
        .args(["add", "-A"])
        .current_dir(repo)
        .status()
        .context("Failed to run `git add -A`")?;
    if !add_status.success() {
        bail!("`git add -A` failed");
    }

    let diff_status = Command::new("git")
        .args(["diff", "--cached", "--quiet"])
        .current_dir(repo)
        .status()
        .context("Failed to run `git diff --cached --quiet`")?;

    if diff_status.success() {
        println!("No changes to commit.");
        return Ok(());
    }

    let commit_status = Command::new("git")
        .args(["commit", "-m", "archstate: update state"])
        .current_dir(repo)
        .status()
        .context("Failed to run `git commit`")?;
    if !commit_status.success() {
        bail!("`git commit` failed");
    }

    let push_status = Command::new("git")
        .arg("push")
        .current_dir(repo)
        .status()
        .context("Failed to run `git push`")?;
    if !push_status.success() {
        bail!("`git push` failed");
    }

    println!("Committed and pushed state repository.");
    Ok(())
}

/// Execute `archstate apply`.
pub fn cmd_apply(
    repo: &Path,
    dry_run: bool,
    skip_packages: bool,
    skip_secrets: bool,
    env: &RuntimeEnv,
) -> Result<()> {
    let manifest = Manifest::load_from_repo(repo)?;

    if dry_run {
        println!("=== archstate apply (DRY RUN) ===");
    }

    // 1. Packages
    if !skip_packages {
        if env.run_system_commands || dry_run {
            packages::apply_packages(
                repo,
                manifest.settings.aur_helper(),
                &manifest.packages.ignore,
                dry_run,
            )?;
        }
    } else if dry_run {
        println!("[dry-run] Skipping packages (--skip-packages)");
    }

    // 1b. Shell (install if missing and set as default login shell)
    shell::apply_shell(
        repo,
        manifest.settings.aur_helper(),
        dry_run,
        skip_packages,
        env.run_system_commands,
    )?;

    // 2. Home files
    system::apply_home_paths(repo, &env.home_dir, &manifest.home.paths, dry_run)?;

    // 3. Secrets
    if !skip_secrets && !manifest.secrets.paths.is_empty() {
        let secrets_dir = repo.join("secrets");
        let existing_secrets: Vec<(&String, PathBuf)> = manifest
            .secrets
            .paths
            .iter()
            .filter_map(|rel| {
                let archive = secrets_dir.join(crypto::secret_archive_filename(rel));
                if archive.exists() {
                    Some((rel, archive))
                } else {
                    eprintln!(
                        "Warning: encrypted secret archive missing, skipping: {}",
                        archive.display()
                    );
                    None
                }
            })
            .collect();

        if dry_run {
            for (rel, archive) in &existing_secrets {
                println!(
                    "[dry-run] [secret] Would decrypt {} -> {}",
                    archive.display(),
                    env.home_dir.join(rel).display()
                );
            }
            if existing_secrets
                .iter()
                .any(|(rel, _)| rel.as_str() == ".ssh")
            {
                println!(
                    "[dry-run] [secret] Would enforce 0700 on {} and 0600 on private keys",
                    env.home_dir.join(".ssh").display()
                );
            }
        } else if !existing_secrets.is_empty() {
            let passphrase = match &env.secret_passphrase {
                Some(p) => p.clone(),
                None => crypto::prompt_passphrase()?,
            };
            for (rel, archive) in &existing_secrets {
                crypto::decrypt_secret_archive(archive, &env.home_dir, &passphrase)?;
                println!("Decrypted secret '{rel}' into {}", env.home_dir.display());
            }
            if existing_secrets
                .iter()
                .any(|(rel, _)| rel.as_str() == ".ssh")
            {
                crypto::enforce_ssh_permissions(&env.home_dir.join(".ssh"))?;
            }
        }
    } else if dry_run && skip_secrets {
        println!("[dry-run] Skipping secrets (--skip-secrets)");
    }

    // 4. System files
    let sys_report = system::apply_system_paths(
        repo,
        &env.root_dir,
        &manifest.system.paths,
        dry_run,
        env.use_sudo,
    )?;

    // 5. systemd-boot kernel params
    boot::apply_kernel_params(
        &env.boot_entries_dir,
        &manifest.kernel_params.params,
        dry_run,
        env.use_sudo,
    )?;

    // 6. Services & zram
    if env.run_system_commands || dry_run {
        system::apply_services(&manifest.services.enable, sys_report.zram_restored, dry_run)?;
    }

    // 7. User systemd services (~/.config/systemd/user & [services].user_enable)
    system::apply_user_services(
        repo,
        &env.home_dir,
        &manifest.services.user_enable,
        dry_run,
        env.run_system_commands,
    )?;

    Ok(())
}

/// Execute `archstate audit`.
pub fn cmd_audit(repo: &Path) -> Result<()> {
    let manifest = Manifest::load_from_repo(repo)?;
    let report = audit::run_audit(&manifest)?;
    audit::print_audit_report(&report);
    Ok(())
}
