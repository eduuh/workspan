//! Verification arguments: common gate flags plus verify-only preflight.
//! Split out of [`super`].
use clap::Args;

#[derive(Args, Debug)]
pub(crate) struct VerifyCommandArgs {
    #[command(flatten)]
    pub(crate) gate: VerifyArgs,
    /// Preview the resolved gate without running checks or recording progress or proof.
    #[arg(long, conflicts_with = "for_")]
    pub(crate) dry_run: bool,
}

#[derive(Args, Debug)]
pub(crate) struct VerifyArgs {
    /// Job to run instead of the aggregate default gate.
    #[arg(long)]
    pub(crate) job: Option<String>,
    /// The done-when criteria (`w<N>`, comma-separated) this run is evidence for. The run is kept
    /// as proof either way; this links it (`workspan proof link` can do it later).
    #[arg(long = "for", value_delimiter = ',')]
    pub(crate) for_: Vec<String>,
    /// Limit total verification execution seconds (admission and pre-land setup excluded).
    #[arg(long, value_parser = parse_timeout)]
    pub(crate) timeout: Option<std::time::Duration>,
}

fn parse_timeout(value: &str) -> Result<std::time::Duration, String> {
    let seconds: f64 = value
        .parse()
        .map_err(|_| "timeout must be positive finite seconds".to_string())?;
    if seconds <= 0.0 {
        return Err("timeout must be positive finite seconds".into());
    }
    let duration = std::time::Duration::try_from_secs_f64(seconds)
        .map_err(|_| "timeout must be positive finite representable seconds".to_string())?;
    if duration.is_zero() || std::time::Instant::now().checked_add(duration).is_none() {
        return Err("timeout must be positive finite representable seconds".into());
    }
    Ok(duration)
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    #[test]
    fn preview_is_verify_only_and_cannot_claim_proof() {
        assert!(crate::Cli::try_parse_from(["bn", "verify", "--dry-run"]).is_ok());
        assert!(crate::Cli::try_parse_from(["bn", "verify", "--dry-run", "--job", "test"]).is_ok());
        assert!(crate::Cli::try_parse_from(["bn", "verify", "--dry-run", "--for", "w1"]).is_err());
        assert!(crate::Cli::try_parse_from(["bn", "gate", "--dry-run"]).is_err());
        assert!(crate::Cli::try_parse_from(["bn", "gate", "--for", "w1"]).is_ok());
    }

    #[test]
    fn execution_deadline_is_opt_in_and_positive_finite() {
        for command in ["verify", "gate"] {
            assert!(crate::Cli::try_parse_from(["bn", command]).is_ok());
            assert!(crate::Cli::try_parse_from(["bn", command, "--timeout", "0.25"]).is_ok());
            for value in ["0", "-1", "nan", "inf", "1e300", "bad"] {
                assert!(
                    crate::Cli::try_parse_from(["bn", command, "--timeout", value]).is_err(),
                    "{command}: {value}"
                );
            }
        }
    }
}
