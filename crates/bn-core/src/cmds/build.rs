//! Declarative `workspan build` jobs. A user's `{"argv":["tool","arg"]}` executes
//! directly; generated jobs describe the extra setup and release gates as data.
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::resolver::{self, Config, JobScope, Resolved};

mod detect;
mod execute;

pub use detect::{detect, Project};

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Recipe {
    Argv(Vec<String>),
    Steps(Vec<Step>),
    Publish(Vec<Publisher>),
    Image { repo: String },
    Ship { repo: String, artifact: PathBuf },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    argv: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unless_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fallback: Option<Vec<String>>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Publisher {
    Cargo { locked: bool },
    Npm,
    Dotnet { project: String },
    Python,
}

pub enum Target {
    Script(PathBuf),
    Declarative { recipe: Recipe, cwd: PathBuf },
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn argv(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

pub fn resolve(cfg: &Config, ctx: &Resolved, name: &str, cwd: &Path) -> io::Result<Option<Target>> {
    if Path::new(name).file_name().and_then(|s| s.to_str()) != Some(name) {
        return Err(invalid("expected a job name, not a path"));
    }
    resolver::job_script(cfg, Some(ctx), name)
        .map(|(scope, path)| target(cfg, Some(ctx), scope, &path, cwd))
        .transpose()
}

impl Recipe {
    /// The parsed document is the snapshot for the entire run, including fallback steps.
    pub fn read(path: &Path) -> io::Result<Self> {
        if !path.symlink_metadata()?.is_file() {
            return Err(invalid(format!(
                "not a regular build job: {}",
                path.display()
            )));
        }
        serde_json::from_slice(&fs::read(path)?)
            .map_err(|e| invalid(format!("invalid job {}: {e}", path.display())))
    }
}

pub fn target(
    cfg: &Config,
    ctx: Option<&Resolved>,
    scope: JobScope,
    path: &Path,
    cwd: &Path,
) -> io::Result<Target> {
    if path.extension().is_some_and(|ext| ext == "sh") {
        return Ok(Target::Script(path.to_owned()));
    }
    let recipe = Recipe::read(path)?;
    let cwd = if scope != JobScope::Project {
        cwd.to_owned()
    } else if crate::fleet_gc::pool_slot(&cfg.worktree_dir, cwd)
        .is_some_and(|(repo, _)| ctx.is_some_and(|ctx| ctx.repo.eq_ignore_ascii_case(&repo)))
    {
        // Pool warm resolves main's job but must build the detached slot, never main itself.
        resolver::repo_root(cwd).unwrap_or_else(|| cwd.to_owned())
    } else {
        path.ancestors()
            .nth(3)
            .ok_or_else(|| invalid("missing project root"))?
            .to_owned()
    };
    Ok(Target::Declarative { recipe, cwd })
}
