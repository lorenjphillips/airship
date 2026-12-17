use super::{Blocked, ReadAdapter, claude, codex};

impl ReadAdapter {
    pub fn dialog_position(self, frame: &str, count: usize) -> Option<usize> {
        (1..=count.min(32)).find(|choice| self.dialog_key(frame, *choice) == Some("Enter"))
    }
    pub fn interrupt_complete(self, frame: &str) -> bool {
        let (busy, marker) = match self {
            Self::Antigravity => return false,
            Self::Claude => (claude::screen::busy(frame), "❯"),
            Self::Codex => (codex::screen::busy(frame), "›"),
        };
        !busy
            && frame
                .lines()
                .rev()
                .take(25)
                .any(|line| line.trim_start().starts_with(marker))
    }
    pub fn dialog_key(self, frame: &str, choice: usize) -> Option<&'static str> {
        match self {
            Self::Antigravity => None,
            Self::Claude => claude::screen::dialog_key(frame, choice),
            Self::Codex => codex::screen::dialog_key(frame, choice),
        }
    }
}

fn row(line: &str) -> &str {
    line.trim()
        .trim_matches(['│', '┃', '║', '╭', '╮', '╰', '╯', '┌', '┐', '└', '┘', ' '])
        .trim()
}

pub(super) fn layout_lines(screen: &str) -> Vec<String> {
    let mut lines: Vec<_> = screen
        .lines()
        .rev()
        .map(row)
        .filter(|s| s.chars().any(char::is_alphanumeric) || s.starts_with(['❯', '›', '>']))
        .take(24)
        .map(str::to_owned)
        .collect();
    lines.reverse();
    lines
}

fn squash(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars().filter(|symbol| !symbol.is_whitespace())
}

fn short_context(blocked: &Blocked, lines: &[String], heads_menu: impl Fn(&str) -> bool) -> String {
    const CONTEXT: usize = 96;
    let mut menu = lines
        .iter()
        .rposition(|line| heads_menu(line))
        .filter(|_| !blocked.options.is_empty());
    while let Some(index) = menu
        && index > 0
        && heads_menu(&lines[index - 1])
    {
        menu = Some(index - 1);
    }
    let heading: Vec<char> = match menu {
        Some(index) => lines[..index]
            .iter()
            .flat_map(|line| squash(line))
            .collect(),
        None => squash(&blocked.text).collect(),
    };
    heading[heading.len().saturating_sub(CONTEXT)..]
        .iter()
        .collect()
}

pub const DIALOG_REVIEW_CHARS: usize = 4000;

fn permission_context(screen: &str, heads_menu: impl Fn(&str) -> bool) -> Option<&str> {
    let mut start = screen.len();
    let mut lines = screen
        .split_inclusive('\n')
        .rev()
        .inspect(|line| start -= line.len());
    lines.find(|line| heads_menu(row(line)))?;
    let question = lines.next()?;
    let prompt = row(question);
    let command = lines.next()?;
    let body = row(command);
    if body.is_empty()
        || body.ends_with(['?', '…'])
        || body.ends_with("...")
        || body.chars().all(|c| "─━═".contains(c))
        || matches!(body, "Shell command" | "Bash command")
    {
        return None;
    }
    let compact = prompt == "Allow this command?"
        && command
            .strip_prefix("Run ")
            .is_some_and(|rest| !rest.trim().is_empty());
    let mut length = command.len() + question.len();
    if !compact {
        let title = lines.next()?;
        length += title.len();
        let heading = row(title);
        if !matches!(heading, "Shell command" | "Bash command")
            || !(matches!(prompt, "Allow this command?" | "Allow command?")
                || prompt.starts_with("Do you want to ") && prompt.ends_with('?'))
        {
            return None;
        }
    }
    let tail = &screen[start..];
    let request = &tail[..length];
    if tail.chars().take(DIALOG_REVIEW_CHARS + 1).count() > DIALOG_REVIEW_CHARS
        || request.contains(['…', '\u{fffd}'])
    {
        return None;
    }
    Some(request.trim_end())
}

pub(super) fn stable(
    mut blocked: Blocked,
    lines: &[String],
    screen: &str,
    heads_menu: impl Fn(&str) -> bool,
) -> Blocked {
    if blocked.kind == "question"
        && blocked.options.iter().any(|label| {
            label.starts_with("Yes, proceed") || label.starts_with("Yes, just this once")
        })
    {
        blocked.kind = "permission".into();
    }
    let context = if blocked.kind == "permission" {
        match permission_context(screen, heads_menu) {
            Some(request) => request.to_owned(),
            None => {
                blocked.options.clear();
                blocked.text.clone()
            }
        }
    } else {
        short_context(&blocked, lines, heads_menu)
    };
    let options: Vec<String> = blocked
        .options
        .iter()
        .map(|option| squash(option).collect())
        .collect();
    blocked.fingerprint = super::claude::screen::sha1(
        format!("{}\0{context}\0{}", blocked.kind, options.join("\0")).as_bytes(),
    );
    blocked
}

