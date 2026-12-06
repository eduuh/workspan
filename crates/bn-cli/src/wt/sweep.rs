//! `workspan wt sweep [--apply] [--windows]` — the worktree-sweep skill's mechanical half for the
//! current repo. It runs the three reclaimers in the skill's safe order (reap, pool prune, prune),
//! dry-run unless `--apply`, each refusing dirty or in-use trees on its own. `--windows` adds the
//! tmux pass: it classifies the repo session's windows and, with `--apply`, closes only those whose
//! every pane is a shell and whose worktree is gone, or whose panes are all dead. Never an attached
//! session, the `planning` session, or a `main` window. Finished cron windows in the `machine`
//! session are listed, never closed: that is machine-wide and needs the user's approval.

use super::*;
use std::collections::BTreeMap;

const SHELLS: [&str; 4] = ["zsh", "bash", "sh", "fish"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pane {
    pub session: String,
    pub attached: bool,
    pub window_id: String,
    pub window_name: String,
    pub command: String,
    pub path: String,
    pub dead: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WindowClass {
    /// Every pane is dead (a `remain-on-exit` corpse). Closed with `--apply`.
    Dead,
    /// Every pane is at a shell and every pane's directory is gone. Closed with `--apply`.
    OutlivedWorktree,
    /// A `machine`-session window whose panes all sit at a shell. Listed only.
    FinishedCron,
}

impl WindowClass {
    fn label(self) -> &'static str {
        match self {
            Self::Dead => "dead panes",
            Self::OutlivedWorktree => "outlived its worktree",
            Self::FinishedCron => "finished cron (machine-wide: not closed)",
        }
    }

    fn closable(self) -> bool {
        !matches!(self, Self::FinishedCron)
    }
}

fn parse_panes(raw: &str) -> Vec<Pane> {
    raw.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            (f.len() == 7).then(|| Pane {
                session: f[0].to_string(),
                attached: f[1] != "0",
                window_id: f[2].to_string(),
                window_name: f[3].to_string(),
                command: f[4].to_string(),
                path: f[5].to_string(),
                dead: f[6] == "1",
            })
        })
        .collect()
}

/// Classify one window from its panes; `None` is a keep. The protected set is checked first.
pub(crate) fn classify(
    repo: &str,
    panes: &[Pane],
    exists: impl Fn(&str) -> bool,
) -> Option<WindowClass> {
    let first = panes.first()?;
    if first.attached || first.session == "planning" || first.window_name == "main" {
        return None;
    }
    if first.session == repo && panes.iter().all(|p| p.dead) {
        return Some(WindowClass::Dead);
    }
    if !panes.iter().all(|p| !p.dead && SHELLS.contains(&p.command.as_str())) {
        return None;
    }
    if first.session == repo && panes.iter().all(|p| !exists(&p.path)) {
        return Some(WindowClass::OutlivedWorktree);
    }
    (first.session == "machine").then_some(WindowClass::FinishedCron)
}

fn sweep_windows(repo: &str, apply: bool) -> usize {
    let fmt = "#{session_name}\t#{session_attached}\t#{window_id}\t#{window_name}\t#{pane_current_command}\t#{pane_current_path}\t#{pane_dead}";
    let Some(raw) = tmux(&["list-panes", "-a", "-F", fmt]) else {
        println!("windows: no tmux server");
        return 0;
    };
    let mut by_window: BTreeMap<String, Vec<Pane>> = BTreeMap::new();
    for p in parse_panes(&raw) {
        by_window.entry(p.window_id.clone()).or_default().push(p);
    }
    let mut closed = 0;
    for (id, panes) in &by_window {
        let Some(class) = classify(repo, panes, |p| Path::new(p).exists()) else {
            continue;
        };
        let name = format!("{}:{}", panes[0].session, panes[0].window_name);
        if apply && class.closable() {
            if tmux_run(&["kill-window", "-t", id]) {
                closed += 1;
                println!("closed {id} {name} — {}", class.label());
            } else {
                println!("failed to close {id} {name}");
            }
        } else {
            println!("would close {id} {name} — {}", class.label());
        }
    }
    closed
}

