//! Durable worker-local attempt registry (#719) — the liveness channel for dispatched work; git
//! stays audit-only. Backed by SQLite in WAL mode so a write survives a crash and is the recovery
//! point (persist BEFORE any process/worktree creation — that admission logic is slice #720, but
//! the schema is designed for it here).
//!
//! **State machine (epic #707 v4):** `QUEUED → RUNNING → SUCCEEDED | FAILED`. Only these four are
//! *stored*. `LOST` is *derived* at reconcile — a `RUNNING` row whose tmux session is gone and
//! that never wrote a finish (see [`DerivedState`] / `derived_state`); it is never a stored
//! state, so there is no 7-state machine.
//!
//! **Idempotency:** `attempt_id` is the primary key. A retried dispatch reuses the exact
//! `attempt_id`, so a second [`Registry::enqueue`] of an admitted request returns
//! [`EnqueueOutcome::AlreadyExists`] — no second worktree/PR. The command result + exit status are
//! stored on the row ([`Registry::finish`]) so a lost ack can be answered by id without re-running.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use std::path::Path;

/// Default worker-local slot limit; extra slots require explicit machine configuration.
pub const MAX_SLOTS: usize = 1;

/// Headroom (MB) kept free above an attempt's memory estimate — the overcommit guard band. The
/// admission gate requires `MemAvailable >= estimate + MEM_RESERVE_MB` (epic #707 v4).
pub const MEM_RESERVE_MB: u64 = 512;

/// The registry schema version, surfaced in `workspan worker status --json` and stored in `schema_meta`.
/// Bump it (and add a migration in [`Registry::migrate`]) on any incompatible schema change.
pub const SCHEMA_VERSION: u32 = 2;

/// A stored attempt state. Exactly four, per epic #707 v4 — `LOST` is derived, never stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum AttemptState {
    /// Recorded by the dispatch client BEFORE ack — the durable recovery point.
    Queued,
    /// Locked by the worker: the agent has been (or is being) spawned. Runtime identity (pid,
    /// tmux session) is persisted here.
    Running,
    /// Terminal: the attempt finished successfully.
    Succeeded,
    /// Terminal: the attempt finished with a failure.
    Failed,
}

impl AttemptState {
    fn as_str(self) -> &'static str {
        match self {
            AttemptState::Queued => "QUEUED",
            AttemptState::Running => "RUNNING",
            AttemptState::Succeeded => "SUCCEEDED",
            AttemptState::Failed => "FAILED",
        }
    }

    fn parse(s: &str) -> Option<AttemptState> {
        match s {
            "QUEUED" => Some(AttemptState::Queued),
            "RUNNING" => Some(AttemptState::Running),
            "SUCCEEDED" => Some(AttemptState::Succeeded),
            "FAILED" => Some(AttemptState::Failed),
            _ => None,
        }
    }
}

impl std::fmt::Display for AttemptState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The reconcile-time view of an attempt: the four stored states plus the derived `LOST`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum DerivedState {
    Queued,
    Running,
    Succeeded,
    Failed,
    /// A `RUNNING` row whose worker/tmux session is no longer alive and which never wrote a
    /// finish. Derived only — never persisted.
    Lost,
}

/// The immutable identity of a new attempt, recorded at `QUEUED` (before ack). `node` is the
/// worker the attempt is bound to; `task` is a human/scheduler label for what it runs.
#[derive(Debug, Clone)]
pub struct NewAttempt {
    pub attempt_id: String,
    pub request_id: String,
    pub task: String,
    pub node: String,
}

/// A full attempt row as stored.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Attempt {
    pub attempt_id: String,
    pub request_id: String,
    pub task: String,
    pub node: String,
    pub state: AttemptState,
    /// The `tmux -L orch` session name, set at `RUNNING` (the liveness domain for LOST derivation).
    pub tmux_session: Option<String>,
    /// The agent process id, set at `RUNNING`.
    pub pid: Option<i64>,
    /// The stored command result (stdout/summary), set at finish — retrievable by id so a lost ack
    /// never forces re-execution.
    pub result: Option<String>,
    /// The exit status, set at finish.
    pub exit_code: Option<i64>,
    /// When the row was first inserted (ISO-8601).
    pub created_ts: String,
    /// When the row last transitioned (ISO-8601).
    pub updated_ts: String,
}

/// The result of an [`Registry::enqueue`]: a genuinely new attempt was admitted, or the
/// `attempt_id` already existed (an idempotent retry — no new work).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnqueueOutcome {
    /// A new `QUEUED` row was inserted.
    Admitted,
    /// An attempt with this `attempt_id` already existed; nothing changed.
    AlreadyExists,
}

