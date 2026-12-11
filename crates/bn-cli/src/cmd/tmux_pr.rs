//! `workspan tmux-pr <path>` — the focused worktree's PR number and CI state for the status bar:
//! `#45 ✓` (green), `#45 ✗` (red), `#45 ◌` (running), `#45 merged`.
//!
//! The bar reruns this every `status-interval`, so it never calls `gh` itself. It prints the
//! cached answer and, when that is older than [`FRESH_SECS`], starts one detached
//! `workspan tmux-pr --refresh` to fetch a new one; a lock file stops a second refresh starting
//! while one is in flight. The first look at a branch therefore prints nothing, and the PR shows on
//! the next repaint. The check verdict is the merge gate's own (`wt::merge::classify_check`), so
//! the bar and `workspan wt merge` agree on what "green" means.
use crate::wt::merge::{Checks, classify_check, rollup_verdict};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const FRESH_SECS: u64 = 60;

/// One cached answer: `None` when the branch has no PR (or `gh` could not say).
#[derive(Debug, PartialEq)]
pub(crate) struct PrState {
    number: u64,
    state: String,
    checks: Checks,
}

fn checks_code(c: Checks) -> &'static str {
    match c {
        Checks::Green => "green",
        Checks::Red => "red",
        Checks::Pending => "pending",
        Checks::None => "none",
    }
}

fn checks_from(code: &str) -> Checks {
    match code {
        "green" => Checks::Green,
        "red" => Checks::Red,
        "pending" => Checks::Pending,
        _ => Checks::None,
    }
}

/// The cache line: `number\tstate\tchecks`, or `none`.
pub(crate) fn encode(pr: Option<&PrState>) -> String {
    match pr {
        Some(p) => format!("{}\t{}\t{}", p.number, p.state, checks_code(p.checks)),
        None => "none".into(),
    }
}

pub(crate) fn decode(line: &str) -> Option<PrState> {
    let mut f = line.trim().splitn(3, '\t');
    let number = f.next()?.parse().ok()?;
    let state = f.next()?.to_string();
    let checks = checks_from(f.next().unwrap_or(""));
    Some(PrState {
        number,
        state,
        checks,
    })
}

/// `gh pr view --json number,state,statusCheckRollup` output → a [`PrState`].
pub(crate) fn parse_view(json: &str) -> Option<PrState> {
    #[derive(serde::Deserialize)]
    struct View {
        number: u64,
        state: String,
        #[serde(default, rename = "statusCheckRollup")]
        rollup: Vec<Run>,
    }
    #[derive(serde::Deserialize)]
    struct Run {
        #[serde(default)]
        status: String,
        #[serde(default)]
        conclusion: String,
        #[serde(default)]
        state: String,
    }
    let v: View = serde_json::from_str(json).ok()?;
    let checks = rollup_verdict(
        v.rollup
            .iter()
            .map(|r| classify_check(&r.status, &r.conclusion, &r.state)),
    );
    Some(PrState {
        number: v.number,
        state: v.state,
        checks,
    })
}

/// The bar fragment for a cached PR. Light theme gets the Tokyo Night Day counterparts.
pub(crate) fn render(pr: &PrState, light: bool) -> String {
    let (green, red, amber, dim, purple) = if light {
        ("#587539", "#f52a65", "#8c6c3e", "#8990b3", "#7847bd")
    } else {
        ("#9ece6a", "#f7768e", "#e0af68", "#565f89", "#bb9af7")
    };
    let n = pr.number;
    match pr.state.as_str() {
        "MERGED" => format!("#[fg={purple}]##{n} merged "),
        "CLOSED" => format!("#[fg={dim}]##{n} closed "),
        _ => match pr.checks {
            Checks::Green => format!("#[fg={dim}]##{n} #[fg={green}]✓ "),
            Checks::Red => format!("#[fg={dim}]##{n} #[fg={red}]✗ "),
            Checks::Pending => format!("#[fg={dim}]##{n} #[fg={amber}]◌ "),
            Checks::None => format!("#[fg={dim}]##{n} "),
        },
    }
}

fn git_in(path: &Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(path)
        .args(args)
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !s.is_empty()).then_some(s)
}

/// The worktree root and branch at `path`, or `None` off a branch or on the default branch,
/// which never has a PR of its own.
fn worktree_branch(path: &Path) -> Option<(PathBuf, String)> {
    let root = git_in(path, &["rev-parse", "--show-toplevel"])?;
    let branch = git_in(path, &["branch", "--show-current"])?;
    if matches!(branch.as_str(), "main" | "master") {
        return None;
    }
    Some((PathBuf::from(root), branch))
}