pub(crate) fn cmd_sweep(cfg: &Config, apply: bool, windows: bool) -> bool {
    let Some(bare) = find_bare_repo(&cwd()) else {
        eprintln!("wt sweep: run it inside a repo; it never sweeps every repo");
        return false;
    };
    let repo = bare
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mode = if apply { "apply" } else { "dry run" };
    println!("== sweep {repo} ({mode}) ==");
    println!("-- 1. reap merged and leaked worktrees");
    let reaped = cmd_reap(cfg, true, false, apply);
    println!("-- 2. pool prune");
    let pruned = super::run_code(
        cfg,
        WtCmd::Pool {
            action: PoolCmd::Prune {
                repo: Some(repo.clone()),
                yes: apply,
                all: false,
                verbose: true,
            },
        },
    ) == 0;
    let registrations = if apply {
        println!("-- 3. prune stale registrations");
        cmd_prune(cfg)
    } else {
        println!("-- 3. prune stale registrations: skipped in a dry run");
        true
    };
    if windows {
        println!("-- 4. tmux windows");
        let closed = sweep_windows(&repo, apply);
        if apply {
            println!("windows closed: {closed}");
        }
    }
    reaped && pruned && registrations
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(session: &str, window: &str, cmd: &str, path: &str, dead: bool) -> Pane {
        Pane {
            session: session.into(),
            attached: false,
            window_id: "@1".into(),
            window_name: window.into(),
            command: cmd.into(),
            path: path.into(),
            dead,
        }
    }

    const GONE: fn(&str) -> bool = |_| false;
    const HERE: fn(&str) -> bool = |_| true;

    #[test]
    fn a_shell_window_whose_worktree_is_gone_is_closable() {
        let w = [pane("bn", "feat-x", "zsh", "/gone", false)];
        assert_eq!(classify("bn", &w, GONE), Some(WindowClass::OutlivedWorktree));
    }

    #[test]
    fn a_window_whose_worktree_exists_is_kept() {
        let w = [pane("bn", "feat-x", "zsh", "/here", false)];
        assert_eq!(classify("bn", &w, HERE), None);
    }

    #[test]
    fn anything_running_a_non_shell_is_kept() {
        let w = [
            pane("bn", "feat-x", "zsh", "/gone", false),
            pane("bn", "feat-x", "claude", "/gone", false),
        ];
        assert_eq!(classify("bn", &w, GONE), None);
    }

    #[test]
    fn protected_windows_are_kept() {
        let mut attached = pane("bn", "feat-x", "zsh", "/gone", true);
        attached.attached = true;
        assert_eq!(classify("bn", &[attached], GONE), None);
        assert_eq!(classify("bn", &[pane("bn", "main", "zsh", "/gone", false)], GONE), None);
        assert_eq!(classify("planning", &[pane("planning", "x", "zsh", "/gone", true)], GONE), None);
    }

    #[test]
    fn other_repos_are_out_of_scope() {
        let w = [pane("other", "feat-x", "zsh", "/gone", false)];
        assert_eq!(classify("bn", &w, GONE), None);
        assert_eq!(classify("bn", &[pane("other", "x", "zsh", "/gone", true)], GONE), None);
    }

    #[test]
    fn all_dead_panes_close_but_a_mix_is_kept() {
        let dead = [pane("bn", "x", "zsh", "/here", true)];
        assert_eq!(classify("bn", &dead, HERE), Some(WindowClass::Dead));
        let mixed = [pane("bn", "x", "zsh", "/here", true), pane("bn", "x", "cargo", "/here", false)];
        assert_eq!(classify("bn", &mixed, HERE), None);
    }

    #[test]
    fn finished_cron_windows_are_listed_but_never_closable() {
        let w = [pane("machine", "dep-prs", "bash", "/home", false)];
        let class = classify("bn", &w, HERE);
        assert_eq!(class, Some(WindowClass::FinishedCron));
        assert!(!class.unwrap().closable());
    }

    #[test]
    fn panes_parse_from_tmux_format() {
        let rows = parse_panes("bn\t0\t@3\tfeat\tzsh\t/p\t0\nbad line\n");
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].window_id.as_str(), rows[0].dead), ("@3", false));
    }
}
