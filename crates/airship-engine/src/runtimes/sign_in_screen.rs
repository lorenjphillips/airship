use super::{
    AdapterError, ReadAdapter,
    claude::screen::{option, pointer},
    dialog_identity::layout_lines,
};
use crate::moves::{session::error, sign_in::SCREEN};

const CLAUDE: Menu = Menu {
    heading: "Claude Code can be used with your Claude subscription or billed based on API usage through your Console account. Select login method:",
    choices: [
        "Claude account with subscription",
        "Anthropic Console account",
    ],
};
const CODEX: Menu = Menu {
    heading: "Welcome to Codex, OpenAI's command-line coding agent Choose how you want to use Codex.",
    choices: ["Sign in with ChatGPT", "Sign in with Device Code"],
};

struct Menu {
    heading: &'static str,
    choices: [&'static str; 2],
}

impl Menu {
    fn fills(&self, lines: &[String]) -> bool {
        let Some(first) = lines
            .iter()
            .rposition(|line| option(line).is_some_and(|(number, _)| number == 1))
        else {
            return false;
        };
        let (heading, rows) = lines.split_at(first);
        let choices: Vec<_> = rows.iter().filter_map(|row| option(row)).collect();
        let last = rows.iter().rposition(|row| option(row).is_some());
        heading.join(" ").ends_with(self.heading)
            && choices
                .iter()
                .map(|(number, _)| *number)
                .eq(1..=choices.len())
            && choices.len() >= self.choices.len()
            && self
                .choices
                .iter()
                .zip(&choices)
                .all(|(expected, (_, label))| {
                    label
                        .strip_prefix(expected)
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with(" · "))
                })
            && rows.iter().filter(|row| pointer(row).is_some()).count() == 1
            && rows
                .iter()
                .any(|row| pointer(row).is_some() && option(row).is_some())
            && last.is_some_and(|last| rows.len() - last <= 3)
    }
}

impl ReadAdapter {
    pub fn sign_in_screen(self, frame: &str) -> bool {
        match self {
            Self::Antigravity => false,
            Self::Claude => {
                CLAUDE.fills(&layout_lines(&super::claude::screen::visible(frame, false)))
            }
            Self::Codex => CODEX.fills(&layout_lines(&super::codex::screen::visible(frame, false))),
        }
    }

    pub fn sign_in_blocked(self, frame: &str, now: i64) -> Option<AdapterError> {
        if self.sign_in_screen(frame) {
            return Some(error(SCREEN));
        }
        self.move_blocked(frame, now)
            .filter(|blocked| blocked.kind == "login")
            .map(|_| error("resumed session has not shown its input box"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLAUDE_FRAME: &str =
        include_str!("../../../airship-fake-runtime/src/fixtures/claude-sign-in.txt");
    const CODEX_FRAME: &str =
        include_str!("../../../airship-fake-runtime/src/fixtures/codex-sign-in.txt");

    #[test]
    fn a_sign_in_menu_counts_only_while_it_is_the_whole_screen() {
        for (adapter, frame, composer) in [
            (ReadAdapter::Claude, CLAUDE_FRAME, "❯ "),
            (ReadAdapter::Codex, CODEX_FRAME, "› "),
        ] {
            assert!(adapter.sign_in_screen(frame));
            let found = adapter.move_blocked(frame, 1).map(|blocked| blocked.kind);
            assert_eq!(found.as_deref(), Some("login"));
            let quoted = frame.replace("❯ 1.", "  1.").replace("> 1.", "  1.");
            for text in [
                format!("{frame}\n{composer}\n"),
                format!("{frame}\nThat menu\nmeans the\naccount is\nsigned out.\n"),
                quoted,
                frame
                    .replace("Console account.", "account.")
                    .replace("Welcome", "Back"),
            ] {
                assert!(!adapter.sign_in_screen(&text), "{text}");
            }
        }
    }

    #[test]
    fn an_old_sign_in_error_in_the_conversation_does_not_block_a_move() {
        for (adapter, line, composer) in [
            (
                ReadAdapter::Claude,
                "⎿ Not logged in · Please run /login",
                "❯ ",
            ),
            (ReadAdapter::Codex, "■ Not logged in", "› "),
        ] {
            let ready = format!("{line}\n{composer}\n");
            assert!(adapter.sign_in_blocked(&ready, 1).is_none());
            assert!(adapter.move_blocked(&ready, 1).is_none());
            let drawing = adapter.sign_in_blocked(line, 1).map(|error| error.message);
            assert!(drawing.is_some_and(|message| !message.starts_with(SCREEN)));
        }
    }
}
