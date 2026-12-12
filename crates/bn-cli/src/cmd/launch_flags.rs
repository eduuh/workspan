use crate::cmd::harness_models::HarnessCatalog;
use crate::*;
use bn_core::pipeline::profile::{self, Layer, Overrides, StageProfile};

#[derive(Debug, serde::Serialize)]
pub(crate) struct ValidatedLaunch {
    profile: StageProfile,
    pub(crate) harness: &'static str,
    catalog: HarnessCatalog,
    unverified_catalog_accepted: bool,
    runtime_availability: &'static str,
}

pub(crate) fn target_profile(
    cfg: &Config,
    repo: &str,
    stage: bn_core::pipeline::stage::Stage,
    task: Option<&bn_core::todo::Task>,
) -> StageProfile {
    profile::layer(
        cfg,
        repo,
        stage,
        &Overrides {
            task: task
                .map(|t| profile::from_task_meta(t, stage))
                .unwrap_or_default(),
            ..Default::default()
        },
    )
}

fn validate_catalog(
    model: &str,
    models: &[String],
    fresh_discovered: bool,
    allow_unverified: bool,
) -> Result<bool, String> {
    let verified = fresh_discovered && models.iter().any(|id| id == model);
    if !verified && !allow_unverified {
        return Err(format!(
            "CLI catalog does not verify model '{model}' (missing, stale, or unlisted); explicitly pass --allow-unverified-model to launch this unchanged selection"
        ));
    }
    Ok(verified)
}

fn validate_selection(
    profile: &StageProfile,
    harness: &str,
    catalog: &HarnessCatalog,
    allow_unverified: bool,
) -> Result<bool, String> {
    let native = bn_core::mcp::Harness::parse(harness)
        .ok_or_else(|| format!("unknown harness '{harness}'"))?;
    if native.model_arg(&profile.model).is_none() {
        return Err(format!(
            "model '{}' is not native syntax for {harness}",
            profile.model
        ));
    }
    let efforts = &catalog.roster.efforts;
    let effort_valid = if catalog.fresh && catalog.roster.efforts_discovered {
        efforts
            .iter()
            .any(|e| e.eq_ignore_ascii_case(&profile.effort))
    } else {
        native.effort_arg(&profile.effort).is_some()
    };
    if !effort_valid {
        return Err(format!(
            "effort '{}' is unsupported by {harness}",
            profile.effort
        ));
    }
    // Claude's catalog is never probed, but its tier aliases are always accepted by the CLI, so
    // unattended lanes pinned to `sonnet`/`opus` would otherwise need --allow-unverified-model.
    let claude_alias = matches!(native, bn_core::mcp::Harness::Claude)
        && bn_core::harness_models::CLAUDE_ALIASES.contains(&profile.model.trim());
    validate_catalog(
        &profile.model,
        &catalog.roster.models,
        (catalog.fresh && catalog.roster.discovered) || claude_alias,
        allow_unverified,
    )
}

pub(crate) fn preflight(
    cfg: &Config,
    mut profile: StageProfile,
    pinned: Option<&str>,
    allow_unverified: bool,
) -> Result<ValidatedLaunch, String> {
    let requested = pinned
        .or(profile.harness.as_deref())
        .or(cfg.default_harness.as_deref())
        .unwrap_or("copilot");
    let harness = bn_core::harness::resolve_relaunch(cfg, requested)?;
    let policy = crate::cmd::dispatch::effective_launch_harness(cfg, pinned, Some(harness));
    if let Some((from, reason)) = policy.fallback_from {
        return Err(format!(
            "refusing to substitute {} for {from}: {reason}",
            policy.harness
        ));
    }
    if pinned.is_some() {
        profile.provenance.harness = Layer::Cli;
    } else if profile.harness.is_none() && cfg.default_harness.is_some() {
        profile.provenance.harness = Layer::Global;
    }
    profile.harness = Some(harness.into());
    let catalog =
        crate::cmd::harness_models::launch_catalog(harness, bn_core::util::now_epoch_secs());
    let verified =
        validate_selection(&profile, harness, &catalog, allow_unverified).map_err(|error| {
            format!(
                "{error}; selection={}, evidence={}; account/runtime availability is unverified",
                serde_json::to_string(&profile).unwrap_or_default(),
                serde_json::to_string(&catalog).unwrap_or_default(),
            )
        })?;
    let selection = ValidatedLaunch {
        unverified_catalog_accepted: !verified,
        profile,
        harness,
        catalog,
        runtime_availability: "unverified",
    };
    eprintln!(
        "workspan model preflight: {}",
        serde_json::to_string(&selection).unwrap_or_default()
    );
    Ok(selection)
}

