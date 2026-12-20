#![cfg(unix)]

use anyhow::{ensure, Context, Result};
use bn_e2e::{proof, Sandbox};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(8);

fn tm(sb: &Sandbox, args: &[&str]) -> Result<String> {
    let output = sb.tmux(args)?;
    ensure!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim_end().to_owned())
}

fn private_file(dir: &Path, prefix: &str, suffix: &str) -> Result<PathBuf> {
    let path = fs::read_dir(dir)?
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|v| v.to_str())
                .is_some_and(|s| s.starts_with(prefix) && s.ends_with(suffix))
        })
        .context("expected a private file")?;
    ensure!(dir.metadata()?.permissions().mode() & 0o777 == 0o700);
    ensure!(path.metadata()?.permissions().mode() & 0o777 == 0o600);
    Ok(path)
}

#[test]
#[ignore = "e2e: needs a built workspan and tmux"]
fn session_naming_never_discards_a_numbered_command_window() -> Result<()> {
    if !proof::tmux_available() {
        return Ok(());
    }
    let sb = Sandbox::new()?;
    let repo = sb.repo();
    let create = |name: &str| {
        tm(
            &sb,
            &[
                "new-session",
                "-dP",
                "-F",
                "#{session_id}",
                "-s",
                name,
                "-c",
                repo.to_str().context("repo path")?,
                "cat",
            ],
        )
    };
    let first = create("71")?;
    sb.workspan(["tmux", "name-session", &first])?
        .expect_success()?;
    ensure!(sb.tmux_sessions()? == ["repo"]);
    let second = create("72")?;
    sb.workspan(["tmux", "name-session", &second])?
        .expect_success()?;
    ensure!(
        tm(
            &sb,
            &[
                "display-message",
                "-p",
                "-t",
                &format!("{second}:"),
                "#{session_name}"
            ]
        )? == "72"
    );
    Ok(())
}

#[test]
#[ignore = "e2e: needs a built workspan and tmux"]
fn private_layout_restores_history_once_without_overwriting_live_sessions() -> Result<()> {
    if !proof::tmux_available() {
        return Ok(());
    }
    let sb = Sandbox::new()?;
    sb.seed_bare_repo("repo")?;
    let repo = sb.repo();
    let dir = repo.to_str().context("repo path")?;
    let id = tm(
        &sb,
        &[
            "new-session",
            "-dP",
            "-F",
            "#{pane_id}",
            "-s",
            "repo",
            "-n",
            "main",
            "-c",
            dir,
            "cat",
        ],
    )?;
    tm(
        &sb,
        &["set", "-g", "@resurrect-capture-pane-contents", "on"],
    )?;
    tm(&sb, &["set", "-g", "@continuum-restore", "on"])?;
    tm(&sb, &["set", "-g", "@continuum-restore-max-delay", "120"])?;
    tm(&sb, &["send-keys", "-t", &id, "-l", "saved history"])?;
    tm(&sb, &["split-window", "-h", "-t", &id, "-c", dir, "cat"])?;
    tm(&sb, &["resize-pane", "-Z", "-t", &id])?;
    tm(
        &sb,
        &[
            "new-window",
            "-d",
            "-t",
            "repo:7",
            "-n",
            "branch two",
            "-c",
            dir,
            "cat",
        ],
    )?;
    tm(&sb, &["new-session", "-d", "-s", "orphan", "cat"])?;
    sb.wait_for("pane history", WAIT, |s| {
        s.capture_pane(&id)
            .is_ok_and(|t| t.contains("saved history"))
    })?;
    sb.workspan(["tmux", "save"])?.expect_success()?;
    let path = private_file(&sb.path("home/.local/state/bn/tmux-layouts"), "", ".json")?;
    let data = fs::read_to_string(&path)?;
    ensure!(
        data.contains("saved history") && !data.contains("orphan"),
        "snapshot did not filter by repo"
    );
    tm(&sb, &["kill-session", "-t", "=repo"])?;
    sb.workspan(["tmux", "save", "--periodic"])?
        .expect_success()?;
    ensure!(data == fs::read_to_string(&path)?, "save interval ignored");
    tm(&sb, &["set", "-g", "@workspan_restore_state", "pending"])?;
    sb.workspan(["tmux", "save", "--quiet"])?.expect_success()?;
    ensure!(
        data == fs::read_to_string(&path)?,
        "early hook replaced layout"
    );
    sb.workspan(["tmux", "restore", "--startup"])?
        .expect_success()?;
    sb.wait_for("restored history", WAIT, |s| {
        s.capture_pane("repo:0.0")
            .is_ok_and(|t| t.contains("saved history"))
    })?;
    ensure!(
        tm(
            &sb,
            &[
                "display-message",
                "-p",
                "-t",
                "repo:0",
                "#{window_panes} #{window_zoomed_flag} #{pane_current_path}"
            ]
        )? == format!("2 1 {dir}")
    );
    ensure!(sb.tmux_windows()?.contains(&"repo:branch two".to_string()));
    tm(&sb, &["rename-window", "-t", "repo:7", "user edits"])?;
    tm(&sb, &["kill-window", "-t", "repo:0"])?;
    sb.workspan(["tmux", "restore"])?.expect_success()?;
    ensure!(sb.tmux_windows()?.contains(&"repo:user edits".to_string()));
    sb.wait_for("missing window restored", WAIT, |s| {
        s.capture_pane("repo:0.0")
            .is_ok_and(|t| t.contains("saved history"))
    })?;
    tm(&sb, &["kill-session", "-t", "=repo"])?;
    sb.workspan(["tmux", "restore", "--startup"])?
        .expect_success()?;
    ensure!(sb.tmux_sessions()? == ["orphan"]);
    Ok(())
}

