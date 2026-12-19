//! Passive inspection: never resolve a worktree, open a lock, or dispatch a command.
use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{json, Value};

use super::records::{hex_key, identifier};
use super::{records_root, Record, State};

pub fn display_text(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

pub struct TimelineRead {
    uid: String,
    sources: Vec<(String, PathBuf)>,
    json: bool,
}

impl TimelineRead {
    pub fn parse(args: &[String]) -> Option<Self> {
        let [mode, uid, rest @ ..] = args else {
            return None;
        };
        if cfg!(windows) || mode != "--timeline" {
            return None;
        }
        let mut rest = rest.iter();
        let mut json = false;
        let mut sources = Vec::new();
        while let Some(arg) = rest.next() {
            match arg.as_str() {
                "--json" if !json => json = true,
                "--source" => sources.push(rest.next()?.clone()),
                _ => return None,
            }
        }
        Self::new(uid, &sources, json)
    }

    pub fn new(uid: &str, extra: &[String], json: bool) -> Option<Self> {
        let valid = |s: &str| identifier(s) && !s.trim().is_empty() && !s.starts_with('-');
        if !valid(uid) {
            return None;
        }
        let mut sources = Vec::new();
        for source in extra {
            let (node, root) = source.split_once('=')?;
            if !valid(node)
                || node == "local"
                || root.is_empty()
                || root.chars().any(char::is_control)
                || sources.iter().any(|(name, _)| name == node)
            {
                return None;
            }
            let path = match Path::new(root).strip_prefix("~") {
                Ok(relative) => dirs::home_dir()?.join(relative),
                Err(_) => PathBuf::from(root),
            };
            sources.push((node.to_owned(), std::path::absolute(path).ok()?));
        }
        Some(Self {
            uid: uid.to_owned(),
            sources,
            json,
        })
    }

    pub fn emit(&self, json: bool, mut out: impl Write, mut err: impl Write) -> io::Result<i32> {
        let local = records_root()?;
        let mut result = Timeline {
            task_uid: &self.uid,
            coverage: "listed_sources_only",
            ordering: "recorded_wall_clock",
            sources: Vec::new(),
            incomplete: false,
            warnings: Vec::new(),
            runs: Vec::new(),
        };
        let mut seen = HashMap::new();
        result.scan("local", &local, &mut seen);
        for (name, root) in &self.sources {
            result.scan(name, root, &mut seen);
        }
        result.runs.sort_by(|a, b| {
            a.record
                .started_at
                .total_cmp(&b.record.started_at)
                .then_with(|| a.node().cmp(b.node()))
                .then_with(|| a.record.id.cmp(&b.record.id))
        });
        result.incomplete = !result.warnings.is_empty();
        if json || self.json {
            serde_json::to_writer(&mut out, &result)?;
            writeln!(out)?;
        } else {
            for row in &result.runs {
                let record = &row.record;
                writeln!(
                    out,
                    "{}:{}  {}  {:.1}s  log: {}",
                    row.node(),
                    record.id,
                    record.state.label(),
                    record.duration,
                    display_text(&record.log.to_string_lossy())
                )?;
            }
            writeln!(out, "Coverage: retained records in listed sources only; clocks may differ; running liveness is unknown.")?;
            for source in &result.sources {
                writeln!(out, "source {}: {}", source.name, source.status)?;
            }
        }
        for warning in &result.warnings {
            writeln!(err, "runs: {}", display_text(warning))?;
        }
        Ok(i32::from(result.incomplete))
    }
}

#[derive(Serialize)]
struct Source<'a> {
    name: &'a str,
    root: &'a Path,
    status: &'static str,
}

#[derive(Serialize)]
struct Timeline<'a> {
    task_uid: &'a str,
    coverage: &'static str,
    ordering: &'static str,
    sources: Vec<Source<'a>>,
    incomplete: bool,
    warnings: Vec<String>,
    runs: Vec<Row<'a>>,
}

struct Row<'a> {
    record: Record,
    source: &'a str,
    availability: &'static str,
    conflict: bool,
}