/// A worker-authoritative admission request (#720). Carries the immutable attempt identity plus
/// the memory estimate the overcommit guard checks against and the tmux session name that becomes
/// this attempt's liveness domain once it is `RUNNING`.
#[derive(Debug, Clone)]
pub struct AdmissionRequest {
    pub attempt_id: String,
    pub request_id: String,
    pub task: String,
    pub node: String,
    /// The agent's estimated memory ceiling (MB); admission requires
    /// `MemAvailable >= this + MEM_RESERVE_MB`.
    pub memory_estimate_mb: u64,
    /// The `tmux -L orch` session the spawned agent will run under — persisted at admission so a
    /// later self-heal/reconcile can probe this attempt's liveness.
    pub tmux_session: String,
}

/// The verdict of [`Registry::admit`], mapping 1:1 to the M1 decision table (issue #720).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdmissionOutcome {
    /// A fresh `RUNNING` reservation was recorded (record-before-ack); the caller may now create
    /// the worktree + tmux session and spawn the agent.
    Accepted,
    /// This `attempt_id` was already recorded (live or terminal) — an idempotent retry. No second
    /// worktree/PR; the stored result is retrievable by id.
    AlreadyExists,
    /// The node cannot take the attempt right now: either the single slot is held by a live
    /// attempt, or `MemAvailable` is below the estimate + reserve.
    RejectedCapacity { reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReservationPhase {
    Legacy,
    Pending,
    Active,
    Stopping,
    Released,
}

impl ReservationPhase {
    fn parse(value: &str) -> rusqlite::Result<Self> {
        match value {
            "legacy" => Ok(Self::Legacy),
            "pending" => Ok(Self::Pending),
            "active" => Ok(Self::Active),
            "stopping" => Ok(Self::Stopping),
            "released" => Ok(Self::Released),
            _ => Err(rusqlite::Error::InvalidQuery),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Reservation {
    pub attempt_id: String,
    pub generation: String,
    pub memory_estimate_mb: Option<u64>,
    pub phase: ReservationPhase,
    pub owner_pid: Option<i64>,
    pub process_group_id: Option<i64>,
    pub tmux_session: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Liveness {
    Alive,
    Stopped,
    Unknown,
}

pub struct Completion<'a> {
    pub success: bool,
    pub exit_code: Option<i64>,
    pub result: Option<&'a str>,
    pub cleanup_complete: bool,
}

/// Registry errors, kept dependency-free (no `thiserror`).
#[derive(Debug)]
pub enum RegistryError {
    /// An underlying SQLite failure.
    Sqlite(rusqlite::Error),
    /// The referenced `attempt_id` (or request) does not exist.
    NotFound(String),
    ReservationRequired(String),
    SchemaVersion(u32),
    /// A state transition that the machine forbids (e.g. finishing a `QUEUED` attempt).
    IllegalTransition {
        attempt_id: String,
        from: AttemptState,
        to: AttemptState,
    },
}

impl std::fmt::Display for RegistryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RegistryError::Sqlite(e) => write!(f, "registry sqlite error: {e}"),
            RegistryError::NotFound(id) => write!(f, "attempt not found: {id}"),
            RegistryError::ReservationRequired(id) => {
                write!(
                    f,
                    "attempt {id} requires generation-addressed cleanup acknowledgment"
                )
            }
            RegistryError::SchemaVersion(version) => {
                write!(f, "unsupported worker registry schema version: {version}")
            }
            RegistryError::IllegalTransition {
                attempt_id,
                from,
                to,
            } => write!(
                f,
                "illegal transition {from} → {to} for attempt {attempt_id}"
            ),
        }
    }
}

impl std::error::Error for RegistryError {}

impl From<rusqlite::Error> for RegistryError {
    fn from(e: rusqlite::Error) -> Self {
        RegistryError::Sqlite(e)
    }
}

pub type Result<T> = std::result::Result<T, RegistryError>;

/// The durable attempt registry, wrapping one SQLite connection (WAL).
pub struct Registry {
    conn: Connection,
}

impl Registry {
    /// Open (creating if absent) the registry at `path`, in WAL mode, and ensure the schema. The
    /// parent directory is created if needed.
    pub fn open(path: &Path) -> Result<Registry> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                RegistryError::Sqlite(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
                    Some(format!("create {}: {e}", parent.display())),
                ))
            })?;
        }
        let conn = Connection::open(path)?;
        Registry::init(conn)
    }

    /// Open an ephemeral in-memory registry — used by tests and by callers that only need the pure
    /// state-machine semantics.
    pub fn open_in_memory() -> Result<Registry> {
        Registry::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Registry> {
        // WAL: durable across a crash and lets a status reader proceed without blocking a writer.
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        // Make `BEGIN IMMEDIATE` block on a peer's write lock (up to 5s) instead of failing with
        // SQLITE_BUSY — this is what serializes concurrent `admit` calls into exactly-one-accepted.
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let mut reg = Registry { conn };
        reg.migrate()?;
        Ok(reg)
    }

    /// Create tables if absent and stamp the schema version. Future incompatible changes read the
    /// stored version here and migrate forward.
    fn migrate(&mut self) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_meta (
                 key   TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS attempts (
                 attempt_id   TEXT PRIMARY KEY,
                 request_id   TEXT NOT NULL,
                 task         TEXT NOT NULL,
                 node         TEXT NOT NULL,
                 state        TEXT NOT NULL,
                 tmux_session TEXT,
                 pid          INTEGER,
                 result       TEXT,
                 exit_code    INTEGER,
                 created_ts   TEXT NOT NULL,
                 updated_ts   TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_attempts_request ON attempts(request_id);
             CREATE INDEX IF NOT EXISTS idx_attempts_state ON attempts(state);",
        )?;
        let version: Option<String> = tx
            .query_row(
                "SELECT value FROM schema_meta WHERE key = 'version'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let version = version
            .map(|v| v.parse::<u32>().unwrap_or(u32::MAX))
            .unwrap_or(1);
        if !(1..=SCHEMA_VERSION).contains(&version) {
            return Err(RegistryError::SchemaVersion(version));
        }
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS reservations (
                 attempt_id TEXT PRIMARY KEY REFERENCES attempts(attempt_id),
                 generation TEXT NOT NULL,
                 memory_estimate_mb TEXT,
                 phase TEXT NOT NULL CHECK(phase IN ('legacy','pending','active','stopping','released')),
                 owner_pid INTEGER,
                 process_group_id INTEGER
             );
             INSERT OR IGNORE INTO reservations(attempt_id, generation, phase)
                 SELECT attempt_id, '', 'legacy' FROM attempts WHERE state = 'RUNNING';",
        )?;
        tx.execute(
            "INSERT INTO schema_meta(key, value) VALUES ('version', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [SCHEMA_VERSION.to_string()],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// The schema version stored in the DB (matches [`SCHEMA_VERSION`] for a freshly-created one).
    pub fn schema_version(&self) -> Result<u32> {
        let v: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM schema_meta WHERE key = 'version'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(v.and_then(|s| s.parse().ok()).unwrap_or(SCHEMA_VERSION))
    }

    /// Insert a new `QUEUED` attempt (the durable recovery point). Idempotent on `attempt_id`: a
    /// retry of an already-recorded attempt returns [`EnqueueOutcome::AlreadyExists`] and changes
    /// nothing, so a lost ack never spawns a second worktree/PR.
    pub fn enqueue(&self, a: &NewAttempt) -> Result<EnqueueOutcome> {
        let now = now_iso();
        let changed = self.conn.execute(
            "INSERT OR IGNORE INTO attempts
                 (attempt_id, request_id, task, node, state, created_ts, updated_ts)
             VALUES (?1, ?2, ?3, ?4, 'QUEUED', ?5, ?5)",
            rusqlite::params![a.attempt_id, a.request_id, a.task, a.node, now],
        )?;
        Ok(if changed == 1 {
            EnqueueOutcome::Admitted
        } else {
            EnqueueOutcome::AlreadyExists
        })
    }

    /// Finish a `RUNNING` attempt into `SUCCEEDED`/`FAILED`, storing the command result + exit code
    /// remotely so the outcome is retrievable by id. Rejects any non-`RUNNING` source state.
    pub fn finish(
        &self,
        attempt_id: &str,
        success: bool,
        exit_code: Option<i64>,
        result: Option<&str>,
    ) -> Result<()> {
        let to = if success {
            AttemptState::Succeeded
        } else {
            AttemptState::Failed
        };
        let tx = self.conn.unchecked_transaction()?;
        let managed: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM reservations WHERE attempt_id = ?1 AND generation != '')",
            [attempt_id],
            |r| r.get(0),
        )?;
        if managed {
            return Err(RegistryError::ReservationRequired(attempt_id.to_owned()));
        }
        let changed = tx.execute(
            "UPDATE attempts
             SET state = ?2, exit_code = ?3, result = ?4, updated_ts = ?5
             WHERE attempt_id = ?1 AND state = 'RUNNING'",
            rusqlite::params![attempt_id, to.as_str(), exit_code, result, now_iso()],
        )?;
        if changed == 0 {
            let current = self.require_state(attempt_id)?;
            return Err(RegistryError::IllegalTransition {
                attempt_id: attempt_id.to_string(),
                from: current,
                to,
            });
        }
        tx.execute(
            "UPDATE reservations SET phase = 'released' WHERE attempt_id = ?1",
            [attempt_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn reservation(&self, attempt_id: &str) -> Result<Option<Reservation>> {
        self.conn
            .query_row(
                &format!("{SELECT_RESERVATION} WHERE attempt_id = ?1"),
                [attempt_id],
                row_to_reservation,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Commits ownership before creation. Once claimed, even an owner crash without a recorded
    /// process group is uncertainty, not permission to release and launch something else.
    pub fn claim_launch(&self, attempt_id: &str, generation: &str) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE reservations SET phase = 'active', owner_pid = ?3
             WHERE attempt_id = ?1 AND generation = ?2 AND phase = 'pending'",
            rusqlite::params![attempt_id, generation, std::process::id()],
        )? == 1)
    }

    pub fn monitor_started(&self, attempt_id: &str, generation: &str) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE reservations SET owner_pid = ?3
             WHERE attempt_id = ?1 AND generation = ?2 AND phase = 'pending'",
            rusqlite::params![attempt_id, generation, std::process::id()],
        )? == 1)
    }

    pub fn record_process_group(
        &self,
        attempt_id: &str,
        generation: &str,
        process_group_id: u32,
    ) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE reservations SET process_group_id = ?3
             WHERE attempt_id = ?1 AND generation = ?2 AND phase IN ('active', 'stopping')
                   AND process_group_id IS NULL",
            rusqlite::params![attempt_id, generation, process_group_id],
        )? == 1)
    }

    pub fn request_stop(&mut self, attempt_id: &str, generation: &str) -> Result<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let pending: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM reservations
             WHERE attempt_id = ?1 AND generation = ?2 AND phase = 'pending')",
            rusqlite::params![attempt_id, generation],
            |r| r.get(0),
        )?;
        let changed = if pending {
            release(
                &tx,
                attempt_id,
                generation,
                &Completion {
                    success: false,
                    exit_code: None,
                    result: Some("cancelled before launch"),
                    cleanup_complete: true,
                },
            )?
        } else {
            tx.execute(
                "UPDATE reservations SET phase = 'stopping'
                 WHERE attempt_id = ?1 AND generation = ?2 AND phase = 'active'",
                rusqlite::params![attempt_id, generation],
            )? == 1
        };
        tx.commit()?;
        Ok(changed)
    }

    /// `cleanup_complete` is the owner's acknowledgment after exit/no-spawn proof and evidence
    /// finalization, never just a timeout or cancel request.
    pub fn complete(
        &mut self,
        attempt_id: &str,
        generation: &str,
        completion: &Completion<'_>,
    ) -> Result<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = release(&tx, attempt_id, generation, completion)?;
        tx.commit()?;
        Ok(changed)
    }

    /// Fetch one attempt by id.
    pub fn get(&self, attempt_id: &str) -> Result<Option<Attempt>> {
        self.conn
            .query_row(
                &format!("{SELECT_ATTEMPT} WHERE attempt_id = ?1"),
                [attempt_id],
                row_to_attempt,
            )
            .optional()
            .map_err(Into::into)
    }

    /// All attempts, newest-created first.
    pub fn list(&self) -> Result<Vec<Attempt>> {
        let mut stmt = self.conn.prepare(&format!(
            "{SELECT_ATTEMPT} ORDER BY created_ts DESC, attempt_id"
        ))?;
        let rows = stmt.query_map([], row_to_attempt)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// All attempts for one `request_id`, newest-created first (a request can have >1 attempt).
    pub fn by_request(&self, request_id: &str) -> Result<Vec<Attempt>> {
        let mut stmt = self.conn.prepare(&format!(
            "{SELECT_ATTEMPT} WHERE request_id = ?1 ORDER BY created_ts DESC, attempt_id"
        ))?;
        let rows = stmt.query_map([request_id], row_to_attempt)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn admit(
        &mut self,
        req: &AdmissionRequest,
        read_mem_available_mb: &dyn Fn() -> Option<u64>,
        is_alive: &dyn Fn(Option<&str>, Option<i64>) -> bool,
    ) -> Result<AdmissionOutcome> {
        self.admit_with_slots(req, MAX_SLOTS, read_mem_available_mb, is_alive)
    }

    /// The memory sample and every held reservation are checked under the same writer lock.
    /// Only legacy rows use the old session probe; pending/active generations need fenced recovery.
    pub fn admit_with_slots(
        &mut self,
        req: &AdmissionRequest,
        slots: usize,
        read_mem_available_mb: &dyn Fn() -> Option<u64>,
        is_alive: &dyn Fn(Option<&str>, Option<i64>) -> bool,
    ) -> Result<AdmissionOutcome> {
        self.admit_with_recovery(req, slots, read_mem_available_mb, is_alive, &|_| {
            Liveness::Unknown
        })
    }

    pub fn admit_with_recovery(
        &mut self,
        req: &AdmissionRequest,
        slots: usize,
        read_mem_available_mb: &dyn Fn() -> Option<u64>,
        is_alive: &dyn Fn(Option<&str>, Option<i64>) -> bool,
        probe: &dyn Fn(&Reservation) -> Liveness,
    ) -> Result<AdmissionOutcome> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let existing: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM attempts WHERE attempt_id = ?1)",
            [&req.attempt_id],
            |r| r.get(0),
        )?;
        if existing {
            tx.commit()?;
            return Ok(AdmissionOutcome::AlreadyExists);
        }

        reconcile_legacy(&tx, is_alive)?;
        Self::reconcile_held(&tx, probe)?;
        let held = held_reservations(&tx)?;
        let available = read_mem_available_mb();
        if let Some(reason) = rejection_reason(req, slots, &held, available) {
            tx.commit()?;
            return Ok(AdmissionOutcome::RejectedCapacity { reason });
        }

        let now = now_iso();
        tx.execute(
            "INSERT INTO attempts
                 (attempt_id, request_id, task, node, state, tmux_session, created_ts, updated_ts)
             VALUES (?1, ?2, ?3, ?4, 'RUNNING', ?5, ?6, ?6)",
            rusqlite::params![
                req.attempt_id,
                req.request_id,
                req.task,
                req.node,
                req.tmux_session,
                now,
            ],
        )?;
        tx.execute(
            "INSERT INTO reservations(attempt_id, generation, memory_estimate_mb, phase, owner_pid)
             VALUES (?1, lower(hex(randomblob(16))), ?2, 'pending', ?3)",
            rusqlite::params![
                req.attempt_id,
                req.memory_estimate_mb.to_string(),
                std::process::id(),
            ],
        )?;
        tx.commit()?;
        Ok(AdmissionOutcome::Accepted)
    }

    pub fn reconcile(
        &mut self,
        is_alive: &dyn Fn(Option<&str>, Option<i64>) -> bool,
    ) -> Result<Vec<String>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let cleared = reconcile_legacy(&tx, is_alive)?;
        tx.commit()?;
        Ok(cleared)
    }

    /// `Stopped` must prove the pending owner cannot launch, or the active owner and owned
    /// payload group are both gone. Uncertainty keeps the full reservation.
    pub fn reconcile_reservations(
        &mut self,
        probe: &dyn Fn(&Reservation) -> Liveness,
    ) -> Result<Vec<String>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let cleared = Self::reconcile_held(&tx, probe)?;
        tx.commit()?;
        Ok(cleared)
    }

    fn reconcile_held(
        conn: &Connection,
        probe: &dyn Fn(&Reservation) -> Liveness,
    ) -> Result<Vec<String>> {
        let mut cleared = Vec::new();
        for reservation in held_reservations(conn)? {
            if probe(&reservation) == Liveness::Stopped
                && release(
                    conn,
                    &reservation.attempt_id,
                    &reservation.generation,
                    &Completion {
                        success: false,
                        exit_code: None,
                        result: Some("reconcile: owner and payload stopped"),
                        cleanup_complete: true,
                    },
                )?
            {
                cleared.push(reservation.attempt_id);
            }
        }
        Ok(cleared)
    }

    fn require_state(&self, attempt_id: &str) -> Result<AttemptState> {
        let s: Option<String> = self
            .conn
            .query_row(
                "SELECT state FROM attempts WHERE attempt_id = ?1",
                [attempt_id],
                |r| r.get(0),
            )
            .optional()?;
        match s.as_deref().and_then(AttemptState::parse) {
            Some(state) => Ok(state),
            None => Err(RegistryError::NotFound(attempt_id.to_string())),
        }
    }
}

