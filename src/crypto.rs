use age::secrecy::SecretString;
use anyhow::{Context, Result, bail};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use walkdir::WalkDir;

/// Convert a secret relative path (e.g. `.ssh`, `.config/keys`) to an archive filename (`ssh.tar.gz.age`).
pub fn secret_archive_filename(rel_path: &str) -> String {
    let trimmed = rel_path
        .trim_start_matches("./")
        .trim_start_matches('/')
        .trim_start_matches('.');
    let sanitized: String = trimmed
        .chars()
        .map(|c| if c == '/' || c == '\\' { '_' } else { c })
        .collect();
    let base = if sanitized.is_empty() {
        "secret".to_string()
    } else {
        sanitized
    };
    format!("{base}.tar.gz.age")
}

/// Prompt the user for a passphrase with confirmation (for encryption).
pub fn prompt_passphrase_confirm() -> Result<String> {
    let first = rpassword::prompt_password("Enter passphrase for secrets: ")
        .context("Failed to read passphrase")?;
    if first.is_empty() {
        bail!("Passphrase cannot be empty");
    }
    let second = rpassword::prompt_password("Confirm passphrase: ")
        .context("Failed to read passphrase confirmation")?;
    if first != second {
        bail!("Passphrases do not match");
    }
    Ok(first)
}

/// Prompt the user for a passphrase once (for decryption).
pub fn prompt_passphrase() -> Result<String> {
    let pass = rpassword::prompt_password("Enter passphrase to decrypt secrets: ")
        .context("Failed to read passphrase")?;
    if pass.is_empty() {
        bail!("Passphrase cannot be empty");
    }
    Ok(pass)
}

/// Archive `home_dir / rel_path` as `.tar.gz` (preserving unix permissions) and encrypt with age scrypt.
pub fn encrypt_secret_path(
    home_dir: &Path,
    rel_path: &str,
    dest_archive: &Path,
    passphrase: &str,
) -> Result<()> {
    let src_path = home_dir.join(rel_path);
    if !src_path.exists() {
        bail!("Secret path does not exist: {}", src_path.display());
    }

    if let Some(parent) = dest_archive.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create directory {}", parent.display()))?;
    }

    // Build .tar.gz into memory buffer first, then encrypt with age.
    let mut gz_buf = Vec::new();
    {
        let gz_encoder = GzEncoder::new(&mut gz_buf, Compression::default());
        let mut tar_builder = tar::Builder::new(gz_encoder);
        tar_builder.follow_symlinks(false);

        let meta = fs::symlink_metadata(&src_path)
            .with_context(|| format!("Failed to stat {}", src_path.display()))?;
        if meta.is_dir() {
            append_dir_skipping_special(&mut tar_builder, rel_path, &src_path)
                .with_context(|| format!("Failed to archive directory {}", src_path.display()))?;
        } else if meta.is_file() || meta.file_type().is_symlink() {
            tar_builder
                .append_path_with_name(&src_path, rel_path)
                .with_context(|| format!("Failed to archive file {}", src_path.display()))?;
        } else {
            bail!(
                "Cannot archive special file (socket/fifo/device): {}",
                src_path.display()
            );
        }

        let gz_encoder = tar_builder.into_inner().context("Failed to finish tar")?;
        gz_encoder.finish().context("Failed to finish gzip")?;
    }

    let encrypted = encrypt_bytes(&gz_buf, passphrase)?;

    // Write atomically via sibling temp file.
    let tmp_path = dest_archive.with_extension("age.tmp");
    {
        let mut f = File::create(&tmp_path)
            .with_context(|| format!("Failed to create {}", tmp_path.display()))?;
        f.write_all(&encrypted)
            .with_context(|| format!("Failed to write {}", tmp_path.display()))?;
        f.sync_all()?;
    }
    fs::rename(&tmp_path, dest_archive).with_context(|| {
        format!(
            "Failed to move {} to {}",
            tmp_path.display(),
            dest_archive.display()
        )
    })?;

    Ok(())
}