#[test]
#[ignore = "e2e: needs a built workspan, tmux and tar"]
fn legacy_layout_and_archive_are_read_only_and_commands_are_not_replayed() -> Result<()> {
    if !proof::tmux_available() {
        return Ok(());
    }
    let sb = Sandbox::new()?;
    let dir = sb.path("home/.tmux/resurrect");
    sb.fake_agent("nvim", &bn_e2e::shims::Behavior::Succeed)?;
    fs::write(sb.repo().join("Session.vim"), "")?;
    fs::create_dir_all(dir.join("pane_contents"))?;
    let record = format!("pane\trepo\t2\t1\t:*\t1\tmain\t:{}\t1\tnvim\t:touch should-not-run\nwindow\trepo\t2\t:legacy\t1\t:*\t\toff\nstate\trepo\t\n", sb.repo().display());
    fs::write(dir.join("original.txt"), &record)?;
    symlink("original.txt", dir.join("last"))?;
    fs::write(dir.join("pane_contents/pane-repo:2.1"), "ARCHIVE TEXT\n")?;
    ensure!(sb
        .command(Path::new("tar"))
        .current_dir(&dir)
        .args(["-czf", "pane_contents.tar.gz", "./pane_contents/"])
        .status()?
        .success());
    fs::remove_dir_all(dir.join("pane_contents"))?;
    tm(&sb, &["new-session", "-d", "-s", "survivor", "cat"])?;
    tm(&sb, &["set", "-g", "@resurrect-strategy-nvim", "session"])?;
    tm(
        &sb,
        &["set", "-g", "@resurrect-capture-pane-contents", "on"],
    )?;
    let archive = dir.join("pane_contents.tar.gz");
    let bytes = fs::read(&archive)?;
    fs::write(&archive, "truncated")?;
    ensure!(sb.workspan(["tmux", "restore"])?.code != Some(0));
    sb.workspan(["tmux", "save", "--quiet"])?.expect_success()?;
    ensure!(sb.tmux_sessions()? == ["survivor"]);
    fs::write(&archive, bytes)?;
    sb.workspan(["tmux", "restore"])?.expect_success()?;
    sb.wait_for("archive text", WAIT, |s| {
        s.capture_pane("repo:2")
            .is_ok_and(|t| t.contains("ARCHIVE TEXT"))
            && s.shim_calls()
                .iter()
                .any(|(bin, cwd, args)| bin == "nvim" && Path::new(cwd) == s.repo() && args == "-S")
    })?;
    ensure!(fs::read_link(dir.join("last"))? == Path::new("original.txt"));
    ensure!(fs::read_to_string(dir.join("last"))? == record);
    ensure!(!dir.join("pane_contents").exists() && !sb.repo().join("should-not-run").exists());
    Ok(())
}

