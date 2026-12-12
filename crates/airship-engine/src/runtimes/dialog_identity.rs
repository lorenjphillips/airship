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

const CONTEXT: usize = 96;

fn squash(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars().filter(|symbol| !symbol.is_whitespace())
}

pub(crate) fn stable(
    mut blocked: Blocked,
    lines: &[String],
    heads_menu: impl Fn(&str) -> bool,
) -> Blocked {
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
    let context: String = heading[heading.len().saturating_sub(CONTEXT)..]
        .iter()
        .collect();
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
    use super::super::{claude, codex};

    fn wrapped(frame: &str, width: usize) -> String {
        let mut output = String::new();
        for line in frame.lines() {
            let symbols: Vec<char> = line.chars().collect();
            if symbols.is_empty() {
                output.push('\n');
            }
            for piece in symbols.chunks(width) {
                output.extend(piece);
                output.push('\n');
            }
        }
        output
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
            let command = frame.replace("cargo test", "cargo build");
            for other in [
                dialog(question, &OPTIONS, 0),
                dialog(QUESTION, &reordered, 0),
                dialog(QUESTION, &relabelled, 0),
                dialog(QUESTION, &OPTIONS[..2], 0),
                command,
            ] {
                let changed = detect(&wrapped(&other, 58), 1).ok_or("other dialog missing")?;
                assert_ne!(changed.fingerprint, seen);
            }
        }
        Ok(())
    }
}