fn cache_file(root: &Path, branch: &str) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (root, branch).hash(&mut h);
    bn_core::resolver::state_dir()
        .join("tmux-pr")
        .join(format!("{:016x}", h.finish()))
}

fn age(path: &Path) -> Option<Duration> {
    let m = std::fs::metadata(path).ok()?.modified().ok()?;
    SystemTime::now().duration_since(m).ok()
}

/// Print the cached fragment for `path`, starting a background refresh when it is stale.
pub(crate) fn emit_tmux_pr(path: &str) {
    let Some((root, branch)) = worktree_branch(Path::new(path)) else {
        return;
    };
    let cache = cache_file(&root, &branch);
    let cached = std::fs::read_to_string(&cache).ok();
    if let Some(pr) = cached.as_deref().and_then(decode) {
        let light = std::env::var("BN_TMUX_THEME").is_ok_and(|t| t == "light");
        print!("{}", render(&pr, light));
    }
    refresh_if_stale(&cache, &["tmux-pr", "--refresh", path], &root);
}

/// When `cache` is older than [`FRESH_SECS`] and no refresh started in that time (its `.lock`),
/// start `workspan <args>` detached in `cwd` to rewrite it. The bar's callers print what is cached
/// and return; the refresh removes the lock when it is done. Shared with the second row's mesh
/// segment.
pub(crate) fn refresh_if_stale(cache: &Path, args: &[&str], cwd: &Path) {
    let fresh = Duration::from_secs(FRESH_SECS);
    if age(cache).is_some_and(|a| a < fresh) {
        return;
    }
    let lock = cache.with_extension("lock");
    if age(&lock).is_some_and(|a| a < fresh) {
        return;
    }
    let _ = std::fs::create_dir_all(cache.parent().unwrap_or(Path::new(".")));
    let _ = std::fs::write(&lock, "");
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe)
            .args(args)
            .current_dir(cwd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
}

/// `--refresh`: ask `gh` (bounded, so a hung call cannot pile up) and rewrite the cache.
pub(crate) fn refresh_tmux_pr(path: &str) {
    let Some((root, branch)) = worktree_branch(Path::new(path)) else {
        return;
    };
    let cache = cache_file(&root, &branch);
    let json = bn_wt::gh::gh_capture_bounded(
        &[
            "pr",
            "view",
            &branch,
            "--json",
            "number,state,statusCheckRollup",
        ],
        Duration::from_secs(15),
    );
    let pr = json.as_deref().and_then(parse_view);
    let _ = std::fs::write(&cache, encode(pr.as_ref()));
    let _ = std::fs::remove_file(cache.with_extension("lock"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_view_folds_its_checks_with_the_merge_gate_rules() {
        let red = r#"{"number":45,"state":"OPEN","statusCheckRollup":[
            {"status":"COMPLETED","conclusion":"SUCCESS"},
            {"status":"COMPLETED","conclusion":"FAILURE"}]}"#;
        assert_eq!(parse_view(red).unwrap().checks, Checks::Red);
        let running = r#"{"number":45,"state":"OPEN","statusCheckRollup":[
            {"status":"IN_PROGRESS","conclusion":""}]}"#;
        assert_eq!(parse_view(running).unwrap().checks, Checks::Pending);
        let bare = r#"{"number":7,"state":"OPEN","statusCheckRollup":[]}"#;
        assert_eq!(parse_view(bare).unwrap().checks, Checks::None);
        assert!(parse_view("not json").is_none());
    }

    #[test]
    fn the_cache_line_round_trips_and_none_means_no_pr() {
        let pr = PrState {
            number: 45,
            state: "OPEN".into(),
            checks: Checks::Green,
        };
        assert_eq!(decode(&encode(Some(&pr))), Some(pr));
        assert_eq!(decode(&encode(None)), None);
    }

    #[test]
    fn the_fragment_escapes_the_hash_and_marks_each_state() {
        let mk = |state: &str, checks| PrState {
            number: 45,
            state: state.into(),
            checks,
        };
        assert!(render(&mk("OPEN", Checks::Green), false).contains("##45 #[fg=#9ece6a]✓"));
        assert!(render(&mk("OPEN", Checks::Red), false).contains("✗"));
        assert!(render(&mk("OPEN", Checks::Pending), false).contains("◌"));
        assert!(render(&mk("MERGED", Checks::Green), false).contains("merged"));
        assert!(render(&mk("OPEN", Checks::Green), true).contains("#587539"));
    }
}
