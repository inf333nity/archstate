use archstate::audit::{
    AuditFilter, build_audit_report, find_unowned_etc_files, parse_pacman_qii_modified,
    parse_pacman_qlq_etc,
};
use archstate::manifest::{MANIFEST_FILE, Manifest};
use archstate::{RuntimeEnv, cmd_apply, cmd_init, cmd_save};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

#[test]
fn init_creates_expected_layout_and_git_repo() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join(".archstate");

    cmd_init(&repo).unwrap();

    assert!(repo.join("packages").is_dir());
    assert!(repo.join("files/home").is_dir());
    assert!(repo.join("files/system").is_dir());
    assert!(repo.join("secrets").is_dir());
    assert!(repo.join(".gitignore").is_file());
    assert!(repo.join(MANIFEST_FILE).is_file());
    assert!(repo.join(".git").is_dir());

    // Loading the generated template manifest must succeed
    let m = Manifest::load_from_repo(&repo).unwrap();
    assert_eq!(m.settings.aur_helper(), Some("paru"));
}

#[test]
fn e2e_save_and_apply_dry_run_on_isolated_tree() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let src_home = tmp.path().join("src_home");
    let src_root = tmp.path().join("src_root");
    let dst_home = tmp.path().join("dst_home");
    let dst_root = tmp.path().join("dst_root");
    let dst_boot = dst_root.join("boot/loader/entries");

    cmd_init(&repo).unwrap();

    // Write tailored manifest
    let manifest_toml = r#"
[settings]
aur_helper = "paru"

[home]
paths = [".config/hypr", ".zshrc"]

[secrets]
paths = [".ssh"]

[system]
paths = [
  "/etc/sddm.conf.d",
  "/etc/systemd/zram-generator.conf",
  "/etc/sudoers.d/pwfeedback",
]

[kernel_params]
params = ["quiet", "splash", "zswap.enabled=0"]

[services]
enable = ["sddm", "NetworkManager"]

