//! Process-level output for CLI commands: JSON envelopes and failing exits.
use bn_core::render::Envelope;

/// Print the success envelope for `tag`/`data` and return `true`, so list/report emitters can
/// guard their JSON short-circuit as `if as_json && json_ok(tag, data) { return; }`.
pub fn json_ok(tag: &str, data: serde_json::Value) -> bool {
    println!("{}", Envelope::success(tag, data).to_json());
    true
}

/// Print an error to stderr and exit 1. Returns `!` so it composes in match arms.
pub fn fail(msg: &str) -> ! {
    eprintln!("{msg}");
    std::process::exit(1);
}

/// Like [`fail`], but honors `--json`: on `json` it emits the stable `{ok:false,error}` envelope to
/// **stdout** (so a `--json` consumer never gets empty output — #452) before exiting 1; otherwise
/// it prints `msg` to stderr. `command` is the envelope's command tag, `code` a stable error code.
pub fn fail_json(json: bool, command: &str, code: &str, msg: &str) -> ! {
    if json {
        println!(
            "{}",
            Envelope::failure(command, code, msg).to_json()
        );
    } else {
        eprintln!("{msg}");
    }
    std::process::exit(1);
}
