//! Signing in to Forge's MCP server with OAuth, the way Forge's own "MCP connection" settings
//! describe: authorization code with PKCE (S256) against the server's advertised authorization
//! server, a loopback redirect to this machine, and refresh tokens.
//!
//! The client id and secret are the ones Forge's settings page shows. The secret is pasted once
//! and kept with the tokens in `<config_dir>/forge-oauth.json` (0600 on unix), never in the repo
//! or the synced config. Nothing here prints a token or the secret.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The client id Forge's settings page lists for MCP connections.
pub const DEFAULT_CLIENT_ID: &str = "forge-mcp-prod";

/// Refresh this long before the access token expires, so a call never races the expiry.
const EXPIRY_SLACK_SECS: i64 = 60;
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// What `forge-oauth.json` holds: the client and the current tokens.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stored {
    pub client_id: String,
    pub client_secret: String,
    #[serde(default)]
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    /// Unix seconds; 0 when the server gave no lifetime.
    #[serde(default)]
    pub expires_at: i64,
    /// The token endpoint the tokens came from, so a refresh needs no discovery.
    #[serde(default)]
    pub token_endpoint: String,
    /// The MCP resource the tokens are for.
    #[serde(default)]
    pub resource: String,
}

impl std::fmt::Debug for Stored {
    // Never print the secret or a token.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stored")
            .field("client_id", &self.client_id)
            .field("expires_at", &self.expires_at)
            .field("resource", &self.resource)
            .finish_non_exhaustive()
    }
}

/// `<config_dir>/forge-oauth.json`.
pub fn path() -> PathBuf {
    crate::resolver::config_dir().join("forge-oauth.json")
}

pub fn load(path: &Path) -> Option<Stored> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Write `stored` to `path`, 0600 on unix from the first byte.
pub fn save(path: &Path, stored: &Stored) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(stored)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = crate::fs::atomic_temp_path(path);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let result = (|| {
        let mut f = opts.open(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn lock_credentials(path: &Path) -> io::Result<std::fs::File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(crate::fs::lock_path(path))?;
    file.lock()?;
    Ok(file)
}

/// A usable access token from `path`, refreshing (and saving) it first when it is about to
/// expire. `Ok(None)` when there is no sign-in; an error, with the server's reason, when the token
/// expired and could not be refreshed, so a new sign-in is needed.
pub fn access_token_at(path: &Path, now: i64) -> io::Result<Option<String>> {
    let Some(mut stored) = load(path) else {
        return Ok(None);
    };
    if stored.access_token.is_empty() {
        return Ok(None);
    }
    if !needs_refresh(&stored, now) {
        return Ok(Some(stored.access_token));
    }
    // Refresh tokens rotate: a waiting process must reread the previous holder's replacement.
    let _lock = lock_credentials(path)?;
    stored = load(path).ok_or_else(|| io::Error::other("could not reread the Forge sign-in"))?;
    if !needs_refresh(&stored, now) {
        return Ok(Some(stored.access_token));
    }
    let expired = |why: String| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "the Forge sign-in in {} expired and could not be refreshed ({why}); sign in again with `workspan forge login`",
                path.display()
            ),
        )
    };
    let refresh = stored
        .refresh_token
        .clone()
        .ok_or_else(|| expired("no refresh token".to_string()))?;
    let form = [
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh.as_str()),
        ("client_id", stored.client_id.as_str()),
        ("client_secret", stored.client_secret.as_str()),
        ("resource", stored.resource.as_str()),
    ];
    let reply = post_form(&stored.token_endpoint, &form).map_err(|e| expired(e.to_string()))?;
    apply_token_reply(&mut stored, &reply, now).map_err(|e| expired(e.to_string()))?;
    save(path, &stored)?;
    Ok(Some(stored.access_token))
}

fn needs_refresh(stored: &Stored, now: i64) -> bool {
    stored.expires_at != 0 && now + EXPIRY_SLACK_SECS >= stored.expires_at
}

/// Fold a token-endpoint reply into `stored`. A refresh reply without a new refresh token keeps
/// the old one.
fn apply_token_reply(stored: &mut Stored, reply: &Value, now: i64) -> io::Result<()> {
    let access = reply["access_token"]
        .as_str()
        .filter(|t| !t.is_empty())
        .ok_or_else(|| io::Error::other(token_error(reply)))?;
    stored.access_token = access.to_string();
    if let Some(r) = reply["refresh_token"].as_str().filter(|t| !t.is_empty()) {
        stored.refresh_token = Some(r.to_string());
    }
    stored.expires_at = reply["expires_in"].as_i64().map_or(0, |s| now + s);
    Ok(())
}