/// Recursively append a directory to a tar archive, preserving permissions and symlinks while
/// skipping non-archivable special files (Unix sockets, FIFOs, device nodes).
fn append_dir_skipping_special<W: Write>(
    tar_builder: &mut tar::Builder<W>,
    archive_root: &str,
    src_dir: &Path,
) -> Result<()> {
    let root_rel = Path::new(archive_root);
    for entry in WalkDir::new(src_dir).follow_links(false) {
        let entry = entry?;
        let path = entry.path();
        let archive_path = if entry.depth() == 0 {
            root_rel.to_path_buf()
        } else {
            root_rel.join(path.strip_prefix(src_dir)?)
        };

        let ft = entry.file_type();
        if ft.is_dir() {
            tar_builder
                .append_dir(&archive_path, path)
                .with_context(|| format!("Failed to append directory {}", path.display()))?;
        } else if ft.is_file() || ft.is_symlink() {
            tar_builder
                .append_path_with_name(path, &archive_path)
                .with_context(|| format!("Failed to append {}", path.display()))?;
        } else {
            eprintln!(
                "Warning: skipping special file (socket/fifo/device): {}",
                path.display()
            );
        }
    }
    Ok(())
}

/// Decrypt an `.tar.gz.age` archive and extract it into `home_dir`, preserving permissions.
pub fn decrypt_secret_archive(
    archive_path: &Path,
    home_dir: &Path,
    passphrase: &str,
) -> Result<()> {
    let ciphertext = fs::read(archive_path).with_context(|| {
        format!(
            "Failed to read encrypted archive {}",
            archive_path.display()
        )
    })?;
    let plaintext = decrypt_bytes(&ciphertext, passphrase)
        .with_context(|| format!("Failed to decrypt {}", archive_path.display()))?;

    let gz_decoder = GzDecoder::new(plaintext.as_slice());
    let mut archive = tar::Archive::new(gz_decoder);
    archive.set_preserve_permissions(true);
    archive.set_preserve_mtime(true);
    archive.set_unpack_xattrs(false);

    fs::create_dir_all(home_dir)
        .with_context(|| format!("Failed to create {}", home_dir.display()))?;
    archive
        .unpack(home_dir)
        .with_context(|| format!("Failed to unpack archive into {}", home_dir.display()))?;

    Ok(())
}

/// Enforce strict permissions on `~/.ssh`:
/// - `0700` on `~/.ssh` directory itself
/// - `0600` on private key files, leaving `*.pub`, `known_hosts`, `known_hosts.old`, `config`, and `authorized_keys` untouched.
pub fn enforce_ssh_permissions(ssh_dir: &Path) -> Result<()> {
    if !ssh_dir.exists() || !ssh_dir.is_dir() {
        return Ok(());
    }

    fs::set_permissions(ssh_dir, fs::Permissions::from_mode(0o700))
        .with_context(|| format!("Failed to chmod 0700 on {}", ssh_dir.display()))?;

    for entry in WalkDir::new(ssh_dir).min_depth(1).max_depth(1) {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type();
        if !file_type.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if is_non_private_ssh_file(name) {
            continue;
        }
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("Failed to chmod 0600 on {}", path.display()))?;
    }

    Ok(())
}

fn is_non_private_ssh_file(file_name: &str) -> bool {
    if file_name.ends_with(".pub") {
        return true;
    }
    matches!(
        file_name,
        "known_hosts" | "known_hosts.old" | "config" | "authorized_keys" | "allowed_signers"
    )
}

pub fn encrypt_bytes(plaintext: &[u8], passphrase: &str) -> Result<Vec<u8>> {
    let encryptor = age::Encryptor::with_user_passphrase(SecretString::from(passphrase.to_owned()));
    let mut encrypted = Vec::new();
    let mut writer = encryptor
        .wrap_output(&mut encrypted)
        .map_err(|e| anyhow::anyhow!("age encryption error: {e}"))?;
    writer.write_all(plaintext)?;
    writer.finish()?;
    Ok(encrypted)
}

