//! The token chain and the HTTP client: finding and validating a token, POSTing queries.

use super::query::{parse_response, queries, Entry, Rate, MAX_ALIASES};
use super::target::Target;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::process::{Command, Stdio};

/// GitHub's API root; `PROTOAGENT_GITHUB_API` replaces it (tests point it at a fake server).
pub(super) fn api() -> String {
    std::env::var("PROTOAGENT_GITHUB_API").unwrap_or_else(|_| "https://api.github.com".into())
}

/// Token sources in the order they are tried (github.md §3; device flow comes later).
pub const SOURCES: [&str; 4] = ["GITHUB_TOKEN", "GH_TOKEN", "gh CLI", "git credentials"];

/// Why there is no GitHub data. On the wire: `{"kind": "no_token"}`,
/// `{"kind": "unreachable", "detail": "…"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum Problem {
    /// no source had a token
    NoToken,
    /// every token found was rejected (401)
    BadToken,
    /// network, TLS, an HTTP error other than 401
    Unreachable(String),
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoToken => write!(f, "no token: set GITHUB_TOKEN or run `gh auth login`"),
            Self::BadToken => write!(f, "token rejected (401)"),
            Self::Unreachable(why) => write!(f, "unreachable: {why}"),
        }
    }
}

/// A validated token and whose it is.
#[derive(Clone)]
pub struct Client {
    pub(super) token: String,
    /// `viewer.login`: the `me` of `classify`
    pub login: String,
    /// one of `SOURCES`
    pub source: &'static str,
}

impl std::fmt::Debug for Client {
    // the token never reaches a log
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("login", &self.login)
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

/// The token of `source`, if it has one. `env` reads environment variables; its `PATH` is
/// where `gh` and `git` are looked up (tests point it at fakes).
pub fn token_from(source: &str, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let run = |prog: &str, args: &[&str], input: Option<&str>| -> Option<String> {
        use std::io::Write;
        let mut cmd = Command::new(prog);
        cmd.args(args)
            .env("GH_PROMPT_DISABLED", "1")
            // git must not ask: no terminal prompt, no askpass window
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ASKPASS", "")
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(path) = env("PATH") {
            cmd.env("PATH", path);
        }
        // the daemon's reaper must not reap it before `wait_with_output` (#359)
        let out = protoagent_sys::spawn_own(&mut cmd, |mut child| {
            if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
                stdin.write_all(input.as_bytes())?;
            }
            child.wait_with_output()
        })
        .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let token = match source {
        "GITHUB_TOKEN" | "GH_TOKEN" => env(source)?,
        "gh CLI" => run("gh", &["auth", "token", "--hostname", "github.com"], None)?,
        "git credentials" => run(
            "git",
            &["-c", "credential.interactive=false", "credential", "fill"],
            Some("protocol=https\nhost=github.com\n\n"),
        )?
        .lines()
        .find_map(|l| l.strip_prefix("password="))?
        .to_string(),
        _ => return None,
    };
    let token = token.trim();
    (!token.is_empty()).then(|| token.to_string())
}

/// Walks the token chain and validates each token with `viewer { login }`; a rejected token
/// passes to the next source, a network failure stops the walk.
pub fn connect() -> Result<Client, Problem> {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let mut found = false;
    for source in SOURCES {
        let Some(token) = token_from(source, &env) else {
            continue;
        };
        found = true;
        let body = match post(&token, "query { viewer { login } }") {
            Ok(body) => body,
            Err(Problem::BadToken) => continue,
            Err(e) => return Err(e),
        };
        let v: Value = serde_json::from_str(&body).unwrap_or_default();
        if let Some(login) = v["data"]["viewer"]["login"].as_str() {
            let login = login.to_string();
            return Ok(Client {
                token,
                login,
                source,
            });
        }
    }
    Err(if found {
        Problem::BadToken
    } else {
        Problem::NoToken
    })
}

/// POSTs one GraphQL query; the response body on HTTP 200.
pub(super) fn post(token: &str, query: &str) -> Result<String, Problem> {
    // one agent for the process: its pool keeps the TLS connection across polls and chunks
    static AGENT: std::sync::LazyLock<ureq::Agent> = std::sync::LazyLock::new(|| {
        ureq::Agent::config_builder()
            .timeout_global(Some(std::time::Duration::from_secs(30)))
            .http_status_as_error(false)
            .user_agent("protoagent")
            .build()
            .into()
    });
    let body = serde_json::json!({ "query": query }).to_string();
    let mut resp = AGENT
        .post(format!("{}/graphql", api()))
        .header("Authorization", format!("bearer {token}"))
        .content_type("application/json")
        .send(body)
        .map_err(|e| Problem::Unreachable(e.to_string()))?;
    match resp.status().as_u16() {
        200 => resp
            .body_mut()
            .read_to_string()
            .map_err(|e| Problem::Unreachable(e.to_string())),
        401 => Err(Problem::BadToken),
        s => Err(Problem::Unreachable(format!("HTTP {s}"))),
    }
}

/// Result of one refresh: an entry per target and the last rate limit seen.
#[derive(Debug, Clone, Default)]
pub struct Fetched {
    pub entries: Vec<(String, Entry)>,
    pub rate: Option<Rate>,
}

/// Fetches `targets` in requests of `MAX_ALIASES`. A failed request fails the whole fetch.
/// shortcut: entries of the requests that did succeed are dropped then; keep them if
/// refreshes of more than 50 targets turn out to fail halfway.
pub fn fetch(client: &Client, targets: &[Target], now: u64) -> Result<Fetched, Problem> {
    let mut out = Fetched::default();
    for (chunk, q) in targets.chunks(MAX_ALIASES).zip(queries(targets)) {
        let body = post(&client.token, &q)?;
        let (entries, rate) = parse_response(chunk, &body, now);
        out.entries.extend(entries);
        out.rate = rate.or(out.rate);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_chain_from_env_and_fake_binaries() {
        let dir = std::env::temp_dir().join(format!("protoagent-gh-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let script = |name: &str, body: &str| {
            use std::os::unix::fs::PermissionsExt;
            let p = dir.join(name);
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).expect("write");
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        };
        script("gh", r#"[ "$1 $2" = "auth token" ] && echo gho_fake"#);
        // `git credential fill` gets the request on stdin
        script(
            "git",
            r#"grep -q host=github.com && printf 'protocol=https\nhost=github.com\nusername=u\npassword=ghp_cred\n'"#,
        );
        let path = format!("{}:/usr/bin:/bin", dir.display());
        let env = |k: &str| match k {
            "PATH" => Some(path.clone()),
            "GH_TOKEN" => Some(" ght_env \n".to_string()),
            _ => None,
        };
        assert_eq!(token_from("GITHUB_TOKEN", &env), None);
        assert_eq!(token_from("GH_TOKEN", &env).as_deref(), Some("ght_env"));
        assert_eq!(token_from("gh CLI", &env).as_deref(), Some("gho_fake"));
        assert_eq!(
            token_from("git credentials", &env).as_deref(),
            Some("ghp_cred")
        );
        // gh logged out (exit 1) → no token from it
        script("gh", "exit 1");
        assert_eq!(token_from("gh CLI", &env), None);
        let nothing = |k: &str| (k == "PATH").then(|| dir.join("none").display().to_string());
        assert_eq!(token_from("gh CLI", &nothing), None, "gh missing");
        let _ = std::fs::remove_dir_all(&dir);
        let c = Client {
            token: "secret".into(),
            login: "me".into(),
            source: "gh CLI",
        };
        assert!(!format!("{c:?}").contains("secret"));
    }
}
