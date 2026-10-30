use super::ReadAdapter;
use serde_json::Value;

pub fn status(
    adapter: ReadAdapter,
    exit: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
) -> Option<bool> {
    if stdout.len().saturating_add(stderr.len()) > 64 * 1024 {
        return None;
    }
    match adapter {
        ReadAdapter::Claude => {
            if exit != Some(0) {
                return None;
            }
            let value: Value = serde_json::from_slice(stdout).ok()?;
            value.get("loggedIn").and_then(Value::as_bool)
        }
        ReadAdapter::Codex => {
            let output = [stdout, stderr]
                .into_iter()
                .filter(|output| !output.is_empty())
                .map(std::str::from_utf8)
                .collect::<Result<Vec<_>, _>>()
                .ok()?;
            if output.len() != 1 {
                return None;
            }
            match (exit, output.first()?.trim()) {
                (Some(0), "Logged in using ChatGPT" | "Logged in using an API key") => Some(true),
                (Some(1), "Not logged in") => Some(false),
                _ => None,
            }
        }
    }
}

pub fn health_status(
    adapter: ReadAdapter,
    exit: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
) -> Option<bool> {
    match (adapter, status(adapter, exit, stdout, stderr)) {
        (ReadAdapter::Claude, Some(true)) => None,
        (_, status) => status,
    }
}

pub fn status_args(adapter: ReadAdapter) -> &'static [&'static str] {
    match adapter {
        ReadAdapter::Claude => &["auth", "status", "--json"],
        ReadAdapter::Codex => &["login", "status"],
    }
}

