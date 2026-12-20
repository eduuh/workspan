//! `workspan machine build-setup <repo>`: make this machine a scheduled pool build machine.
//! Each step checks first and reports ok, done or NEEDS YOU, so rerunning it is how a machine is
//! checked. Nothing here prompts; a step that needs a person is listed with what to run.

use super::{join, prerequisites::Platform, settings};
use crate::Config;
use std::io;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use toml_edit::{Array, DocumentMut, Item, Table};

pub(super) struct Build {
    pub repo: String,
    pub url: Option<String>,
    pub branch: String,
    pub work: bool,
    pub depth: String,
    pub filter: String,
}

#[derive(Default)]
struct Report {
    lines: Vec<String>,
    needs: Vec<String>,
}

impl Report {
    fn ok(&mut self, s: String) {
        self.lines.push(format!("  ok    {s}"));
    }
    fn done(&mut self, s: String) {
        self.lines.push(format!("  done  {s}"));
    }
    fn needs(&mut self, s: String) {
        self.lines.push(format!("  NEEDS YOU  {s}"));
        self.needs.push(s);
    }
}

fn plain(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(['.', '-'])
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
}

fn table<'a>(doc: &'a mut DocumentMut, name: &str) -> io::Result<&'a mut dyn toml_edit::TableLike> {
    doc.entry(name)
        .or_insert(Item::Table(Table::new()))
        .as_table_like_mut()
        .ok_or_else(|| io::Error::other(format!("[{name}] is not a table")))
}

fn include(doc: &mut DocumentMut, name: &str, key: &str, item: &str) -> io::Result<()> {
    let list = table(doc, name)?
        .entry(key)
        .or_insert(toml_edit::value(Array::new()))
        .as_array_mut()
        .ok_or_else(|| io::Error::other(format!("{name}.{key} is not a list")))?;
    if !list.iter().any(|v| v.as_str() == Some(item)) {
        list.push(item);
    }
    Ok(())
}

/// The machine config with cron on and `repo` listed and scheduled; `None` when already so.
/// Edits in place, so comments and unrelated settings stay exactly as they were.
fn machine_config(text: &str, repo: &str) -> io::Result<Option<String>> {
    let mut doc: DocumentMut = text.parse().map_err(io::Error::other)?;
    let machine = table(&mut doc, "machine")?;
    if machine.get("cron").and_then(Item::as_bool) != Some(true) {
        machine.insert("cron", toml_edit::value(true));
    }
    include(&mut doc, "machine", "repos", repo)?;
    include(&mut doc, "pool", "scheduled", repo)?;
    let out = doc.to_string();
    Ok((out != text).then_some(out))
}

fn work_config(text: &str, repo: &str) -> io::Result<Option<String>> {
    let mut doc: DocumentMut = text.parse().map_err(io::Error::other)?;
    include(&mut doc, "work", "work_repos", &repo.to_ascii_lowercase())?;
    let out = doc.to_string();
    Ok((out != text).then_some(out))
}

fn edit(
    report: &mut Report,
    path: &Path,
    what: &str,
    dry_run: bool,
    change: impl Fn(&str) -> io::Result<Option<String>>,
) -> io::Result<()> {
    let Some(text) = change(&settings::read(path)?)? else {
        report.ok(what.to_owned());
        return Ok(());
    };
    if dry_run {
        report
            .lines
            .push(format!("  would update {what} ({})", path.display()));
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    settings::write(path, &text)?;
    report.done(format!("{what} ({})", path.display()));
    Ok(())
}

fn run(program: &str, args: &[&str], env: &[(&str, &str)]) -> io::Result<Output> {
    Command::new(program)
        .args(args)
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .output()
}

fn last_line(out: &Output) -> String {
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    text.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("no output")
        .trim()
        .to_owned()
}

fn linger(report: &mut Report) -> io::Result<()> {
    let user = join::username()?;
    let state = run(
        "loginctl",
        &["show-user", &user, "-p", "Linger", "--value"],
        &[],
    );
    if state.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "yes") {
        report.ok("linger".into());
    } else if run("loginctl", &["enable-linger", &user], &[]).is_ok_and(|o| o.status.success()) {
        report.done("linger enabled".into());
    } else {
        report.needs(format!(
            "enable linger once: sudo loginctl enable-linger {user}"
        ));
    }
    Ok(())
}

