use super::*;

fn link(name: &str, url: &str) -> Link {
    Link {
        id: "k1".into(),
        url: url.into(),
        name: name.into(),
        tags: vec!["dri".into()],
        repo: Some("bn".into()),
        branch: None,
        created: "2026-01-01".into(),
        uses: 0,
        last: None,
        new: false,
        expires: None,
    }
}

#[test]
fn everything_searchable_is_in_the_row_fzf_matches_on() {
    let plain = link("Prod subscription", "https://portal.azure.com/x");
    let pr = link("PR 7", "https://github.com/o/r/pull/7");
    let fresh = Link {
        new: true,
        ..pr.clone()
    };
    let saved_today = Link {
        created: today(),
        ..pr.clone()
    };
    for (label, l, needle, present) in [
        ("the name", &plain, "Prod subscription", true),
        ("the repo", &plain, "bn", true),
        ("a tag", &plain, "dri", true),
        ("the host", &plain, "portal.azure.com", true),
        ("an old link is not marked new", &pr, "•new", false),
        ("a new link is marked in the picker row", &fresh, "•new", true),
        ("the day, so typing it filters", &saved_today, "today", true),
    ] {
        let display = render(l);
        assert_eq!(display.contains(needle), present, "{label}: {display}");
    }
}

#[test]
fn expand_cases() {
    let mk = |id: &str, tags: &[&str], created: &str| {
        let mut l = link(id, &format!("https://{id}"));
        l.id = id.into();
        l.tags = tags.iter().map(|t| t.to_string()).collect();
        l.created = created.into();
        l
    };
    let standup = [
        mk("k1", &["standup"], "2026-01-01"),
        mk("k2", &["standup"], "2026-01-01"),
    ];
    let by_day = [
        mk("k1", &[], "2026-10-06"),
        mk("k2", &[], "2026-10-06"),
        mk("k3", &[], "2026-10-07"),
    ];
    for (label, items, keys, expected) in [
        (
            "a group key expands to its members and a link opens once",
            &standup[..],
            vec!["k2".to_string(), "#standup".to_string()],
            vec!["k2", "k1"],
        ),
        (
            "a day row opens every link saved that day by its date",
            &by_day[..],
            vec!["@2026-10-06".to_string()],
            vec!["k1", "k2"],
        ),
    ] {
        assert_eq!(expand(items, &keys), expected, "{label}");
    }
}

#[test]
fn a_group_sits_just_above_its_best_ranked_member() {
    let mk = |id: &str, tags: &[&str]| {
        let mut l = link(id, &format!("https://{id}"));
        l.id = id.into();
        l.tags = tags.iter().map(|t| t.to_string()).collect();
        l
    };
    let items = [mk("k1", &[]), mk("k2", &["standup"]), mk("k3", &["standup"])];
    let ranked: Vec<&Link> = items.iter().collect();
    let keys: Vec<String> = rows(&ranked)
        .iter()
        .map(|r| r.rsplit(TAB).next().unwrap().to_string())
        .collect();
    assert_eq!(keys, ["k1", "#standup", "k2", "k3"]);
}

#[test]
fn a_scoped_group_picker_contains_only_individual_links() {
    let mut a = link("a", "https://a");
    a.id = "k1".into();
    a.tags = vec!["dashboards".into()];
    let mut b = link("b", "https://b");
    b.id = "k2".into();
    b.tags = vec!["dashboards".into()];
    let items = [a, b];
    let ranked: Vec<&Link> = items.iter().collect();
    let keys: Vec<String> = picker_rows(&ranked, false)
        .iter()
        .map(|row| row.rsplit(TAB).next().unwrap().to_string())
        .collect();
    assert_eq!(keys, ["k1", "k2"]);
}