fn rejection_reason(
    req: &AdmissionRequest,
    slots: usize,
    held: &[Reservation],
    available: Option<u64>,
) -> Option<String> {
    if slots == 0 || held.len() >= slots {
        return Some(format!("no free slot: {}/{slots} in use", held.len()));
    }
    if slots > 1
        && (available.is_none()
            || req.memory_estimate_mb == 0
            || held
                .iter()
                .any(|r| r.memory_estimate_mb.is_none_or(|mb| mb == 0)))
    {
        return Some("multiple worker slots require known memory and positive estimates".into());
    }
    let needed = req
        .memory_estimate_mb
        .checked_add(MEM_RESERVE_MB)
        .and_then(|needed| {
            held.iter().try_fold(needed, |sum, reservation| {
                sum.checked_add(reservation.memory_estimate_mb.unwrap_or(0))
            })
        });
    let Some(needed) = needed else {
        return Some("memory reservation total overflow".into());
    };
    available
        .filter(|available| *available < needed)
        .map(|available| {
            format!("insufficient memory: {available}MB available < {needed}MB reserved")
        })
}

fn held_reservations(conn: &Connection) -> Result<Vec<Reservation>> {
    let mut statement = conn.prepare(&format!("{SELECT_RESERVATION} WHERE phase != 'released'"))?;
    let rows = statement.query_map([], row_to_reservation)?;
    rows.collect::<rusqlite::Result<_>>().map_err(Into::into)
}

