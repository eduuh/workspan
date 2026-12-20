use super::*;
use bn_core::test_support::{config, env_lock, EnvGuard};
use std::cell::Cell;
use std::process::Command;
use std::time::Duration;

fn isolated(test: impl FnOnce(&Config)) {
    let _lock = env_lock();
    let dir = tempfile::tempdir_in(".").unwrap();
    let root = dir.path();
    let _config = EnvGuard::set("BN_CONFIG", root.join("config.toml"));
    let _cfg_dir = EnvGuard::set("BN_CONFIG_DIR", root.join("config"));
    let _state = EnvGuard::set("BN_STATE_DIR", root.join("state"));
    let _notes = EnvGuard::set("BN_NOTES_DIR", root.join("notes"));
    let _personal = EnvGuard::set("BN_MCP_PERSONAL_SKILLS_DIR", root.join("skills"));
    let _prompts = EnvGuard::set("BN_MCP_SKILLS_DIR", "../../config/prompts");
    let _today = EnvGuard::set("BN_TODAY", "2026-12-01");
    let _ai = EnvGuard::set("BN_PROMPT_AI", "0");
    test(&config(root));
}

fn items(source: &str) -> Vec<FeedItem> {
    feed::read_all()
        .into_iter()
        .find(|s| s.source == source)
        .unwrap()
        .items
}

#[test]
fn calendar_publishes_in_time_order_and_prepares_the_highest_priority_upcoming_meeting() {
    isolated(|cfg| {
        let _ai = EnvGuard::set("BN_PROMPT_AI", "1");
        let _model = EnvGuard::set("BN_PROMPT_MODEL", "selected-model");
        let _timeout = EnvGuard::set("BN_PROMPT_TIMEOUT", "7");
        let calls = Cell::new(0);
        let capture = |command: Command, timeout: Duration| {
            let call = calls.get();
            calls.set(call + 1);
            let args = command
                .get_args()
                .map(|s| s.to_str().unwrap())
                .collect::<Vec<_>>();
            match call {
                0 => {
                    assert_eq!(timeout, Duration::from_secs(42));
                    assert!(args[2].contains("Tuesday 2026-12-01"));
                    Some("calendar prose".into())
                }
                1 => {
                    assert_eq!(timeout, Duration::from_secs(7));
                    assert_eq!(args[2..], ["--model", "selected-model", "--no-color"]);
                    assert!(args[1].contains("calendar prose"));
                    Some(r#"```json
                    [{"id":"top","subject":"Prepare this","importance":"Critical","joinUrl":"meeting-link"},
                     {"id":"early","subject":"Earlier","start":"00:00","importance":"medium"}]
                    ```"#.into())
                }
                2 => {
                    assert!(args[2].contains("Subject: Prepare this"));
                    Some(r#"[{"id":"brief","text":"Read the agenda","link":"document"}]"#.into())
                }
                3 => Some("not JSON".into()),
                _ => panic!("unexpected tool invocation"),
            }
        };
        calendar(&Client {
            cfg,
            timeout: Duration::from_secs(42),
            capture: &capture,
        })
        .unwrap();
        assert_eq!(items("meetings")[0].text, "00:00  Earlier");
        assert_eq!(items("meetings")[1].text, "??:??  Prepare this");
        assert_eq!(meetings::read().unwrap().events[1].url, "meeting-link");
        assert_eq!(items("meeting-prep")[0].url, "document");
    });
}

#[test]
fn malformed_calendar_preserves_state_but_empty_array_retires_only_meeting_attention() {
    isolated(|cfg| {
        for source in ["meetings", "other"] {
            attention::add(
                source,
                source,
                "info",
                None,
                None,
                None,
                None,
                &util::today(),
            )
            .unwrap();
        }
        feed::ingest(
            "meetings",
            vec![FeedItem {
                key: "old".into(),
                text: "last good".into(),
                url: String::new(),
            }],
        )
        .unwrap();
        for (response, remaining) in [("malformed", 2), ("[]", 1)] {
            calendar(&Client {
                cfg,
                timeout: Duration::from_secs(1),
                capture: &|cmd, _| {
                    assert_eq!(cmd.get_program(), "workiq");
                    Some(response.into())
                },
            })
            .unwrap();
            assert_eq!(attention::open_items(&util::today()).len(), remaining);
            assert_eq!(items("meetings")[0].text, "last good");
        }
        assert_eq!(attention::open_items(&util::today())[0].source, "other");
    });
}

#[test]
fn sweep_keeps_unanswered_sources_and_deduplicates_whole_goals() {
    isolated(|cfg| {
        let today = util::today();
        daily::add(cfg, &today, "Read the whole report", None, None).unwrap();
        feed::ingest(
            "teams",
            vec![FeedItem {
                key: "old".into(),
                text: "last good".into(),
                url: String::new(),
            }],
        )
        .unwrap();
        let calls = Cell::new(0);
        let capture = |cmd: Command, _: Duration| {
            assert_eq!(cmd.get_program(), "workiq");
            let call = calls.get();
            calls.set(call + 1);
            match call {
                0 => Some(r#"[{"id":"msg","title":"Reply","link":"mail-link"}]"#.into()),
                1 => None,
                2 => Some(r#"[{"text":"Read","link":"link"},{"text":"Read"},{"text":"Read the whole report"}]"#.into()),
                3 => Some(r#"[{"who":"First","topic":"issue","days":1},{"who":"Second","topic":"request","days":4}]"#.into()),
                _ => panic!("unexpected tool invocation"),
            }
        };
        sweep(&Client {
            cfg,
            timeout: Duration::from_secs(1),
            capture: &capture,
        })
        .unwrap();
        assert_eq!(items("email")[0].url, "mail-link");
        assert_eq!(items("teams")[0].text, "last good");
        assert_eq!(items("owe")[0].text, "4d  Second — request");
        let goals = daily::read(&cfg.daily_file(&today)).unwrap().front.goals;
        assert_eq!(goals.len(), 2);
        assert_eq!(goals[1].link.as_deref(), Some("link"));
    });
}
