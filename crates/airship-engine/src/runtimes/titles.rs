use super::{ReadAdapter, ReadInput, Reader};
use serde_json::Value;
#[cfg(test)]
use serde_json::json;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;

impl Reader {
    pub fn title(&self, input: &ReadInput<'_>) -> Option<String> {
        let session = input.expected_session?;
        match self {
            Self::Antigravity => None,
            Self::Claude { reader, .. } => reader
                .parser
                .title
                .clone()
                .or_else(|| reader.parser.custom_title_seen.then(String::new)),
            Self::Codex { .. } => index_title(input.config, session),
        }
    }
}

fn index_title(config: &std::path::Path, session: &str) -> Option<String> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NONBLOCK | nix::libc::O_NOFOLLOW)
        .open(config.join("session_index.jsonl"))
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let size = file.metadata().ok()?.len();
    let start = size.saturating_sub(64 * 1024);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = String::new();
    file.take(64 * 1024).read_to_string(&mut bytes).ok()?;
    let mut lines = bytes.lines();
    if start > 0 {
        lines.next();
    }
    lines
        .rev()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|record| record["id"].as_str() == Some(session))
        .and_then(|record| match record.get("thread_name") {
            Some(Value::String(title)) => Some(crate::titles::candidate(title).unwrap_or_default()),
            Some(Value::Null) => Some(String::new()),
            _ => None,
        })
}

impl ReadAdapter {
    pub fn retained_title(
        self,
        env: &std::collections::BTreeMap<String, String>,
        session: &str,
    ) -> Option<String> {
        match self {
            Self::Antigravity => None,
            Self::Codex => index_title(std::path::Path::new(env.get("CODEX_HOME")?), session),
            Self::Claude => None,
        }
    }

    pub fn record_title(self, record: &Value, custom_seen: &mut bool) -> Option<Option<String>> {
        match self {
            Self::Antigravity => None,
            Self::Claude => match record["type"].as_str() {
                Some("custom-title")
                    if record["customTitle"]
                        .as_str()
                        .is_some_and(crate::titles::placeholder) =>
                {
                    None
                }
                Some("custom-title") => {
                    *custom_seen = true;
                    Some(
                        record["customTitle"]
                            .as_str()
                            .and_then(crate::titles::candidate),
                    )
                }
                Some(kind @ ("summary" | "ai-title")) if !*custom_seen => {
                    let field = if kind == "summary" { kind } else { "aiTitle" };
                    Some(record[field].as_str().and_then(crate::titles::candidate))
                }
                _ => None,
            },
            Self::Codex => None,
        }
    }

    pub fn title_command(self) -> Option<Vec<String>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn codex_index_uses_the_latest_matching_name() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-native-title-{}",
            crate::operations::random_hex(12)?
        ));
        std::fs::create_dir(&root)?;
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            std::fs::write(
                root.join("session_index.jsonl"),
                "{\"id\":\"synthetic\",\"thread_name\":\"Old name\"}\n{\"id\":\"other\",\"thread_name\":\"Other conversation\"}\n{\"id\":\"synthetic\",\"thread_name\":\"Improve result ordering\"}\n",
            )?;
            assert_eq!(
                index_title(&root, "synthetic").as_deref(),
                Some("Improve result ordering")
            );
            assert!(index_title(&root, "missing").is_none());
            Ok(())
        })();
        std::fs::remove_dir_all(root)?;
        result
    }

    #[test]
    fn native_titles_are_session_scoped_and_sanitized() {
        let mut parser = crate::runtimes::claude::transcript::Parser::new("synthetic-session");
        parser.feed(&json!({"type":"ai-title","sessionId":"synthetic-session","aiTitle":"Rank search results"}), 0);
        assert_eq!(parser.title.as_deref(), Some("Rank search results"));
        assert!(!parser.custom_title_seen);
        parser.feed(&json!({"type":"custom-title","sessionId":"synthetic-session","customTitle":"Improve search result ranking"}), 0);
        assert_eq!(
            parser.title.as_deref(),
            Some("Improve search result ranking")
        );
        parser.feed(&json!({"type":"ai-title","sessionId":"synthetic-session","aiTitle":"Generated after a native rename"}), 0);
        assert_eq!(
            parser.title.as_deref(),
            Some("Improve search result ranking")
        );
        parser.feed(&json!({"type":"custom-title","sessionId":"synthetic-session","customTitle":"Renamed native conversation"}), 1);
        parser.feed(&json!({"type":"summary","sessionId":"synthetic-session","summary":"Lesser priority summary"}), 2);
        assert_eq!(parser.title.as_deref(), Some("Renamed native conversation"));
        parser.feed(
            &json!({"type":"custom-title","sessionId":"synthetic-session","customTitle":""}),
            3,
        );
        assert!(parser.title.is_none());
        assert!(parser.custom_title_seen);
        let mut other = crate::runtimes::claude::transcript::Parser::new("synthetic-session");
        other.feed(&json!({"type":"custom-title","sessionId":"another-session","customTitle":"Wrong conversation"}), 0);
        assert!(other.title.is_none());
        let mut secret = crate::runtimes::claude::transcript::Parser::new("synthetic-session");
        secret.feed(&json!({"type":"custom-title","sessionId":"synthetic-session","customTitle":"sk-synthetic-secret-token"}), 0);
        assert!(secret.title.is_none());
    }

    #[test]
    fn a_generated_unit_name_never_hides_the_native_title() {
        let mut parser = crate::runtimes::claude::transcript::Parser::new("session");
        parser.feed(
            &json!({"type":"custom-title","sessionId":"session","customTitle":"sample-1a2b3c"}),
            0,
        );
        assert!(parser.title.is_none());
        assert!(!parser.custom_title_seen);
        parser.feed(
            &json!({"type":"ai-title","sessionId":"session","aiTitle":"Rank search results"}),
            1,
        );
        assert_eq!(parser.title.as_deref(), Some("Rank search results"));
        parser.feed(
            &json!({"type":"custom-title","sessionId":"session","customTitle":"release-lead"}),
            2,
        );
        assert_eq!(parser.title.as_deref(), Some("release-lead"));
    }

    #[test]
    fn generated_requests_fail_closed_for_every_adapter() {
        assert!(ReadAdapter::Claude.title_command().is_none());
        assert!(ReadAdapter::Codex.title_command().is_none());
        let stub = crate::runtimes::stub::Stub {
            executable: std::path::PathBuf::from("/synthetic/runtime"),
        };
        assert!(crate::runtimes::RuntimeRead::title_command(&stub).is_none());
    }
}