pub(crate) fn agent_model_suffix(selection: &ValidatedLaunch, disabled_mcps: &[String]) -> String {
    let mut suffix = format!(
        " -- --model {} {} {}",
        shq(&selection.profile.model),
        if selection.harness == "claude" {
            "--effort"
        } else {
            "--reasoning-effort"
        },
        shq(&selection.profile.effort),
    );
    for name in disabled_mcps {
        suffix.push_str(" --disable-mcp-server ");
        suffix.push_str(&shq(name));
    }
    suffix
}

#[cfg(test)]
mod tests {
    use super::*;
    use bn_core::pipeline::stage::Stage;

    #[test]
    fn model_preflight_unknown_catalog_requires_opt_in() {
        let models = vec!["supported".to_string()];
        assert!(validate_catalog("chosen", &models, false, false).is_err());
        assert!(!validate_catalog("chosen", &models, false, true).unwrap());
        assert!(validate_catalog("supported", &models, true, false).unwrap());
    }

    #[test]
    fn model_preflight_verifies_claude_alias_without_a_probed_catalog() {
        let _lock = bn_core::test_support::env_lock();
        let dir = tempfile::tempdir().unwrap();
        let _state = bn_core::test_support::EnvGuard::set("BN_STATE_DIR", dir.path());
        let cfg = bn_core::test_support::config(dir.path());
        let mut profile = target_profile(&cfg, "demo", Stage::Execute, None);
        profile.model = "sonnet".into();
        let selected = preflight(&cfg, profile, Some("claude"), false).unwrap();
        assert!(!selected.unverified_catalog_accepted);
    }

