# Changelog

All notable changes to `archstate` will be documented in this file.

## [0.1.0] - 2026-12-23

### Added
- Declarative whitelist-based backup and restore CLI (`init`, `save`, `apply`, `audit`) defaulting to `~/.archstate` (`--repo` override).
- Package management (`packages/pacman.txt`, `packages/aur.txt`) with:
  - `[packages].ignore` glob filtering on both `save` and `apply`.
  - Pre-install database synchronization (`pacman -Syu --noconfirm --ask=4`).
  - Optional `settings.aur_helper` (`paru`/`yay`) with automatic installation via `pacman` or AUR `makepkg`.
  - Nonexistent package skipping and automatic conflict resolution (`--ask=4` + per-package fallback).
- Automatic login shell detection (`shell.toml`), installation, and `chsh -s` on `apply`.
- Native `age` (`scrypt`) passphrase encryption for `[secrets].paths` with in-memory `.tar.gz` archiving, Unix socket/FIFO skipping, atomic writes, and `~/.ssh` permission hardening.
- Safe recursive file restoration handling read-only (`0444`) files, `0555` directories, and symlinks.
- Atomic `/etc/sudoers.d/*` installation validated with `sudo visudo -cf`.
- Idempotent `systemd-boot` kernel parameter patching with `.bak` backups.
- System service enablement, `zram-generator` reload/activation, and automatic `systemd --user` unit discovery + activation (`~/.config/systemd/user/` and `[services].user_enable`).
- Two-stage `/etc` audit (`pacman -Qii` `[modified]` + unowned regular files in `/etc`).