#[test]
#[ignore = "e2e: needs a built workspan and tmux"]
fn pane_recording_is_opt_in_private_and_leaves_foreign_pipes_alone() -> Result<()> {
    if !proof::tmux_available() {
        return Ok(());
    }
    let sb = Sandbox::new()?;
    let logs = sb.path("home/.local/state/bn/tmux-logs");
    let id = tm(
        &sb,
        &[
            "new-session",
            "-dP",
            "-F",
            "#{pane_id}",
            "-s",
            "repo",
            "cat",
        ],
    )?;
    tm(&sb, &["split-window", "-t", &id, "cat"])?;
    sb.workspan(["tmux", "borders"])?.expect_success()?;
    ensure!(
        tm(
            &sb,
            &["display-message", "-p", "-t", &id, "#{pane-border-status}"]
        )? == "top"
    );
    ensure!(!logs.exists());
    let log = |action: &str| sb.workspan(["tmux", "log", action, &id]);
    log("toggle")?.expect_success()?;
    tm(&sb, &["send-keys", "-t", &id, "-l", "RECORD_ME"])?;
    sb.wait_for("active log", WAIT, |_| {
        private_file(&logs, "tmux-%", ".log")
            .is_ok_and(|p| fs::read_to_string(p).is_ok_and(|t| t.contains("RECORD_ME")))
    })?;
    log("toggle")?.expect_success()?;
    tm(&sb, &["send-keys", "-t", &id, "-l", &"line\n".repeat(50)])?;
    tm(&sb, &["send-keys", "-t", &id, "-l", "NOT_RECORDED"])?;
    sb.wait_for("new output", WAIT, |s| {
        s.capture_pane(&id)
            .is_ok_and(|t| t.contains("NOT_RECORDED") && !t.contains("RECORD_ME"))
    })?;
    log("screen")?.expect_success()?;
    log("history")?.expect_success()?;
    let read = |prefix: &str| -> Result<String> {
        Ok(fs::read_to_string(private_file(&logs, prefix, ".log")?)?)
    };
    ensure!(!read("tmux-%")?.contains("NOT_RECORDED"));
    ensure!(
        read("tmux-screen-")?.contains("NOT_RECORDED")
            && !read("tmux-screen-")?.contains("RECORD_ME")
    );
    ensure!(read("tmux-history-")?.contains("RECORD_ME"));
    if tm(&sb, &["display-message", "-p", "#{>=:#{version},3.8}"])? == "1" {
        log("times")?.expect_success()?;
        let timed = read("tmux-history-times-")?;
        ensure!(timed.lines().any(|line| line
            .split_once("RECORD_ME")
            .is_some_and(|(prefix, _)| prefix.bytes().any(|b| b.is_ascii_digit()))));
    }
    tm(&sb, &["pipe-pane", "-t", &id, "sleep 30"])?;
    let stale = private_file(&logs, "tmux-%", ".log")?;
    tm(
        &sb,
        &[
            "set",
            "-p",
            "-t",
            &id,
            "@bn_logging_file",
            stale.to_str().context("log path")?,
        ],
    )?;
    ensure!(log("toggle")?.code != Some(0));
    ensure!(tm(&sb, &["display-message", "-p", "-t", &id, "#{pane_pipe}"])? == "1");
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "e2e: needs a built workspan and tmux"]
fn clipboard_pastes_into_the_requested_pane_and_cleans_up_the_private_buffer() -> Result<()> {
    if !proof::tmux_available()
        || fs::read_to_string("/proc/version").is_ok_and(|v| v.to_lowercase().contains("microsoft"))
    {
        return Ok(());
    }
    let sb = Sandbox::new()?;
    sb.fake_agent("wl-paste", &bn_e2e::shims::Behavior::Succeed)?;
    let pane = tm(
        &sb,
        &[
            "new-session",
            "-dP",
            "-F",
            "#{pane_id}",
            "-s",
            "repo",
            "cat",
        ],
    )?;
    let other = tm(
        &sb,
        &["split-window", "-P", "-F", "#{pane_id}", "-t", &pane, "cat"],
    )?;
    tm(&sb, &["set-buffer", "unrelated"])?;
    let paste = sb
        .command(&sb.path("home/.config/bn/workspan"))
        .env("WAYLAND_DISPLAY", "sandbox")
        .env_remove("DISPLAY")
        .args(["tmux", "clipboard", "paste", &pane])
        .output()?;
    ensure!(
        paste.status.success(),
        "{}",
        String::from_utf8_lossy(&paste.stderr)
    );
    sb.wait_for("clipboard paste", WAIT, |s| {
        s.capture_pane(&pane)
            .is_ok_and(|text| text.contains("[fake-agent] done"))
    })?;
    ensure!(!sb.capture_pane(&other)?.contains("[fake-agent] done"));
    ensure!(tm(&sb, &["show-buffer"])? == "unrelated");
    Ok(())
}

