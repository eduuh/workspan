#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn login_defaults_to_oauth_without_starting_legacy_automation_or_changing_provider() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config");
    let bin = dir.path().join("bin");
    fs::create_dir(&config).unwrap();
    fs::create_dir(&bin).unwrap();
    fs::write(config.join("config.toml"), "[tasks]\nprovider = \"file\"\n").unwrap();
    let legacy = bin.join("playwright-cli");
    fs::write(
        &legacy,
        "#!/bin/sh\nprintf attempted > \"$HOME/legacy-login\"\nexit 91\n",
    )
    .unwrap();
    fs::set_permissions(&legacy, fs::Permissions::from_mode(0o755)).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_workspan"))
        .args(["forge", "login", "--json", "--timeout", "0"])
        .current_dir(dir.path())
        .env_clear()
        .env("HOME", dir.path())
        .env("BN_CONFIG_DIR", &config)
        .env("BN_CONFIG", config.join("config.toml"))
        .env("BN_NO_CATCHUP", "1")
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .output()
        .unwrap();

    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success());
    assert!(
        stdout.contains("no Forge OAuth client secret"),
        "{stdout}\n{stderr}"
    );
    assert!(!dir.path().join("legacy-login").exists());
    assert!(!config.join("forge-token").exists());
    assert!(!config.join("forge-oauth.json").exists());
    assert_eq!(
        fs::read_to_string(config.join("config.toml")).unwrap(),
        "[tasks]\nprovider = \"file\"\n"
    );
}
