use super::*;

fn composer_rows(text: &str, columns: usize) -> Vec<String> {
    let mut rows = Vec::new();
    for line in text.replace('\t', "        ").split('\n') {
        let mut row = String::new();
        let mut used = 0;
        for character in line.chars() {
            let width = if ('\u{300}'..='\u{36f}').contains(&character) {
                0
            } else if ('\u{2e80}'..='\u{a4cf}').contains(&character)
                || ('\u{1f300}'..='\u{1faff}').contains(&character)
            {
                2
            } else {
                1
            };
            if used + width > columns.saturating_sub(2) {
                rows.push(std::mem::take(&mut row));
                used = 0;
            }
            row.push(character);
            used += width;
        }
        rows.push(row);
    }
    rows
}

fn word_rows(text: &str, columns: usize) -> Vec<String> {
    let mut rows = Vec::new();
    for line in text.split('\n') {
        let mut row = String::new();
        for word in line.split_inclusive(' ') {
            if !row.is_empty() && row.len() + word.trim_end().len() > columns - 3 {
                rows.push(std::mem::take(&mut row));
            }
            row.push_str(word);
        }
        rows.push(row);
    }
    rows
}

pub(crate) fn folder_trust_frame(path: &str, selected: usize) -> String {
    let mut frame = "\x1b[1m  Folder access\x1b[0m\n".to_owned();
    for row in composer_rows(path, 78) {
        frame.push_str(&format!("  \x1b[2m{row:76}\x1b[0m\n"));
    }
    frame.push_str("\n  Trust this folder? Codex can read, edit, and run files here, subject to your\n  permission settings. Folder settings can run code automatically, even\n  without a model request. Continue only if you trust these files. Your trust\n  decision will be saved.\n\n");
    for (index, label) in ["Trust and continue", "Back to Agent Command Center"]
        .into_iter()
        .enumerate()
    {
        if selected == index + 1 {
            frame.push_str(&format!("\x1b[1;7m› {}. {label}\n", index + 1));
        } else {
            frame.push_str(&format!("\x1b[0m  {}. {label}\n", index + 1));
        }
    }
    frame.push_str("\n  \x1b[1menter\x1b[0;2m continue · \x1b[0;1mesc\x1b[0;2m back · \x1b[0;1m⌃c\x1b[0;2m quit\x1b[0m\n");
    frame
}

fn sign_in_frame(emulation: Emulation) -> Option<&'static str> {
    match emulation {
        Emulation::Stub => None,
        Emulation::Claude => Some(include_str!("../fixtures/claude-sign-in.txt")),
        Emulation::Codex => Some(include_str!("../fixtures/codex-sign-in.txt")),
    }
}