fn token_error(reply: &Value) -> String {
    match (reply["error"].as_str(), reply["error_description"].as_str()) {
        (Some(e), Some(d)) => format!("Forge OAuth: {e}: {d}"),
        (Some(e), None) => format!("Forge OAuth: {e}"),
        _ => "Forge OAuth: the token endpoint returned no access token".to_string(),
    }
}

/// The authorization server's endpoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    pub authorize: String,
    pub token: String,
}

/// `https://api.wira360.com/mcp` -> `https://api.wira360.com`.
pub fn origin(url: &str) -> String {
    let after = url.find("://").map_or(0, |i| i + 3);
    match url[after..].find('/') {
        Some(i) => url[..after + i].to_string(),
        None => url.to_string(),
    }
}

/// Read `<origin>/.well-known/oauth-authorization-server`; fall back to `/oauth/authorize` and
/// `/oauth/token` on the MCP server's origin when it cannot be read.
pub fn discover(mcp_url: &str) -> Endpoints {
    let base = origin(mcp_url);
    let fallback = Endpoints {
        authorize: format!("{base}/oauth/authorize"),
        token: format!("{base}/oauth/token"),
    };
    let meta = agent()
        .get(&format!("{base}/.well-known/oauth-authorization-server"))
        .call()
        .ok()
        .and_then(|mut r| r.body_mut().read_to_string().ok())
        .and_then(|b| serde_json::from_str::<Value>(&b).ok());
    match meta {
        Some(m) => Endpoints {
            authorize: m["authorization_endpoint"]
                .as_str()
                .map_or(fallback.authorize, str::to_string),
            token: m["token_endpoint"]
                .as_str()
                .map_or(fallback.token, str::to_string),
        },
        None => fallback,
    }
}

/// A PKCE verifier and its S256 challenge.
pub fn pkce() -> io::Result<(String, String)> {
    let verifier = random_token(32)?;
    let challenge =
        b64url(ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()).as_ref());
    Ok((verifier, challenge))
}

fn random_token(bytes: usize) -> io::Result<String> {
    use ring::rand::SecureRandom;
    let mut buf = vec![0u8; bytes];
    ring::rand::SystemRandom::new()
        .fill(&mut buf)
        .map_err(|_| io::Error::other("no system randomness"))?;
    Ok(b64url(&buf))
}

fn b64url(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Percent-encode everything but RFC 3986 unreserved characters.
fn pct(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn pct_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
                match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(b) => {
                        out.push(b);
                        i += 3;
                        continue;
                    }
                    None => out.push(b'%'),
                }
            }
            b'+' => out.push(b' '),
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The URL to send the browser to.
pub fn authorize_url(
    endpoint: &str,
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    challenge: &str,
    resource: &str,
) -> String {
    let sep = if endpoint.contains('?') { '&' } else { '?' };
    format!(
        "{endpoint}{sep}response_type=code&client_id={}&redirect_uri={}&scope=mcp&state={}\
         &code_challenge={}&code_challenge_method=S256&resource={}",
        pct(client_id),
        pct(redirect_uri),
        pct(state),
        pct(challenge),
        pct(resource)
    )
}

/// The `code` from a loopback request line (`GET /callback?code=…&state=… HTTP/1.1`), checking
/// `state`. An `error=` from the server becomes an `Err` carrying its description.
pub fn parse_callback(request_line: &str, want_state: &str) -> Result<String, String> {
    let target = request_line.split_whitespace().nth(1).unwrap_or("");
    let query = target.split_once('?').map_or("", |(_, q)| q);
    let param = |name: &str| {
        query.split('&').find_map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (k == name).then(|| pct_decode(v))
        })
    };
    if let Some(err) = param("error") {
        let desc = param("error_description").unwrap_or_default();
        return Err(format!("Forge refused the sign-in: {err} {desc}")
            .trim()
            .to_string());
    }
    if param("state").as_deref() != Some(want_state) {
        return Err("the sign-in reply did not match this request (state)".into());
    }
    param("code")
        .filter(|c| !c.is_empty())
        .ok_or_else(|| "the sign-in reply carried no code".into())
}

