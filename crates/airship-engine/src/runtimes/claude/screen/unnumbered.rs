use super::{footer, option, pointer};

pub(super) fn trust_label(line: &str) -> bool {
    matches!(
        pointer(line).unwrap_or(line),
        "No, exit" | "Yes, I trust this folder"
    )
}

pub(super) fn unnumbered_trust(lines: &[String]) -> &[String] {
    let Some(selected) = lines
        .iter()
        .rposition(|s| pointer(s).is_some() && trust_label(s))
    else {
        return &[];
    };
    let start = if selected > 0 && trust_label(&lines[selected - 1]) {
        selected - 1
    } else {
        selected
    };
    if start + 2 >= lines.len()
        || !trust_label(&lines[start + 1])
        || pointer(&lines[start]).unwrap_or(&lines[start])
            == pointer(&lines[start + 1]).unwrap_or(&lines[start + 1])
        || lines[start..start + 2]
            .iter()
            .filter(|s| pointer(s).is_some())
            .count()
            != 1
        || !lines[start + 2..].iter().all(|s| footer(s))
    {
        return &[];
    }
    &lines[start..]
}

pub(super) struct UnnumberedQuestion {
    pub(super) title: String,
    pub(super) body: Vec<String>,
    pub(super) options: Vec<String>,
    pub(super) selected: usize,
}

fn message(text: &str) -> bool {
    text.starts_with(['⏺', '●', '⎿', '❯', '›', '>'])
}

fn border(text: &str) -> bool {
    text.starts_with(['╭', '┌', '╰', '└'])
        || text.starts_with("───")
        || !text.is_empty() && text.chars().all(|c| "╭╮┌┐─━═▔".contains(c))
}

fn logo(text: &str) -> bool {
    text.starts_with(['▐', '▛', '▜', '▌', '▝', '▘', '▗', '▖', '▟', '▙'])
}

fn may_wrap(rows: &[(usize, &str)], widest: usize) -> bool {
    const PADDING: usize = 4;
    let [(indent, text), (_, next)] = rows else {
        return false;
    };
    let word = next.split_whitespace().next().unwrap_or_default();
    indent + text.chars().count() + 1 + word.chars().count() + PADDING > widest
}

