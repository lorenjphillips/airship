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
