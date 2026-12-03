//! Harness folder-trust settings shared by agent launchers and `workspan trust-folder`.
use crate::*;

pub(crate) use bn_core::trust::apply_folder_trust;

pub(crate) fn emit_trust_folder(path: Option<String>, harness: &str, as_json: bool) {
    let path = path
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    // Only persist absolute paths: a nonexistent relative path could be a misplaced harness name.
    if !path.is_absolute() {
        let msg = format!(
            "workspan trust-folder: '{}' is not an absolute folder path — pass a real directory (folder trust only accepts absolute paths; the harness goes in --harness)",
            path.display()
        );
        if as_json {
            println!(
                "{}",
                Envelope::failure("trust_folder", "not_absolute", msg).to_json()
            );
            return;
        }
        fail(&msg);
    }
    let path = path.to_string_lossy().to_string();
    let trusted = apply_folder_trust(&path, harness);

    if as_json {
        let env = Envelope::success(
            "trust_folder",
            serde_json::json!({ "path": path, "harnesses": trusted }),
        );
        println!("{}", env.to_json());
    } else {
        println!("trusted {path} for: {}", trusted.join(", "));
    }
}