#[cfg(test)]
mod tests {
    use super::super::{ReadAdapter, claude, codex};

    const PERMISSIONS: [(ReadAdapter, &str); 2] = [
        (
            ReadAdapter::Claude,
            include_str!("../../tests/fixtures/runtimes/screens/claude/permission.json"),
        ),
        (
            ReadAdapter::Codex,
            include_str!("../../tests/fixtures/runtimes/screens/codex/permission.json"),
        ),
    ];

    #[test]
    fn permission_requires_the_command_above_the_question() -> Result<(), Box<dyn std::error::Error>>
    {
        for (adapter, fixture) in PERMISSIONS {
            let data: serde_json::Value = serde_json::from_str(fixture)?;
            let frame = data["screen"].as_str().ok_or("screen")?;
            let (_, missing) = frame.split_once('\n').ok_or("command")?;
            for prefix in [
                "",
                "Building\n",
                "Which build?\n",
                "Shell command\n",
                "Bash command\n  \n",
            ] {
                let screen = format!("{prefix}{missing}");
                let blocked = adapter.move_blocked(&screen, 1).ok_or("permission")?;
                assert_eq!(blocked.kind, "permission");
                assert!(blocked.options.is_empty(), "{screen}");
                assert_eq!(adapter.dialog_key(&screen, 1), None);
                assert_eq!(adapter.dialog_key(&screen, 2), None);
            }
        }
        Ok(())
    }

    #[test]
    fn earlier_output_is_outside_the_permission_request() -> Result<(), Box<dyn std::error::Error>>
    {
        for (adapter, fixture) in PERMISSIONS {
            let data: serde_json::Value = serde_json::from_str(fixture)?;
            let frame = data["screen"].as_str().ok_or("screen")?;
            let seen = adapter.move_blocked(frame, 1).ok_or("permission")?;
            assert_eq!(seen.options.len(), 2);
            for prefix in [
                "Building…",
                "1. Old output",
                "Which build?",
                "Type your answer",
                &"x".repeat(4000),
            ] {
                let screen = format!("{prefix}\n{frame}");
                let current = adapter.move_blocked(&screen, 2).ok_or("permission")?;
                assert_eq!(current.options, seen.options);
                assert_eq!(current.fingerprint, seen.fingerprint);
                assert_eq!(adapter.dialog_key(&screen, 1), Some("Enter"));
            }
        }
        Ok(())
    }

