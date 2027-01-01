//! Which pools the scheduled warm refreshes, and the freshness report behind
//! `workspan wt pool freshness`. Both read the same facts, so the report always says what the
//! schedule will do.
//!
//! Warming follows use. A repo leased in the last day is refreshed on every run that finds main has
//! moved, a quieter one daily, and one nobody has leased for two weeks not at all.
use bn_core::events::Event;
use bn_core::resolver::Config;
use serde::Serialize;

const DAY: i64 = 24 * 3600;

/// A repo nobody has leased for this long is not warmed on a schedule.
const UNUSED_AFTER_SECS: i64 = 14 * DAY;

/// Minimum gap between scheduled warm attempts.
const POOL_REFRESH_ATTEMPT_MIN_AGE_SECS: i64 = 30 * 60;

/// What a pool refresh should do this tick.
#[derive(Debug, PartialEq, Eq)]
pub enum PoolRefreshPlan {
    /// Nothing to warm (no clones, all fresh, or attempted recently) — logged, not an error.
    Skip(String),
    /// Warm these repos, in name order.
    Warm(Vec<String>),
}

/// One repo's warm and lease history, from this machine's event log.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct History {
    /// The last warm that left the whole pool current, and the commit it built.
    warmed_at: Option<i64>,
    warmed_commit: Option<String>,
    /// The last warm of any outcome.
    attempted_at: Option<i64>,
    leased_at: Option<i64>,
    /// Leases within [`UNUSED_AFTER_SECS`].
    leases: u32,
}

fn history(events: &[Event], repo: &str, now: i64) -> History {
    let mut h = History::default();
    let of_repo = |e: &&Event| {
        e.fields
            .get("repo")
            .and_then(|v| v.as_str())
            .is_some_and(|r| r.eq_ignore_ascii_case(repo))
    };
    for e in events.iter().filter(of_repo) {
        match e.kind.as_str() {
            "pool_get" => {
                h.leased_at = h.leased_at.max(Some(e.ts));
                h.leases += u32::from(now - e.ts < UNUSED_AFTER_SECS);
            }
            "pool_warm" => {
                h.attempted_at = h.attempted_at.max(Some(e.ts));
                // Events older than the `complete` field count as successful.
                let complete = e.fields.get("complete").and_then(|v| v.as_bool());
                if complete.unwrap_or(true) && h.warmed_at.is_none_or(|at| e.ts >= at) {
                    h.warmed_at = Some(e.ts);
                    h.warmed_commit = e
                        .fields
                        .get("commit")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                }
            }
            _ => {}
        }
    }
    h
}

/// Whether the scheduled warm should refresh a pool, and the reason either way.
fn warm_due(h: &History, main: Option<&str>, now: i64) -> (bool, &'static str) {
    let Some(leased_at) = h.leased_at.filter(|at| now - at < UNUSED_AFTER_SECS) else {
        return (false, "not used in 14 days");
    };
    let Some(warmed_at) = h.warmed_at else {
        return (true, "in use and never fully warmed");
    };
    if main.is_some() && h.warmed_commit.as_deref() == main {
        return (false, "warm at the latest main");
    }
    if now - leased_at < DAY {
        return (true, "used today and main has moved");
    }
    if now - warmed_at >= DAY {
        return (true, "main has moved since the last daily warm");
    }
    (false, "warmed in the last day")
}

/// One repo's answer to "when was this last warmed, and does it need it?".
#[derive(Debug, Serialize)]
pub struct Freshness {
    pub repo: String,
    /// Epoch seconds of the last warm that left the whole pool current.
    pub last_warmed: Option<i64>,
    /// Epoch seconds of the last warm of any outcome; later than `last_warmed` when it fell short.
    pub last_attempt: Option<i64>,
    /// How many commits main is ahead of the last warm, as of the last fetch.
    pub commits_behind: Option<u64>,
    pub last_leased: Option<i64>,
    pub leases_14d: u32,
    /// Free slots with a finished build, out of `slots`.
    pub ready: usize,
    pub slots: usize,
    /// Whether the next scheduled warm will refresh it. Always false for `[pool] scheduled` repos,
    /// which are rebuilt at fixed times instead.
    pub due: bool,
    pub reason: String,
}

impl Freshness {
    pub fn line(&self, now: i64) -> String {
        let ago = |at: Option<i64>| match at {
            Some(at) => format!("{} ago", crate::wt_pool::fmt_age((now - at).max(0))),
            None => "never".into(),
        };
        let behind = match self.commits_behind {
            Some(0) => ", at latest main".to_string(),
            Some(n) => format!(", {n} commit(s) behind"),
            None => String::new(),
        };
        let short = if self.last_attempt > self.last_warmed {
            format!(" (last attempt {} fell short)", ago(self.last_attempt))
        } else {
            String::new()
        };
        format!(
            "{}: warmed {}{behind}{short}; leased {} ({} in 14d); {}/{} ready; {}: {}",
            self.repo,
            ago(self.last_warmed),
            ago(self.last_leased),
            self.leases_14d,
            self.ready,
            self.slots,
            if self.due { "due" } else { "not due" },
            self.reason
        )
    }
}