impl Tui {
    pub(super) fn draw(&self, output: &mut impl Write) -> io::Result<()> {
        if self.headless {
            return Ok(());
        }
        write!(output, "\x1b[?2004h\x1b[2J\x1b[H")?;
        if let Some(kind) = &self.dialog {
            if kind == "trust" && self.emulation == Emulation::Codex && self.workspace_trust {
                let path = self
                    .trust_path
                    .clone()
                    .unwrap_or_else(|| self.cwd.display().to_string());
                output.write_all(
                    folder_trust_frame(&path, self.selected)
                        .replace('\n', "\r\n")
                        .as_bytes(),
                )?;
                return output.flush();
            }
            if kind == "login"
                && let Some(frame) = sign_in_frame(self.emulation)
            {
                output.write_all(frame.replace('\n', "\r\n").as_bytes())?;
                return output.flush();
            }
            let title = match kind.as_str() {
                "permission" => "Do you want to proceed?",
                "question" => "Which option should I use?",
                "trust" if self.startup_trust && self.emulation == Emulation::Claude => {
                    "Quick safety check: Is this a project you created or one you trust?"
                }
                "trust" => "Trust this folder?",
                "login" => "Not logged in · /login",
                "bypass_confirm" => "Enable bypass permissions?",
                _ => kind,
            };
            writeln!(output, "{title}\r")?;
            let labels = if self.startup_trust && self.emulation == Emulation::Claude {
                ["No, exit", "Yes, I trust this folder"]
            } else if self.emulation == Emulation::Codex && kind == "trust" {
                ["Trust and continue", "Back to Agent Command Center"]
            } else if self.emulation == Emulation::Codex && kind == "question" {
                ["First", "Second"]
            } else {
                ["Yes, proceed", "No, cancel"]
            };
            for (index, label) in labels.iter().enumerate() {
                if self.startup_trust && self.emulation == Emulation::Claude {
                    writeln!(
                        output,
                        "{} {label}\r",
                        if self.selected == index + 1 {
                            "❯"
                        } else {
                            " "
                        }
                    )?;
                    continue;
                }
                writeln!(
                    output,
                    "{} {}. {label}\r",
                    if self.selected == index + 1 {
                        if self.emulation == Emulation::Codex {
                            "›"
                        } else {
                            "❯"
                        }
                    } else {
                        " "
                    },
                    index + 1
                )?;
            }
            writeln!(
                output,
                "{}\r",
                if self.emulation == Emulation::Codex {
                    "enter continue · esc quit"
                } else {
                    "Enter to confirm · Esc to cancel"
                }
            )?;
            if kind == "question" {
                writeln!(output, "↑/↓ to navigate questions · Type your answer\r")?;
            }
        } else if self.state["status"] == "busy" && !self.render_busy {
            writeln!(output, "• Working (esc to interrupt)\r")?;
        } else {
            if let Some(last) = self.state["last_message"]
                .as_str()
                .filter(|text| !text.is_empty())
            {
                writeln!(
                    output,
                    "{} {last}\r",
                    if self.emulation == Emulation::Codex {
                        "•"
                    } else {
                        "●"
                    }
                )?;
            }
            if self.render_busy && self.emulation != Emulation::Codex {
                writeln!(output, "• Working (esc to interrupt)\r")?;
            }
            let draft: String = if self.render_torn {
                "transitional frame".into()
            } else if self.render_pending {
                String::new()
            } else {
                let text = self.state["draft"].as_str().unwrap_or("");
                text.chars()
                    .take(self.render_prefix.unwrap_or(usize::MAX))
                    .collect()
            };
            if self.placeholder_version > 0 {
                writeln!(output, "Startup notice {}\r", self.placeholder_version)?;
            }
            let marker = if self.emulation == Emulation::Codex {
                "›"
            } else {
                "❯"
            };
            let separator = if self.emulation == Emulation::Claude {
                '\u{a0}'
            } else {
                ' '
            };
            let marker = if self.emulation == Emulation::Codex {
                format!("\x1b[1m{marker}\x1b[0m")
            } else {
                marker.to_string()
            };
            let bordered = self.emulation == Emulation::Codex
                && std::env::var("AIRSHIP_STUB_CODEX_BORDERED").as_deref() == Ok("true");
            if bordered {
                write!(output, "{}\r\n", "─".repeat(self.columns))?;
            }
            if self.collapse_paste && !draft.is_empty() && self.render_prefix.is_none() {
                let summary = if self.emulation == Emulation::Codex {
                    format!("[Pasted Content {} chars]", draft.chars().count())
                } else {
                    let breaks = draft.bytes().filter(|byte| *byte == b'\n').count();
                    if breaks == 0 {
                        "[Pasted text #1]".into()
                    } else {
                        format!("[Pasted text #1 +{breaks} lines]")
                    }
                };
                write!(output, "{marker}{separator}{summary}\r\n")?;
            } else if draft.is_empty() {
                let placeholder = match self.placeholder_version {
                    1 => "Try a suggested task",
                    2 => "Ask about this workspace",
                    _ if self.emulation == Emulation::Codex => "Ask Codex to do anything",
                    _ => "Try a synthetic prompt",
                };
                let (cursor, rest) = placeholder.split_at(1);
                let style = ["2m", "7m"][usize::from(self.emulation == Emulation::Claude)];
                write!(
                    output,
                    "{marker}{separator}\x1b[{style}{cursor}\x1b[0;2m{rest}\x1b[0m\r\n"
                )?;
            } else {
                let rows = if self.composer_rows == usize::MAX {
                    composer_rows(&draft, self.columns)
                } else {
                    word_rows(&draft, self.columns)
                };
                let hidden = rows.len().saturating_sub(self.composer_rows);
                let marked = hidden == 0 || self.emulation == Emulation::Codex;
                let arrow = if hidden > 0 { "\x1b[2m↑\x1b[0m" } else { "" };
                if !marked {
                    let label = format!("─── ↑ {hidden} more ");
                    let name = self.name.as_ref().map(|name| format!(" {name} ─"));
                    let name = name.unwrap_or_default();
                    let width = self.columns.saturating_sub(name.chars().count());
                    write!(output, "{label:─<width$}{name}\r\n")?;
                }
                for (index, row) in rows[hidden..].iter().enumerate() {
                    if index == 0 && marked {
                        write!(output, "{marker}{separator}{row}{arrow}\r\n")?;
                    } else {
                        write!(output, "  {row}\r\n")?;
                    }
                }
            }
            if bordered {
                write!(
                    output,
                    "{}\r\n  fixture-model high · ~/workspace\r\n  ← for agents · ? for shortcuts     ⚠ 3 warnings · f2 to view\r\n",
                    "─".repeat(self.columns)
                )?;
            } else if self.emulation == Emulation::Codex {
                if self.render_busy {
                    write!(
                        output,
                        "\r\n  fixture-model high · /fixture/workspace\r\n  tab to queue message\r\n"
                    )?;
                } else if self.state["received"].as_u64().unwrap_or(0) > 0 && self.columns >= 60 {
                    write!(
                        output,
                        "\r\n  \x1b[38;5;223mfixture-model xhigh\x1b[39m · \x1b[38;5;151m~/workspace\x1b[39m · \x1b[38;5;225mReturn FIXTURE…\r\n\x1b[39m  \x1b[1m?\x1b[0m for shortcuts     ⚠ \x1b[38;5;179m3 warnings\x1b[39m · \x1b[1mf2\x1b[0m to view\r\n"
                    )?;
                } else if draft.is_empty() {
                    write!(
                        output,
                        "\r\n  fixture-model xhigh · /fixture/workspace\r\n  ? for shortcuts\r\n"
                    )?;
                } else {
                    let status = if self.columns < 60 {
                        "fixture · /work"
                    } else {
                        "fixture-model high · /fixture/workspace"
                    };
                    write!(
                        output,
                        "\r\n  \x1b[38;5;223m{status}\x1b[39m\r\n{}⚠ \x1b[38;5;179m2 warnings\x1b[39m · \x1b[1mf2\x1b[0m to view\r\n",
                        " ".repeat(self.columns.saturating_sub(25))
                    )?;
                }
            } else if self.emulation == Emulation::Claude {
                let hint = if self.collapse_paste && !draft.is_empty() {
                    "  paste again to expand"
                } else if self.collapse_paste && self.placeholder_version > 0 {
                    "  ● high · /effort"
                } else {
                    "? for shortcuts"
                };
                write!(output, "{}\r\n{hint}\r\n", "─".repeat(self.columns))?;
            }
        }
        output.flush()
    }
}
