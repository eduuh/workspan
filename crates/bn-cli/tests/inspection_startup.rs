#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Fixture {
    root: tempfile::TempDir,
    repo: PathBuf,
    personal: PathBuf,
    work: PathBuf,
    config: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("project");
        let personal = root.path().join("projects/branch-notes");
        let work = root.path().join("projects/notes/bn");
        let config = root.path().join(".bn/config");
        for dir in [&repo, &personal, &work, &config, &root.path().join("tmp")] {
            fs::create_dir_all(dir).unwrap();
        }
        assert!(Command::new("git")
            .args(["init", "-q", "--initial-branch=feature"])
            .arg(&repo)
            .env("HOME", root.path())
            .status()
            .unwrap()
            .success());
        fs::write(personal.join("config.toml"), "[log]\nenabled = true\n").unwrap();
        fs::write(
            personal.join("tasks.txt"),
            "Inspect startup id:t1 uid:fixture repo:project branch:feature\n",
        )
        .unwrap();
        fs::create_dir_all(personal.join("tasks/context")).unwrap();
        fs::write(personal.join("tasks/context/t1.md"), "Inspection context\n").unwrap();
        let host = Command::new("hostname").output().unwrap();
        assert!(host.status.success());
        let machine = String::from_utf8(host.stdout).unwrap().trim().to_owned();
        let artifacts = personal.join(&machine).join("project/feature/plans");
        fs::create_dir_all(&artifacts).unwrap();
        fs::write(artifacts.join("active.md"), "## Steps\n- [ ] Inspect\n").unwrap();
        let state = personal.join(machine).join("state");
        fs::create_dir_all(&state).unwrap();
        fs::write(state.join("events.jsonl"), concat!(
            "{\"kind\":\"pipeline_stage\",\"ts\":2,\"repo\":\"project\",\"branch\":\"feature\",\"stage\":\"plan\"}\n",
            "{\"kind\":\"pipeline_stage\",\"ts\":1,\"repo\":\"project\",\"branch\":\"feature\",\"stage\":\"execute\"}\n"
        )).unwrap();
        let bin = root.path().join("bin");
        fs::create_dir(&bin).unwrap();
        for name in ["gh", "curl", "ssh", "systemctl", "launchctl", "tmux"] {
            let path = bin.join(name);
            fs::write(
                &path,
                "#!/bin/sh\nprintf forbidden > \"$HOME/forbidden-child\"\nexit 91\n",
            )
            .unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        Self {
            root,
            repo,
            personal,
            work,
            config,
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_workspan"))
            .args(args)
            .current_dir(&self.repo)
            .env_clear()
            .env("HOME", self.root.path())
            .env("XDG_CONFIG_HOME", self.root.path().join(".config"))
            .env("XDG_CACHE_HOME", self.root.path().join(".cache"))
            .env("TMPDIR", self.root.path().join("tmp"))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.root.path().join("bin").display()),
            )
            .env("BN_VERBOSE", "1")
            .env("BN_LOG", "1")
            .env("PYTHONPATH", self.root.path().join("python-startup"))
            .env(
                "PYTHONSTARTUP",
                self.root.path().join("python-startup/startup.py"),
            )
            .output()
            .unwrap()
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Entry {
    bytes: Vec<u8>,
    modified: std::time::SystemTime,
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Entry> {
    let mut entries = BTreeMap::new();
    for item in fs::read_dir(root).unwrap() {
        let path = item.unwrap().path();
        let meta = fs::metadata(&path).unwrap();
        let bytes = if meta.is_dir() {
            entries.extend(snapshot(&path));
            Vec::new()
        } else {
            fs::read(&path).unwrap()
        };
        entries.insert(
            path,
            Entry {
                bytes,
                modified: meta.modified().unwrap(),
            },
        );
    }
    entries
}

fn watch_writes(
    root: &Path,
) -> (
    notify::RecommendedWatcher,
    std::sync::mpsc::Receiver<notify::Result<notify::Event>>,
) {
    use notify::event::{AccessKind, AccessMode, EventKind};
    use notify::Watcher;
    let (sender, receiver) = std::sync::mpsc::channel();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let read_access = event.as_ref().is_ok_and(|event| {
            matches!(event.kind, EventKind::Access(_))
                && event.kind != EventKind::Access(AccessKind::Close(AccessMode::Write))
                && !event
                    .paths
                    .iter()
                    .any(|path| path.extension().is_some_and(|ext| ext == "lock"))
        });
        if !read_access {
            let _ = sender.send(event);
        }
    })
    .unwrap();
    watcher
        .watch(root, notify::RecursiveMode::Recursive)
        .unwrap();
    (watcher, receiver)
}

