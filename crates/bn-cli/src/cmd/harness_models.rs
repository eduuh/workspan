use crate::*;
use bn_core::runner::{CommandRunner, RealRunner};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub(crate) const CACHE_TTL_SECS: i64 = 86_400;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct HarnessRoster {
    pub(crate) harness: String,
    pub(crate) models: Vec<String>,
    pub(crate) efforts: Vec<String>,
    pub(crate) discovered: bool,
    pub(crate) fetched_at: i64,
    #[serde(default)]
    pub(crate) efforts_discovered: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct HarnessCatalog {
    #[serde(flatten)]
    pub(crate) roster: HarnessRoster,
    pub(crate) cache_state: &'static str,
    pub(crate) fresh: bool,
    pub(crate) age_secs: Option<i64>,
    pub(crate) model_source: &'static str,
    pub(crate) effort_source: &'static str,
    pub(crate) probe_error: Option<String>,
}

fn cache_path() -> std::path::PathBuf {
    bn_core::resolver::state_dir().join("harness-models.json")
}

fn read_cache(path: &Path) -> Result<Vec<HarnessRoster>, &'static str> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            "missing"
        } else {
            "unreadable"
        }
    })?;
    serde_json::from_str(&text).map_err(|_| "unreadable")
}

fn write_cache(path: &Path, rosters: &[HarnessRoster]) -> Result<(), String> {
    let text = serde_json::to_string_pretty(rosters).map_err(|error| error.to_string())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    std::fs::write(path, text).map_err(|error| error.to_string())
}

fn probe_copilot(runner: &impl CommandRunner) -> Result<(Vec<String>, Vec<String>), String> {
    let out = runner.run_with_timeout(
        "copilot",
        &["completion", "zsh"],
        std::time::Duration::from_secs(5),
    );
    if !out.success {
        return Err("Copilot completion probe failed or exceeded its 5s deadline".into());
    }
    let models = bn_core::harness_models::parse_completion_values(&out.stdout, "--model");
    let efforts = bn_core::harness_models::parse_completion_values(&out.stdout, "--effort");
    if models.is_empty() {
        return Err("Copilot completion returned no model catalog".into());
    }
    Ok((models, efforts))
}

fn default_efforts(harness: &str) -> Vec<String> {
    bn_core::mcp::Harness::parse(harness)
        .map(|h| h.efforts().iter().map(|s| s.to_string()).collect())
        .unwrap_or_default()
}

fn fallback(harness: &str) -> HarnessRoster {
    HarnessRoster {
        harness: harness.to_string(),
        models: if harness == "claude" {
            bn_core::harness_models::CLAUDE_ALIASES
                .iter()
                .map(|s| s.to_string())
                .collect()
        } else {
            Vec::new()
        },
        efforts: default_efforts(harness),
        discovered: false,
        fetched_at: 0,
        efforts_discovered: false,
    }
}

fn catalog_at(
    path: &Path,
    harness: &str,
    now: i64,
    refresh: bool,
    runner: &impl CommandRunner,
) -> HarnessCatalog {
    let harness = bn_core::harness::normalize(harness).unwrap_or(harness);
    let cached = read_cache(path);
    let mut rosters = cached.clone().unwrap_or_default();
    let hit = rosters.iter().find(|r| r.harness == harness).cloned();
    let mut roster = hit.clone().unwrap_or_else(|| fallback(harness));
    let mut cache_state = cached
        .err()
        .unwrap_or(if hit.is_some() { "cached" } else { "missing" });
    let fresh =
        roster.discovered && (0..=CACHE_TTL_SECS).contains(&now.saturating_sub(roster.fetched_at));
    if hit.is_some() {
        cache_state = if fresh { "fresh" } else { "stale" };
    }
    let mut probe_error = None;
    if refresh && harness == "copilot" && !fresh {
        match probe_copilot(runner) {
            Ok((models, efforts)) => {
                roster = HarnessRoster {
                    harness: harness.into(),
                    models,
                    efforts_discovered: !efforts.is_empty(),
                    efforts: if efforts.is_empty() {
                        default_efforts(harness)
                    } else {
                        efforts
                    },
                    discovered: true,
                    fetched_at: now,
                };
                rosters.retain(|r| r.harness != harness);
                rosters.push(roster.clone());
                if write_cache(path, &rosters).is_err() {
                    probe_error = Some("fresh catalog could not be persisted".into());
                }
                cache_state = "refreshed";
            }
            Err(error) => probe_error = Some(error),
        }
    }
    let age_secs = roster
        .discovered
        .then(|| now.saturating_sub(roster.fetched_at));
    HarnessCatalog {
        fresh: age_secs.is_some_and(|age| (0..=CACHE_TTL_SECS).contains(&age)),
        cache_state,
        age_secs,
        model_source: if roster.discovered {
            "harness-completion"
        } else {
            "built-in"
        },
        effort_source: if roster.efforts_discovered {
            "harness-completion"
        } else {
            "built-in"
        },
        roster,
        probe_error,
    }
}

