use super::{mesh, settings, Report};
use crate::{cmd::machine::maintenance::unattended::capture, Config};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

const BOT: &str = "workspan@users.noreply.github.com";
const REPORTS: &str = "refs/heads/bn-status/*:refs/bn-status/*";

trait Repository {
    fn git(&self, args: &[&str], input: Option<&str>) -> io::Result<String>;
}

struct Notes(PathBuf);

impl Notes {
    fn locate(cfg: &Config) -> Option<Self> {
        // The default work root can fall back to personal notes. Never
        // infer a publication destination from that or a containing repo.
        if cfg.work_root == cfg.personal_root
            && std::env::var_os("BN_NOTES_DIR").is_none_or(|s| s.is_empty())
        {
            return None;
        }
        let mut root = cfg.work_root.canonicalize().ok()?;
        if !root.join(".git").exists() && root.file_name()? == "bn" {
            root.pop();
        }
        root.join(".git").exists().then_some(Self(root))
    }
}

impl Repository for Notes {
    fn git(&self, args: &[&str], input: Option<&str>) -> io::Result<String> {
        let mut command = crate::git::git_command(&[
            "-c",
            "remote.origin.mirror=false",
            "-c",
            "commit.gpgSign=false",
        ]);
        for key in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_COMMON_DIR",
            "GIT_NAMESPACE",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_PARAMETERS",
        ] {
            command.env_remove(key);
        }
        command
            .current_dir(&self.0)
            .args(args)
            .env("GIT_ALLOW_PROTOCOL","ssh:https:file")
            .env("GIT_NO_REPLACE_OBJECTS","1")
            .env("GIT_NO_LAZY_FETCH","1")
            .env("GIT_AUTHOR_NAME","workspan")
            .env("GIT_COMMITTER_NAME","workspan")
            .env("GIT_AUTHOR_EMAIL",BOT)
            .env("GIT_COMMITTER_EMAIL",BOT)
            .env("GIT_SSH_COMMAND",concat!(
                "ssh -oBatchMode=yes -oStrictHostKeyChecking=yes -oClearAllForwardings=yes ",
                "-oForwardAgent=no -oConnectTimeout=10 -oServerAliveInterval=10 -oServerAliveCountMax=3"
            ));
        let result = capture(command, input, Duration::from_secs(45))?;
        if !result.success {
            return Err(io::Error::other(format!("notes git {} failed", args[0])));
        }
        Ok(result.stdout.trim_end().to_owned())
    }
}

fn object_id(value: &str) -> io::Result<&str> {
    if matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(value)
    } else {
        Err(io::Error::other("invalid report object id"))
    }
}

fn read_report(repo: &dyn Repository, object: &str) -> io::Result<Report> {
    let path = format!("{object}:tunnels.status");
    let size = repo.git(&["cat-file", "-s", &path], None)?;
    if !size.parse::<usize>().is_ok_and(|n| n <= 1024) {
        return Err(io::Error::other("unexpected report size"));
    }
    Report::parse(&repo.git(&["cat-file", "blob", &path], None)?)
        .ok_or_else(|| io::Error::other("invalid notes report"))
}

pub(super) fn cached(cfg: &Config, name: &str) -> Option<Report> {
    let repo = Notes::locate(cfg)?;
    read_report(&repo, &format!("refs/bn-status/{name}")).ok()
}

fn previous(
    repo: &dyn Repository,
    name: &str,
    remote: &str,
) -> io::Result<Option<(String, Report)>> {
    let listing = repo.git(&["ls-remote", "--heads", "origin", remote], None)?;
    if listing.is_empty() {
        return Ok(None);
    }
    let oid = object_id(
        listing
            .strip_suffix(&format!("\t{remote}"))
            .unwrap_or_default(),
    )?;
    let subject = format!("tunnel report: {name}");
    let stamp = repo.git(
        &[
            "show",
            "-s",
            "--no-notes",
            "--no-show-signature",
            "--format=%ae%n%s",
            oid,
        ],
        None,
    )?;
    let tree = repo.git(&["ls-tree", oid], None)?;
    let blob = tree
        .strip_prefix("100644 blob ")
        .and_then(|s| s.strip_suffix("\ttunnels.status"));
    if !stamp.split_once('\n').is_some_and(|(author, title)| {
        matches!(author, BOT | "workspan@localhost") && title == subject
    }) || blob.is_none_or(|s| object_id(s).is_err())
    {
        return Err(io::Error::other("refusing an unrecognized notes branch"));
    }
    Ok(Some((oid.to_owned(), read_report(repo, oid)?)))
}

fn send(repo: &dyn Repository, name: &str, report: &Report) -> io::Result<Report> {
    let remote = format!("refs/heads/bn-status/{name}");
    let origin = repo.git(&["remote", "get-url", "--all", "origin"], None)?;
    if origin.lines().count() != 1
        || origin == "origin"
        || origin != repo.git(&["remote", "get-url", "--push", "--all", "origin"], None)?
    {
        return Err(io::Error::other(
            "reports require one matching notes fetch and push destination",
        ));
    }
    repo.git(
        &[
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-prune",
            "--no-auto-maintenance",
            "--no-write-fetch-head",
            "--no-recurse-submodules",
            "--refmap=",
            "origin",
            REPORTS,
        ],
        None,
    )?;
    let parent = previous(repo, name, &remote)?;
    if let Some((_, prior)) = &parent {
        if !report.changed_or_due(prior) {
            return Ok(*prior);
        }
    }
    // Build a single-file tree directly from the allowlisted report.
    // No user checkout, index, working branch or force push is involved.
    let blob = repo.git(&["hash-object", "-w", "--stdin"], Some(&report.text()))?;
    let entry = format!("100644 blob {}\ttunnels.status\n", object_id(&blob)?);
    let tree = repo.git(&["mktree"], Some(&entry))?;
    let subject = format!("tunnel report: {name}");
    let mut args = vec!["commit-tree", object_id(&tree)?, "-m", &subject];
    if let Some((parent, _)) = &parent {
        args.extend(["-p", parent.as_str()]);
    }
    let commit = repo.git(&args, None)?;
    let refspec = format!("{}:{remote}", object_id(&commit)?);
    repo.git(
        &[
            "push",
            "--quiet",
            "--no-follow-tags",
            "--recurse-submodules=no",
            "origin",
            &refspec,
        ],
        None,
    )?;
    Ok(*report)
}