#[test]
fn only_what_was_said_is_harvested_never_tool_output() {
    for (label, lines, said_urls, unsaid_urls) in [
        (
            "claude transcript",
            vec![
                r#"{"type":"user","message":{"content":"look at https://github.com/o/r/pull/1"}}"#,
                r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"https://github.com/o/r/pull/2"}]}}"#,
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Opened https://github.com/o/r/pull/3"},{"type":"tool_use","input":{"cmd":"https://github.com/o/r/pull/4"}}]}}"#,
            ],
            vec!["pull/1", "pull/3"],
            vec!["pull/2", "pull/4"],
        ),
        (
            "copilot events yield messages and skip tool events",
            vec![
                r#"{"type":"user.message","data":{"content":"see https://github.com/o/r/pull/1"}}"#,
                r#"{"type":"tool.execution_complete","data":{"result":"https://github.com/o/r/pull/2"}}"#,
                r#"{"type":"assistant.message","data":{"content":"Opened https://github.com/o/r/pull/3"}}"#,
                r#"{"type":"hook.start","data":{}}"#,
            ],
            vec!["pull/1", "pull/3"],
            vec!["pull/2"],
        ),
    ] {
        let said = spoken_text(&lines.join("\n"));
        for url in said_urls {
            assert!(said.contains(url), "{label}: missing {url}");
        }
        for url in unsaid_urls {
            assert!(!said.contains(url), "{label}: harvested {url}");
        }
    }
}

#[test]
fn tag_changes_split_into_adds_and_drops() {
    let (add, drop) = split_changes(&["+standup -dri".into(), "#docs,-#oncall".into(), "-".into()]);
    assert_eq!(add, ["standup", "docs"]);
    assert_eq!(drop, ["dri", "oncall"]);
}

#[test]
fn a_long_name_is_cut_with_an_ellipsis_not_silently() {
    assert_eq!(truncate("abcdefghij", 5), "abcd…");
    assert_eq!(truncate("abc", 5), "abc");
}

#[test]
fn one_link_shares_as_a_single_escaped_hyperlink() {
    let escaped = link("ICM <sev2> & co", "https://x.test/?a=1&b=\"2\"");
    let a = link("A", "https://a.test");
    let b = link("B", "https://b.test");
    for (label, links, html, text) in [
        (
            "one link is a single escaped hyperlink",
            vec![&escaped],
            r#"<a href="https://x.test/?a=1&amp;b=&quot;2&quot;">ICM &lt;sev2&gt; &amp; co</a>"#,
            "ICM <sev2> & co https://x.test/?a=1&b=\"2\"",
        ),
        (
            "several links share as a list",
            vec![&a, &b],
            r#"<ul><li><a href="https://a.test">A</a></li><li><a href="https://b.test">B</a></li></ul>"#,
            "A https://a.test\nB https://b.test",
        ),
    ] {
        let (got_html, got_text) = share_payload(&links);
        assert_eq!(got_html, html, "{label}");
        assert_eq!(got_text, text, "{label}");
    }
}

#[test]
fn fzf_expect_output_maps_to_an_action_and_ids() {
    assert_eq!(
        parse_pick("\nrow one\tk3\n"),
        Some((PickAction::Open, vec!["k3".to_string()]))
    );
    assert_eq!(
        parse_pick("ctrl-y\nrow\tk1\nrow\tk7\n"),
        Some((PickAction::Copy, vec!["k1".to_string(), "k7".to_string()]))
    );
    assert_eq!(parse_pick("ctrl-y\n"), None);
    assert_eq!(
        parse_pick("ctrl-t\nrow\t#standup\n"),
        Some((PickAction::Tag, vec!["#standup".to_string()]))
    );
    assert_eq!(parse_pick("ctrl-d\nrow\tk2\n").unwrap().0, PickAction::Delete);
    assert_eq!(parse_pick("ctrl-e\nrow\tk2\n").unwrap().0, PickAction::Rename);
    // A group row comes back as its tag key beside plain ids.
    let (_, keys) = parse_pick(&format!("\n▸ #standup (2 links){TAB}#standup\nProd{TAB}k7\n")).unwrap();
    assert_eq!(keys, ["#standup", "k7"]);
}

#[test]
fn a_copilot_session_id_cannot_climb_out_of_session_state() {
    assert!(copilot_events("80b2f300-1330-42a6-949d-58744f052fc3").is_some());
    assert!(copilot_events("../../etc").is_none());
    assert!(copilot_events("").is_none());
}
