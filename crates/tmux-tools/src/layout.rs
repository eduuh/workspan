//! Private, per-socket layouts. Never save a process command line or replay shell input.
mod legacy;
mod restore;

use crate::pane;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::NamedTempFile;
use tmux_kit::tmux_try;

pub use restore::{replay, restore};

const RECOVERY: &str = "@workspan_restore_state";

pub fn recovery_ready() -> Result<bool> {
    Ok(matches!(pane::option(RECOVERY)?.as_str(), "" | "ready"))
}

fn recovery_state(state: &str) -> Result<()> {
    tmux_try(&["set-option", "-g", RECOVERY, state])?;
    Ok(())
}

#[derive(Default, Serialize, Deserialize)]
struct Layout {
    sessions: BTreeMap<String, Session>,
    current: String,
    previous: String,
}

#[derive(Default, Serialize, Deserialize)]
struct Session {
    group: Option<String>,
    windows: BTreeMap<u32, Window>,
    active: Option<u32>,
    alternate: Option<u32>,
}

#[derive(Default, Serialize, Deserialize)]
struct Window {
    name: String,
    layout: String,
    zoomed: bool,
    automatic_rename: bool,
    panes: BTreeMap<u32, Pane>,
}

#[derive(Default, Serialize, Deserialize)]
struct Pane {
    cwd: PathBuf,
    title: String,
    active: bool,
    editor: Option<Editor>,
    history: String,
}

#[derive(Serialize, Deserialize)]
enum Editor {
    Vim,
    Nvim,
}

fn editor(command: &str) -> Option<Editor> {
    match command {
        "vim" => Some(Editor::Vim),
        "nvim" => Some(Editor::Nvim),
        _ => None,
    }
}

fn history_mode() -> Result<Option<bool>> {
    Ok(
        if pane::option("@resurrect-capture-pane-contents")? == "on" {
            Some(pane::option("@resurrect-pane-contents-area")? != "visible")
        } else {
            None
        },
    )
}

struct Store {
    path: PathBuf,
    default_socket: bool,
    _lock: File,
}

fn root() -> Result<PathBuf> {
    // Workspan's notes and general state can be synced. Pane history must stay local.
    let dir = pane::home()?.join(".local/state/bn/tmux-layouts");
    pane::private_dir(&dir)?;
    Ok(dir)
}

fn locked_store() -> Result<Store> {
    let socket = tmux_try(&["display-message", "-p", "#{socket_path}"])?;
    let socket = socket.trim_end_matches('\n');
    ensure!(!socket.is_empty(), "no tmux socket");
    let key: String = socket.bytes().map(|b| format!("{b:02x}")).collect();
    let path = root()?.join(format!("{key}.json"));
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    Ok(Store {
        path,
        default_socket: socket.ends_with("/default"),
        _lock: lock,
    })
}

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn server_started() -> Result<u64> {
    Ok(tmux_try(&["display-message", "-p", "#{start_time}"])?
        .trim()
        .parse()?)
}

fn due() -> Result<bool> {
    let status = tmux_try(&[
        "display-message",
        "-p",
        "#{@continuum-save-interval}:#{@continuum-save-last-timestamp}:#{start_time}",
    ])?;
    let mut fields = status.trim().split(':');
    let interval = fields
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(15);
    let last = fields
        .next()
        .and_then(|s| s.parse().ok())
        .or_else(|| fields.next()?.parse().ok())
        .context("missing tmux start time")?;
    Ok(interval > 0 && now()?.saturating_sub(last) >= interval.saturating_mul(60))
}