/// Sign in through the browser and save the result to `path`. `open` is handed the URL to show
/// (the CLI opens the default browser). Waits up to `wait` for the redirect back.
pub fn sign_in(
    path: &Path,
    mcp_url: &str,
    client_id: &str,
    client_secret: &str,
    wait: Duration,
    open: &dyn Fn(&str),
) -> io::Result<Stored> {
    let endpoints = discover(mcp_url);
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let redirect = format!(
        "http://127.0.0.1:{}/callback",
        listener.local_addr()?.port()
    );
    let (verifier, challenge) = pkce()?;
    let state = random_token(16)?;
    let url = authorize_url(
        &endpoints.authorize,
        client_id,
        &redirect,
        &state,
        &challenge,
        mcp_url,
    );
    open(&url);

    let code = wait_for_code(&listener, &state, wait)?;
    let _lock = lock_credentials(path)?;
    let form = [
        ("grant_type", "authorization_code"),
        ("code", code.as_str()),
        ("redirect_uri", redirect.as_str()),
        ("client_id", client_id),
        ("client_secret", client_secret),
        ("code_verifier", verifier.as_str()),
        ("resource", mcp_url),
    ];
    let reply = post_form(&endpoints.token, &form)?;
    let mut stored = Stored {
        client_id: client_id.to_string(),
        client_secret: client_secret.to_string(),
        access_token: String::new(),
        refresh_token: None,
        expires_at: 0,
        token_endpoint: endpoints.token,
        resource: mcp_url.to_string(),
    };
    apply_token_reply(&mut stored, &reply, crate::util::now_epoch_secs())?;
    save(path, &stored)?;
    Ok(stored)
}

/// Accept loopback requests until one carries the code (a browser may also ask for a favicon),
/// answering each with a short page.
fn wait_for_code(listener: &TcpListener, state: &str, wait: Duration) -> io::Result<String> {
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + wait;
    loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                stream.set_nonblocking(false)?;
                stream.set_read_timeout(Some(Duration::from_secs(10)))?;
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line)?;
                if !line.contains("/callback") {
                    let _ =
                        stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                    continue;
                }
                let result = parse_callback(&line, state);
                let body = match &result {
                    Ok(_) => "Forge is connected to workspan. You can close this tab.".to_string(),
                    Err(e) => format!("workspan could not finish the Forge sign-in: {e}"),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                return result.map_err(io::Error::other);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!("no sign-in within {}s", wait.as_secs()),
                    ));
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(e) => return Err(e),
        }
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(HTTP_TIMEOUT))
        .http_status_as_error(false)
        .build()
        .into()
}