pub(crate) fn cached_catalog(harness: &str, now: i64) -> HarnessCatalog {
    catalog_at(&cache_path(), harness, now, false, &RealRunner)
}

pub(crate) fn launch_catalog(harness: &str, now: i64) -> HarnessCatalog {
    catalog_at(&cache_path(), harness, now, true, &RealRunner)
}

pub(crate) fn emit_harness_models(harness: Option<&str>, as_json: bool) {
    let now = bn_core::util::now_epoch_secs();
    let harnesses = match harness {
        Some(h) => vec![bn_core::harness::normalize(h)
            .unwrap_or_else(|| fail(&format!("unknown harness '{h}' (use copilot | claude)")))],
        None => bn_core::harness::KNOWN_HARNESSES.to_vec(),
    };
    let catalogs: Vec<_> = harnesses.iter().map(|h| cached_catalog(h, now)).collect();
    if as_json {
        println!(
            "{}",
            Envelope::success(
                "harness-models",
                serde_json::json!({ "harnesses": catalogs })
            )
            .to_json()
        );
        return;
    }
    for catalog in catalogs {
        let r = &catalog.roster;
        println!(
            "{}: {} models, source={}, fresh={}, fetched_at={}, age_secs={:?}, cache={}",
            r.harness,
            r.models.len(),
            catalog.model_source,
            catalog.fresh,
            r.fetched_at,
            catalog.age_secs,
            catalog.cache_state
        );
        for model in &r.models {
            println!("  {model}");
        }
        println!(
            "  effort ({}): {}",
            catalog.effort_source,
            r.efforts.join(" | ")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bn_core::runner::FakeRunner;

    struct NoProbe;

    impl CommandRunner for NoProbe {
        fn run(&self, _: &str, _: &[&str]) -> bn_core::runner::CommandOutput {
            panic!("passive catalog read attempted discovery");
        }
    }

    #[test]
    fn model_preflight_cache_only_never_probes_or_repairs_and_failure_keeps_age() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.json");
        let runner = FakeRunner::new();
        let missing = catalog_at(&path, "copilot", 100, false, &NoProbe);
        assert_eq!(missing.cache_state, "missing");
        assert!(missing.roster.models.is_empty());
        assert!(!path.exists());
        std::fs::write(&path, "broken").unwrap();
        assert_eq!(
            catalog_at(&path, "copilot", 100, false, &NoProbe).cache_state,
            "unreadable"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "broken");
        let mut stale = fallback("copilot");
        stale.discovered = true;
        stale.models = vec!["kept".into()];
        stale.fetched_at = 1;
        write_cache(&path, &[stale]).unwrap();
        let before = std::fs::read(&path).unwrap();
        let catalog = catalog_at(&path, "copilot", CACHE_TTL_SECS + 2, true, &runner);
        assert!(!catalog.fresh);
        assert_eq!(catalog.roster.fetched_at, 1);
        assert!(catalog.probe_error.is_some());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn model_preflight_refresh_preserves_catalog_and_separate_effort_source() {
        let dir = tempfile::tempdir().unwrap();
        let runner = FakeRunner::new().on(
            "copilot",
            &["completion", "zsh"],
            "--model)\nlocal -a __vals=('chosen' 'other')\n",
        );
        let path = dir.path().join("catalog.json");
        let catalog = catalog_at(&path, "copilot", 100, true, &runner);
        assert!(catalog.fresh);
        assert_eq!(catalog.roster.models, ["chosen", "other"]);
        assert_eq!(catalog.effort_source, "built-in");
        assert!(!catalog_at(&path, "copilot", 99, false, &runner).fresh);
        assert!(!catalog_at(&path, "copilot", CACHE_TTL_SECS + 101, false, &runner).fresh);
    }
}