pub fn save(periodic: bool, quiet: bool, keep: impl Fn(&str) -> bool) -> Result<()> {
    // Moving a restored window can itself fire window-unlinked. Never queue that
    // partial snapshot behind the restore lock, or save over a failed recovery.
    let automated = periodic || quiet;
    if (periodic && !due()?) || (automated && !recovery_ready()?) {
        return Ok(());
    }
    let store = locked_store()?;
    if (periodic && !due()?) || (automated && !recovery_ready()?) {
        return Ok(());
    }
    ensure!(
        automated || !matches!(pane::option(RECOVERY)?.as_str(), "pending" | "restoring"),
        "tmux recovery has not finished"
    );
    let snapshot = capture(keep)?;
    let mut staged = NamedTempFile::new_in(root()?)?;
    let mut writer = BufWriter::new(&mut staged);
    serde_json::to_writer(&mut writer, &snapshot)?;
    writer.flush()?;
    drop(writer);
    staged.as_file().sync_all()?;
    staged.persist(store.path)?;
    tmux_try(&[
        "set-option",
        "-g",
        "@continuum-save-last-timestamp",
        &now()?.to_string(),
    ])?;
    if !automated {
        recovery_state("ready")?;
        tmux_try(&["display-message", "Saved tmux layout"])?;
    }
    Ok(())
}

fn capture(keep: impl Fn(&str) -> bool) -> Result<Layout> {
    let history = history_mode()?;
    let mut groups = HashMap::new();
    let mut layout = Layout::default();
    let rows = tmux_try(&[
        "list-panes",
        "-a",
        "-F",
        concat!(
            "#{session_name}\t#{session_group}\t#{window_index}\t#{window_name}\t",
            "#{window_flags}\t#{window_layout}\t#{automatic-rename}\t#{pane_index}\t",
            "#{pane_id}\t#{pane_active}\t#{pane_floating_flag}\t#{pane_current_path}\t",
            "#{pane_current_command}\t#{pane_title}"
        ),
    ])?;
    for row in rows.lines() {
        let fields = row.splitn(14, '\t').collect::<Vec<_>>();
        let &[name, group, index, window, flags, geometry, rename, number, id, active, floating, cwd, command, title] =
            fields.as_slice()
        else {
            anyhow::bail!("incomplete tmux pane record");
        };
        if !keep(name) || floating == "1" {
            continue;
        }
        let session = layout.sessions.entry(name.to_owned()).or_default();
        let index = index.parse()?;
        if flags.contains('*') {
            session.active = Some(index);
        } else if flags.contains('-') {
            session.alternate = Some(index);
        }
        if !group.is_empty() {
            let original = *groups.entry(group).or_insert(name);
            if name != original {
                session.group = Some(original.into());
                continue;
            }
        }
        let window = session.windows.entry(index).or_insert_with(|| Window {
            name: window.into(),
            layout: geometry.into(),
            zoomed: flags.contains('Z'),
            automatic_rename: rename == "1",
            ..Window::default()
        });
        window.panes.insert(
            number.parse()?,
            Pane {
                cwd: cwd.into(),
                title: title.into(),
                active: active == "1",
                editor: editor(command),
                history: history
                    .map(|full| pane::capture(id, full))
                    .transpose()?
                    .unwrap_or_default(),
            },
        );
    }
    let state = tmux_try(&[
        "display-message",
        "-p",
        "#{client_session}\t#{client_last_session}",
    ])?;
    if let Some((current, previous)) = state.trim_end_matches('\n').split_once('\t') {
        if layout.sessions.contains_key(current) {
            layout.current = current.into();
        }
        if layout.sessions.contains_key(previous) {
            layout.previous = previous.into();
        }
    }
    Ok(layout)
}

impl Store {
    fn read(&self, startup: bool) -> Result<Option<Layout>> {
        if self.path.try_exists()? {
            let file = File::open(&self.path)?;
            let mut layout: Layout =
                serde_json::from_reader(BufReader::new(file)).context("invalid tmux layout")?;
            if history_mode()?.is_none() {
                for pane in layout
                    .sessions
                    .values_mut()
                    .flat_map(|s| s.windows.values_mut())
                    .flat_map(|w| w.panes.values_mut())
                {
                    pane.history.clear();
                }
            }
            return Ok(Some(layout));
        }
        if startup && !self.default_socket {
            return Ok(None);
        }
        legacy::read()
    }
}