fn post_form(url: &str, form: &[(&str, &str)]) -> io::Result<Value> {
    let body = form
        .iter()
        .map(|(k, v)| format!("{}={}", pct(k), pct(v)))
        .collect::<Vec<_>>()
        .join("&");
    let mut resp = agent()
        .post(url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .send(body)
        .map_err(|e| io::Error::other(format!("Forge OAuth {url}: {e}")))?;
    let status = resp.status().as_u16();
    let text = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| io::Error::other(format!("Forge OAuth {url}: reading reply: {e}")))?;
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if status >= 400 {
        return Err(io::Error::other(format!(
            "{} (HTTP {status})",
            token_error(&v)
        )));
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn stored(expires_at: i64) -> Stored {
        Stored {
            client_id: "c".into(),
            client_secret: "s3cret".into(),
            access_token: "at".into(),
            refresh_token: Some("rt".into()),
            expires_at,
            token_endpoint: "https://x/oauth/token".into(),
            resource: "https://x/mcp".into(),
        }
    }

    #[test]
    fn pkce_challenge_is_s256_of_verifier() {
        let (v, c) = pkce().unwrap();
        assert!(v.len() >= 43);
        let want = b64url(ring::digest::digest(&ring::digest::SHA256, v.as_bytes()).as_ref());
        assert_eq!(c, want);
        // RFC 7636 appendix B vector.
        let rfc = b64url(
            ring::digest::digest(
                &ring::digest::SHA256,
                b"dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk",
            )
            .as_ref(),
        );
        assert_eq!(rfc, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn authorize_url_encodes_every_param() {
        let u = authorize_url(
            "https://x/oauth/authorize",
            "forge-mcp-prod",
            "http://127.0.0.1:5/callback",
            "st",
            "ch",
            "https://x/mcp",
        );
        assert!(
            u.starts_with("https://x/oauth/authorize?response_type=code&client_id=forge-mcp-prod")
        );
        assert!(u.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A5%2Fcallback"));
        assert!(u.contains("code_challenge_method=S256"));
        assert!(u.contains("resource=https%3A%2F%2Fx%2Fmcp"));
    }

    #[test]
    fn callback_checks_state_and_surfaces_errors() {
        assert_eq!(
            parse_callback("GET /callback?code=a%2Fb&state=s1 HTTP/1.1", "s1").unwrap(),
            "a/b"
        );
        assert!(parse_callback("GET /callback?code=a&state=other HTTP/1.1", "s1").is_err());
        let e = parse_callback(
            "GET /callback?error=invalid_request&error_description=bad+redirect HTTP/1.1",
            "s1",
        )
        .unwrap_err();
        assert!(e.contains("invalid_request bad redirect"), "{e}");
        assert!(parse_callback("GET /callback?state=s1 HTTP/1.1", "s1").is_err());
    }

    #[test]
    fn token_replies_fold_in_and_refresh_keeps_the_old_refresh_token() {
        let mut s = stored(0);
        apply_token_reply(
            &mut s,
            &json!({"access_token": "new", "expires_in": 3600}),
            100,
        )
        .unwrap();
        assert_eq!(s.access_token, "new");
        assert_eq!(s.refresh_token.as_deref(), Some("rt"));
        assert_eq!(s.expires_at, 3700);
        let err = apply_token_reply(&mut s, &json!({"error": "invalid_grant"}), 0).unwrap_err();
        assert!(err.to_string().contains("invalid_grant"));
    }

    #[test]
    fn a_fresh_token_is_used_without_a_refresh_and_saved_0600() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("forge-oauth.json");
        save(&p, &stored(10_000)).unwrap();
        assert_eq!(access_token_at(&p, 100).unwrap().as_deref(), Some("at"));
        assert!(needs_refresh(&stored(10_000), 9_950));
        assert!(!needs_refresh(&stored(0), i64::MAX - 100));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        assert!(!format!("{:?}", stored(0)).contains("s3cret"));
    }

    #[test]
    fn an_expired_token_that_cannot_refresh_says_why_instead_of_vanishing() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("forge-oauth.json");
        assert!(access_token_at(&p, 100).unwrap().is_none());

        let mut s = stored(1_000);
        s.token_endpoint = "http://127.0.0.1:1/oauth/token".into();
        save(&p, &s).unwrap();
        let err = access_token_at(&p, 5_000).unwrap_err().to_string();
        assert!(err.contains("could not be refreshed"), "{err}");
        assert!(err.contains("workspan forge login"), "{err}");
        assert!(!err.contains("s3cret"), "{err}");

        s.refresh_token = None;
        save(&p, &s).unwrap();
        let err = access_token_at(&p, 5_000).unwrap_err().to_string();
        assert!(err.contains("no refresh token"), "{err}");
    }

    #[test]
    fn a_waiting_refresh_uses_the_previous_holders_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("forge-oauth.json");
        let mut expired = stored(1_000);
        expired.refresh_token = None;
        save(&path, &expired).unwrap();
        let held = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(crate::fs::lock_path(&path))
            .unwrap();
        held.lock().unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        let worker_path = path.clone();
        let worker = std::thread::spawn(move || {
            sender.send(access_token_at(&worker_path, 5_000)).unwrap();
        });
        assert!(matches!(
            receiver.recv_timeout(Duration::from_millis(100)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ));

        let mut replacement = stored(10_000);
        replacement.access_token = "replacement".into();
        save(&path, &replacement).unwrap();
        held.unlock().unwrap();

        assert_eq!(
            receiver
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap()
                .as_deref(),
            Some("replacement")
        );
        worker.join().unwrap();
    }

    #[test]
    fn origin_strips_the_path() {
        assert_eq!(
            origin("https://api.wira360.com/mcp"),
            "https://api.wira360.com"
        );
        assert_eq!(origin("http://h:8/a/b"), "http://h:8");
    }
}