fn synchronize(
    repo: &dyn Repository,
    marker: &Path,
    name: &str,
    report: &Report,
) -> io::Result<()> {
    if !settings::valid_name(name, 63) || marker.is_symlink() {
        return Err(io::Error::other("invalid report destination"));
    }
    if !report.due(marker)? {
        return Ok(());
    }
    let published = send(repo, name, report)?;
    // Retry failed publications even when the local heartbeat hasn't changed.
    settings::write(marker, &published.text())?;
    Ok(())
}

pub(super) fn available(cfg: &Config) -> bool {
    Notes::locate(cfg).is_some()
}

pub(super) fn status(cfg: &Config, name: &str) -> String {
    if !available(cfg) {
        return "no dedicated work-notes repository".into();
    }
    let marker = mesh::cache(&format!("tunnel-published/{name}"));
    let Some(report) = settings::read(&marker)
        .ok()
        .and_then(|text| Report::parse(&text))
    else {
        return "not published yet".into();
    };
    let age = bn_core::util::now_epoch_secs().saturating_sub(report.at);
    if age < 0 {
        return "timestamp in the future".into();
    }
    format!(
        "published {}m ago{}",
        age / 60,
        if age > 1500 { " (stale)" } else { "" }
    )
}

pub(super) fn share(cfg: &Config, name: &str, report: &Report) {
    let Some(repo) = Notes::locate(cfg) else {
        return;
    };
    if !settings::valid_name(name, 63) {
        return;
    }
    let marker = mesh::cache(&format!("tunnel-published/{name}"));
    if let Err(e) = synchronize(&repo, &marker, name, report) {
        eprintln!("machine maintenance: offline report not published ({e}); retrying next pass");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::machine::report::Reason;
    use std::cell::Cell;

    #[derive(Default)]
    struct Fake {
        sent: Cell<usize>,
        fail: Cell<bool>,
        foreign: Cell<bool>,
    }

    impl Repository for Fake {
        fn git(&self, args: &[&str], input: Option<&str>) -> io::Result<String> {
            let id = "a".repeat(40);
            let prior = self.sent.get() >= 2;
            match args[0] {
                "remote" => Ok("notes".into()),
                "fetch" => Ok(String::new()),
                "ls-remote" if prior => Ok(format!("{id}\trefs/heads/bn-status/lab")),
                "ls-remote" => Ok(String::new()),
                "show" => Ok("workspan@localhost\ntunnel report: lab".into()),
                "ls-tree" if self.foreign.get() => Ok(format!("100644 blob {id}\tuser-data")),
                "ls-tree" => Ok(format!("100644 blob {id}\ttunnels.status")),
                "cat-file" if args[1] == "-s" => Ok("40".into()),
                "cat-file" => Ok("at=1\nrole=host\nhost=ok\nreason=\n".into()),
                "hash-object" if input.and_then(Report::parse).is_some() => Ok(id),
                "mktree" => Ok(id),
                "commit-tree" if !prior || args.ends_with(&["-p", id.as_str()]) => Ok(id),
                "push"
                    if args.last().copied()
                        == Some(format!("{id}:refs/heads/bn-status/lab").as_str())
                        && !args.iter().any(|a| a.starts_with("--force")) =>
                {
                    self.sent.set(self.sent.get() + 1);
                    if self.fail.get() {
                        return Err(io::Error::other("offline"));
                    }
                    Ok(String::new())
                }
                _ => Err(io::Error::other("unexpected git operation")),
            }
        }
    }

    #[test]
    fn failed_publication_is_retried_and_unrelated_branches_are_never_replaced() {
        let dir = tempfile::tempdir_in(".").unwrap();
        let marker = dir.path().join("sent");
        let repo = Fake::default();
        let mut report = Report::new(true, Some(true), Reason::Healthy);
        repo.fail.set(true);
        assert!(synchronize(&repo, &marker, "lab", &report).is_err());
        assert!(!marker.exists());
        repo.fail.set(false);
        synchronize(&repo, &marker, "lab", &report).unwrap();
        report.at += 60;
        synchronize(&repo, &marker, "lab", &report).unwrap();
        assert_eq!(repo.sent.get(), 2);
        report.reason = Reason::SignedOut;
        synchronize(&repo, &marker, "lab", &report).unwrap();
        report.at += 900;
        synchronize(&repo, &marker, "lab", &report).unwrap();
        repo.foreign.set(true);
        report.reason = Reason::Healthy;
        assert!(synchronize(&repo, &marker, "lab", &report).is_err());
        assert_eq!(repo.sent.get(), 4);
    }
}