impl Row<'_> {
    fn node(&self) -> &str {
        self.record
            .correlation
            .node_id
            .as_deref()
            .unwrap_or(self.source)
    }
}

impl Serialize for Row<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let rec = &self.record;
        // Project only the audited fields. In particular never expose argv, labels or cwd.
        let mut row = json!({
            "command_run_id": rec.id, "source": self.source,
            "workspace": rec.workspace, "state": rec.state,
            "started_at": rec.started_at, "finished_at": rec.finished_at,
            "duration": rec.duration, "exit_code": rec.exit_code,
            "liveness": if rec.state == State::Running { "unknown" } else { "not_applicable" },
            "log": { "node_id": rec.correlation.node_id, "path": rec.log, "availability": self.availability },
        });
        if let (Value::Object(fields), Value::Object(correlation)) =
            (&mut row, json!(rec.correlation))
        {
            fields.extend(correlation);
        }
        if let Some(timeout) = rec.timeout_seconds {
            row["timeout_seconds"] = timeout.into();
        }
        if let Some(signal) = rec.signal {
            row["signal"] = signal.into();
        }
        if let Some(cleanup) = rec.cleanup_complete {
            row["cleanup_complete"] = cleanup.into();
        }
        if self.conflict {
            row["conflict"] = true.into();
        }
        row.serialize(serializer)
    }
}

type Seen = HashMap<(bool, String, String), usize>;

fn entries(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths = fs::read_dir(root)?
        .map(|item| item.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?;
    paths.sort();
    Ok(paths)
}

impl<'a> Timeline<'a> {
    fn scan(&mut self, name: &'a str, root: &'a Path, seen: &mut Seen) {
        let mut status = "available";
        match entries(root) {
            Err(e) if name == "local" && e.kind() == io::ErrorKind::NotFound => {
                status = "no_retained_data";
            }
            Err(e) => {
                status = "unavailable";
                self.warnings
                    .push(format!("source {name}: {}: {e}", root.display()));
            }
            Ok(dirs) => {
                for dir in dirs {
                    if dir.is_symlink() {
                        self.warnings
                            .push(format!("symlink in record source: {}", dir.display()));
                        continue;
                    }
                    if !dir.is_dir()
                        || !dir
                            .file_name()
                            .and_then(|s| s.to_str())
                            .is_some_and(|s| hex_key(s, 64))
                    {
                        continue;
                    }
                    let paths = match entries(&dir) {
                        Ok(paths) => paths,
                        Err(e) => {
                            self.warnings.push(format!("{}: {e}", dir.display()));
                            continue;
                        }
                    };
                    for path in paths {
                        if path.extension().is_some_and(|ext| ext == "json") {
                            match Record::read(&path) {
                                Ok(record) => self.add(name, record, &path, seen),
                                Err(e) => self.warnings.push(e.to_string()),
                            }
                        }
                    }
                }
            }
        }
        self.sources.push(Source { name, root, status });
    }

    fn add(&mut self, source: &'a str, record: Record, path: &Path, seen: &mut Seen) {
        let node = record.correlation.node_id.as_deref();
        if source != "local" && node.is_some_and(|node| node != source) {
            self.warnings
                .push(format!("record node/source mismatch: {}", path.display()));
            return;
        }
        if record.correlation.task_uid.as_deref() != Some(self.task_uid) {
            return;
        }
        let key = (
            node.is_some(),
            node.unwrap_or(source).to_owned(),
            record.id.clone(),
        );
        let conflict = if let Some(&index) = seen.get(&key) {
            let previous = &mut self.runs[index];
            if previous.record == record {
                return;
            }
            previous.conflict = true;
            self.warnings
                .push(format!("conflicting copies of command run: {}", record.id));
            true
        } else {
            seen.insert(key, self.runs.len());
            false
        };
        let availability = if source != "local" {
            "unknown"
        } else if record.log.is_file() {
            "available"
        } else {
            self.warnings.push(format!(
                "retained log missing for command run: {}",
                record.id
            ));
            "missing"
        };
        self.runs.push(Row {
            record,
            source,
            availability,
            conflict,
        });
    }
}