#[test]
#[ignore = "e2e: needs a built workspan and tmux"]
fn a_visible_hint_copies_the_literal_url_and_tab_inserts_without_enter() -> Result<()> {
    if !proof::tmux_available() {
        return Ok(());
    }
    let sb = Sandbox::new()?;
    sb.fake_agent("nvim", &bn_e2e::shims::Behavior::Succeed)?;
    let repo = sb.repo();
    let id = tm(
        &sb,
        &[
            "new-session",
            "-dP",
            "-F",
            "#{pane_id}",
            "-s",
            "repo",
            "-c",
            repo.to_str().context("source directory")?,
            "cat",
        ],
    )?;
    tm(&sb, &["set", "-s", "set-clipboard", "off"])?;
    let url = "https://example.test/path?q=1&x=2";
    tm(&sb, &["send-keys", "-t", &id, "-l", url])?;
    sb.wait_for("literal URL", WAIT, |s| {
        s.capture_pane(&id).is_ok_and(|t| t.contains(url))
    })?;
    let bin = sb.path("home/.config/bn/workspan");
    let launch = |verb: &str| {
        tm(
            &sb,
            &[
                "new-window",
                "-P",
                "-F",
                "#{pane_id}",
                bin.to_str().context("binary path")?,
                "tmux",
                verb,
                &id,
            ],
        )
    };
    let hints = launch("hints")?;
    sb.wait_for("visible hint", WAIT, |s| {
        s.capture_pane(&hints)
            .is_ok_and(|t| t.contains("attps://example.test"))
    })?;
    tm(&sb, &["send-keys", "-t", &hints, "a"])?;
    sb.wait_for("copied URL", WAIT, |s| {
        tm(s, &["show-buffer"]).is_ok_and(|t| t == url)
    })?;
    if sb
        .command(Path::new("fzf"))
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        let picker = launch("extract")?;
        sb.wait_for("history picker", WAIT, |s| {
            s.capture_pane(&picker).is_ok_and(|t| t.contains(url))
        })?;
        tm(&sb, &["send-keys", "-t", &picker, "Tab"])?;
        sb.wait_for("literal insert", WAIT, |s| {
            s.capture_pane(&id).is_ok_and(|t| t.trim() == url.repeat(2))
        })?;
        tm(&sb, &["send-keys", "-t", &id, "Enter"])?;
        sb.wait_for("line echoed by cat", WAIT, |s| {
            s.capture_pane(&id)
                .is_ok_and(|t| t.matches(url).count() == 4)
        })?;
        tm(&sb, &["send-keys", "-t", &id, "-l", "example.test.rs"])?;
        sb.wait_for("file in source pane", WAIT, |s| {
            s.capture_pane(&id)
                .is_ok_and(|t| t.contains("example.test.rs"))
        })?;
        let picker = launch("extract")?;
        sb.wait_for("file in picker", WAIT, |s| {
            s.capture_pane(&picker)
                .is_ok_and(|t| t.contains("example.test.rs"))
        })?;
        tm(&sb, &["send-keys", "-t", &picker, "C-e"])?;
        let expected = format!("-- {}", repo.join("example.test.rs").display());
        sb.wait_for("editor in picker terminal", WAIT, |s| {
            s.shim_calls().iter().any(|(bin, cwd, args)| {
                bin == "nvim" && Path::new(cwd) == repo && args == &expected
            })
        })?;
    }
    Ok(())
}
