# archstate

[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.88%2B-orange.svg)](https://www.rust-lang.org/)
[![Platform: Arch Linux](https://img.shields.io/badge/platform-Arch%20Linux-1793d1.svg)](https://archlinux.org/)

*Read this in other languages: [Русский](README.ru.md)*

**archstate** is a CLI tool written in Rust for backing up and restoring Arch Linux (and derivatives such as CachyOS, EndeavourOS, etc.) system state, featuring native passphrase-based secret encryption via [`age`](https://age-encryption.org/).

## Why archstate?

- **Strict whitelist (`manifest.toml`)**: Only the home configs, system files, and secrets you explicitly declare are tracked. Stale files deleted from your system are automatically cleaned from the state repository on `save`.
- **Smart package management**:
  - Exports sorted explicit native (`pacman -Qqen`) and foreign/AUR (`pacman -Qqem`) package lists.
  - Supports `[packages].ignore` glob patterns (e.g. `"nvidia-*"`, `"*-debug"`) on both `save` and `apply`.
  - Automatically syncs repositories (`pacman -Syu --noconfirm --ask=4`) before installation.
  - Optional `aur_helper` (`paru` / `yay`): auto-installed via `pacman` or AUR `makepkg` if configured and missing; cleanly skips AUR packages if omitted.
  - Skips nonexistent packages with warnings and resolves package conflicts automatically (`--ask=4` with per-package fallback).
- **Automatic login shell sync**: Detects the shell from which `archstate save` was invoked, saves it to `shell.toml`, and installs + sets it as default (`chsh -s`) on `apply`.
- **Native secret encryption**: Archives `[secrets].paths` in RAM as `.tar.gz` (preserving permissions and symlinks, skipping Unix sockets/FIFOs/devices) and encrypts them natively using `age` (`scrypt` + `ChaCha20-Poly1305`) with a single passphrase prompt — no external `age` binary required. Automatically hardens `~/.ssh` permissions (`0700` dir, `0600` private keys) on restore.
- **Safe system restore**:
  - `/etc/sudoers.d/*` drop-ins are staged in `/tmp`, set to `root:root` `0440`, validated with `sudo visudo -cf`, and atomically moved into place only on success.
  - `systemd-boot` entries (`/boot/loader/entries/*.conf`) are backed up (`.bak`) and patched idempotently — missing flags from `[kernel_params].params` are appended to `options` without touching `root=PARTUUID=...`.
  - Enables system services (`[services].enable`), activates `systemd-zram-setup@zram0.service` when `/etc/systemd/zram-generator.conf` is restored, and reloads/enables/starts user systemd units from `~/.config/systemd/user/` and `[services].user_enable`.
- **Two-stage `/etc` audit**: Finds modified package configs (`LC_ALL=C sudo pacman -Qii`) and unowned regular files in `/etc` not covered by `manifest.toml`, filtering out known system noise and `[audit].ignore` globs.

## Installation

### From source (Cargo)

Requires Rust **1.88+** (Edition 2024):

```bash
git clone https://github.com/<your-username>/archstate.git
cd archstate
cargo build --release
install -Dm755 target/release/archstate ~/.local/bin/archstate
```

Or install directly with Cargo:

```bash
cargo install --path .
```

## Quick Start

By default, the state repository is stored at `~/.archstate` (override with `--repo <PATH>`).

```bash
# 1. Initialize the state repository (~/.archstate)
archstate init

# 2. Edit ~/.archstate/manifest.toml to declare what you want tracked
$EDITOR ~/.archstate/manifest.toml

# 3. Save packages, shell, configs, and encrypted secrets
archstate save
# Or commit and push to your remote Git repository:
archstate save --push

# 4. Audit /etc for untracked modifications
archstate audit

# 5. Preview what will happen on a target machine (no changes made)
archstate apply --dry-run

# 6. Apply state on a fresh Arch Linux install
archstate apply
```

## CLI Reference

| Command | Flags | Description |
| :--- | :--- | :--- |
| `archstate init` | `--repo <PATH>` | Create repository layout, `.gitignore`, template `manifest.toml`, and initialize Git. |
| `archstate save` | `--push`, `--skip-secrets`, `--repo <PATH>` | Export packages, detect shell, sync home/system files, encrypt secrets, run `/etc` audit, and optionally commit & push. |
| `archstate apply` | `--dry-run`, `--skip-packages`, `--skip-secrets`, `--repo <PATH>` | Sync & install packages, restore shell, home files, secrets, system files, `systemd-boot` params, and system/user services. |
| `archstate audit` | `--repo <PATH>` | Report modified package configs and unowned files in `/etc` not covered by `manifest.toml`. |

## Example `manifest.toml`

```toml
[settings]
# Optional AUR helper ("paru" or "yay"). Auto-installed if set; omit to skip AUR packages.
aur_helper = "paru"

[packages]
# Exact names or glob patterns excluded during both `save` and `apply`
ignore = [
  "nvidia-*",
  "*-debug",
]

[home]
paths = [
  ".config/hypr",
  ".config/nvim",
  ".config/systemd",
  ".zshrc",
]

[secrets]
# Paths relative to $HOME, encrypted into secrets/<name>.tar.gz.age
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
# Optional explicit user units (units in ~/.config/systemd/user/ are also auto-discovered)
user_enable = []

[audit]
ignore = [
  "/etc/NetworkManager/system-connections/*",
]
```

## State Repository Layout

```text
~/.archstate/
├── .gitignore
├── manifest.toml
├── shell.toml
├── packages/
│   ├── pacman.txt
│   └── aur.txt
├── files/
│   ├── home/...
│   └── system/...
└── secrets/
    ├── ssh.tar.gz.age
    └── gnupg.tar.gz.age
```

## Documentation

- [Configuration Reference (`manifest.toml` & `shell.toml`)](docs/configuration.md)
- [Architecture, Encryption & Safety Model](docs/architecture.md)
- [Contributing Guide](CONTRIBUTING.md)
- [Changelog](CHANGELOG.md)

## License

MIT — see [LICENSE](LICENSE).
