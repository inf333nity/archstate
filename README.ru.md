# archstate

[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.88%2B-orange.svg)](https://www.rust-lang.org/)
[![Platform: Arch Linux](https://img.shields.io/badge/platform-Arch%20Linux-1793d1.svg)](https://archlinux.org/)

*Read this in other languages: [English](README.md)*

**archstate** — декларативная CLI-утилита на Rust для бэкапа и развёртывания состояния Arch Linux (и производных: CachyOS, EndeavourOS и др.) по белому списку (`manifest.toml`), с нативным шифрованием секретов по паролю (`age` scrypt).

## Возможности

- **Белый список в `manifest.toml`**: хранятся только явно указанные конфиги в `$HOME`, системные файлы и секреты. Удалённые из системы файлы автоматически очищаются из репозитория при `save`.
- **Умная работа с пакетами**:
  - Выгрузка и восстановление `pacman -Qqen` (`packages/pacman.txt`) и `pacman -Qqem` (`packages/aur.txt`).
  - Поддержка ignorelist `[packages].ignore` (точные имена и glob-паттерны, например `"nvidia-*"`), применяемого при `save` и `apply`.
  - Автоматическая синхронизация баз (`sudo pacman -Syu --noconfirm --ask=4`) перед установкой.
  - Опциональный `aur_helper` (`paru` / `yay`): ставится автоматически из репозиториев `pacman` или сборкой из AUR (`makepkg`), если указан и отсутствует; если не указан — AUR-пакеты пропускаются без ошибки.
  - Несуществующие пакеты пропускаются с предупреждением, а конфликты пакетов разрешаются автоматически (`--ask=4` + поштучный фолбэк).
- **Автосохранение оболочки (shell)**: `archstate save` определяет shell, из которого запущена утилита, и сохраняет его в `shell.toml`; `archstate apply` устанавливает пакет (при необходимости) и назначает его shell по умолчанию (`sudo chsh -s`).
- **Нативное шифрование секретов**: упаковка в `.tar.gz` в памяти (с сохранением прав и симлинков, пропуском Unix-сокетов/FIFO/устройств) и шифрование через крейт `age` (`scrypt` + `ChaCha20-Poly1305`) без внешней утилиты `age`. При восстановлении `~/.ssh` принудительно выставляются права `0700` на каталог и `0600` на приватные ключи.
- **Безопасное восстановление системы**:
  - `/etc/sudoers.d/*`: временный файл → `chown root:root` + `chmod 0440` → валидация `sudo visudo -cf` → атомарный `mv`.
  - `systemd-boot`: идемпотентное дописывание `[kernel_params].params` в `options` существующих `/boot/loader/entries/*.conf` с бэкапом `.bak`, не затрагивая `root=PARTUUID=...`.
  - Сервисы и zram: `systemctl enable` для `[services].enable`, запуск `systemd-zram-setup@zram0.service` при восстановлении `/etc/systemd/zram-generator.conf`, а также `systemctl --user daemon-reload` / `enable` / `start` для пользовательских юнитов из `~/.config/systemd/user/` и `[services].user_enable`.
- **Двухэтапный `audit`**: находит изменённые пакетные конфиги (`LC_ALL=C sudo pacman -Qii`) и ничейные обычные файлы в `/etc` (без симлинков), отфильтровывая системный шум, `[audit].ignore` и пути из `[system].paths`.

## Сборка и установка

Требуется Rust **1.88+** (Edition 2024):

```bash
git clone https://github.com/<your-username>/archstate.git
cd archstate
cargo build --release
install -Dm755 target/release/archstate ~/.local/bin/archstate
```

## Использование

По умолчанию репозиторий состояния располагается в `~/.archstate` (переопределяется глобальным флагом `--repo <PATH>`).

```bash
# 1. Инициализация репозитория состояния
archstate init

# 2. Настройка ~/.archstate/manifest.toml и сохранение текущего состояния
archstate save
archstate save --push            # git add -A, commit (если есть diff) и push
archstate save --skip-secrets    # без перешифрования секретов

# 3. Аудит неучтённых изменений в /etc
archstate audit

# 4. Развёртывание состояния на новой системе
archstate apply --dry-run        # просмотр плана и диффов без изменений
archstate apply                  # полное развёртывание
archstate apply --skip-packages --skip-secrets
```

## Структура репозитория состояния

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

## Документация

- [Справочник конфигурации (`manifest.toml` и `shell.toml`)](docs/configuration.md)
- [Архитектура, шифрование и модель безопасности](docs/architecture.md)
- [Руководство для контрибьюторов](CONTRIBUTING.md)
- [История изменений](CHANGELOG.md)

## Лицензия

MIT — см. [LICENSE](LICENSE).
