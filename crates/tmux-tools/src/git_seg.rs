//! A tmux status-bar segment for the git state of a directory: branch, ahead/behind, dirty count,
//! with the branch linked to its GitHub page on tmux 3.8+.
//!
//! ```tmux
//! set -g status-right "#(tmux-git '#{pane_current_path}')"
//! ```
//!
//! Set `BN_TMUX_THEME=light` in the command's environment for the light palette.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// How [`emit`] re-runs itself to refresh a stale cache entry in the background.
pub struct Reexec {
    /// The file stem the running executable must have (guards against re-executing a test harness).
    pub exe_stem: &'static str,
    /// Arguments that select this segment before `--refresh <dir>`, e.g. `&["tmux-git"]`.
    pub subcommand: &'static [&'static str],
}

/// Run `git -C <dir> <args>` and return stdout when it exits 0.
fn git_capture(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Parsed `git status --porcelain=v2 --branch` state the segment needs.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct GitSeg {
    pub branch: String,
    pub ahead: i64,
    pub behind: i64,
    pub dirty: usize,
}

/// Parse porcelain-v2 `--branch` output into [`GitSeg`]. Header lines start with `#`; every other
/// non-empty line is a changed/untracked entry (counts toward `dirty`).
pub fn parse_git_status(status: &str) -> GitSeg {
    let mut seg = GitSeg::default();
    for line in status.lines() {
        if let Some(b) = line.strip_prefix("# branch.head ") {
            seg.branch = b.to_string();
        } else if let Some(ab) = line.strip_prefix("# branch.ab ") {
            let mut it = ab.split_whitespace();
            seg.ahead = it
                .next()
                .and_then(|a| a.trim_start_matches('+').parse().ok())
                .unwrap_or(0);
            seg.behind = it
                .next()
                .and_then(|b| b.trim_start_matches('-').parse().ok())
                .unwrap_or(0);
        } else if line.starts_with('#') || line.is_empty() {
            // other headers / blank — ignore
        } else {
            seg.dirty += 1;
        }
    }
    seg
}

/// Render the themed (Tokyo Night, fg-only) status fragment for a parsed [`GitSeg`], or `None`
/// outside a git repo (empty branch). A clean, up-to-date branch renders as just `⎇ <branch>`.
pub fn render_git_seg(seg: &GitSeg) -> Option<String> {
    if seg.branch.is_empty() {
        return None;
    }
    let branch = if seg.branch == "(detached)" {
        "detached"
    } else {
        &seg.branch
    };
    let mut out = format!("#[fg=#3b4261]\u{2502} #[fg=#7aa2f7]\u{2387} {branch}");
    if seg.ahead > 0 {
        out.push_str(&format!(" #[fg=#e0af68]\u{2191}{}", seg.ahead));
    }
    if seg.behind > 0 {
        out.push_str(&format!(" #[fg=#7dcfff]\u{2193}{}", seg.behind));
    }
    if seg.dirty > 0 {
        out.push_str(&format!(" #[fg=#f7768e]\u{25cf}{}", seg.dirty));
    } else {
        out.push_str(" #[fg=#9ece6a]\u{25cf}");
    }
    Some(out)
}

/// A cached segment younger than this is printed as is. Older, it is still printed, and a detached
/// `--refresh` run recomputes it for the next tick. Just under tmux's default 5s
/// `status-interval`, so every tick starts one refresh and the bar is never more than a tick
/// behind.
const GIT_SEG_TTL_SECS: u64 = 4;
/// A refresh lock older than this belongs to a refresh that died; it is taken over.
const GIT_SEG_LOCK_STALE_SECS: u64 = 60;

/// `workspan tmux-git [path]` — emit the git segment for `path` (tmux passes `#{pane_current_path}`)
/// or cwd. Silent outside a git repo so the segment collapses.
///
/// The segment is one `git status` including the untracked walk, which on a ~100k-file monorepo
/// takes 1.5–3s, and tmux reruns it every `status-interval` for every client. So the result is
/// cached per path: a fresh entry prints with no git call, a stale one prints at once and a
/// detached `--refresh` run recomputes it (one at a time per path, behind a lock). Only a cold
/// miss pays the git call inline. tmux already shows the previous run's output while a `#()` job
/// runs, so serving the last result is what the bar did before — minus the blocked process.
pub fn emit(path: Option<String>, refresh: bool, reexec: &Reexec) {
    let dir = path
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    if !dir.is_dir() {
        return;
    }
    let cache = git_seg_cache_path(&dir);
    if refresh {
        refresh_git_seg(&dir, &cache);
        return;
    }
    match std::fs::read_to_string(&cache) {
        Ok(seg) => {
            print!("{}", themed(&seg, light_theme()));
            if age_secs(&cache).is_none_or(|age| age >= GIT_SEG_TTL_SECS) {
                spawn_git_seg_refresh(&dir, reexec);
            }
        }
        Err(_) => {
            let seg = compute_git_seg(&dir);
            write_git_seg_cache(&cache, &seg);
            print!("{}", themed(&seg, light_theme()));
        }
    }
}

/// Whether tmux asked for the light palette. tmux.conf passes its `@bn_theme` option to status
/// commands as `BN_TMUX_THEME`; anything but `light` (unset, an older config) is the dark default.
fn light_theme() -> bool {
    std::env::var("BN_TMUX_THEME").is_ok_and(|t| t == "light")
}

/// Repaint a rendered segment for the light theme. Segments are rendered and cached in the dark
/// palette, which the tests and `tat`'s ANSI mapping know; the light one is a straight swap of
/// each colour for its counterpart in `config/workflow/themes/tokyo-night-day.conf`.
pub fn themed(seg: &str, light: bool) -> String {
    const SWAP: [(&str, &str); 8] = [
        ("#3b4261", "#a8aecb"),
        ("#565f89", "#8990b3"),
        ("#7aa2f7", "#2e7de9"),
        ("#7dcfff", "#007197"),
        ("#9ece6a", "#587539"),
        ("#e0af68", "#8c6c3e"),
        ("#f7768e", "#f52a65"),
        ("#c0caf5", "#3760bf"),
    ];
    if !light {
        return seg.to_string();
    }
    SWAP.iter()
        .fold(seg.to_string(), |s, (dark, day)| s.replace(dark, day))
}

/// Run `git status` for `dir` and render the segment; empty outside a git repo.
fn compute_git_seg(dir: &Path) -> String {
    // `--no-optional-locks`: this is a read-only display segment that reruns every
    // status-interval, and a plain `git status` takes a write lock to refresh the index —
    // racing the automated commits agents make in the same worktree. (The documented
    // workaround was to switch the whole dashboard off with `status-interval 0` during heavy
    // git work.) Both `-C` and this are git-global flags, so the leading `-C <dir>` that
    // `git_capture` prepends stays valid. Cost: a stat-dirty-but-identical file keeps showing
    // in `dirty` until some other git command refreshes the index — a cosmetic overcount on a
    // counter that is only ever a count.
    git_capture(
        dir,
        &[
            "--no-optional-locks",
            "status",
            "--porcelain=v2",
            "--branch",
        ],
    )
    .and_then(|status| {
        let seg = parse_git_status(&status);
        let rendered = render_git_seg(&seg)?;
        Some(match branch_link_for(dir, &seg.branch) {
            Some(url) => link_branch(&rendered, &url),
            None => rendered,
        })
    })
    .unwrap_or_default()
}

/// The branch's page on its forge, when the running tmux can draw it as a link.
///
/// `#[link=…]` is a tmux 3.8 style attribute; an older server does not know it and would mangle the
/// whole segment, so the version is checked before a URL is even looked up. The remote read is a
/// local config lookup, no network, and happens only on a cache refresh.
fn branch_link_for(dir: &Path, branch: &str) -> Option<String> {
    if tmux_kit::tmux_version().is_none_or(|v| v < (3, 8)) {
        return None;
    }
    let remote = git_capture(dir, &["remote", "get-url", "origin"])?;
    branch_url(remote.trim(), branch)
}

/// Turn a GitHub remote (`git@github.com:o/r.git`, `https://github.com/o/r`) and a branch into the
/// branch's web URL. `None` for any other host, a detached HEAD, or a branch tmux's `link=` cannot
/// carry (it takes no spaces or commas and has a length limit). Pure.
pub fn branch_url(remote: &str, branch: &str) -> Option<String> {
    let path = remote
        .strip_prefix("git@github.com:")
        .or_else(|| remote.strip_prefix("https://github.com/"))
        .or_else(|| remote.strip_prefix("ssh://git@github.com/"))?;
    let path = path.trim_end_matches('/').trim_end_matches(".git");
    let safe = |s: &str| !s.is_empty() && !s.contains([' ', ',', '#', ']', '\t']);
    if !safe(path) || !safe(branch) || branch == "(detached)" {
        return None;
    }
    let url = format!("https://github.com/{path}/tree/{branch}");
    (url.len() <= 200).then_some(url)
}

/// Wrap the segment's branch name (everything after the leading divider) in an OSC 8 link.
fn link_branch(rendered: &str, url: &str) -> String {
    match rendered.split_once("\u{2387} ") {
        Some((head, tail)) => {
            let (name, rest) = tail.split_once(' ').unwrap_or((tail, ""));
            let rest = if rest.is_empty() {
                String::new()
            } else {
                format!(" {rest}")
            };
            format!("{head}#[link={url}]\u{2387} {name}#[nolink]{rest}")
        }
        None => rendered.to_string(),
    }
}

/// Cache file for `dir`'s segment: `$TMPDIR/bn-tmuxgit/<hash of the path>`.
pub fn git_seg_cache_path(dir: &Path) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    dir.hash(&mut h);
    std::env::temp_dir()
        .join("bn-tmuxgit")
        .join(format!("{:016x}", h.finish()))
}