/// The freshness of `repo`, or of every cloned repo.
pub fn freshness(cfg: &Config, repo: Option<&str>, now: i64) -> Vec<Freshness> {
    let events = bn_core::events::read_all();
    bn_core::pool::pooled_repos(cfg)
        .into_iter()
        .filter(|r| repo.is_none_or(|want| want.eq_ignore_ascii_case(r)))
        .map(|repo| assess(cfg, &events, repo, now))
        .collect()
}

fn assess(cfg: &Config, events: &[Event], repo: String, now: i64) -> Freshness {
    let h = history(events, &repo, now);
    let (main, commits_behind) = main_since(cfg, &repo, h.warmed_commit.as_deref());
    let (due, reason) = if is_scheduled(cfg, &repo) {
        (false, "rebuilt at fixed times ([pool] scheduled)")
    } else {
        warm_due(&h, main.as_deref(), now)
    };
    let (ready, slots) = crate::wt_pool::ready_slots(cfg, &repo);
    Freshness {
        repo,
        last_warmed: h.warmed_at,
        last_attempt: h.attempted_at,
        commits_behind,
        last_leased: h.leased_at,
        leases_14d: h.leases,
        ready,
        slots,
        due,
        reason: reason.into(),
    }
}

/// The commit a warm would build now, and how many commits it is ahead of `warmed`. As of the last
/// fetch: `main-sync` keeps that within 15 minutes.
fn main_since(cfg: &Config, repo: &str, warmed: Option<&str>) -> (Option<String>, Option<u64>) {
    let Some(bare) = crate::wt::bare_for(cfg, repo) else {
        return (None, None);
    };
    let bare = bare.to_string_lossy().to_string();
    let base = crate::wt_pool::default_base(&bare);
    let git = |args: &[&str]| crate::wt::git_out(&[&["--git-dir", bare.as_str()], args].concat());
    let main = git(&["rev-parse", &format!("{base}^{{commit}}")]);
    let behind = warmed
        .and_then(|from| git(&["rev-list", "--count", &format!("{from}..{base}")]))
        .and_then(|n| n.trim().parse().ok());
    (main, behind)
}

pub fn freshness_json(
    cfg: &Config,
    repo: Option<&str>,
) -> Result<serde_json::Value, (&'static str, String)> {
    let repos = freshness(cfg, repo, bn_core::util::now_epoch_secs());
    match repo {
        Some(name) if repos.is_empty() => {
            Err(("missing_repo", format!("no bare clone named '{name}'")))
        }
        _ => Ok(serde_json::json!({ "repos": repos })),
    }
}

/// The `pool-build` cron owns these, at fixed times.
fn is_scheduled(cfg: &Config, repo: &str) -> bool {
    cfg.pool_scheduled
        .iter()
        .any(|s| s.eq_ignore_ascii_case(repo))
}

pub fn plan_pool_refresh(cfg: &Config, now: i64) -> PoolRefreshPlan {
    let events = bn_core::events::read_all();
    let attempted = events.iter().any(|e| {
        e.kind == "pool_refresh_attempt" && now - e.ts < POOL_REFRESH_ATTEMPT_MIN_AGE_SECS
    });
    if attempted {
        return PoolRefreshPlan::Skip("pool-warm attempted recently".to_string());
    }
    let due: Vec<String> = bn_core::pool::pooled_repos(cfg)
        .into_iter()
        .map(|repo| assess(cfg, &events, repo, now))
        .filter(|f| f.due)
        .map(|f| f.repo)
        .collect();
    if due.is_empty() {
        return PoolRefreshPlan::Skip("every pool in use is fresh".into());
    }
    PoolRefreshPlan::Warm(due)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warming_follows_use_and_main() {
        let now = 100 * DAY;
        let h = |leased: i64, warmed: Option<i64>| History {
            leased_at: Some(now - leased),
            warmed_at: warmed.map(|ago| now - ago),
            warmed_commit: warmed.map(|_| "old".into()),
            ..History::default()
        };
        for (label, h, main, due) in [
            ("never leased", History::default(), "new", false),
            (
                "unused two weeks",
                h(14 * DAY, Some(20 * DAY)),
                "new",
                false,
            ),
            ("in use, never warmed", h(DAY, None), "new", true),
            ("used today, main moved", h(60, Some(3600)), "new", true),
            ("used today, main still", h(60, Some(3 * DAY)), "old", false),
            ("quiet, warmed today", h(3 * DAY, Some(3600)), "new", false),
            (
                "quiet, warmed yesterday",
                h(3 * DAY, Some(DAY)),
                "new",
                true,
            ),
        ] {
            assert_eq!(warm_due(&h, Some(main), now).0, due, "{label}");
        }
    }

    #[test]
    fn a_warm_that_fell_short_is_an_attempt_not_a_refresh() {
        let warm = |ts: i64, complete: bool, commit: &str| Event {
            kind: "pool_warm".into(),
            ts,
            fields: serde_json::Map::from_iter([
                ("repo".into(), "bn".into()),
                ("complete".into(), complete.into()),
                ("commit".into(), commit.into()),
            ]),
        };
        let h = history(&[warm(100, true, "a"), warm(200, false, "b")], "bn", 300);
        assert_eq!(h.warmed_at, Some(100));
        assert_eq!(h.warmed_commit.as_deref(), Some("a"));
        assert_eq!(h.attempted_at, Some(200));
    }
}