pub(super) fn unnumbered_question(screen: &str) -> Option<UnnumberedQuestion> {
    let rows: Vec<(usize, &str)> = screen
        .lines()
        .map(|line| {
            let line = line.trim_end();
            let line = line.strip_prefix('│').unwrap_or(line);
            let line = line.strip_suffix('│').unwrap_or(line).trim_end();
            let text = line.trim_start();
            (line.chars().count() - text.chars().count(), text)
        })
        .collect();
    let confirm = rows
        .iter()
        .rposition(|(_, text)| text.to_lowercase().starts_with("enter to confirm"))?;
    if rows[confirm..]
        .iter()
        .any(|(_, text)| text.starts_with(['─', '━']))
    {
        return None;
    }
    let hints = rows[confirm..]
        .iter()
        .flat_map(|(_, text)| text.split_whitespace())
        .filter(|word| !word.chars().all(|c| "╰╯└┘─━".contains(c)))
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    if !["cancel", "close", "exit"]
        .iter()
        .any(|action| hints == format!("enter to confirm · esc to {action}"))
    {
        return None;
    }
    let pointed = rows[..confirm]
        .iter()
        .rposition(|(_, text)| pointer(text).is_some_and(|label| !label.is_empty()))?;
    let (margin, text) = rows[pointed];
    let marker = text.chars().next()?.len_utf8();
    let column = margin + 1 + text[marker..].chars().take_while(|c| *c == ' ').count();
    let belongs = |(indent, text): &(usize, &str)| !text.is_empty() && *indent >= column;
    let start = pointed
        - rows[..pointed]
            .iter()
            .rev()
            .take_while(|row| belongs(row))
            .count();
    let end = pointed
        + 1
        + rows[pointed + 1..confirm]
            .iter()
            .take_while(|row| belongs(row))
            .count();
    if rows[end..confirm].iter().any(|(_, text)| !text.is_empty()) {
        return None;
    }
    let widest = screen
        .lines()
        .map(|line| line.trim_end().chars().count())
        .max()?;
    let mut options: Vec<String> = Vec::new();
    let mut selected = 0;
    let mut ambiguous = false;
    for (index, (indent, text)) in rows.iter().enumerate().take(end).skip(start) {
        if index == pointed {
            options.push(pointer(text)?.into());
            selected = options.len();
        } else if *indent == column {
            ambiguous |= index > start && may_wrap(&rows[index - 1..=index], widest);
            options.push((*text).into());
        } else {
            let label = options.last_mut()?;
            label.push(' ');
            label.push_str(text);
        }
    }
    let trust_pair = matches!(options.as_slice(), [first, second]
        if first != second && trust_label(first) && trust_label(second));
    if options.len() < 2 || trust_pair || options.iter().any(|label| option(label).is_some()) {
        return None;
    }
    if ambiguous {
        options.clear();
    }
    let top = rows[..start]
        .iter()
        .rposition(|(indent, text)| message(text) || *indent < 2 && border(text) || logo(text));
    if top.is_some_and(|top| rows[top].1.trim_start_matches('─').starts_with(" ↑ ")) {
        return None;
    }
    let quoting = top.is_some_and(|top| message(rows[top].1));
    if (quoting || top.is_none()) && margin >= 2 {
        return None;
    }
    let body: Vec<&str> = rows[top.map_or(0, |top| top + 1)..start]
        .iter()
        .skip_while(|(indent, text)| text.is_empty() || quoting && *indent >= 2)
        .map(|(_, text)| *text)
        .collect();
    let mut paragraphs = body
        .split(|text| text.is_empty())
        .filter(|rows| !rows.is_empty())
        .map(|rows| rows.join(" "));
    let mut title = paragraphs.next()?;
    if title.ends_with(':')
        && let Some(subject) = paragraphs.next()
    {
        title = format!("{title} {subject}");
    }
    Some(UnnumberedQuestion {
        title,
        body: body.into_iter().map(String::from).collect(),
        options,
        selected,
    })
}

#[cfg(test)]
mod tests {
    use super::super::*;

    fn screen(fixture: &str) -> Result<String, Box<dyn std::error::Error>> {
        let fixture: Value = serde_json::from_str(fixture)?;
        Ok(fixture["screen"].as_str().ok_or("screen missing")?.into())
    }

    #[test]
    fn unnumbered_questions_need_an_answer() -> Result<(), Box<dyn std::error::Error>> {
        let directory = screen(include_str!(
            "../../../../tests/fixtures/runtimes/screens/claude/question--new-directory.json"
        ))?;
        let autocompact = screen(include_str!(
            "../../../../tests/fixtures/runtimes/screens/claude/question--autocompact.json"
        ))?;
        for (frame, title, options) in [
            (
                &directory,
                "Adding a new directory: /fixture/project",
                &["No, start without it", "Yes, add it"][..],
            ),
            (
                &autocompact,
                "Autocompact now defaults to 400k tokens",
                &["Apply (all models)", "Apply (Opus 5.6 only)", "Keep 1M"][..],
            ),
        ] {
            let mut prints = Vec::new();
            for shown in [
                frame.clone(),
                format!("⏺ All done.\n  1. Earlier step\n\n{frame}"),
                format!("⏺ All done.\n\n────────────\n{frame}"),
            ] {
                let observation = observe(
                    &PaneEvidence {
                        frame: &shown,
                        running: true,
                        record: None,
                        records: &[],
                        recent: false,
                        now: 100,
                    },
                    &serde_json::json!({"state":"idle"}),
                );
                assert_eq!(observation.activity, "needs_you", "{shown}");
                assert_eq!(ready_reason(&observation, true), "dialog open");
                assert_eq!(observation.draft, "");
                assert!(!first_input_ready(&shown) && !has_composer(&shown));
                let found = observation.blocked.ok_or("question missing")?;
                assert_eq!(
                    (found.kind.as_str(), found.text.as_str()),
                    ("question", title)
                );
                assert_eq!(found.options, options);
                prints.push(found.fingerprint);
            }
            let moved = frame
                .replace(&format!("❯ {}", options[0]), &format!("  {}", options[0]))
                .replace(&format!("  {}", options[1]), &format!("❯ {}", options[1]));
            prints.push(detect(&moved, 1).ok_or("moved question")?.fingerprint);
            assert!(prints.iter().all(|print| *print == prints[0]));
            assert_eq!(dialog_key(frame, 1), Some("Enter"));
            assert_eq!(dialog_key(frame, 2), Some("Down"));
            assert_eq!(dialog_key(&moved, 1), Some("Up"));
            assert_eq!(dialog_key(&moved, 2), Some("Enter"));
            assert_eq!(dialog_key(frame, 0), None);
            assert_eq!(dialog_key(frame, options.len() + 1), None);
            assert!(detect(&format!("{frame}\n❯ "), 1).is_none());
        }
        let other = directory.replace("/fixture/project", "/fixture/other");
        assert_ne!(
            detect(&other, 1).ok_or("other directory")?.fingerprint,
            detect(&directory, 1).ok_or("directory")?.fingerprint
        );
        Ok(())
    }