/// Write the cache atomically (temp file + rename), so a concurrent reader never sees half a
/// segment.
fn write_git_seg_cache(cache: &Path, seg: &str) {
    let Some(parent) = cache.parent() else {
        return;
    };
    let _ = std::fs::create_dir_all(parent);
    let tmp = cache.with_extension(format!("tmp{}", std::process::id()));
    if std::fs::write(&tmp, seg).is_ok() && std::fs::rename(&tmp, cache).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// The detached refresh: take the per-path lock (or leave, when another refresh holds it),
/// recompute, write, release.
fn refresh_git_seg(dir: &Path, cache: &Path) {
    let lock = cache.with_extension("lock");
    if let Some(parent) = lock.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if age_secs(&lock).is_some_and(|age| age >= GIT_SEG_LOCK_STALE_SECS) {
        let _ = std::fs::remove_file(&lock);
    }
    if std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock)
        .is_err()
    {
        return;
    }
    let seg = compute_git_seg(dir);
    write_git_seg_cache(cache, &seg);
    let _ = std::fs::remove_file(&lock);
}

/// Re-exec this binary detached as `<exe> [subcommand] --refresh <dir>`. Only when the running
/// executable really is `reexec.exe_stem`: under `cargo test` `current_exe()` is the test harness,
/// which would read the arguments as test filters.
fn spawn_git_seg_refresh(dir: &Path, reexec: &Reexec) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    if exe.file_stem().and_then(|s| s.to_str()) != Some(reexec.exe_stem) {
        return;
    }
    let _ = Command::new(exe)
        .args(reexec.subcommand)
        .arg("--refresh")
        .arg(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

/// Age of `path` in whole seconds, or `None` when it does not exist / has no usable mtime.
fn age_secs(path: &Path) -> Option<u64> {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()?
        .elapsed()
        .ok()
        .map(|e| e.as_secs())
}

#[cfg(test)]
mod git_seg_cache_tests {
    use super::*;

    #[test]
    fn cache_path_is_stable_per_dir_and_distinct_across_dirs() {
        let a = git_seg_cache_path(std::path::Path::new("/w/BigMono/_pool/2"));
        let b = git_seg_cache_path(std::path::Path::new("/w/BigMono/_pool/3"));
        assert_eq!(
            a,
            git_seg_cache_path(std::path::Path::new("/w/BigMono/_pool/2"))
        );
        assert_ne!(a, b);
        assert!(a.parent().is_some_and(|p| p.ends_with("bn-tmuxgit")));
    }

    #[test]
    fn refresh_writes_the_segment_and_releases_the_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("cache").join("seg");
        // Not a git repo: the segment renders empty, but the cache is still written so the next
        // tick costs no git call.
        refresh_git_seg(tmp.path(), &cache);
        assert_eq!(std::fs::read_to_string(&cache).unwrap(), "");
        assert!(!cache.with_extension("lock").exists());
    }

    #[test]
    fn refresh_backs_off_while_another_holds_the_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("seg");
        std::fs::write(cache.with_extension("lock"), "").unwrap();
        refresh_git_seg(tmp.path(), &cache);
        assert!(
            !cache.exists(),
            "a held lock means another refresh is running"
        );
    }
}

