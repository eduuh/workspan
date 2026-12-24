use super::*;
use crate::test_support::forge::{row, ForgeEnv};

#[test]
fn sync_round_trips_cross_repo_tasks_and_completed_history_without_duplicates() {
    let mut env = ForgeEnv::new("todo-sync-round-trip", vec![]).unwrap();
    env.cfg.tasks_provider = TaskProviderKind::ForgeSync;
    env.cfg.tasks_forge_goal = Some("g-inbox".into());
    let store = crate::task_store::task_store(&env.cfg);
    store
        .append(&Task::new_todo(
            "t1",
            "Build bridge +integration @dev repo:workspan",
            None,
            "",
            "manual",
            "2026-12-01",
        ))
        .unwrap();
    store
        .append(&Task::new_todo(
            "t2",
            "Add endpoint repo:wira360",
            None,
            "",
            "manual",
            "2026-12-12",
        ))
        .unwrap();
    let mut old = row(
        "old",
        "Previously shipped",
        "2025-01-01",
        &[("uid", "old-uid")],
    );
    old.is_completed = true;
    old.completed_at = Some("2025-01-02".into());
    env.fake.archived.lock().unwrap().push(old);

    let report = run(&env.cfg, None).unwrap();
    assert!(report.failures.is_empty(), "{report:?}");
    assert_eq!((report.uploaded, report.downloaded), (2, 1));
    let mut file = store.load().unwrap();
    let tasks: Vec<_> = file.tasks().collect();
    assert_eq!(tasks.len(), 3);
    assert_eq!(tasks[0].meta("repo"), Some("workspan"));
    assert_eq!(tasks[0].projects(), ["integration"]);
    assert_eq!(tasks[0].contexts(), ["dev"]);
    assert_eq!(tasks[1].meta("repo"), Some("wira360"));
    assert_eq!(tasks[0].meta("goal"), Some("g-inbox"));
    assert_eq!(tasks[1].meta("goal"), Some("g-inbox"));
    assert!(tasks[2].done);
    assert_eq!(tasks[2].completion.as_deref(), Some("2025-01-02"));
    assert!(env
        .fake
        .take_calls()
        .contains(&"list_sync_tasks Some(\"archive\")".into()));

    let report = run(&env.cfg, None).unwrap();
    assert_eq!(
        (report.uploaded, report.downloaded, report.conflicts),
        (0, 0, 0)
    );
    assert_eq!(env.fake.rows.lock().unwrap().len(), 2);
    assert!(!env
        .fake
        .take_calls()
        .iter()
        .any(|call| call.starts_with("sync_bn_task")));

    let activity = file
        .task_mut("t1")
        .unwrap()
        .meta("forge-id")
        .unwrap()
        .to_string();
    env.fake
        .edit(&activity, |row| {
            row.title = "Ship smart:ok".into();
            row.agent_meta
                .insert("detail".into(), "words with spaces".into());
        })
        .unwrap();
    run(&env.cfg, None).unwrap();
    file = store.load().unwrap();
    file.task_mut("t1").unwrap().mark_done("2026-12-11");
    store.save(&file).unwrap();
    assert_eq!(run(&env.cfg, None).unwrap().uploaded, 1);
    assert!(env.fake.row(&activity).is_completed);
    assert_eq!(
        env.fake.row(&activity).completed_at.as_deref(),
        Some("2026-12-11T00:00:00Z")
    );
    assert_eq!(env.fake.row(&activity).title, "Ship smart:ok");
    assert_eq!(
        env.fake
            .row(&activity)
            .agent_meta
            .get("detail")
            .map(String::as_str),
        Some("words with spaces")
    );
    assert_eq!(store.load().unwrap().tasks().count(), 3);

    let mut file = store.load().unwrap();
    file.task_mut("t1").unwrap().remove_meta("repo");
    store.save(&file).unwrap();
    run(&env.cfg, None).unwrap();
    assert!(!env.fake.row(&activity).agent_meta.contains_key("repo"));
    let mut file = store.load().unwrap();
    assert_eq!(file.task_mut("t1").unwrap().meta("repo"), None);
    file.task_mut("t1")
        .unwrap()
        .set_meta("branch", "another-edit");
    store.save(&file).unwrap();
    run(&env.cfg, None).unwrap();
    assert!(!env.fake.row(&activity).agent_meta.contains_key("repo"));
}

