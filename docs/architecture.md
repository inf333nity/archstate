# Architecture & Security Model

## Module Layout

| Module | Responsibility |
| :--- | :--- |
| `src/main.rs` | Entry point; parses CLI arguments and dispatches commands with `RuntimeEnv::host()`. |
| `src/cli.rs` | `clap` derive definitions (`init`, `save`, `apply`, `audit`, global `--repo`). |
| `src/lib.rs` | High-level orchestration (`cmd_init`, `cmd_save`, `cmd_apply`, `cmd_audit`) and `RuntimeEnv` dependency injection for isolated tests. |
| `src/manifest.rs` | `manifest.toml` schema, serde deserialization, default template, and path traversal validation. |
| `src/packages.rs` | Package export (`pacman -Qqen`/`-Qqem`), `[packages].ignore` glob filtering, DB sync (`pacman -Syu --noconfirm --ask=4`), automatic AUR helper bootstrap, missing-package filtering, and conflict-resilient installation. |
| `src/shell.rs` | Parent-process shell detection via `/proc`, `/etc/shells` matching, package inference, and idempotent `chsh -s`. |
| `src/crypto.rs` | In-memory `.tar.gz` archiving (skipping sockets/FIFOs/devices), native `age` scrypt encryption/decryption, atomic file writes, and `~/.ssh` permission hardening. |
| `src/system.rs` | Recursive file/symlink/permission sync (handling read-only files/dirs safely), safe `visudo -cf` sudoers installation, system services, zram activation, and `systemd --user` discovery/activation. |
| `src/boot.rs` | Idempotent `systemd-boot` entry patching with `.bak` backup creation. |
| `src/audit.rs` | Two-stage `/etc` auditor (modified package configs via `pacman -Qii` + unowned regular files in `/etc` minus `pacman -Qlq`). |

---

## Secret Encryption Details

`archstate` encrypts secrets natively in Rust without shelling out to an external `age` binary:

1. **Single passphrase prompt**: `rpassword` reads the passphrase without terminal echo (with confirmation on `save`).
2. **In-memory archive**: Each path in `[secrets].paths` is archived as `.tar.gz` into a `Vec<u8>` buffer in RAM (`follow_symlinks(false)`), preserving Unix permissions and mtimes while skipping non-archivable special files (Unix domain sockets, FIFOs, device nodes). No unencrypted archive is written to disk.
3. **Standard `age` format**: The `.tar.gz` bytes are encrypted with `age::Encryptor::with_user_passphrase` (scrypt KDF + ChaCha20-Poly1305 AEAD). Archives are 100% compatible with the standard `age` CLI (`age -d secrets/ssh.tar.gz.age | tar -xz`).
4. **Atomic write**: Ciphertext is written to `<archive>.age.tmp`, flushed with `sync_all()`, and atomically renamed to `<archive>.tar.gz.age`.

---

## Safety Guarantees

- **Path validation**: `manifest.toml` rejects `..` components in all paths, absolute paths in `[home]`/`[secrets]`, and relative paths in `[system]`.
- **Atomic `sudoers` validation**: Any path under `/etc/sudoers.d/*` is never written directly to `/etc/sudoers.d/`. It is copied to `/tmp/archstate-sudoers-<pid>-<name>.tmp`, set to `root:root` `0440`, validated with `sudo visudo -cf`, and moved atomically only if `visudo` succeeds.
- **Non-destructive `systemd-boot` patching**: Existing `/boot/loader/entries/*.conf` files are never overwritten wholesale; only missing kernel parameters are appended to the `options` line after saving a `.bak` copy.
- **Idempotent file overwrites**: Replacing existing read-only (`0444`) files (such as plugin files) or running binaries unlinks the target before copying and applies directory permissions deepest-first so `0555` directories never block updates.
- **Resilient package installation**: Nonexistent packages are filtered out before installation, `--ask=4` resolves conflicts with preinstalled packages automatically, and a per-package fallback prevents a single conflicting/broken package from aborting the entire `apply` run.

---

## Two-Stage `/etc` Audit

1. **Stage A (Modified package configs)**: Runs `LC_ALL=C sudo pacman -Qii` and extracts paths marked `[modified]` (equivalent to `awk '/\[modified\]/ {print $(NF - 1)}'`).
2. **Stage B (Unowned files in `/etc`)**: Walks `/etc` collecting regular files only (skipping symlinks such as `systemd/*.wants/*`) and subtracts all `/etc/` paths owned by installed packages (`pacman -Qlq`).
3. **Filtering**: Removes known system noise (`/etc/ld.so.cache`, `/etc/machine-id`, `/etc/fstab`, `/etc/passwd*`, `/etc/shadow*`, `/etc/ssl/**`, `/etc/pacman.d/gnupg/**`, `*-`, `*.pacnew`, `*.pacsave`, etc.), user-defined `[audit].ignore` globs, and any path already covered by `[system].paths` (including nested files under whitelisted directories).