#[cfg(test)]
mod branch_link_tests {
    use super::*;

    #[test]
    fn github_remotes_in_every_spelling_give_the_branch_page() {
        let want = Some("https://github.com/o/r/tree/feat/x".to_string());
        for remote in [
            "git@github.com:o/r.git",
            "https://github.com/o/r.git",
            "https://github.com/o/r",
            "ssh://git@github.com/o/r.git",
        ] {
            assert_eq!(branch_url(remote, "feat/x"), want, "{remote}");
        }
    }

    #[test]
    fn anything_tmux_could_not_carry_or_we_cannot_address_gives_no_link() {
        assert_eq!(branch_url("https://dev.azure.com/o/p/_git/r", "main"), None);
        assert_eq!(branch_url("git@github.com:o/r.git", "(detached)"), None);
        assert_eq!(branch_url("git@github.com:o/r.git", "a,b"), None);
        assert_eq!(branch_url("git@github.com:o/r.git", ""), None);
    }

    #[test]
    fn the_light_theme_swaps_every_colour_and_dark_is_untouched() {
        let seg = GitSeg {
            branch: "main".into(),
            ahead: 1,
            behind: 1,
            dirty: 1,
        };
        let dark = render_git_seg(&seg).unwrap();
        assert_eq!(themed(&dark, false), dark);
        let day = themed(&dark, true);
        assert!(day.contains("#[fg=#2e7de9]") && day.contains("#[fg=#f52a65]"));
        for hex in ["#3b4261", "#7aa2f7", "#e0af68", "#7dcfff", "#f7768e"] {
            assert!(!day.contains(hex), "{hex} survived in {day}");
        }
    }

    #[test]
    fn only_the_branch_name_is_linked_and_the_counters_keep_their_colours() {
        let seg = GitSeg {
            branch: "main".into(),
            ahead: 2,
            ..Default::default()
        };
        let plain = render_git_seg(&seg).unwrap();
        let linked = link_branch(&plain, "https://github.com/o/r/tree/main");
        assert!(linked.contains("#[link=https://github.com/o/r/tree/main]\u{2387} main#[nolink] "));
        assert!(linked.ends_with(plain.split_once("main").unwrap().1));
    }
}