fn release(
    conn: &Connection,
    attempt_id: &str,
    generation: &str,
    completion: &Completion<'_>,
) -> Result<bool> {
    let phase: Option<String> = conn.query_row(
        "SELECT phase FROM reservations WHERE attempt_id = ?1 AND generation = ?2 AND phase != 'released'",
        rusqlite::params![attempt_id, generation],
        |r| r.get(0),
    ).optional()?;
    let Some(phase) = phase else {
        return Ok(false);
    };
    let state = if !completion.cleanup_complete {
        AttemptState::Running
    } else if completion.success && phase != "stopping" {
        AttemptState::Succeeded
    } else {
        AttemptState::Failed
    };
    let changed = conn.execute(
        "UPDATE attempts SET state = ?2, exit_code = ?3, result = COALESCE(?4, result), updated_ts = ?5
         WHERE attempt_id = ?1 AND state = 'RUNNING'",
        rusqlite::params![attempt_id, state.as_str(), completion.exit_code, completion.result, now_iso()],
    )?;
    if changed == 0 {
        return Ok(false);
    }
    conn.execute(
        "UPDATE reservations SET phase = ?3 WHERE attempt_id = ?1 AND generation = ?2",
        rusqlite::params![
            attempt_id,
            generation,
            if completion.cleanup_complete {
                "released"
            } else {
                "stopping"
            },
        ],
    )?;
    Ok(completion.cleanup_complete)
}

