#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

fn cli(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_workspan"));
    command
        .current_dir(root)
        .env_clear()
        .env("HOME", root)
        .env("GIT_CEILING_DIRECTORIES", root.parent().unwrap())
        .env("PATH", "/usr/bin:/bin")
        .env("BN_NO_CATCHUP", "1")
        .env("BN_CMD_TASK_UID", "task")
        .env("BN_CMD_ATTEMPT_ID", "attempt");
    command
}

fn records(root: &Path) -> Vec<Value> {
    let output = cli(root).args(["cmd", "runs", "--json"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn pooled_start_uses_notes_argv_in_the_checkout_and_honors_a_user_script_override() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let checkout = root.join("worktrees/demo/_pool/3");
    fs::create_dir_all(&checkout).unwrap();
    fs::write(checkout.join("marker"), "pool slot\n").unwrap();
    fs::write(checkout.join("$HOME"), "literal argument\n").unwrap();
    let jobs = root.join("notes/jobs/demo");
    fs::create_dir_all(&jobs).unwrap();
    fs::write(jobs.join("start.json"), r#"{"argv":["cat","marker"]}"#).unwrap();
    let mut cmd = cli(root);
    cmd.current_dir(&checkout)
        .env("BN_WORKTREE_DIR", root.join("worktrees"))
        .env("BN_NOTES_DIR", root.join("notes"))
        .args([
            "build",
            "--repo",
            "demo",
            "--branch",
            "remote-app",
            "start",
            "--",
            "$HOME",
        ]);
    let output = cmd.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"pool slot\nliteral argument\n");
    fs::write(jobs.join("start.sh"), "exit 37\n").unwrap();
    assert_eq!(cmd.output().unwrap().status.code(), Some(37));
}

#[test]
fn native_run_preserves_arguments_logs_and_task_scope_without_shipped_scripts() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let ran = cli(root)
        .args([
            "cmd",
            "run",
            "--label",
            "private",
            "--",
            "printf",
            "<%s>",
            "two words",
            "",
            "$HOME",
            "--flag",
        ])
        .output()
        .unwrap();
    assert!(ran.status.success(), "{ran:?}");
    assert_eq!(ran.stdout, b"<two words><><$HOME><--flag>");
    let original = records(root).remove(0);
    let id = original["id"].as_str().unwrap();
    let log = Path::new(original["log"].as_str().unwrap());
    assert_eq!(
        fs::metadata(log).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(fs::read(log).unwrap(), ran.stdout);
    let retry = cli(root)
        .args(["cmd", "runs", "--rerun", id])
        .output()
        .unwrap();
    assert!(retry.status.success(), "{retry:?}");
    assert_eq!(retry.stdout, ran.stdout);
    let after = records(root).remove(0);
    assert_ne!(original["log"], after["log"]);
    assert_eq!(after["task_uid"], "task");
    assert!(after.get("attempt_id").is_none());
    assert!(!cli(root)
        .env("BN_CMD_TASK_UID", "other")
        .args(["cmd", "runs", "--rerun", id])
        .output()
        .unwrap()
        .status
        .success());

    let overrides = root.join("overrides");
    fs::create_dir(&overrides).unwrap();
    fs::write(overrides.join("runs.sh"), "exit 37\n").unwrap();
    let mut normal = cli(root);
    normal
        .env("BN_CMDS_DIR", &overrides)
        .args(["cmd", "runs", "--timeline", "task", "--json"]);
    assert_eq!(normal.output().unwrap().status.code(), Some(37));
    let inspected = cli(root)
        .env("BN_CMDS_DIR", &overrides)
        .env("PATH", &overrides)
        .args(["--inspect", "cmd", "runs", "--timeline", "task", "--json"])
        .output()
        .unwrap();
    assert!(inspected.status.success(), "{inspected:?}");
    let data: Value = serde_json::from_slice(&inspected.stdout).unwrap();
    assert_eq!(data["runs"].as_array().unwrap().len(), 2);
    assert_eq!(data["runs"][0]["command_run_id"], id);
    assert!(!String::from_utf8(inspected.stdout)
        .unwrap()
        .contains("private"));
}

#[test]
fn deadline_records_terminal_state_after_a_quiet_child_and_preserves_failure_output() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let ran = cli(root)
        .args([
            "cmd",
            "run",
            "--label",
            "gate",
            "--interval",
            "0.03",
            "--idle-after",
            "0.04",
            "--timeout",
            "0.2",
            "--",
            "sleep",
            "8",
        ])
        .output()
        .unwrap();
    assert_eq!(ran.status.code(), Some(124), "{ran:?}");
    let status = String::from_utf8(ran.stderr).unwrap();
    assert!(status.contains("Still running: gate") && status.contains("WARNING: no output"));
    let record = records(root).remove(0);
    assert_eq!(record["state"], "timed_out");
    assert_eq!(record["cleanup_complete"], true);
    let failed = cli(root)
        .args(["cmd", "run", "--", "cat", "missing-input"])
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(1));
    let failure = records(root).remove(0);
    let retained = cli(root)
        .args(["cmd", "runs", "--logs", failure["id"].as_str().unwrap()])
        .output()
        .unwrap();
    assert!(String::from_utf8(retained.stdout)
        .unwrap()
        .contains("missing-input"));
}
