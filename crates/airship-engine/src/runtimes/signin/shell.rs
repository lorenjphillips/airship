use super::ReadAdapter;

pub fn shell_status_script(adapter: ReadAdapter) -> &'static str {
    match adapter {
        ReadAdapter::Antigravity => "printf 'info\n'",
        ReadAdapter::Claude => {
            "value=$(claude auth status --json 2>/dev/null </dev/null); code=$?; case \"$code:$(printf '%s' \"$value\" | tr -d '[:space:]')\" in '0:{'*'\"loggedIn\":true'*'}') printf 'pass\\n';; '0:{'*'\"loggedIn\":false'*'}'|'1:{'*'\"loggedIn\":false'*'}') printf 'warn\\n';; *) printf 'info\\n';; esac"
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
    fn shell_status_reports_only_explicit_claude_states() -> std::io::Result<()> {
        for (body, exit, expected) in [
            ("{\n  \"loggedIn\": true\n}", 0, "pass\n"),
            ("{\n  \"loggedIn\": false\n}", 0, "warn\n"),
            ("{\n  \"loggedIn\": false\n}", 1, "warn\n"),
            ("{\n  \"loggedIn\": true\n}", 1, "info\n"),
            ("{\n  \"loggedIn\": false\n}", 124, "info\n"),
            ("", 1, "info\n"),
        ] {
            let script = format!(
                "claude() {{ printf '%s' '{body}'; return {exit}; }}; {}",
                shell_status_script(ReadAdapter::Claude)
            );
            let output = std::process::Command::new("/bin/sh")
                .args(["-c", &script])
                .stdin(std::process::Stdio::null())
                .output()?;
            assert_eq!(output.stdout, expected.as_bytes(), "{body} {exit}");
        }
        Ok(())
    }

    #[test]
    fn managed_unknown_is_not_replaced_by_shell_sign_in() {
        let detail = context_diagnostic(ReadAdapter::Claude, None, Some(true)).unwrap_or_default();
        assert!(detail.contains("managed context unknown; shell context signed in"));
        assert!(detail.contains("login keychain"));
        assert!(!compare_shell_context(ReadAdapter::Codex));
        assert!(context_diagnostic(ReadAdapter::Codex, Some(true), Some(false)).is_none());
    }
}