fn reconcile_legacy(
    conn: &Connection,
    is_alive: &dyn Fn(Option<&str>, Option<i64>) -> bool,
) -> Result<Vec<String>> {
    let mut cleared = Vec::new();
    for reservation in held_reservations(conn)?
        .into_iter()
        .filter(|r| r.phase == ReservationPhase::Legacy)
    {
        let attempt = conn.query_row(
            &format!("{SELECT_ATTEMPT} WHERE attempt_id = ?1"),
            [&reservation.attempt_id],
            row_to_attempt,
        )?;
        if !is_alive(attempt.tmux_session.as_deref(), attempt.pid)
            && release(
                conn,
                &attempt.attempt_id,
                &reservation.generation,
                &Completion {
                    success: false,
                    exit_code: None,
                    result: Some("reconcile: legacy session dead"),
                    cleanup_complete: true,
                },
            )?
        {
            cleared.push(attempt.attempt_id);
        }
    }
    Ok(cleared)
}

const SELECT_RESERVATION: &str =
    "SELECT attempt_id, generation, memory_estimate_mb, phase, owner_pid, process_group_id,
     (SELECT tmux_session FROM attempts WHERE attempts.attempt_id = reservations.attempt_id)
     FROM reservations";

fn row_to_reservation(row: &rusqlite::Row<'_>) -> rusqlite::Result<Reservation> {
    let memory: Option<String> = row.get(2)?;
    let phase: String = row.get(3)?;
    Ok(Reservation {
        attempt_id: row.get(0)?,
        generation: row.get(1)?,
        memory_estimate_mb: memory
            .map(|m| {
                m.parse::<u64>().map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        2,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })
            })
            .transpose()?,
        phase: ReservationPhase::parse(&phase)?,
        owner_pid: row.get(4)?,
        process_group_id: row.get(5)?,
        tmux_session: row.get(6)?,
    })
}