#[test]
fn forge_wins_a_write_race_and_failed_sync_preserves_offline_edits() {
    let mut env = ForgeEnv::new(
        "todo-sync-conflict",
        vec![row("a1", "Original", "2026-12-01", &[("uid", "one")])],
    )
    .unwrap();
    env.cfg.tasks_provider = TaskProviderKind::ForgeSync;
    run(&env.cfg, None).unwrap();
    let store = crate::task_store::task_store(&env.cfg);
    let mut file = store.load().unwrap();
    file.task_mut("t1")
        .unwrap()
        .set_meta("branch", "local-edit");
    file.task_mut("t1").unwrap().mark_done("2026-12-12");
    store.save(&file).unwrap();
    *env.fake.race.lock().unwrap() = Some("a1".into());

    let report = run(&env.cfg, None).unwrap();
    assert_eq!(report.conflicts, 1);
    assert!(!env.fake.row("a1").is_completed);
    let file = store.load().unwrap();
    let task = file.tasks().next().unwrap();
    assert_eq!(task.summary(), "edited elsewhere");
    assert_eq!(task.meta("branch"), None);
    assert!(!task.done);

    let mut file = store.load().unwrap();
    file.task_mut("t1").unwrap().mark_done("2026-12-12");
    store.save(&file).unwrap();
    env.fake
        .fail_sync
        .store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(run(&env.cfg, None).is_err());
    assert!(store.load().unwrap().tasks().next().unwrap().done);
    assert!(
        crate::task_store::load_passive(&env.cfg)
            .unwrap()
            .tasks()
            .next()
            .unwrap()
            .done
    );
    env.fake
        .fail_sync
        .store(false, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(run(&env.cfg, None).unwrap().uploaded, 1);
    assert!(env.fake.row("a1").is_completed);
}

#[test]
fn migrating_todos_preserves_history_and_offline_source_idempotency() {
    let mut env = ForgeEnv::new("todo-sync-provenance", vec![]).unwrap();
    env.cfg.tasks_provider = TaskProviderKind::ForgeSync;
    env.cfg.tasks_forge_goal = Some("g-inbox".into());
    let store = crate::task_store::task_store(&env.cfg);
    let issue_url = "https://github.com/eduuh/workspan/issues/7";
    let mut historical = Task::new_todo(
        "t1",
        "Previously shipped",
        None,
        "",
        issue_url,
        "2025-01-01",
    );
    historical.mark_done("2025-01-02");
    store.append(&historical).unwrap();
    store
        .append(&Task::new_todo(
            "t2",
            "Old finding key:scanner:old",
            None,
            "",
            "scanner",
            "2026-12-12",
        ))
        .unwrap();

    run(&env.cfg, None).unwrap();
    let mut file = store.load().unwrap();
    let historical = file.task_mut("t1").unwrap();
    assert_eq!(historical.created.as_deref(), Some("2025-01-01"));
    assert_eq!(historical.completion.as_deref(), Some("2025-01-02"));
    assert!(crate::task_pull::existing_srcs(&file).contains(issue_url));
    let outcome = file.ingest(&[], "scanner", "", true, "2026-12-12").unwrap();
    assert_eq!(outcome.resolved, 1);
    assert!(file.task_mut("t2").unwrap().done);
    store.save(&file).unwrap();
    run(&env.cfg, None).unwrap();
    let reloaded = store.load().unwrap();
    let historical = reloaded
        .tasks()
        .find(|task| task.id() == Some("t1"))
        .unwrap();
    assert_eq!(historical.completion.as_deref(), Some("2025-01-02"));
    let activity = historical.meta("forge-id").unwrap().to_string();
    env.fake
        .edit(&activity, |row| {
            row.agent_meta.insert(
                "origin".into(),
                "https://github.com/eduuh/workspan/issues/8".into(),
            );
        })
        .unwrap();
    run(&env.cfg, None).unwrap();
    assert!(crate::task_pull::existing_srcs(&store.load().unwrap())
        .contains("https://github.com/eduuh/workspan/issues/8"));
    env.fake
        .edit(&activity, |row| {
            row.agent_meta.remove("origin");
        })
        .unwrap();
    run(&env.cfg, None).unwrap();
    let mut file = store.load().unwrap();
    assert!(crate::task_pull::existing_srcs(&file).is_empty());
    file.task_mut("t1").unwrap().set_meta("branch", "unrelated");
    store.save(&file).unwrap();
    run(&env.cfg, None).unwrap();
    assert!(!env.fake.row(&activity).agent_meta.contains_key("origin"));
}

#[test]
fn sync_pulls_only_repo_goals_and_keeps_local_work_under_other_goals() {
    let mut family = row("f1", "Buy school shoes", "2026-12-01", &[]);
    family.goal_id = "g-family".into();
    family.goal_repo_url = None;
    let mut env = ForgeEnv::new(
        "todo-sync-repo-goals",
        vec![row("r1", "Fix the build", "2026-12-01", &[]), family],
    )
    .unwrap();
    env.cfg.tasks_provider = TaskProviderKind::ForgeSync;
    env.cfg.tasks_forge_goal = Some("g-inbox".into());
    let store = crate::task_store::task_store(&env.cfg);
    let mut stale = mapped_task(&env.fake.row("f1"), "t1");
    stale.set_meta_raw("forge-id", "f1");
    store.append(&stale).unwrap();
    store
        .append(&Task::new_todo(
            "t2",
            "Jot an idea",
            None,
            "",
            "manual",
            "2026-12-12",
        ))
        .unwrap();

    let report = run(&env.cfg, None).unwrap();
    assert!(report.failures.is_empty(), "{report:?}");
    let summaries: Vec<_> = store
        .load()
        .unwrap()
        .tasks()
        .map(|task| task.summary())
        .collect();
    assert_eq!(summaries, ["Jot an idea", "Fix the build"]);

    let report = run(&env.cfg, None).unwrap();
    assert_eq!((report.uploaded, report.downloaded), (0, 0));
    assert_eq!(store.load().unwrap().tasks().count(), 2);
}

#[test]
fn sync_routes_by_area_and_repo_alias_and_marks_area_on_the_way_down() {
    let mut till = row("r1", "Count the till", "2026-12-01", &[]);
    till.goal_id = "g-area".into();
    let mut env = ForgeEnv::new("todo-sync-routing", vec![till]).unwrap();
    env.cfg.tasks_provider = TaskProviderKind::ForgeSync;
    env.cfg.tasks_forge_routing = mapping::Routing::new(
        [("bn".into(), [("sokoni".into(), "g-area".into())].into())].into(),
        [("old".into(), "bn".into())].into(),
    );
    let store = crate::task_store::task_store(&env.cfg);
    for (id, text) in [
        ("t1", "Till screen +sokoni repo:bn"),
        ("t2", "Rename repo:old"),
    ] {
        store
            .append(&Task::new_todo(id, text, None, "", "manual", "2026-12-12"))
            .unwrap();
    }

    let report = run(&env.cfg, None).unwrap();
    assert!(report.failures.is_empty(), "{report:?}");
    let file = store.load().unwrap();
    let goal_of = |summary: &str| {
        file.tasks()
            .find(|task| task.summary().starts_with(summary))
            .and_then(|task| task.meta("goal"))
            .map(str::to_string)
    };
    assert_eq!(goal_of("Till screen").as_deref(), Some("g-area"));
    assert_eq!(goal_of("Rename").as_deref(), Some("g-bn"));
    let pulled = file
        .tasks()
        .find(|task| task.summary() == "Count the till")
        .unwrap();
    assert_eq!(pulled.meta("area"), Some("sokoni"));
    assert_eq!(run(&env.cfg, None).unwrap().uploaded, 0);
}

#[test]
fn sync_keeps_title_words_ending_in_a_colon_in_both_directions() {
    let mut env = ForgeEnv::new("todo-sync-colon-words", vec![]).unwrap();
    env.cfg.tasks_provider = TaskProviderKind::ForgeSync;
    env.cfg.tasks_forge_goal = Some("g-inbox".into());
    let store = crate::task_store::task_store(&env.cfg);
    let title = "Glance: quick wins: rebuild widget";
    store
        .append(&Task::new_todo(
            "t1",
            &format!("{title} repo:homelab"),
            None,
            "",
            "manual",
            "2026-12-24",
        ))
        .unwrap();

    assert_eq!(run(&env.cfg, None).unwrap().uploaded, 1);
    assert_eq!(env.fake.rows.lock().unwrap()[0].title, title);

    {
        let mut rows = env.fake.rows.lock().unwrap();
        rows[0].title = "Registry: point the tile at it".into();
        rows[0].version += 1;
    }
    assert_eq!(run(&env.cfg, None).unwrap().downloaded, 1);
    let file = store.load().unwrap();
    assert_eq!(
        file.tasks().next().unwrap().summary(),
        "Registry: point the tile at it"
    );
}