pub(super) fn setup(cfg: &Config, build: &Build, dry_run: bool) -> io::Result<String> {
    if !plain(&build.repo) || !plain(&build.branch) {
        return Err(io::Error::other("expected a plain repo and branch name"));
    }
    let exe = std::env::current_exe()?;
    let exe = exe
        .to_str()
        .ok_or_else(|| io::Error::other("workspan's path is not UTF-8"))?;
    let platform = Platform::current();
    let mut report = Report::default();
    let repo = &build.repo;

    edit(
        &mut report,
        &bn_core::resolver::machine_config_path(),
        &format!("machine config: cron on, {repo} listed and scheduled"),
        dry_run,
        |text| machine_config(text, repo),
    )?;
    if build.work {
        edit(
            &mut report,
            &bn_core::resolver::config_root().join("config.toml"),
            "work repo routing",
            dry_run,
            |text| work_config(text, repo),
        )?;
    }

    let bare = bn_core::repos::bare_dir(cfg).join(format!("{repo}.git"));
    if dry_run {
        let mut steps = Vec::new();
        if matches!(platform, Platform::Linux | Platform::Wsl) {
            steps.push("enable linger".to_owned());
        }
        steps.push("register workspan timers, keeping self-update paused".into());
        if platform == Platform::Wsl {
            steps.push("install the WSL sign-in keeper (workspan machine wsl install)".into());
        }
        steps.push("run workspan machine setup, preserving the saved hosting opt-out".into());
        steps.push(format!(
            "clone {repo} into {} unless origin/{} is there (depth {}, filter {})",
            bare.display(),
            build.branch,
            build.depth,
            build.filter
        ));
        for step in steps {
            report.lines.push(format!("  would {step}"));
        }
        return Ok(format!(
            "build-setup {} for {repo} (preview):\n{}",
            cfg.machine(),
            report.lines.join("\n")
        ));
    }

    if matches!(platform, Platform::Linux | Platform::Wsl) {
        linger(&mut report)?;
    }

    if run(exe, &["cron", "register"], &[]).is_ok_and(|o| o.status.success()) {
        let _ = run(exe, &["cron", "unregister", "self-update"], &[]);
        report.ok("workspan timers registered (self-update paused)".into());
    } else {
        report.needs("workspan cron register failed; run it by hand to see why".into());
    }

    if platform == Platform::Wsl {
        match run(exe, &["machine", "wsl", "install"], &[]) {
            Ok(o) if o.status.success() => report.ok("WSL sign-in keeper".into()),
            Ok(o) => report.needs(format!(
                "WSL keeper: {}; run: workspan machine wsl install",
                last_line(&o)
            )),
            Err(e) => report.needs(format!("WSL keeper: {e}")),
        }
    }

    // A build machine may intentionally be connect-only; setup must preserve that saved opt-out.
    match run(exe, &["machine", "setup"], &[]) {
        Ok(o) if o.status.success() => report.ok(format!("tunnels: {}", last_line(&o))),
        Ok(o) => report.needs(format!(
            "machine setup: {} (sign in: workspan machine setup --interactive)",
            last_line(&o)
        )),
        Err(e) => report.needs(format!("machine setup: {e}")),
    }

    let bare_arg = bare.to_string_lossy();
    let origin = format!("refs/remotes/origin/{}", build.branch);
    let cloned = run(
        "git",
        &[
            "--git-dir",
            &bare_arg,
            "rev-parse",
            "--verify",
            "-q",
            &origin,
        ],
        &[],
    )
    .is_ok_and(|o| o.status.success());
    if cloned {
        report.ok(format!("{repo} cloned ({})", bare.display()));
    } else if let Some(url) = &build.url {
        let refspec = format!("+refs/heads/{0}:refs/remotes/origin/{0}", build.branch);
        let env = [
            ("GCM_INTERACTIVE", "never"),
            ("WT_CLONE_DEPTH", build.depth.as_str()),
            ("WT_CLONE_FILTER", build.filter.as_str()),
            ("WT_FETCH_REFSPEC", refspec.as_str()),
        ];
        match run(exe, &["wt", "clone", url], &env) {
            Ok(o) if o.status.success() => report.done(format!("{repo} cloned")),
            _ => report.needs(format!(
                "{repo} clone failed; check its git credentials, then rerun this"
            )),
        }
    } else {
        report.needs(format!("no {repo} clone and no --url to clone it from"));
    }

    let body = report.lines.join("\n");
    if report.needs.is_empty() {
        Ok(format!(
            "build-setup {} for {repo}:\n{body}\nready: pool builds run on this machine's schedule; check with workspan machine fleet",
            cfg.machine()
        ))
    } else {
        Err(io::Error::other(format!(
            "build-setup {} for {repo} needs you:\n{body}",
            cfg.machine()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_edits_keep_comments_and_settings_and_are_idempotent() {
        let text = "# mine\n[machine]\nrepos = [\"a\"] # keep\nname = \"x\"\n\n[other]\nk = 1\n";
        let once = machine_config(text, "b").unwrap().unwrap();
        assert!(once.starts_with("# mine\n[machine]\n"));
        assert!(once.contains("# keep") && once.contains("name = \"x\"") && once.contains("k = 1"));
        let parsed: DocumentMut = once.parse().unwrap();
        assert_eq!(parsed["machine"]["cron"].as_bool(), Some(true));
        assert_eq!(parsed["machine"]["repos"].as_array().unwrap().len(), 2);
        assert_eq!(parsed["pool"]["scheduled"][0].as_str(), Some("b"));
        assert!(machine_config(&once, "b").unwrap().is_none());
        assert!(work_config("", "Repo")
            .unwrap()
            .unwrap()
            .contains("\"repo\""));
    }
}
