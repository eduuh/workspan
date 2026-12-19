use super::*;
use bn_core::worker::{
    registry::{AdmissionRequest, Completion, Registry},
    transport::{FakeSshRunner, SshRun},
};
use clap::Parser;

fn job() -> Job {
    Job {
        request_id: "build-42".into(),
        checkout: "/checkout".into(),
        revision: "a".repeat(40),
        memory_mb: 1024,
        command: vec!["cargo".into(), "test".into(), "argument with spaces".into()],
    }
}

fn admit(reg: &mut Registry, job: &Job) {
    let id = attempt_id(&job.request_id).unwrap();
    let request = AdmissionRequest {
        attempt_id: id.clone(),
        tmux_session: id,
        node: "node".into(),
        task: job.task().unwrap(),
        request_id: job.request_id.clone(),
        memory_estimate_mb: job.memory_mb,
    };
    reg.admit(&request, &|| Some(4096), &|_, _| false).unwrap();
}

#[test]
fn preview_cannot_submit_implicitly_and_both_checkouts_must_match() {
    let parse = |args: &[&str]| {
        crate::Cli::try_parse_from(
            [
                "workspan",
                "worker",
                "compute",
                "host",
                "--checkout",
                "/repo",
            ]
            .iter()
            .chain(args),
        )
    };
    assert!(parse(&[]).is_ok());
    assert!(parse(&["--", "cargo", "test"]).is_err());
    assert!(parse(&["--submit", "--request-id", "id", "--", "cargo", "test"]).is_err());
    let revision = job().revision;
    assert!(parse(&[
        "--submit",
        "--request-id",
        "id",
        "--revision",
        &revision,
        "--",
        "cargo",
        "test"
    ])
    .is_ok());
    let mut checkout = Checkout {
        revision: revision.clone(),
        dirty: true,
    };
    assert!(checkout.verify("local", &revision).is_err());
    checkout.dirty = false;
    assert!(checkout.verify("remote", &"b".repeat(40)).is_err());
}

#[test]
fn lost_ack_queries_only_the_original_request_and_rejects_reused_ids() {
    let mut reg = Registry::open_in_memory().unwrap();
    admit(&mut reg, &job());
    let dir = tempfile::tempdir_in(".").unwrap();
    let db = dir.path().join("registry.db");
    let stored = peer::submit(&mut reg, &db, &job(), 1, &|_| panic!("duplicate launch")).unwrap();
    let reply: std::result::Result<Reply, String> = Ok(Reply::Job(stored));
    let ssh = FakeSshRunner::new(vec![
        SshRun::Spawned {
            status: Some(255),
            stdout: String::new(),
            stderr: "connection lost".into(),
        },
        SshRun::Spawned {
            status: Some(0),
            stdout: serde_json::to_string(&reply).unwrap(),
            stderr: String::new(),
        },
    ]);
    let client = client::Client {
        argv: vec![],
        ssh: &ssh,
    };
    let receipt = client.submit(job()).unwrap();
    assert_eq!(receipt.state, State::Pending);
    let requests = ssh
        .stdins
        .borrow()
        .iter()
        .map(|bytes| serde_json::from_slice::<Request>(bytes.as_ref().unwrap()).unwrap())
        .collect::<Vec<_>>();
    assert!(
        matches!(&requests[..], [Request::Submit(job), Request::Status(id)] if *id == job.request_id)
    );
    let mut changed = job();
    changed.command.push("different".into());
    assert!(peer::submit(&mut reg, &db, &changed, 1, &|_| panic!("duplicate launch")).is_err());
}

#[test]
fn logs_resume_by_byte_and_cancel_is_fenced_until_owner_exit() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let db = dir.path().join("registry.db");
    let mut reg = Registry::open_in_memory().unwrap();
    admit(&mut reg, &job());
    let id = job().request_id;
    let key = attempt_id(&id).unwrap();
    let generation = reg.reservation(&key).unwrap().unwrap().generation;
    assert!(reg.claim_launch(&key, &generation).unwrap());
    let log = peer::log_path(&db, &generation);
    std::fs::create_dir(log.parent().unwrap()).unwrap();
    let mut bytes = vec![0xff; LOG_CHUNK];
    bytes.extend(b"--- exited 0 ---\n");
    std::fs::write(&log, &bytes).unwrap();
    let first = peer::receipt(&reg, &db, &id, None, Some(0)).unwrap();
    assert_eq!(first.state, State::Running);
    let first = first.log.unwrap();
    assert!(peer::cancel(&mut reg, &db, &id, "stale").is_err());
    let stopping = peer::cancel(&mut reg, &db, &id, &generation).unwrap();
    assert_eq!(stopping.state, State::Stopping);
    reg.complete(
        &key,
        &generation,
        &Completion {
            success: false,
            exit_code: Some(137),
            result: Some("cancelled"),
            cleanup_complete: true,
        },
    )
    .unwrap();
    let end = peer::receipt(&reg, &db, &id, Some(&generation), Some(first.next_offset)).unwrap();
    assert_eq!((end.state, end.exit_code), (State::Failed, Some(137)));
    assert_eq!([first.bytes, end.log.unwrap().bytes].concat(), bytes);
}

#[cfg(unix)]
#[test]
fn detached_owner_rechecks_the_checkout_after_admission_and_never_reruns() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let db = dir.path().join("registry.db");
    let mut reg = Registry::open(&db).unwrap();
    let mut job = job();
    job.checkout = dir
        .path()
        .canonicalize()
        .unwrap()
        .join("checkout-was-removed");
    job.command = vec!["/never-launched".into()];
    admit(&mut reg, &job);
    let id = &job.request_id;
    let key = attempt_id(id).unwrap();
    let generation = reg.reservation(&key).unwrap().unwrap().generation;
    let log = peer::log_path(&db, &generation);
    std::fs::create_dir(log.parent().unwrap()).unwrap();
    let spec = log.with_extension("request");
    std::fs::write(&spec, serde_json::to_vec(&job).unwrap()).unwrap();
    assert!(runner::run(&db, id, "stale").is_err());
    assert!(spec.exists());
    assert_eq!(runner::run(&db, id, &generation).unwrap(), 1);
    assert!(!spec.exists());
    let stored = peer::receipt(&reg, &db, id, None, None).unwrap();
    assert_eq!(stored.state, State::Failed);
    assert!(stored.result.unwrap().contains("remote checkout"));
    assert!(runner::run(&db, id, &generation).is_err());
}