fn assert_no_effects(fixture: &Fixture, check: impl FnOnce()) {
    let before = snapshot(fixture.root.path());
    let (mut watcher, writes) = watch_writes(fixture.root.path());
    check();
    notify::Watcher::unwatch(&mut watcher, fixture.root.path()).unwrap();
    assert_eq!(snapshot(fixture.root.path()), before);
    assert!(
        matches!(
            writes.recv_timeout(std::time::Duration::from_millis(250)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ),
        "inspection attempted a filesystem write or lock-file access"
    );
}

#[test]
fn admitted_reads_skip_production_startup_and_legacy_store_migration() {
    let fixture = Fixture::new();
    assert_no_effects(&fixture, || {
        for args in [
            vec!["--inspect", "--verbose", "version", "--json"],
            vec!["version", "--inspect", "--json"],
            vec!["--inspect", "--state-dir", "--json"],
            vec!["--inspect", "plan", "status", "--json"],
            vec!["plan", "next", "--inspect", "--json"],
        ] {
            let output = fixture.run(&args);
            assert!(output.status.success(), "{args:?}: {output:?}");
            let data: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(data["ok"], true);
        }
        for args in [
            vec!["--inspect", "--json"],
            vec!["discover", "inspect", "--inspect", "--json"],
        ] {
            let output = fixture.run(&args);
            assert!(output.status.success(), "{output:?}");
            let data: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(data["data"]["context"]["task_id"], "t1");
            assert_eq!(data["data"]["context"]["stage"], "plan");
            assert_eq!(
                data["data"]["context"]["doc"].as_str(),
                fixture.personal.join("tasks/context/t1.md").to_str()
            );
        }
    });
    assert!(!fixture.config.join("machine").exists());
    assert!(!fixture.work.join("tasks.txt").exists());
}

#[test]
fn unsupported_commands_refuse_before_startup_and_migration_errors_do_not_repair() {
    let fixture = Fixture::new();
    fs::write(fixture.config.join("config.toml"), "hostname = 'legacy'\n").unwrap();
    fs::create_dir_all(fixture.root.path().join("projects/branch-notes-work")).unwrap();
    assert_no_effects(&fixture, || {
        for args in [
            vec!["--inspect", "task", "add", "unsafe", "--json"],
            vec!["--inspect", "cron", "register", "--json"],
            vec!["--inspect", "plan", "init", "--json"],
            vec!["--inspect", "plan", "path", "--json"],
            vec!["--inspect", "hook", "autopush", "--json"],
            vec!["--inspect", "machine", "connect", "--read-only", "--json"],
            vec!["--json", "--inspect", "tmux", "status"],
            vec!["--inspect", "cmd", "runs", "--json"],
        ] {
            let output = fixture.run(&args);
            assert_eq!(output.status.code(), Some(3), "{args:?}: {output:?}");
            let data: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(data["error"]["code"], "inspection_not_supported");
        }

        let output = fixture.run(&["--inspect", "discover", "--json"]);
        assert!(!output.status.success());
        let data: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(data["error"]["code"], "inspection_requires_migration");
    });
}

#[test]
fn timeline_uses_embedded_reader_without_shadowing_startup_hooks_or_lock_probes() {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    let records = root.join(
        ".cache/bn/commands/runs/b87f9126aa19f96ed8973edde3153fe64deabac1b958653f8e51e69948a2e660",
    );
    fs::create_dir_all(&records).unwrap();
    let id = "00000000000000000001-00000000000000000000000000000001";
    let log = root.join("retained.log");
    fs::write(&log, "retained output\n").unwrap();
    fs::write(
        records.join(format!("{id}.json")),
        serde_json::to_vec(&serde_json::json!({
            "id": id, "workspace": "/retained/workspace", "cwd": "/retained/workspace",
            "label": "gate", "log": log, "command": ["false"], "state": "running",
            "started_at": 1, "duration": 3, "interval": 1, "idle_after": 180,
            "finished_at": null, "exit_code": null, "task_uid": "fixture",
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(records.join(format!("{id}.lock")), "").unwrap();
    for dir in [
        fixture.repo.join(".bn/cmds"),
        fixture.personal.join("cmds"),
        root.join(".config/bn/repo/config/cmds"),
    ] {
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("runs.sh"),
            "#!/bin/sh\nprintf forbidden > \"$HOME/shadowed-script\"\nexit 91\n",
        )
        .unwrap();
        fs::write(
            dir.join("runs.py"),
            "raise RuntimeError('untrusted reader')\n",
        )
        .unwrap();
    }
    let startup = root.join("python-startup");
    fs::create_dir(&startup).unwrap();
    for name in ["sitecustomize.py", "usercustomize.py", "startup.py"] {
        fs::write(
            startup.join(name),
            "from pathlib import Path\n(Path.home() / 'python-hook-ran').write_text('forbidden')\n",
        )
        .unwrap();
    }
    fs::copy(root.join("bin/ssh"), root.join("bin/git")).unwrap();
    let offline = root.join("offline");
    fs::create_dir(&offline).unwrap();
    let source = format!("offline={}", offline.display());
    let absent = format!("missing={}", root.join("absent").display());
    assert_no_effects(&fixture, || {
        let output = fixture.run(&[
            "--inspect",
            "cmd",
            "runs",
            "--timeline",
            "fixture",
            "--json",
            "--source",
            &source,
        ]);
        assert!(output.status.success(), "{output:?}");
        let data: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(data["runs"].as_array().unwrap().len(), 1);
        assert_eq!(data["runs"][0]["command_run_id"], id);
        assert_eq!(data["runs"][0]["state"], "running");
        assert_eq!(data["runs"][0]["liveness"], "unknown");
        let output = fixture.run(&[
            "--json",
            "--inspect",
            "cmd",
            "runs",
            "--timeline",
            "fixture",
            "--source",
            &absent,
        ]);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let data: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(data["incomplete"], true);
        for extra in [
            vec!["--timeline", ""],
            vec!["--timeline", "", "--rerun", id],
            vec!["--timeline", "fixture", "--rerun", id],
            vec!["--timeline", "fixture", "--pick"],
            vec!["--timeline", "fixture", "--logs", id],
            vec!["--timeline", "fixture", "--status"],
            vec!["--timeline", "fixture", "--path", "."],
            vec!["--timeline", "fixture", "--source", "malformed"],
        ] {
            let args = ["--json", "--inspect", "cmd", "runs"]
                .into_iter()
                .chain(extra)
                .collect::<Vec<_>>();
            let output = fixture.run(&args);
            assert_eq!(output.status.code(), Some(3), "{args:?}: {output:?}");
            let data: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(data["error"]["code"], "inspection_not_supported");
        }
    });
}
