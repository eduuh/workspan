use super::*;

const NOW: u64 = 1_700_000_000;
const SHA: &str = "1234567890123456789012345678901234567890";

fn context(key: &str) -> String {
    match key {
        "GITHUB_ACTIONS" | "MERGED" => "true",
        "GITHUB_REPOSITORY" | "HEAD_REPO" => "owner/repo",
        "GITHUB_REF" => "refs/heads/main",
        "GITHUB_WORKFLOW_REF" => "owner/repo/.github/workflows/cleanup.yml@refs/heads/main",
        "DEFAULT_BRANCH" => "main",
        "GITHUB_EVENT_NAME" => "schedule",
        "GITHUB_RUN_ID" => "9",
        "PR_NUMBER" => "42",
        "PR_ACTION" => "closed",
        "HEAD_BRANCH" => "topic/&other=1",
        "HEAD_SHA" => SHA,
        _ => "",
    }
    .into()
}

fn merged(key: &str) -> String {
    match key {
        "GITHUB_EVENT_NAME" => "pull_request".into(),
        "GITHUB_WORKFLOW_REF" => {
            "owner/repo/.github/workflows/cancel-on-merge.yml@refs/heads/main".into()
        }
        _ => context(key),
    }
}

#[test]
fn cleanup_retries_transient_list_errors_and_never_deletes_from_partial_results() {
    for failures in [1, 3] {
        let mut attempts = 0;
        let mut deletes = Vec::new();
        let result = run("cleanup", context, NOW, |_| {}, &mut |args| match args {
            ["--paginate", "repos/owner/repo/actions/artifacts", ..] => {
                Ok("101\t2023-11-07T22:13:19Z\n102\t2023-11-07T22:13:20Z\n".into())
            }
            ["--paginate", "repos/owner/repo/actions/caches", ..] => {
                attempts += 1;
                if attempts <= failures {
                    Err("unexpected EOF".into())
                } else {
                    Ok("201\t2023-10-01T00:00:00.0000000Z\n202\t2023-11-14T00:00:00Z\n".into())
                }
            }
            ["-X", "DELETE", path] => {
                deletes.push(path.to_string());
                Ok(String::new())
            }
            _ => panic!("unexpected API call {args:?}"),
        });
        if failures == 1 {
            result.unwrap();
            assert_eq!(attempts, 2);
            assert_eq!(
                deletes,
                [
                    "repos/owner/repo/actions/artifacts/101",
                    "repos/owner/repo/actions/caches/201"
                ]
            );
        } else {
            assert_eq!(attempts, 3);
            assert_eq!(result.unwrap_err(), "unexpected EOF");
            assert!(deletes.is_empty());
        }
    }
}

#[test]
fn rejects_unsafe_retention_or_unmerged_and_fork_events_before_any_request() {
    for (mode, key, value) in [
        ("cleanup", "CACHE_AGE_DAYS", "0"),
        ("cleanup", "ARTIFACT_AGE_DAYS", "7+2"),
        ("cleanup", "CACHE_AGE_DAYS", "18446744073709551615"),
        (
            "cleanup",
            "GITHUB_WORKFLOW_REF",
            "owner/repo/.github/workflows/ci.yml@refs/heads/main",
        ),
        ("cancel", "MERGED", "false"),
        ("cancel", "HEAD_REPO", "other/repo"),
        ("cancel", "GITHUB_REF", "refs/heads/other"),
    ] {
        let get = |k: &str| {
            if k == key {
                value.to_owned()
            } else if mode == "cancel" {
                merged(k)
            } else {
                context(k)
            }
        };
        assert!(run(mode, get, NOW, |_| {}, &mut |_| panic!(
            "no API calls allowed"
        ))
        .is_err());
    }
}

#[test]
fn cancellation_matches_only_this_pr_ci_head_once_across_both_states() {
    let mut cancelled = Vec::new();
    run("cancel", merged, NOW, |_| {}, &mut |args| match args {
        ["--paginate", path, ..] => {
            let scope = format!("repos/owner/repo/actions/workflows/ci.yml/runs?event=pull_request&head_sha={SHA}&status=");
            let state = path.strip_prefix(&scope).unwrap();
            let head = format!("owner/repo\ttopic/&other=1\t{SHA}\t42");
            match state {
                "in_progress" => Ok(format!(
                    "9\tpull_request\tin_progress\t{head}\n\
                     10\tpull_request\tin_progress\t{head}\n\
                     11\tpush\tin_progress\t{head}\n\
                     12\tpull_request\tin_progress\t{head}\t43\n\
                     13\tpull_request\tin_progress\towner/repo\ttopic/&other=1\tother\t42\n\
                     14\tpull_request\tin_progress\towner/repo\ttopic/&other=1\t{SHA}\t43\n"
                )),
                "queued" => Ok(format!("10\tpull_request\tqueued\t{head}\n15\tpull_request\tqueued\t{head}\n")),
                _ => panic!("unexpected status {state}"),
            }
        }
        ["-X", "POST", path] => {
            cancelled.push(path.to_string());
            if path.ends_with("/15/cancel") { Err("HTTP 409".into()) } else { Ok(String::new()) }
        }
        _ => panic!("unexpected API call {args:?}"),
    }).unwrap();
    assert_eq!(
        cancelled,
        [
            "repos/owner/repo/actions/runs/10/cancel",
            "repos/owner/repo/actions/runs/15/cancel"
        ]
    );
}
