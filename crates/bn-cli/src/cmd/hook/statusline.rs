//! `workspan hook statusline`: Claude Code's statusLine — model and git worktree identity. Port of
//! claude-statusline.sh. Inside tmux it also copies the model and context use onto the calling
//! pane (`@bn_model`, `@bn_ctx`), which the pane border draws beside the agent state; a field the
//! payload lacks is left empty, so the border just omits it.

use serde_json::Value;
use std::path::Path;
use std::process::{Command, Stdio};

/// (model, context-use percent as a whole number), each empty when the payload lacks it.
fn fields(p: &Value) -> (String, String) {
    let model = p
        .pointer("/model/display_name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let ctx = match p.pointer("/context_window/used_percentage") {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    };
    let ctx = ctx.split('.').next().unwrap_or_default().to_string();
    (model, ctx)
}

/// `[model] repo:branch`, the repo being the worktree's directory name.
fn line(model: &str, dir: &Path) -> String {
    let git = |args: &[&str]| {
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let top = git(&["rev-parse", "--show-toplevel"]).map(std::path::PathBuf::from);
    let name = top
        .as_deref()
        .unwrap_or(dir)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let branch = git(&["branch", "--show-current"]);
    let model = if model.is_empty() { String::new() } else { format!("[{model}] ") };
    let branch = branch.map(|b| format!(":{b}")).unwrap_or_default();
    format!("{model}{name}{branch}")
}

pub(super) fn run(p: &Value) {
    let (model, ctx) = fields(p);
    if let Some(pane) = std::env::var_os("TMUX_PANE").filter(|v| !v.is_empty()) {
        let pane = pane.to_string_lossy().into_owned();
        let _ = Command::new("tmux")
            .args(["set", "-p", "-t", &pane, "@bn_model", &model, ";"])
            .args(["set", "-p", "-t", &pane, "@bn_ctx", &ctx])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let dir = std::env::current_dir().unwrap_or_else(|_| ".".into());
    print!("{}", line(&model, &dir));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn model_and_context_come_from_the_payload() {
        let p = json!({"model": {"display_name": "Opus"}, "context_window": {"used_percentage": 41.7}});
        assert_eq!(fields(&p), ("Opus".into(), "41".into()));
        assert_eq!(fields(&json!({})), (String::new(), String::new()));
    }

    #[test]
    fn the_line_names_the_worktree_and_branch() {
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("demo");
        std::fs::create_dir(&repo).unwrap();
        let ok = Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .arg(&repo)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        assert_eq!(line("Model", &repo), "[Model] demo:main");
        assert_eq!(line("", t.path()), t.path().file_name().unwrap().to_string_lossy());
    }
}
