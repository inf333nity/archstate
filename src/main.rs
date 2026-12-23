use anyhow::Result;
use archstate::cli::{Cli, Command};
use archstate::{RuntimeEnv, cmd_apply, cmd_audit, cmd_init, cmd_save};
use clap::Parser;

fn main() -> Result<()> {
    let cli = Cli::parse();
    let repo = cli.repo_path()?;

    match cli.command {
        Command::Init => cmd_init(&repo),
        Command::Save { push, skip_secrets } => {
            let env = RuntimeEnv::host()?;
            cmd_save(&repo, push, skip_secrets, &env)
        }
        Command::Apply {
            dry_run,
            skip_packages,
            skip_secrets,
        } => {
            let env = RuntimeEnv::host()?;
            cmd_apply(&repo, dry_run, skip_packages, skip_secrets, &env)
        }
        Command::Audit => cmd_audit(&repo),
    }
}