    #[test]
    fn a_quoted_unnumbered_question_is_conversation() -> Result<(), Box<dyn std::error::Error>> {
        let frame = screen(include_str!(
            "../../../../tests/fixtures/runtimes/screens/claude/idle--quoted-question.json"
        ))?;
        assert!(detect(&frame, 1).is_none());
        assert!(has_composer(&frame));
        assert_eq!(input_draft(&frame), "");
        let (quote, _) = frame.split_once("\n────").ok_or("composer")?;
        assert!(quote.trim_end().ends_with("esc to exit"));
        assert!(detect(quote, 1).is_none());
        let (_, scrolled) = quote.split_once("screen:\n").ok_or("message marker")?;
        assert!(!scrolled.contains('⏺'));
        assert!(detect(scrolled, 1).is_none());
        assert_eq!(dialog_key(scrolled, 1), None);
        Ok(())
    }

    #[test]
    fn an_answer_covers_everything_the_dialog_says() -> Result<(), Box<dyn std::error::Error>> {
        let directory = screen(include_str!(
            "../../../../tests/fixtures/runtimes/screens/claude/question--new-directory.json"
        ))?
        .replace("directory:\n", "directory:\n\n");
        let seen = detect(&directory, 1).ok_or("directory")?;
        assert_eq!(seen.text, "Adding a new directory: /fixture/project");
        for (from, to) in [
            ("/fixture/project", "/fixture/other"),
            ("read, edit, and execute", "read"),
        ] {
            let other = detect(&directory.replace(from, to), 1).ok_or("other dialog")?;
            assert_eq!(other.options, seen.options);
            assert_ne!(other.fingerprint, seen.fingerprint, "{to}");
        }
        let wrapped = directory.replace("edit, and", "edit,\n and");
        let wrapped = detect(&wrapped, 1).ok_or("wrapped dialog")?;
        assert_eq!(wrapped.fingerprint, seen.fingerprint);
        Ok(())
    }

    #[test]
    fn a_startup_banner_is_not_part_of_the_question() -> Result<(), Box<dyn std::error::Error>> {
        let directory = screen(include_str!(
            "../../../../tests/fixtures/runtimes/screens/claude/question--new-directory.json"
        ))?;
        let seen = detect(&directory, 1).ok_or("directory")?;
        for banner in [
            "╭─── Claude Code v2.1.354 ───╮\n│ Welcome back!              │\n│ /fixture/start             │\n╰────────────────────────────╯",
            " ▐▛███▜▌   Claude Code v2.1.354\n▝▜█████▛▘  Opus 5.6\n  ▘▘ ▝▝    /fixture/start",
        ] {
            for gap in ["\n", "\n\n"] {
                let shown = format!("{banner}{gap}{directory}");
                let found = detect(&shown, 1).ok_or("question under banner")?;
                assert_eq!(found, seen, "{shown}");
            }
        }
        Ok(())
    }

