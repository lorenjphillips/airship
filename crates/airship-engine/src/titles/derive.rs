use unicode_segmentation::UnicodeSegmentation;

pub fn phrase(input: &str) -> String {
    let end = input
        .char_indices()
        .nth(4096)
        .map_or(input.len(), |(offset, _)| offset);
    let mut fenced = false;
    for line in input[..end].lines().take(80) {
        let line = line.trim();
        if line.starts_with("```") || line.starts_with("~~~") {
            fenced = !fenced;
            continue;
        }
        let line = strip_preamble(line);
        if fenced || ignored(line) {
            continue;
        }
        let words: Vec<_> = line
            .split_whitespace()
            .take(80)
            .map(|word| {
                word.trim_matches([
                    '"', '\'', '.', ',', ';', ':', '!', '?', '(', ')', '[', ']', '{', '}', '¿',
                    '¡', '。', '“', '”', '`',
                ])
            })
            .map(|word| {
                if word.starts_with(['/', '~']) {
                    "file"
                } else {
                    word
                }
            })
            .filter(|word| !word.is_empty() && !private(word))
            .collect();
        let mut text = words.join(" ");
        if text.chars().count() > 40 {
            for prefix in [
                "explain why ",
                "add ",
                "implement ",
                "make ",
                "discuss ",
                "the ",
            ] {
                if text.to_lowercase().starts_with(prefix) {
                    text = text[prefix.len()..].to_owned();
                    break;
                }
            }
        }
        if topicless(&text) {
            continue;
        }
        let normalized = if text.chars().any(char::is_lowercase) {
            text
        } else {
            text.to_lowercase()
        };
        let mut chars = normalized.chars();
        if let Some(first) = chars.next() {
            return bounded(&first.to_uppercase().chain(chars).collect::<String>());
        }
    }
    "New conversation".into()
}

fn strip_preamble(mut line: &str) -> &str {
    line = line.trim_start_matches(['#', '-', '*', ' ']);
    if let Some((number, rest)) = line.split_once(". ")
        && number.chars().all(|c| c.is_ascii_digit())
    {
        line = rest;
    }
    for label in ["[Bug]", "[bug]", "[Feature]", "[feature]"] {
        if let Some(rest) = line.strip_prefix(label) {
            line = rest.trim_start();
        }
    }
    loop {
        let lower = line.to_lowercase();
        let prefix = [
            "could you please help me ",
            "could you please ",
            "please ",
            "please help me ",
            "i need you to ",
            "hey there",
            "quick question:",
            "can you please ",
            "hi",
            "hello",
            "hey",
            "thanks",
            "please",
        ]
        .into_iter()
        .find(|prefix| {
            lower.starts_with(prefix)
                && (prefix.ends_with([' ', ':'])
                    || line[prefix.len()..].starts_with(|c: char| !c.is_alphanumeric())
                    || line.len() == prefix.len())
        });
        let Some(prefix) = prefix else {
            break;
        };
        line = line[prefix.len()..].trim_start_matches([' ', ',', '!', '.', ':']);
    }
    line
}

fn topicless(text: &str) -> bool {
    matches!(
        text.to_lowercase().as_str(),
        "" | "fix this" | "help me" | "can you take a look" | "i have a question" | "thank you"
    )
}

fn ignored(line: &str) -> bool {
    let lower = line.to_lowercase();
    line.is_empty()
        || line.starts_with(['/', '~', '{', '}', '[', ']', '<', '>', '$'])
        || [
            "at ",
            "Traceback",
            "Caused by:",
            "Attachments:",
            "Attached ",
            "File \"",
            "ValueError:",
            "![",
            "#!",
            "use ",
            "import ",
            "fn ",
            "def ",
            "const ",
            "let ",
            "var ",
            "class ",
            "function ",
            "return ",
            "print(",
            "git ",
            "Context was refreshed by ",
        ]
        .iter()
        .any(|prefix| line.starts_with(prefix))
        || line.ends_with(';')
        || line.contains(" = ")
        || line.split_whitespace().next().is_some_and(|word| {
            ["INFO", "DEBUG", "TRACE", "FATAL", "ERROR", "WARN"]
                .contains(&word.trim_end_matches(':'))
        })
        || line.split_whitespace().next().is_some_and(|word| {
            word.len() == 10
                && word.chars().filter(|c| *c == '-').count() == 2
                && word.starts_with(|c: char| c.is_ascii_digit())
        })
        || [
            "password:",
            "secret:",
            "token:",
            "authorization:",
            "api_key",
            "apikey",
            "bearer ",
            "recovery code",
            "the pin is",
            "passphrase ",
            "do not title",
        ]
        .iter()
        .any(|pattern| lower.contains(pattern))
        || line.chars().any(dangerous)
}

fn dangerous(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

pub fn private(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    word.starts_with(['/', '~'])
        || word.contains(['\\', '@', '=', '`', ':'])
        || word.contains("../")
        || ["sk-", "ghp-", "github-", "akia", "eyj", "xox"]
            .iter()
            .any(|prefix| lower.starts_with(prefix))
        || word.len() >= 24 && word.is_ascii() && word.chars().any(|c| c.is_ascii_digit())
        || word.chars().filter(char::is_ascii_digit).count() >= 5
        || word.chars().any(dangerous)
}

fn dangling(word: &str) -> bool {
    [
        "a", "an", "the", "with", "at", "for", "to", "of", "and", "or", "in", "on", "after",
        "before", "this", "why", "old", "very",
    ]
    .contains(&word.to_lowercase().as_str())
}

fn bounded(text: &str) -> String {
    let words: Vec<_> = text.split_whitespace().collect();
    let mut kept = Vec::new();
    for word in &words {
        if kept
            .iter()
            .map(|w: &&str| w.chars().count() + 1)
            .sum::<usize>()
            + word.chars().count()
            > 40
        {
            break;
        }
        kept.push(*word);
    }
    let truncated = kept.len() < words.len();
    while kept.last().is_some_and(|word| dangling(word)) {
        kept.pop();
    }
    if kept.is_empty() {
        let mut output = String::new();
        for grapheme in text.graphemes(true) {
            if output.chars().count() + grapheme.chars().count() > 39 {
                break;
            }
            output.push_str(grapheme);
        }
        return if output.is_empty() {
            "New conversation".into()
        } else {
            output + "…"
        };
    }
    let mut output = kept.join(" ");
    if truncated {
        if output.chars().count() == 40 && kept.len() > 1 {
            kept.pop();
            output = kept.join(" ");
        }
        if output.chars().count() < 40 {
            output.push('…');
        }
    }
    output
}

pub fn placeholder(name: &str) -> bool {
    name.rsplit_once('-').is_some_and(|(stem, tag)| {
        !stem.is_empty()
            && !name.contains(char::is_whitespace)
            && matches!(tag.len(), 6 | 8 | 12 | 32)
            && tag.contains(|digit: char| digit.is_ascii_digit())
            && tag
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    })
}

pub fn candidate(text: &str) -> Option<String> {
    let clean = text
        .trim()
        .trim_matches(['"', '\''])
        .trim_end_matches(['.', '!', '?'])
        .trim();
    if clean.is_empty()
        || clean.chars().count() > 120
        || clean.chars().any(dangerous)
        || clean.split_whitespace().any(private)
        || ignored(clean)
        || topicless(clean)
    {
        None
    } else {
        Some(bounded(clean))
    }
}

#[cfg(test)]
#[path = "derive_tests.rs"]
mod tests;