    #[test]
    fn model_preflight_refuses_disabled_provider_without_substitution() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = bn_core::test_support::config(dir.path());
        cfg.disabled_harnesses = vec!["claude".into()];
        cfg.default_harness = Some("claude".into());
        let mut profile = target_profile(&cfg, "demo", Stage::Execute, None);
        profile.model = "opus".into();
        let error = preflight(&cfg, profile, Some("claude"), true).unwrap_err();
        assert!(error.contains("disabled"), "{error}");
        assert_eq!(cfg.default_harness.as_deref(), Some("claude"));
    }

    #[test]
    fn model_preflight_fresh_unlisted_custom_id_requires_opt_in_and_stays_unverified() {
        let _lock = bn_core::test_support::env_lock();
        let dir = tempfile::tempdir().unwrap();
        let _state = bn_core::test_support::EnvGuard::set("BN_STATE_DIR", dir.path());
        let cfg = bn_core::test_support::config(dir.path());
        let mut profile = target_profile(&cfg, "demo", Stage::Execute, None);
        profile.model = "custom-local-model".into();
        profile.effort = "high".into();
        let catalog = serde_json::json!([{
            "harness": "copilot", "models": ["catalog-model"], "efforts": ["high"],
            "discovered": true, "efforts_discovered": true,
            "fetched_at": bn_core::util::now_epoch_secs()
        }]);
        std::fs::write(dir.path().join("harness-models.json"), catalog.to_string()).unwrap();
        assert!(preflight(&cfg, profile.clone(), Some("copilot"), false).is_err());
        let selected = preflight(&cfg, profile, Some("copilot"), true).unwrap();
        assert!(selected.catalog.fresh);
        assert!(selected.unverified_catalog_accepted);
        assert_eq!(
            agent_model_suffix(&selected, &[]),
            " -- --model 'custom-local-model' --reasoning-effort 'high'"
        );
        let mut invalid = selected.profile;
        invalid.effort = "invalid-effort".into();
        assert!(preflight(&cfg, invalid, Some("copilot"), true).is_err());
    }

    #[test]
    fn model_preflight_keeps_exact_selection_and_refuses_bad_effort() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = bn_core::test_support::config(dir.path());
        let mut profile = target_profile(&cfg, "demo", Stage::Execute, None);
        profile.model = "chosen-model".into();
        profile.effort = "high".into();
        let catalog = HarnessCatalog {
            roster: crate::cmd::harness_models::HarnessRoster {
                harness: "copilot".into(),
                models: vec!["chosen-model".into()],
                efforts: vec!["high".into()],
                discovered: true,
                fetched_at: 100,
                efforts_discovered: true,
            },
            cache_state: "cached",
            fresh: true,
            age_secs: Some(0),
            model_source: "harness-completion",
            effort_source: "harness-completion",
            probe_error: None,
        };
        assert!(validate_selection(&profile, "copilot", &catalog, false).is_ok());
        let mut selected = ValidatedLaunch {
            profile,
            harness: "copilot",
            catalog,
            unverified_catalog_accepted: false,
            runtime_availability: "unverified",
        };
        assert_eq!(agent_model_suffix(&selected, &["project server".into()]),
            " -- --model 'chosen-model' --reasoning-effort 'high' --disable-mcp-server 'project server'");
        selected.profile.effort = "unsupported".into();
        assert!(validate_selection(&selected.profile, "copilot", &selected.catalog, true).is_err());
    }

    #[test]
    fn model_preflight_refusal_precedes_launch_allocations() {
        const CHILD: &str = "BN_TEST_MODEL_PREFLIGHT_ENTRY";
        if let Ok(entry) = std::env::var(CHILD) {
            let root =
                std::path::PathBuf::from(std::env::var_os("BN_TEST_MODEL_PREFLIGHT_ROOT").unwrap());
            let mut cfg = bn_core::test_support::config(&root);
            cfg.worktree_dir = root.join("worktree");
            let ctx = Resolved {
                repo: "demo".into(),
                branch: "feature".into(),
            };
            for stage in [
                Stage::Investigate,
                Stage::Plan,
                Stage::Critique,
                Stage::Execute,
            ] {
                cfg.pipeline.stages.insert(
                    stage,
                    bn_core::resolver::StageConfig {
                        model: Some("unlisted-model".into()),
                        effort: Some("high".into()),
                        harness: Some("copilot".into()),
                        ..Default::default()
                    },
                );
            }
            let bare = cfg.bare_dir().join("demo.git");
            std::fs::create_dir_all(&bare).unwrap();
            let task =
                bn_core::task_store::capture(&cfg, "preflight fixture", None, "test").unwrap();
            bn_core::task_store::claim(&cfg, task.id().unwrap(), "demo", "feature").unwrap();
            let roster = serde_json::json!([{
                "harness": "copilot", "models": ["available-model"], "efforts": ["high"],
                "discovered": true, "efforts_discovered": true,
                "fetched_at": bn_core::util::now_epoch_secs()
            }]);
            let state = root.join("state");
            std::fs::create_dir_all(&state).unwrap();
            std::fs::write(state.join("harness-models.json"), roster.to_string()).unwrap();
            match entry.as_str() {
                "dispatch" => crate::cmd::dispatch::run_dispatch(
                    &cfg,
                    Some(&ctx),
                    None,
                    None,
                    task.id().unwrap(),
                    None,
                    None,
                    false,
                    Some("copilot"),
                    false,
                    None,
                    false,
                    false,
                    crate::cmd::dispatch::PlanGate::Auto,
                    false,
                    false,
                    false,
                    false,
                    crate::cli::OnPoolFull::Fail,
                    None,
                    false,
                    false,
                    &[],
                    None,
                    None,
                    false,
                    true,
                ),
                "critic" => crate::cmd::critic::run_critic_dispatch(
                    &cfg,
                    Some(&ctx),
                    None,
                    "feature",
                    None,
                    "main",
                    Some("copilot"),
                    false,
                    false,
                    true,
                ),
                "pipeline" => crate::cmd::pipeline::emit_pipeline_investigate_finish(
                    &cfg,
                    Some(&ctx),
                    None,
                    None,
                    &[],
                    None,
                    false,
                    false,
                    true,
                ),
                "fanout" => crate::cmd::pipeline::emit_pipeline_investigate_finish(
                    &cfg,
                    Some(&ctx),
                    None,
                    None,
                    &["focused question".into()],
                    None,
                    false,
                    false,
                    true,
                ),
                _ => panic!("unknown test entry"),
            }
            panic!("unverified selection reached launch allocation without opt-in");
        }
        for entry in ["dispatch", "critic", "pipeline", "fanout"] {
            let root = tempfile::tempdir().unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "cmd::launch_flags::tests::model_preflight_refusal_precedes_launch_allocations",
                    "--nocapture",
                ])
                .env(CHILD, entry)
                .env("BN_TEST_MODEL_PREFLIGHT_ROOT", root.path())
                .env("BN_STATE_DIR", root.path().join("state"))
                .output()
                .unwrap();
            assert!(!output.status.success(), "{entry} unexpectedly launched");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                stdout.contains("CLI catalog does not verify model"),
                "{entry}: stdout={stdout}, stderr={}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                !root.path().join("worktree").exists(),
                "{entry} allocated worktree"
            );
        }
    }
}