    #[test]
    fn known_screens_keep_their_kind_without_numbers() -> Result<(), Box<dyn std::error::Error>> {
        for (kind, title) in [
            ("login", "Select login method:"),
            ("trust", "Do you trust the files in this folder?"),
            ("picker", "Resume session"),
            ("bypass_confirm", "Bypass permissions mode"),
            ("question", "Pick a theme"),
        ] {
            for count in [2, 5] {
                let choices: Vec<_> = (1..=count).map(|n| format!("Choice {n}")).collect();
                let frame = format!(
                    " {title}\n\n Synthetic details.\n\n ❯ {}\n\n enter to confirm · esc to cancel\n",
                    choices.join("\n   ")
                );
                let found = detect(&frame, 1).ok_or("dialog missing")?;
                assert_eq!((found.kind.as_str(), found.text.as_str()), (kind, title));
                assert!(!has_composer(&frame) && !first_input_ready(&frame));
            }
        }
        Ok(())
    }

    #[test]
    fn choices_that_may_be_one_wrapped_choice_are_not_offered()
    -> Result<(), Box<dyn std::error::Error>> {
        let rule = "─".repeat(48);
        let show = |choices: &str| {
            format!(
                "{rule}\n Pick a time\n\n Synthetic details.\n\n{choices}\n\n enter to confirm · esc to cancel\n"
            )
        };
        let wrapped = show(
            " ❯ Now\n   Remind me about this choice again in a much\n   later session\n   Never",
        );
        let found = detect(&wrapped, 1).ok_or("wrapped dialog")?;
        assert_eq!(
            (found.kind.as_str(), found.text.as_str()),
            ("question", "Pick a time")
        );
        assert!(found.options.is_empty());
        assert!((1..=4).all(|choice| dialog_key(&wrapped, choice).is_none()));
        assert!(!has_composer(&wrapped) && input_draft(&wrapped).is_empty());

        let separate = show(" ❯ Now\n   Remind me in an hour\n   Never");
        let found = detect(&separate, 1).ok_or("separate choices")?;
        assert_eq!(found.options, ["Now", "Remind me in an hour", "Never"]);
        assert_eq!(dialog_key(&separate, 3), Some("Down"));
        Ok(())
    }

    #[test]
    fn one_trust_label_does_not_hide_a_dialog() -> Result<(), Box<dyn std::error::Error>> {
        for (title, kind) in [
            ("Bypass permissions mode", "bypass_confirm"),
            ("Pick a mode", "question"),
        ] {
            let frame = format!(
                " {title}\n\n Synthetic details of this mode.\n\n ❯ No, exit\n   Yes, I accept\n\n enter to confirm · esc to exit\n"
            );
            let found = detect(&frame, 1).ok_or("dialog missing")?;
            assert_eq!(found.kind, kind);
            assert_eq!(found.options, ["No, exit", "Yes, I accept"]);
            assert!(!first_input_ready(&frame) && input_draft(&frame).is_empty());
            assert_eq!(dialog_key(&frame, 2), Some("Down"));
        }
        Ok(())
    }

    #[test]
    fn a_draft_is_never_a_question() -> Result<(), Box<dyn std::error::Error>> {
        let directory = screen(include_str!(
            "../../../../tests/fixtures/runtimes/screens/claude/question--new-directory.json"
        ))?;
        let rule = "─".repeat(40);
        let choices = "❯ No, start without it\n  Yes, add it\n\n  enter to confirm · esc to exit";
        for composer in [
            format!("─── ↑ 5 more {rule}\n{}", directory.trim_end()),
            format!("Earlier reply.\n\n{rule} fixture-session ──\n{choices}"),
        ] {
            assert!(detect(&composer, 1).is_none(), "{composer}");
            let frame = format!("{composer}\n{rule}\n");
            assert!(detect(&frame, 1).is_none(), "{frame}");
            assert!(has_composer(&frame));
            assert!(input_draft(&frame).contains("No, start without it"));
            assert_eq!(dialog_key(&frame, 1), None);
        }
        Ok(())
    }
}