pub fn device_auth_supported(help: &[u8]) -> bool {
    if help.len() > 64 * 1024 {
        return false;
    }
    std::str::from_utf8(help).is_ok_and(|help| {
        help.split_whitespace()
            .any(|token| token == "--device-auth")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_native_states_only() {
        assert_eq!(
            status(
                ReadAdapter::Claude,
                Some(0),
                br#"{"loggedIn":true,"account":"discarded"}"#,
                b""
            ),
            Some(true)
        );
        assert_eq!(
            status(ReadAdapter::Claude, Some(0), br#"{"loggedIn":false}"#, b""),
            Some(false)
        );
        for body in [
            br#"{"loggedIn":"true"}"#.as_slice(),
            br#"{"authenticated":true}"#,
            b"not json",
        ] {
            assert_eq!(status(ReadAdapter::Claude, Some(0), body, b""), None);
        }
        assert_eq!(
            status(ReadAdapter::Claude, Some(1), br#"{"loggedIn":true}"#, b""),
            None
        );
        assert_eq!(
            status(
                ReadAdapter::Codex,
                Some(0),
                b"",
                b"Logged in using ChatGPT\n"
            ),
            Some(true)
        );
        assert_eq!(
            status(ReadAdapter::Codex, Some(1), b"Not logged in\n", b""),
            Some(false)
        );
        assert_eq!(
            status(ReadAdapter::Codex, Some(0), b"Not logged in", b""),
            None
        );
        assert_eq!(
            status(ReadAdapter::Codex, None, b"Logged in using ChatGPT", b""),
            None
        );
        assert_eq!(
            status(
                ReadAdapter::Codex,
                Some(0),
                b"Logged in using ChatGPT",
                b"warning"
            ),
            None
        );
        assert_eq!(
            status(
                ReadAdapter::Codex,
                Some(0),
                b"prefix Logged in using ChatGPT",
                b""
            ),
            None
        );
    }

    #[test]
    fn hyperlinked_claude_login_output_yields_the_browser_url() {
        let url = "https://claude.com/cai/oauth/authorize?code=true&client_id=fixture&response_type=code&redirect_uri=https%3A%2F%2Fplatform.claude.com%2Foauth%2Fcode%2Fcallback&scope=user%3Ainference&code_challenge=fixture&code_challenge_method=S256&state=fixture";
        for end in ["\x07", "\x1b\\"] {
            let output = format!(
                "Opening browser to sign in\r\nIf the browser didn't open, visit: \x1b]8;;{url}{end}{url}\x1b]8;;{end}\r\nPaste code here if prompted > "
            );
            let progress = super::progress(ReadAdapter::Claude, output.as_bytes());
            assert_eq!(progress.url.as_deref(), Some(url));
            assert!(progress.manual_code && progress.input_required);
        }
    }

    #[test]
    fn claude_credential_presence_does_not_prove_login_health() {
        assert_eq!(
            health_status(ReadAdapter::Claude, Some(0), br#"{"loggedIn":true}"#, b""),
            None
        );
        assert_eq!(
            health_status(ReadAdapter::Claude, Some(0), br#"{"loggedIn":false}"#, b""),
            Some(false)
        );
        assert_eq!(
            health_status(ReadAdapter::Codex, Some(0), b"Logged in using ChatGPT", b""),
            Some(true)
        );
    }

    #[test]
    fn native_probes_and_capability_bounds() {
        assert_eq!(
            status_args(ReadAdapter::Claude),
            &["auth", "status", "--json"]
        );
        assert_eq!(status_args(ReadAdapter::Codex), &["login", "status"]);
        assert!(device_auth_supported(
            b"Options:\n  --device-auth  Use device flow\n"
        ));
        assert!(!device_auth_supported(b"Options: --device-authentication"));
        assert!(!device_auth_supported(&vec![b' '; 65537]));
        assert_eq!(
            status(ReadAdapter::Claude, Some(0), &vec![b' '; 65537], b""),
            None
        );
    }
}

use crate::{
    config::document::error,
    operations::{Authorization, InspectionScope, RequestKey},
    storage::{self, LaunchRoot},
};
use airship_protocol::public::ErrorRecord;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Progress {
    pub url: Option<String>,
    pub device_code: Option<String>,
    pub manual_code: bool,
    pub input_required: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Attempt {
    pub id: String,
    pub runtime: String,
    pub generation: String,
    pub revision: u64,
    pub created_at: u64,
    pub expires_at: u64,
    pub state: String,
    pub progress: Progress,
    pub helper: Option<LaunchRoot>,
    pub pane: Option<String>,
    pub submitted: bool,
    #[serde(default)]
    pub cancel_requested: bool,
}
impl Attempt {
    pub fn active(&self) -> bool {
        matches!(self.state.as_str(), "starting" | "waiting" | "cancelling")
    }
    pub fn public(&self, installed: bool, logged_in: Option<bool>) -> Value {
        let logged_in = if self.active() { None } else { logged_in };
        let state = if !installed {
            "not_installed"
        } else if self.active() {
            &self.state
        } else if logged_in == Some(true) {
            "signed_in"
        } else {
            &self.state
        };
        let progress = if self.active() {
            self.progress.clone()
        } else {
            Progress::default()
        };
        json!({"runtime":self.runtime,"installed":installed,"logged_in":logged_in,"state":state,"attempt":self.id,"expires_at":self.expires_at,"url":progress.url,"device_code":progress.device_code,"manual_code":progress.manual_code,"input_required":progress.input_required})
    }
}
pub enum Request {
    Read(String),
    Begin {
        authorization: Authorization,
        generation: String,
        key: RequestKey,
        runtime: String,
    },
    Claim {
        runtime: String,
        attempt: String,
        helper: LaunchRoot,
        pane: String,
    },
    Progress {
        runtime: String,
        attempt: String,
        progress: Progress,
    },
    Submit {
        runtime: String,
        attempt: String,
    },
    Cancel {
        runtime: String,
        attempt: String,
    },
    Complete {
        runtime: String,
        attempt: String,
        state: String,
    },
}
pub enum Reply {
    Attempt(Option<Attempt>),
    Began { attempt: Attempt, created: bool },
}
pub(crate) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS runtime_sign_in(attempt TEXT NOT NULL,revision INTEGER NOT NULL,runtime TEXT NOT NULL,generation TEXT NOT NULL,request_key TEXT NOT NULL,principal TEXT NOT NULL,created_at INTEGER NOT NULL,expires_at INTEGER NOT NULL,state TEXT NOT NULL,data TEXT NOT NULL,PRIMARY KEY(attempt,revision));CREATE INDEX IF NOT EXISTS runtime_sign_in_runtime ON runtime_sign_in(runtime,created_at,revision);";

pub fn login_argv(adapter: ReadAdapter, device_auth: bool) -> Result<Vec<String>, ErrorRecord> {
    match adapter {
        ReadAdapter::Claude => Ok(["claude", "auth", "login"]
            .into_iter()
            .map(String::from)
            .collect()),
        ReadAdapter::Codex if device_auth => Ok(["codex", "login", "--device-auth"]
            .into_iter()
            .map(String::from)
            .collect()),
        _ => Err(error(
            "sign_in_unsupported",
            "native device sign-in is unavailable; use the runtime's terminal login",
        )),
    }
}
fn official_url(adapter: ReadAdapter, url: &str) -> bool {
    if url.len() > 8192
        || !url.is_ascii()
        || url.bytes().any(|byte| {
            byte.is_ascii_control()
                || byte.is_ascii_whitespace()
                || matches!(byte, b'"' | b'\'' | b'<' | b'>' | b'\\' | b'#')
        })
    {
        return false;
    }
    match adapter {
        ReadAdapter::Codex => url == "https://auth.openai.com/codex/device",
        ReadAdapter::Claude => {
            let Some((base, query)) = url.split_once('?') else {
                return false;
            };
            if ![
                "https://claude.ai/oauth/authorize",
                "https://claude.com/cai/oauth/authorize",
                "https://console.anthropic.com/oauth/authorize",
                "https://platform.claude.com/oauth/authorize",
            ]
            .contains(&base)
            {
                return false;
            }
            let mut names = std::collections::BTreeSet::new();
            query.split('&').all(|part| {
                part.split_once('=').is_some_and(|(name, value)| {
                    [
                        "code",
                        "client_id",
                        "response_type",
                        "redirect_uri",
                        "scope",
                        "state",
                        "code_challenge",
                        "code_challenge_method",
                    ]
                    .contains(&name)
                        && names.insert(name)
                        && !value.is_empty()
                        && value.len() <= 2048
                        && (name != "redirect_uri"
                            || [
                                "https://console.anthropic.com/oauth/code/callback",
                                "https%3a%2f%2fconsole.anthropic.com%2foauth%2fcode%2fcallback",
                                "https://claude.ai/oauth/code/callback",
                                "https%3a%2f%2fclaude.ai%2foauth%2fcode%2fcallback",
                                "https://platform.claude.com/oauth/code/callback",
                                "https%3a%2f%2fplatform.claude.com%2foauth%2fcode%2fcallback",
                            ]
                            .contains(&value.to_ascii_lowercase().as_str()))
                })
            })
        }
    }
}
pub fn progress(adapter: ReadAdapter, output: &[u8]) -> Progress {
    if output.len() > 65536 {
        return Progress::default();
    }
    let output = String::from_utf8_lossy(output);
    let mut clean = String::new();
    let mut chars = output.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\x1b' {
            clean.push(ch);
        } else if chars.peek() == Some(&']') {
            while let Some(next) = chars.next() {
                if next == '\x07' {
                    break;
                }
                if next == '\x1b' {
                    chars.next();
                    break;
                }
            }
        } else {
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        }
    }
    let url = clean
        .split_whitespace()
        .map(|word| word.trim_matches(|ch| matches!(ch, '(' | ')' | '"' | '\'')))
        .find(|url| official_url(adapter, url))
        .map(String::from);
    let device_code = match adapter {
        ReadAdapter::Codex => clean
            .lines()
            .map(str::trim)
            .find(|line| {
                line.split_once('-').is_some_and(|(left, right)| {
                    (4..=5).contains(&left.len())
                        && (4..=5).contains(&right.len())
                        && left
                            .bytes()
                            .chain(right.bytes())
                            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
                })
            })
            .map(String::from),
        _ => None,
    };
    let manual_code = matches!(adapter, ReadAdapter::Claude) && url.is_some();
    Progress {
        url,
        device_code,
        manual_code,
        input_required: manual_code,
    }
}
pub(crate) fn bytes(request: &Request) -> storage::Result<usize> {
    let size = match request {
        Request::Read(runtime) => runtime.len(),
        Request::Begin {
            authorization,
            generation,
            key,
            runtime,
        } => {
            authorization.principal_key.len() + generation.len() + key.random.len() + runtime.len()
        }
        Request::Claim {
            runtime,
            attempt,
            helper,
            pane,
        } => runtime.len() + attempt.len() + serde_json::to_vec(helper)?.len() + pane.len(),
        Request::Progress {
            runtime,
            attempt,
            progress,
        } => runtime.len() + attempt.len() + serde_json::to_vec(progress)?.len(),
        Request::Submit { runtime, attempt }
        | Request::Cancel { runtime, attempt }
        | Request::Complete {
            runtime, attempt, ..
        } => runtime.len() + attempt.len(),
    };
    if size > 16384 {
        return Err(storage::Error::InvalidRequest("sign_in"));
    }
    Ok(size)
}
fn latest(connection: &Connection, runtime: &str) -> storage::Result<Option<Attempt>> {
    let value:Option<String>=connection.query_row("SELECT data FROM runtime_sign_in WHERE runtime=?1 ORDER BY created_at DESC,rowid DESC LIMIT 1",[runtime],|row|row.get(0)).optional()?;
    value
        .map(|value| serde_json::from_str(&value).map_err(Into::into))
        .transpose()
}
fn append(
    connection: &mut Connection,
    attempt: &Attempt,
    principal: &str,
    request_key: &str,
    now: u64,
) -> storage::Result<()> {
    let count: u64 = connection.query_row("SELECT count(*) FROM runtime_sign_in", [], |row| {
        storage::unsigned(row, 0)
    })?;
    if count >= 180000 {
        return Err(storage::Error::StoreBusy);
    }
    let transaction = connection.transaction()?;
    transaction.execute(
        "INSERT INTO runtime_sign_in VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![
            attempt.id,
            storage::db(attempt.revision)?,
            attempt.runtime,
            attempt.generation,
            request_key,
            principal,
            storage::db(attempt.created_at)?,
            storage::db(attempt.expires_at)?,
            attempt.state,
            serde_json::to_string(attempt)?
        ],
    )?;
    transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'runtime.sign_in',?1,?2,'public',?3,?4)",params![attempt.id,storage::db(attempt.revision)?,json!({"runtime":attempt.runtime,"state":attempt.state}).to_string(),storage::db(now)?])?;
    transaction.commit()?;
    Ok(())
}
fn advance_expired(
    connection: &mut Connection,
    runtime: &str,
    now: u64,
) -> storage::Result<Option<Attempt>> {
    use crate::host::process::{NativeProcessInspector, ProcessInspector};
    let mut saved = latest(connection, runtime)?;
    if let Some(attempt) = saved.as_mut()
        && attempt.active()
    {
        let lost = if let Some(root) = &attempt.helper {
            root.managed().ok().is_none_or(|root| {
                NativeProcessInspector
                    .inspect(root.process.pid)
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                    || NativeProcessInspector
                        .inspect(root.process.pid)
                        .is_ok_and(|process| process.identity != root.process)
            })
        } else {
            now > attempt.created_at.saturating_add(30)
        };
        if now >= attempt.expires_at || lost {
            attempt.state = if now >= attempt.expires_at {
                "expired"
            } else {
                "failed"
            }
            .into();
            attempt.progress = Progress::default();
            attempt.revision += 1;
            append(connection, attempt, "service", "", now)?;
        }
    }
    Ok(saved)
}
pub(crate) fn apply(
    connection: &mut Connection,
    request: Request,
    now: u64,
) -> storage::Result<Result<Reply, ErrorRecord>> {
    bytes(&request)?;
    let runtime = match &request {
        Request::Read(runtime)
        | Request::Begin { runtime, .. }
        | Request::Claim { runtime, .. }
        | Request::Progress { runtime, .. }
        | Request::Submit { runtime, .. }
        | Request::Cancel { runtime, .. }
        | Request::Complete { runtime, .. } => runtime,
    };
    if runtime.is_empty()
        || runtime.len() > 64
        || !runtime
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(storage::Error::InvalidRequest("runtime"));
    }
    let mut current = if matches!(
        &request,
        Request::Read(_) | Request::Begin { .. } | Request::Submit { .. } | Request::Cancel { .. }
    ) {
        advance_expired(connection, runtime, now)?
    } else {
        latest(connection, runtime)?
    };
    if let Request::Read(_) = request {
        return Ok(Ok(Reply::Attempt(current)));
    }
    if let Request::Begin {
        authorization,
        generation,
        key,
        runtime,
    } = &request
    {
        let (saved_generation, policy): (String, u64) = connection.query_row(
            "SELECT generation,policy_revision FROM meta WHERE singleton=1",
            [],
            |row| Ok((row.get(0)?, storage::unsigned(row, 1)?)),
        )?;
        if generation != &saved_generation || authorization.policy_revision != policy {
            return Err(storage::Error::RevisionChanged);
        }
        if matches!(authorization.inspect, InspectionScope::Unverified) {
            return Err(storage::Error::Refused);
        }
        key.validate(now)?;
        if let Some(attempt) = current.take().filter(Attempt::active) {
            return Ok(Ok(Reply::Began {
                attempt,
                created: false,
            }));
        }
        let id = format!("signin-{}", key.random);
        let existing: Option<(String,String,String)> = connection
            .query_row(
                "SELECT data,principal,generation FROM runtime_sign_in WHERE attempt=?1 ORDER BY revision DESC LIMIT 1",
                [&id],
                |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
            )
            .optional()?;
        if let Some((existing, principal, saved_generation)) = existing {
            if principal != authorization.principal_key || saved_generation != *generation {
                return Err(storage::Error::IdempotencyConflict("payload_or_principal"));
            }
            return Ok(Ok(Reply::Began {
                attempt: serde_json::from_str(&existing)?,
                created: false,
            }));
        }
        let attempt = Attempt {
            id,
            runtime: runtime.clone(),
            generation: generation.clone(),
            revision: 1,
            created_at: now,
            expires_at: now.saturating_add(600),
            state: "starting".into(),
            progress: Progress::default(),
            helper: None,
            pane: None,
            submitted: false,
            cancel_requested: false,
        };
        append(
            connection,
            &attempt,
            &authorization.principal_key,
            &key.random,
            now,
        )?;
        return Ok(Ok(Reply::Began {
            attempt,
            created: true,
        }));
    }
    let expected = match &request {
        Request::Claim { attempt, .. }
        | Request::Progress { attempt, .. }
        | Request::Submit { attempt, .. }
        | Request::Cancel { attempt, .. }
        | Request::Complete { attempt, .. } => attempt,
        _ => return Err(storage::Error::InvalidRequest("sign_in")),
    };
    let Some(mut attempt) = current.filter(|current| {
        &current.id == expected
            && (current.active()
                || matches!(&request, Request::Complete { .. }) && current.state == "failed")
    }) else {
        return Ok(Err(error(
            "sign_in_changed",
            "sign-in attempt changed or is no longer active",
        )));
    };
    match request {
        Request::Claim { helper, pane, .. }
            if attempt.helper.is_none() && attempt.state == "starting" =>
        {
            attempt.helper = Some(helper);
            attempt.pane = Some(pane);
        }
        Request::Progress { progress, .. } if attempt.state != "cancelling" => {
            attempt.progress = progress;
            if attempt.submitted {
                attempt.progress.input_required = false;
            }
            attempt.state = "waiting".into();
        }
        Request::Submit { .. }
            if attempt.state == "waiting"
                && attempt.progress.input_required
                && !attempt.submitted =>
        {
            attempt.submitted = true;
            attempt.progress.input_required = false;
        }
        Request::Cancel { .. } => {
            attempt.cancel_requested = true;
            attempt.state = "cancelling".into();
            attempt.progress = Progress::default();
        }
        Request::Complete { state, .. }
            if ["signed_in", "failed", "expired", "cancelled"].contains(&state.as_str()) =>
        {
            attempt.state = if now >= attempt.expires_at {
                "expired".into()
            } else if attempt.state == "cancelling" && state != "cancelled" {
                "cancelling".into()
            } else {
                state
            };
            attempt.progress = Progress::default();
        }
        _ => {
            return Ok(Err(error(
                "sign_in_changed",
                "sign-in attempt is not ready for this action",
            )));
        }
    }
    attempt.revision += 1;
    append(connection, &attempt, "service", "", now)?;
    Ok(Ok(Reply::Attempt(Some(attempt))))
}

#[cfg(test)]
mod attempt_tests {
    use super::*;
    #[test]
    fn native_output_only_keeps_reviewed_authorization_fields() {
        let parsed=progress(ReadAdapter::Claude,b"native-token=discard\nhttps://claude.ai/oauth/authorize?code=true&state=synthetic-state&code_challenge=challenge\n");
        assert!(parsed.manual_code && parsed.input_required);
        assert!(parsed.url.is_some());
        assert!(
            progress(
                ReadAdapter::Claude,
                b"https://claude.ai/oauth/authorize?token=discard-me"
            )
            .url
            .is_none()
        );
        assert!(progress(ReadAdapter::Claude,b"https://claude.ai/oauth/authorize?redirect_uri=https://untrusted.invalid/callback").url.is_none());
        let parsed = progress(
            ReadAdapter::Codex,
            b"https://auth.openai.com/codex/device\n\x1b[32mABCD-EFGHI\x1b[0m\nsecret=discard-me\n",
        );
        assert_eq!(parsed.device_code.as_deref(), Some("ABCD-EFGHI"));
        assert!(
            progress(
                ReadAdapter::Codex,
                b"https://auth.openai.com/codex/device?token=discard-me"
            )
            .url
            .is_none()
        );
    }
    #[test]
    fn attempts_append_and_submission_cannot_replay() -> Result<(), Box<dyn std::error::Error>> {
        let mut connection = Connection::open_in_memory()?;
        connection.execute_batch("CREATE TABLE meta(singleton INTEGER,generation TEXT,policy_revision INTEGER);INSERT INTO meta VALUES(1,'synthetic-generation',0);CREATE TABLE events(transaction_id TEXT,kind TEXT,entity_id TEXT,revision INTEGER,visibility TEXT,payload TEXT,created_at INTEGER);")?;
        connection.execute_batch(SCHEMA)?;
        let authorization = Authorization {
            principal_key: "external:fixture".into(),
            asker_key: "fixture".into(),
            policy_revision: 0,
            inspect: InspectionScope::External,
        };
        let request = || Request::Begin {
            authorization: authorization.clone(),
            generation: "synthetic-generation".into(),
            key: RequestKey {
                random: "a".repeat(32),
                issued_at: 100,
            },
            runtime: "synthetic".into(),
        };
        let Reply::Began { attempt, created } =
            apply(&mut connection, request(), 100)?.map_err(|error| error.message)?
        else {
            return Err("begin".into());
        };
        assert!(created);
        assert!(matches!(
            apply(&mut connection, request(), 101)?,
            Ok(Reply::Began { created: false, .. })
        ));
        let progress = Progress {
            url: Some("https://claude.ai/oauth/authorize?code=true&state=synthetic".into()),
            device_code: None,
            manual_code: true,
            input_required: true,
        };
        apply(
            &mut connection,
            Request::Progress {
                runtime: "synthetic".into(),
                attempt: attempt.id.clone(),
                progress,
            },
            101,
        )?
        .map_err(|error| error.message)?;
        apply(
            &mut connection,
            Request::Submit {
                runtime: "synthetic".into(),
                attempt: attempt.id.clone(),
            },
            102,
        )?
        .map_err(|error| error.message)?;
        assert!(
            apply(
                &mut connection,
                Request::Submit {
                    runtime: "synthetic".into(),
                    attempt: attempt.id.clone()
                },
                103
            )?
            .is_err()
        );
        let Reply::Attempt(Some(expired)) =
            apply(&mut connection, Request::Read("synthetic".into()), 701)?
                .map_err(|error| error.message)?
        else {
            return Err("read".into());
        };
        assert_eq!(expired.state, "expired");
        assert!(expired.progress.url.is_none());
        let rows: i64 =
            connection.query_row("SELECT count(*) FROM runtime_sign_in", [], |row| row.get(0))?;
        assert_eq!(rows, 4);
        Ok(())
    }
}
pub fn shell_status_script(adapter: ReadAdapter) -> &'static str {
    match adapter {
        ReadAdapter::Claude => {
            "if command -v jq >/dev/null 2>&1; then value=$(claude auth status --json 2>/dev/null) && state=$(printf '%s' \"$value\" | jq -er 'if .loggedIn == true then \"pass\" elif .loggedIn == false then \"warn\" else \"info\" end' 2>/dev/null) && printf '%s\\n' \"$state\" || printf 'info\\n'; else printf 'info\\n'; fi"
        }
        ReadAdapter::Codex => {
            "value=$(codex login status 2>&1); code=$?; case \"$code:$value\" in '0:Logged in using ChatGPT'|'0:Logged in using an API key') printf 'pass\\n';; '1:Not logged in') printf 'warn\\n';; *) printf 'info\\n';; esac"
        }
    }
}

pub fn compare_shell_context(adapter: ReadAdapter) -> bool {
    matches!(adapter, ReadAdapter::Claude)
}

pub fn context_diagnostic(
    adapter: ReadAdapter,
    managed: Option<bool>,
    shell: Option<bool>,
) -> Option<String> {
    if !compare_shell_context(adapter) {
        return None;
    }
    let state = |value| match value {
        Some(true) => "signed in",
        Some(false) => "not signed in",
        None => "unknown",
    };
    Some(format!(
        "Native status: managed context {}; shell context {}. GUI-service managed sessions use the login keychain; SSH-shell sessions use file credentials. Shell sign-in does not establish managed sign-in. A failed managed probe remains unknown.",
        state(managed),
        state(shell)
    ))
}

#[cfg(test)]
mod context_tests {
    use super::*;

    #[test]
    fn managed_unknown_is_not_replaced_by_shell_sign_in() {
        let detail = context_diagnostic(ReadAdapter::Claude, None, Some(true)).unwrap_or_default();
        assert!(detail.contains("managed context unknown; shell context signed in"));
        assert!(detail.contains("login keychain"));
        assert!(!compare_shell_context(ReadAdapter::Codex));
        assert!(context_diagnostic(ReadAdapter::Codex, Some(true), Some(false)).is_none());
    }
}
