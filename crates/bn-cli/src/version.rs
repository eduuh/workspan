use bn_core::render::Envelope;

// The shared build script uses the release workflow's version or the local workspace version.
pub(crate) const VERSION: &str = concat!(
    env!("BN_VERSION"),
    " (git ",
    env!("BN_GIT_SHA"),
    ", built ",
    env!("BN_BUILD_DATE"),
    ", ",
    env!("BN_BUILD_TARGET"),
    ")"
);

pub(crate) fn line() -> String {
    format!("{} {VERSION}", crate::identity::name())
}

pub(crate) fn render(json: bool) -> String {
    if json {
        Envelope::success("version", serde_json::json!({ "version": line() })).to_json()
    } else {
        line()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_render_is_the_version_line() {
        assert_eq!(render(false), line());
    }

    #[test]
    fn json_render_uses_the_standard_envelope() {
        let rendered = render(true);
        let parsed: serde_json::Value = serde_json::from_str(&rendered).expect("valid json");
        assert_eq!(
            parsed,
            serde_json::json!({
                "v": bn_core::render::ENVELOPE_VERSION,
                "ok": true,
                "command": "version",
                "data": { "version": line() },
                "error": serde_json::Value::Null,
            })
        );
    }
}