const SELECT_ATTEMPT: &str =
    "SELECT attempt_id, request_id, task, node, state, tmux_session, pid, \
     result, exit_code, created_ts, updated_ts FROM attempts";

fn row_to_attempt(r: &rusqlite::Row<'_>) -> rusqlite::Result<Attempt> {
    let state_str: String = r.get(4)?;
    Ok(Attempt {
        attempt_id: r.get(0)?,
        request_id: r.get(1)?,
        task: r.get(2)?,
        node: r.get(3)?,
        state: AttemptState::parse(&state_str).unwrap_or(AttemptState::Failed),
        tmux_session: r.get(5)?,
        pid: r.get(6)?,
        result: r.get(7)?,
        exit_code: r.get(8)?,
        created_ts: r.get(9)?,
        updated_ts: r.get(10)?,
    })
}

/// Current timestamp as ISO-8601. Honors `$BN_NOW` (epoch seconds) for deterministic tests, like
/// the rest of workspan's time helpers ([`crate::util::now_stamp`]).
fn now_iso() -> String {
    if let Ok(s) = std::env::var("BN_NOW") {
        if let Ok(n) = s.trim().parse::<i64>() {
            if let Some(dt) = chrono::DateTime::from_timestamp(n, 0) {
                return dt.to_rfc3339();
            }
        }
    }
    chrono::Utc::now().to_rfc3339()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    fn request(id: &str, memory_estimate_mb: u64) -> AdmissionRequest {
        AdmissionRequest {
            attempt_id: id.into(),
            request_id: format!("request-{id}"),
            task: "test".into(),
            node: "worker".into(),
            memory_estimate_mb,
            tmux_session: format!("agent-{id}"),
        }
    }

    #[test]
    fn pending_attempts_hold_slots_before_their_sessions_exist() {
        let mut reg = Registry::open_in_memory().unwrap();
        let first = request("first", 1000);
        assert_eq!(
            reg.admit(&first, &|| Some(8000), &|_, _| false).unwrap(),
            AdmissionOutcome::Accepted
        );
        assert!(matches!(
            reg.admit(&request("second", 1000), &|| Some(8000), &|_, _| false)
                .unwrap(),
            AdmissionOutcome::RejectedCapacity { .. }
        ));
        assert_eq!(
            reg.admit_with_slots(&first, 2, &|| Some(8000), &|_, _| false)
                .unwrap(),
            AdmissionOutcome::AlreadyExists
        );
        assert_eq!(
            reg.admit_with_slots(&request("second", 1000), 2, &|| Some(8000), &|_, _| false)
                .unwrap(),
            AdmissionOutcome::Accepted
        );
        assert!(matches!(
            reg.admit_with_slots(&request("third", 1000), 2, &|| Some(8000), &|_, _| false)
                .unwrap(),
            AdmissionOutcome::RejectedCapacity { .. }
        ));
        assert_eq!(reg.list().unwrap().len(), 2);
    }

    #[test]
    fn admission_charges_held_memory_and_rejects_unknown_multislot_budgets() {
        let mut reg = Registry::open_in_memory().unwrap();
        assert_eq!(
            reg.admit_with_slots(&request("first", 2000), 2, &|| Some(4096), &|_, _| false)
                .unwrap(),
            AdmissionOutcome::Accepted
        );
        assert!(matches!(
            reg.admit_with_slots(&request("second", 2000), 2, &|| Some(4096), &|_, _| false)
                .unwrap(),
            AdmissionOutcome::RejectedCapacity { .. }
        ));
        for (estimate, available, slots) in [
            (1000, None, 2),
            (0, Some(8000), 2),
            (u64::MAX, Some(u64::MAX), 1),
            (1000, Some(8000), 0),
        ] {
            let mut isolated = Registry::open_in_memory().unwrap();
            assert!(matches!(
                isolated
                    .admit_with_slots(
                        &request("invalid", estimate),
                        slots,
                        &|| available,
                        &|_, _| false
                    )
                    .unwrap(),
                AdmissionOutcome::RejectedCapacity { .. }
            ));
        }
        let mut legacy_policy = Registry::open_in_memory().unwrap();
        assert_eq!(
            legacy_policy
                .admit(&request("unknown", 0), &|| None, &|_, _| false)
                .unwrap(),
            AdmissionOutcome::Accepted
        );
    }

    #[test]
    fn independent_connections_cannot_overbook_the_slot_limit() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("registry.db");
        Registry::open(&path).unwrap();
        let barrier = Arc::new(Barrier::new(3));
        #[allow(
            clippy::needless_collect,
            reason = "all barrier participants must spawn before joining the first thread"
        )]
        let threads: Vec<_> = (0..3)
            .map(|index| {
                let path = path.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    let mut reg = Registry::open(&path).unwrap();
                    barrier.wait();
                    reg.admit_with_slots(
                        &request(&index.to_string(), 1000),
                        2,
                        &|| Some(16000),
                        &|_, _| false,
                    )
                    .unwrap()
                })
            })
            .collect();
        let outcomes: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(
            outcomes
                .iter()
                .filter(|o| **o == AdmissionOutcome::Accepted)
                .count(),
            2
        );
        assert_eq!(Registry::open(&path).unwrap().list().unwrap().len(), 2);
    }

    #[test]
    fn recovery_fences_pending_launches_and_stop_waits_for_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("registry.db");
        let mut reg = Registry::open(&path).unwrap();
        reg.admit(&request("pending", 1000), &|| Some(8000), &|_, _| false)
            .unwrap();
        let pending = reg.reservation("pending").unwrap().unwrap();
        assert!(reg
            .reconcile_reservations(&|_| Liveness::Unknown)
            .unwrap()
            .is_empty());
        drop(reg);
        let mut reg = Registry::open(&path).unwrap();
        assert_eq!(
            reg.reconcile_reservations(&|_| Liveness::Stopped).unwrap(),
            ["pending"]
        );
        assert!(!reg.claim_launch("pending", &pending.generation).unwrap());

        reg.admit(&request("active", 1000), &|| Some(8000), &|_, _| false)
            .unwrap();
        let active = reg.reservation("active").unwrap().unwrap();
        assert!(reg.claim_launch("active", &active.generation).unwrap());
        assert!(reg.request_stop("active", &active.generation).unwrap());
        assert!(!reg
            .complete(
                "active",
                &active.generation,
                &Completion {
                    success: false,
                    exit_code: Some(1),
                    result: Some("partial evidence"),
                    cleanup_complete: false,
                }
            )
            .unwrap());
        assert!(matches!(
            reg.admit(&request("blocked", 1000), &|| Some(8000), &|_, _| false)
                .unwrap(),
            AdmissionOutcome::RejectedCapacity { .. }
        ));
        assert!(!reg
            .complete(
                "active",
                "stale",
                &Completion {
                    success: true,
                    exit_code: Some(0),
                    result: None,
                    cleanup_complete: true,
                }
            )
            .unwrap());
        let completion = Completion {
            success: false,
            exit_code: Some(1),
            result: Some("cleanup confirmed"),
            cleanup_complete: true,
        };
        assert!(reg
            .complete("active", &active.generation, &completion)
            .unwrap());
        assert!(!reg
            .complete("active", &active.generation, &completion)
            .unwrap());
        assert_eq!(
            reg.get("active").unwrap().unwrap().result.as_deref(),
            Some("cleanup confirmed")
        );
        assert_eq!(
            reg.admit(&request("replacement", 1000), &|| Some(8000), &|_, _| false)
                .unwrap(),
            AdmissionOutcome::Accepted
        );
    }

    #[test]
    fn v1_migration_holds_unknown_legacy_memory_and_preserves_results() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("registry.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO schema_meta VALUES ('version', '1');
             CREATE TABLE attempts (
                 attempt_id TEXT PRIMARY KEY, request_id TEXT NOT NULL, task TEXT NOT NULL,
                 node TEXT NOT NULL, state TEXT NOT NULL, tmux_session TEXT, pid INTEGER,
                 result TEXT, exit_code INTEGER, created_ts TEXT NOT NULL, updated_ts TEXT NOT NULL
             );
             INSERT INTO attempts VALUES ('old', 'req-old', 'task', 'worker', 'RUNNING',
                 'old-session', NULL, NULL, NULL, 'created', 'updated');
             INSERT INTO attempts VALUES ('done', 'req-done', 'task', 'worker', 'SUCCEEDED',
                 NULL, NULL, 'saved result', 0, 'created', 'updated');",
        )
        .unwrap();
        drop(conn);
        let mut reg = Registry::open(&path).unwrap();
        assert_eq!(reg.schema_version().unwrap(), SCHEMA_VERSION);
        assert_eq!(
            reg.get("done").unwrap().unwrap().result.as_deref(),
            Some("saved result")
        );
        assert!(matches!(
            reg.admit_with_slots(&request("new", 1000), 2, &|| Some(16000), &|_, _| true)
                .unwrap(),
            AdmissionOutcome::RejectedCapacity { .. }
        ));
        drop(reg);
        let mut reg = Registry::open(&path).unwrap();
        assert_eq!(
            reg.reconcile_reservations(&|_| Liveness::Stopped).unwrap(),
            ["old"]
        );
        assert_eq!(
            reg.admit_with_slots(&request("new", 1000), 2, &|| Some(16000), &|_, _| false)
                .unwrap(),
            AdmissionOutcome::Accepted
        );
    }

    #[test]
    fn cancellation_after_final_claim_keeps_capacity_until_the_owner_acknowledges_exit() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("registry.db");
        let mut reg = Registry::open(&path).unwrap();
        reg.admit(&request("claimed", 1000), &|| Some(8000), &|_, _| false)
            .unwrap();
        let reservation = reg.reservation("claimed").unwrap().unwrap();
        let generation = reservation.generation.clone();
        let barrier = Arc::new(Barrier::new(2));
        let child_barrier = barrier.clone();
        let thread = std::thread::spawn(move || {
            let mut reg = Registry::open(&path).unwrap();
            assert!(reg.claim_launch("claimed", &generation).unwrap());
            child_barrier.wait();
            child_barrier.wait();
            assert!(reg
                .complete(
                    "claimed",
                    &generation,
                    &Completion {
                        success: true,
                        exit_code: Some(0),
                        result: Some("owner exit confirmed"),
                        cleanup_complete: true,
                    }
                )
                .unwrap());
        });
        barrier.wait();
        assert!(reg
            .request_stop("claimed", &reservation.generation)
            .unwrap());
        assert!(matches!(
            reg.finish("claimed", true, Some(0), None),
            Err(RegistryError::ReservationRequired(_))
        ));
        assert!(matches!(
            reg.admit(&request("replacement", 1000), &|| Some(8000), &|_, _| false)
                .unwrap(),
            AdmissionOutcome::RejectedCapacity { .. }
        ));
        barrier.wait();
        thread.join().unwrap();
        assert_eq!(
            reg.get("claimed").unwrap().unwrap().state,
            AttemptState::Failed
        );
        assert_eq!(
            reg.admit(&request("replacement", 1000), &|| Some(8000), &|_, _| false)
                .unwrap(),
            AdmissionOutcome::Accepted
        );
    }
}