[audit]
ignore = ["/etc/NetworkManager/system-connections/*"]
"#;
    fs::write(repo.join(MANIFEST_FILE), manifest_toml).unwrap();

    // Populate isolated source home
    fs::create_dir_all(src_home.join(".config/hypr")).unwrap();
    fs::write(
        src_home.join(".config/hypr/hyprland.conf"),
        "monitor=,preferred,auto,1\n",
    )
    .unwrap();
    fs::write(
        src_home.join(".config/hypr/stale.conf"),
        "to be deleted later\n",
    )
    .unwrap();
    fs::write(src_home.join(".zshrc"), "export EDITOR=nvim\n").unwrap();

    // Populate isolated source .ssh
    let ssh_dir = src_home.join(".ssh");
    fs::create_dir_all(&ssh_dir).unwrap();
    fs::set_permissions(&ssh_dir, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(ssh_dir.join("id_ed25519"), "SECRET-KEY").unwrap();
    fs::set_permissions(
        ssh_dir.join("id_ed25519"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    fs::write(ssh_dir.join("id_ed25519.pub"), "ssh-ed25519 PUB").unwrap();
    fs::set_permissions(
        ssh_dir.join("id_ed25519.pub"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();

    // Populate isolated source root
    fs::create_dir_all(src_root.join("etc/sddm.conf.d")).unwrap();
    fs::write(
        src_root.join("etc/sddm.conf.d/autologin.conf"),
        "[Autologin]\nUser=pd\n",
    )
    .unwrap();
    fs::create_dir_all(src_root.join("etc/systemd")).unwrap();
    fs::write(
        src_root.join("etc/systemd/zram-generator.conf"),
        "[zram0]\nzram-size = ram / 2\n",
    )
    .unwrap();
    fs::create_dir_all(src_root.join("etc/sudoers.d")).unwrap();
    fs::write(
        src_root.join("etc/sudoers.d/pwfeedback"),
        "Defaults pwfeedback\n",
    )
    .unwrap();

    let save_env = RuntimeEnv {
        home_dir: src_home.clone(),
        root_dir: src_root.clone(),
        boot_entries_dir: src_root.join("boot/loader/entries"),
        use_sudo: false,
        run_system_commands: false,
        secret_passphrase: Some("test-passphrase-123".to_string()),
        detected_shell: Some("/usr/bin/fish".to_string()),
    };

    // First save
    cmd_save(&repo, false, false, &save_env).unwrap();
    assert!(repo.join("shell.toml").is_file());
    let saved_shell = archstate::shell::load_shell(&repo).unwrap().unwrap();
    assert_eq!(saved_shell.path, "/usr/bin/fish");
    assert_eq!(saved_shell.package.as_deref(), Some("fish"));
    assert!(repo.join("files/home/.config/hypr/stale.conf").is_file());
    assert!(repo.join("files/home/.zshrc").is_file());
    assert!(
        repo.join("files/system/etc/sddm.conf.d/autologin.conf")
            .is_file()
    );
    assert!(
        repo.join("files/system/etc/systemd/zram-generator.conf")
            .is_file()
    );
    assert!(repo.join("files/system/etc/sudoers.d/pwfeedback").is_file());
    assert!(repo.join("secrets/ssh.tar.gz.age").is_file());

    // Delete stale.conf from source and re-save: stale copy must be cleaned from repo!
    fs::remove_file(src_home.join(".config/hypr/stale.conf")).unwrap();
    cmd_save(&repo, false, true, &save_env).unwrap();
    assert!(!repo.join("files/home/.config/hypr/stale.conf").exists());
    assert!(repo.join("files/home/.config/hypr/hyprland.conf").is_file());

    // Prepare isolated destination with an existing systemd-boot entry
    fs::create_dir_all(&dst_home).unwrap();
    fs::create_dir_all(&dst_boot).unwrap();
    let boot_entry = dst_boot.join("2026-arch.conf");
    let orig_boot =
        "title Arch Linux\nlinux /vmlinuz-linux\noptions root=PARTUUID=aaa-bbb rw quiet\n";
    fs::write(&boot_entry, orig_boot).unwrap();

    let apply_env = RuntimeEnv {
        home_dir: dst_home.clone(),
        root_dir: dst_root.clone(),
        boot_entries_dir: dst_boot.clone(),
        use_sudo: false,
        run_system_commands: false,
        secret_passphrase: Some("test-passphrase-123".to_string()),
        detected_shell: None,
    };

    // Apply --dry-run must NOT modify destination home, root, or boot entry
    cmd_apply(&repo, true, false, false, &apply_env).unwrap();
    assert!(!dst_home.join(".zshrc").exists());
    assert!(!dst_home.join(".ssh").exists());
    assert!(!dst_root.join("etc/sddm.conf.d/autologin.conf").exists());
    assert_eq!(fs::read_to_string(&boot_entry).unwrap(), orig_boot);
    assert!(!dst_boot.join("2026-arch.conf.bak").exists());

    // Real apply into isolated destination TempDir
    cmd_apply(&repo, false, true, false, &apply_env).unwrap();
    assert_eq!(
        fs::read_to_string(dst_home.join(".zshrc")).unwrap(),
        "export EDITOR=nvim\n"
    );
    assert_eq!(
        fs::read_to_string(dst_home.join(".ssh/id_ed25519")).unwrap(),
        "SECRET-KEY"
    );
    assert_eq!(
        fs::metadata(dst_home.join(".ssh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(dst_home.join(".ssh/id_ed25519"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(dst_home.join(".ssh/id_ed25519.pub"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o644
    );
    assert_eq!(
        fs::read_to_string(dst_root.join("etc/sddm.conf.d/autologin.conf")).unwrap(),
        "[Autologin]\nUser=pd\n"
    );
    assert_eq!(
        fs::read_to_string(&boot_entry).unwrap(),
        "title Arch Linux\nlinux /vmlinuz-linux\noptions root=PARTUUID=aaa-bbb rw quiet splash zswap.enabled=0\n"
    );
    assert_eq!(
        fs::read_to_string(dst_boot.join("2026-arch.conf.bak")).unwrap(),
        orig_boot
    );
}

#[test]
fn audit_two_stage_pipeline_end_to_end() {
    let tmp = TempDir::new().unwrap();
    let fake_etc = tmp.path().join("etc");

    fs::create_dir_all(fake_etc.join("sddm.conf.d")).unwrap();
    fs::create_dir_all(fake_etc.join("NetworkManager/system-connections")).unwrap();
    fs::create_dir_all(fake_etc.join("systemd/system/multi-user.target.wants")).unwrap();
    fs::create_dir_all(fake_etc.join("sysctl.d")).unwrap();

    // Owned file
    fs::write(fake_etc.join("pacman.conf"), "# modified").unwrap();
    // Covered by [system].paths directory
    fs::write(fake_etc.join("sddm.conf.d/10-theme.conf"), "[Theme]").unwrap();
    // Ignored by [audit].ignore
    fs::write(
        fake_etc.join("NetworkManager/system-connections/wifi.nmconnection"),
        "[connection]",
    )
    .unwrap();
    // System noise
    fs::write(fake_etc.join("fstab"), "UUID=...").unwrap();
    fs::write(fake_etc.join("pacman.conf.pacnew"), "# pacnew").unwrap();
    // Symlink (must be ignored by Stage B)
    symlink(
        "/usr/lib/systemd/system/sddm.service",
        fake_etc.join("systemd/system/multi-user.target.wants/sddm.service"),
    )
    .unwrap();
    // Genuine unowned file
    fs::write(
        fake_etc.join("sysctl.d/99-custom.conf"),
        "fs.inotify.max_user_watches=524288",
    )
    .unwrap();

    let qii_stdout = "\
Name            : pacman
Backup Files    :
MODIFIED        /etc/pacman.conf
                /etc/pacman.conf [modified]
                /etc/dkms/framework.conf [modified]
                /etc/fstab [modified]
";
    let qlq_stdout = "\
/etc/
/etc/pacman.conf
/etc/fstab
/usr/bin/pacman
";

    let raw_modified = parse_pacman_qii_modified(qii_stdout);
    let owned_etc = parse_pacman_qlq_etc(qlq_stdout);
    let raw_unowned = find_unowned_etc_files(&fake_etc, Path::new("/etc"), &owned_etc);

    let filter = AuditFilter::new(
        &[
            "/etc/sddm.conf.d".to_string(),
            "/etc/dkms/framework.conf".to_string(),
        ],
        &["/etc/NetworkManager/system-connections/*".to_string()],
    )
    .unwrap();

    let report = build_audit_report(raw_modified, raw_unowned, &filter);
    assert_eq!(
        report.modified_configs,
        vec![PathBuf::from("/etc/pacman.conf")]
    );
    assert_eq!(
        report.unowned_etc_files,
        vec![PathBuf::from("/etc/sysctl.d/99-custom.conf")]
    );
}

#[test]
fn apply_dry_run_without_aur_helper_and_with_package_ignore() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let dst_home = tmp.path().join("dst_home");
    let dst_root = tmp.path().join("dst_root");
    let dst_boot = dst_root.join("boot/loader/entries");

    cmd_init(&repo).unwrap();
    fs::create_dir_all(&dst_home).unwrap();
    fs::create_dir_all(&dst_boot).unwrap();

    // Manifest with no aur_helper and a [packages].ignore list
    let manifest_toml = r#"
[packages]
ignore = ["nvidia-*", "obsolete-pkg"]
"#;
    fs::write(repo.join(MANIFEST_FILE), manifest_toml).unwrap();
    fs::write(
        repo.join("packages/pacman.txt"),
        "neovim\nnvidia-dkms\nobsolete-pkg\n",
    )
    .unwrap();
    fs::write(repo.join("packages/aur.txt"), "some-aur-pkg\n").unwrap();

    let env = RuntimeEnv {
        home_dir: dst_home,
        root_dir: dst_root,
        boot_entries_dir: dst_boot,
        use_sudo: false,
        run_system_commands: false,
        secret_passphrase: None,
        detected_shell: None,
    };

    // Dry-run must succeed even without aur_helper set
    cmd_apply(&repo, true, false, true, &env).unwrap();
}