    #[test]
    fn a_command_newline_is_not_a_soft_wrap() -> Result<(), &'static str> {
        for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
            let single = dialog("Do you want to proceed?", &OPTIONS, 0)
                .replace("cargo test --workspace --all-targets", "echo hello  pwd");
            let seen = adapter.move_blocked(&single, 1).ok_or("permission")?;
            assert_eq!(seen.options, OPTIONS);
            let multiple = single.replace("hello  pwd", "hello\n  pwd");
            let changed = adapter.move_blocked(&multiple, 2).ok_or("permission")?;
            assert_ne!(changed.fingerprint, seen.fingerprint);
            assert!(changed.options.is_empty());
            assert_eq!(adapter.dialog_key(&multiple, 1), None);
        }
        Ok(())
    }

    fn wrapped(frame: &str, width: u16) -> String {
        let mut parser = vt100::Parser::new(64, width, 0);
        parser.process(frame.replace('\n', "\r\n").as_bytes());
        parser.screen().contents()
    }

    fn dialog(question: &str, options: &[&str], selected: usize) -> String {
        let mut frame = format!(
            "Earlier output that stays on screen\nShell command\n  cargo test --workspace --all-targets\n{question}\n"
        );
        for (index, option) in options.iter().enumerate() {
            let pointer = if index == selected { "❯" } else { " " };
            frame.push_str(&format!("{pointer} {}. {option}\n", index + 1));
        }
        frame.push_str("Esc to cancel\n");
        frame
    }

    const QUESTION: &str =
        "Do you want to run this synthetic command in the fixture workspace now?";
    const OPTIONS: [&str; 3] = [
        "Yes, proceed",
        "Yes, and do not ask again for commands like this one in this session",
        "No, and tell the agent what to do differently",
    ];

    #[test]
    fn permission_covers_the_whole_command_across_reflow() -> Result<(), &'static str> {
        for detect in [claude::screen::detect, codex::screen::detect] {
            for count in [9, 90] {
                let frame = dialog("Do you want to proceed?", &OPTIONS, 0).replace(
                    "cargo test --workspace --all-targets",
                    &format!("alpha {}", "example-file ".repeat(count)),
                );
                let seen = detect(&frame, 1).ok_or("permission missing")?;
                assert_eq!(seen.kind, "permission");
                assert_eq!(seen.options, OPTIONS);
                for width in [44, 72, 120] {
                    let moved = frame
                        .replace("Earlier output that stays on screen\n", "")
                        .replace("❯ 1.", "  1.")
                        .replace("  2.", "❯ 2.");
                    let narrow = detect(&wrapped(&moved, width), 2).ok_or("redraw missing")?;
                    assert_eq!(seen.fingerprint, narrow.fingerprint, "width {width}");
                    let changed = moved.replace("alpha", "bravo");
                    let next = detect(&wrapped(&changed, width), 3).ok_or("change missing")?;
                    assert_eq!(next.kind, "permission");
                    assert_eq!(next.options, narrow.options);
                    assert_ne!(next.fingerprint, narrow.fingerprint, "width {width}");
                }
            }
        }
        Ok(())
    }

    #[test]
    fn incomplete_permission_stays_blocked_without_keys() -> Result<(), &'static str> {
        for (adapter, detect) in [
            (
                super::ReadAdapter::Claude,
                claude::screen::detect as fn(&str, i64) -> _,
            ),
            (super::ReadAdapter::Codex, codex::screen::detect),
        ] {
            let long = format!(
                "Shell command\n  alpha {}\nDo you want to proceed?\n",
                "x".repeat(4000)
            );
            for heading in [
                "",
                "Do you want to proceed?\n",
                "Shell command\nDo you want to proceed?\n",
                "Shell command\n  alpha …\nDo you want to proceed?\n",
                "Shell command\n  alpha ...\nDo you want to proceed?\n",
                &long,
            ] {
                let frame = format!("{heading}❯ 1. Yes, proceed\n  2. No, cancel\nEsc to cancel\n");
                let found = detect(&frame, 1).ok_or("permission missing")?;
                assert_eq!(found.kind, "permission");
                assert!(found.options.is_empty());
                assert_eq!(adapter.dialog_key(&frame, 1), None);
                assert_eq!(adapter.dialog_key(&frame, 2), None);
            }
        }
        Ok(())
    }

    #[test]
    fn one_dialog_keeps_its_fingerprint_at_every_width() -> Result<(), &'static str> {
        let frame = dialog(QUESTION, &OPTIONS, 0);
        for detect in [claude::screen::detect, codex::screen::detect] {
            let wide = detect(&wrapped(&frame, 120), 1).ok_or("wide dialog missing")?;
            assert_eq!(wide.options.len(), 3);
            for width in [100, 72, 58, 44] {
                let narrow = detect(&wrapped(&frame, width), 2).ok_or("narrow dialog missing")?;
                assert_eq!(narrow.kind, wide.kind, "width {width}");
                assert_eq!(narrow.fingerprint, wide.fingerprint, "width {width}");
            }
            let moved = detect(&dialog(QUESTION, &OPTIONS, 2), 3).ok_or("moved dialog missing")?;
            assert_eq!(moved.fingerprint, wide.fingerprint);
        }
        Ok(())
    }

    #[test]
    fn another_dialog_gets_another_fingerprint() -> Result<(), &'static str> {
        let frame = dialog(QUESTION, &OPTIONS, 0);
        for detect in [claude::screen::detect, codex::screen::detect] {
            let seen = detect(&frame, 1).ok_or("dialog missing")?.fingerprint;
            let question =
                "Do you want to remove this synthetic file from the fixture workspace now?";
            let reordered = [OPTIONS[0], OPTIONS[2], OPTIONS[1]];
            let relabelled = [OPTIONS[0], OPTIONS[1], "No"];
            for other in [
                dialog(question, &OPTIONS, 0),
                dialog(QUESTION, &reordered, 0),
                dialog(QUESTION, &relabelled, 0),
                dialog(QUESTION, &OPTIONS[..2], 0),
                frame.replace("cargo test", "cargo build"),
                frame.replace("cargo test", "cargotest"),
            ] {
                let changed = detect(&wrapped(&other, 58), 1).ok_or("other dialog missing")?;
                assert_ne!(changed.fingerprint, seen);
            }
        }
        Ok(())
    }
}