pub fn decrypt_bytes(ciphertext: &[u8], passphrase: &str) -> Result<Vec<u8>> {
    let decryptor =
        age::Decryptor::new(ciphertext).map_err(|e| anyhow::anyhow!("age header error: {e}"))?;
    let identity = age::scrypt::Identity::new(SecretString::from(passphrase.to_owned()));
    let mut reader = decryptor
        .decrypt(std::iter::once(&identity as &dyn age::Identity))
        .map_err(|e| anyhow::anyhow!("age decryption failed (wrong passphrase?): {e}"))?;
    let mut decrypted = Vec::new();
    reader.read_to_end(&mut decrypted)?;
    Ok(decrypted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn archive_naming() {
        assert_eq!(secret_archive_filename(".ssh"), "ssh.tar.gz.age");
        assert_eq!(secret_archive_filename(".gnupg"), "gnupg.tar.gz.age");
        assert_eq!(
            secret_archive_filename(".config/age/keys"),
            "config_age_keys.tar.gz.age"
        );
    }

    #[test]
    fn encrypt_decrypt_preserves_permissions_and_rejects_wrong_passphrase() {
        let src_home = TempDir::new().unwrap();
        let dst_home = TempDir::new().unwrap();
        let repo_dir = TempDir::new().unwrap();

        let ssh_dir = src_home.path().join(".ssh");
        fs::create_dir_all(&ssh_dir).unwrap();
        fs::set_permissions(&ssh_dir, fs::Permissions::from_mode(0o700)).unwrap();

        let priv_key = ssh_dir.join("id_ed25519");
        fs::write(&priv_key, "PRIVATE-KEY-CONTENT").unwrap();
        fs::set_permissions(&priv_key, fs::Permissions::from_mode(0o600)).unwrap();

        let pub_key = ssh_dir.join("id_ed25519.pub");
        fs::write(&pub_key, "ssh-ed25519 AAAA...").unwrap();
        fs::set_permissions(&pub_key, fs::Permissions::from_mode(0o644)).unwrap();

        let archive = repo_dir.path().join("secrets/ssh.tar.gz.age");
        encrypt_secret_path(src_home.path(), ".ssh", &archive, "correct-horse").unwrap();
        assert!(archive.exists());

        // Wrong passphrase must fail
        let err = decrypt_secret_archive(&archive, dst_home.path(), "wrong-pass");
        assert!(err.is_err());

        // Correct passphrase restores content and permissions
        decrypt_secret_archive(&archive, dst_home.path(), "correct-horse").unwrap();
        let restored_priv = dst_home.path().join(".ssh/id_ed25519");
        let restored_pub = dst_home.path().join(".ssh/id_ed25519.pub");
        assert_eq!(
            fs::read_to_string(&restored_priv).unwrap(),
            "PRIVATE-KEY-CONTENT"
        );
        assert_eq!(
            fs::metadata(&restored_priv).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&restored_pub).unwrap().permissions().mode() & 0o777,
            0o644
        );
    }

    #[test]
    fn ssh_permission_hardening_skips_public_and_config_files() {
        let tmp = TempDir::new().unwrap();
        let ssh_dir = tmp.path().join(".ssh");
        fs::create_dir_all(&ssh_dir).unwrap();
        fs::set_permissions(&ssh_dir, fs::Permissions::from_mode(0o755)).unwrap();

        let priv_key = ssh_dir.join("id_rsa");
        let pub_key = ssh_dir.join("id_rsa.pub");
        let known_hosts = ssh_dir.join("known_hosts");
        let config = ssh_dir.join("config");

        for f in [&priv_key, &pub_key, &known_hosts, &config] {
            fs::write(f, "data").unwrap();
            fs::set_permissions(f, fs::Permissions::from_mode(0o644)).unwrap();
        }

        enforce_ssh_permissions(&ssh_dir).unwrap();

        assert_eq!(
            fs::metadata(&ssh_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&priv_key).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&pub_key).unwrap().permissions().mode() & 0o777,
            0o644
        );
        assert_eq!(
            fs::metadata(&known_hosts).unwrap().permissions().mode() & 0o777,
            0o644
        );
        assert_eq!(
            fs::metadata(&config).unwrap().permissions().mode() & 0o777,
            0o644
        );
    }

    #[test]
    fn encrypt_secret_skips_unix_sockets() {
        use std::os::unix::net::UnixListener;

        let src_home = TempDir::new().unwrap();
        let dst_home = TempDir::new().unwrap();
        let repo_dir = TempDir::new().unwrap();

        let state_dir = src_home.path().join(".local/state/noctalia/mpvpaper");
        fs::create_dir_all(&state_dir).unwrap();
        fs::write(state_dir.join("state.json"), r#"{"ok":true}"#).unwrap();

        // Create a live Unix domain socket inside the secret directory
        let sock_path = state_dir.join("ipc-_.sock");
        let _listener = UnixListener::bind(&sock_path).unwrap();

        let archive = repo_dir
            .path()
            .join("secrets/local_state_noctalia.tar.gz.age");
        encrypt_secret_path(
            src_home.path(),
            ".local/state/noctalia",
            &archive,
            "socket-test-pass",
        )
        .unwrap();

        decrypt_secret_archive(&archive, dst_home.path(), "socket-test-pass").unwrap();
        assert_eq!(
            fs::read_to_string(
                dst_home
                    .path()
                    .join(".local/state/noctalia/mpvpaper/state.json")
            )
            .unwrap(),
            r#"{"ok":true}"#
        );
        assert!(
            !dst_home
                .path()
                .join(".local/state/noctalia/mpvpaper/ipc-_.sock")
                .exists()
        );
    }
}
