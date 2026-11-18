pub fn phrase(input: &str) -> String {
    let end = input
        .char_indices()
        .nth(4096)
        .map_or(input.len(), |(offset, _)| offset);
    let input = &input[..end];
    let mut fenced = false;
    for line in input.lines().take(80) {
        let line = line.trim();
        if line.starts_with("```") || line.starts_with("~~~") {
            fenced = !fenced;
            continue;
        }
        if fenced || ignored(line) {
            continue;
        }
        let mut words = Vec::new();
        for word in line.split_whitespace().take(80) {
            let word = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '/' && c != '~');
            if word.is_empty() || private(word) {
                continue;
            }
            if words.is_empty()
                && matches!(
                    word.to_lowercase().as_str(),
                    "hi" | "hello" | "hey" | "please" | "thanks" | "thank" | "you"
                )
            {
                continue;
            }
            if words
                .iter()
                .map(|word: &&str| word.chars().count() + 1)
                .sum::<usize>()
                + word.chars().count()
                > 40
            {
                if words.is_empty() && !word.is_ascii() {
                    return sentence(&word.chars().take(40).collect::<String>());
                }
                break;
            }
            words.push(word);
            if words.len() == 8 {
                break;
            }
        }
        if !words.is_empty() {
            return sentence(&words.join(" "));
        }
    }
    "New conversation".into()
}

fn ignored(line: &str) -> bool {
    line.is_empty()
        || line.starts_with(['/', '~', '{', '}', '[', ']', '<', '>', '$'])
        || line.starts_with("at ")
        || line.starts_with("Traceback")
        || line.starts_with("Caused by:")
        || line.starts_with("Attachments:")
        || line.starts_with("Attached ")
        || line.starts_with("![")
        || line.starts_with("#!")
        || line.starts_with("use ")
        || line.starts_with("import ")
        || line.starts_with("fn ")
        || line.starts_with("def ")
        || [
            "const ",
            "let ",
            "var ",
            "class ",
            "function ",
            "return ",
            "print(",
        ]
        .iter()
        .any(|prefix| line.starts_with(prefix))
        || line.ends_with(';')
        || line.split_whitespace().next().is_some_and(|word| {
            ["info", "debug", "trace", "fatal"]
                .contains(&word.trim_end_matches(':').to_ascii_lowercase().as_str())
        })
        || line.contains(" = ")
        || line.contains("ERROR")
        || line.contains("WARN")
        || line.chars().next().is_some_and(|c| c.is_ascii_digit())
        || line.split_whitespace().any(|word| {
            matches!(
                word.trim_end_matches(':').to_ascii_lowercase().as_str(),
                "password" | "secret" | "token" | "authorization" | "api_key" | "apikey" | "bearer"
            )
        })
}

pub fn private(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    word.contains(['/', '\\', '@', '=', '`', '_', '.'])
        || word.contains("://")
        || word.contains(':')
        || ["sk-", "ghp-", "github-", "akia", "eyj", "xox"]
            .iter()
            .any(|prefix| lower.starts_with(prefix))
        || word.len() >= 16 && word.is_ascii()
        || word.chars().filter(char::is_ascii_digit).count() >= 4
        || word.chars().any(|c| c.is_control())
}

fn sentence(text: &str) -> String {
    let normalized = if text.chars().any(char::is_lowercase) {
        text.into()
    } else {
        text.to_lowercase()
    };
    let mut chars = normalized.chars();
    let Some(first) = chars.next() else {
        return "New conversation".into();
    };
    first.to_uppercase().chain(chars).collect()
}

pub fn candidate(text: &str) -> Option<String> {
    let clean = text
        .trim()
        .trim_matches(['"', '\''])
        .trim_end_matches(|c: char| c.is_ascii_punctuation())
        .trim();
    if clean.is_empty()
        || clean.chars().count() > 80
        || clean.contains(['\n', '\r'])
        || clean.split_whitespace().any(private)
        || ignored(clean)
    {
        None
    } else {
        Some(clean.chars().take(40).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_shaped_first_messages() {
        assert_eq!(
            phrase(&"2026-01-01 INFO synthetic log\n".repeat(10000)),
            "New conversation"
        );
        for (input, expected) in [
            ("", "New conversation"),
            ("hello!", "New conversation"),
            (
                "Hi, please fix the search results.",
                "Fix the search results",
            ),
            ("Why does the cache expire?", "Why does the cache expire"),
            ("/compact", "New conversation"),
            ("/review changes", "New conversation"),
            ("/workspace/project/src/main.rs", "New conversation"),
            (
                "```rust\nfn main() {}\n```\nfix the parser",
                "Fix the parser",
            ),
            ("const secret = 'synthetic';", "New conversation"),
            (
                "2026-01-01 ERROR failed\n at engine.start(file:23)\nFix startup",
                "Fix startup",
            ),
            ("Attachments:\n/workspace/image.png", "New conversation"),
            ("[image attached]", "New conversation"),
            ("请帮我修复搜索功能。", "请帮我修复搜索功能"),
            (
                "¿Cómo puedo mejorar la búsqueda?",
                "Cómo puedo mejorar la búsqueda",
            ),
            ("Corriger la recherche", "Corriger la recherche"),
            ("FIX SEARCH RESULTS!", "Fix search results"),
            (
                "INFO task completed\nDEBUG retry\nExplain the failure",
                "Explain the failure",
            ),
            ("print(\"example\")", "New conversation"),
            ("image.png", "New conversation"),
            (
                "https://example.invalid/secret?key=synthetic",
                "New conversation",
            ),
            ("123e4567-e89b-12d3-a456-426614174000", "New conversation"),
            (
                "Improve /workspace/private/file.rs search",
                "Improve search",
            ),
            (
                "Bearer abcdefghijklmnopqrstuvwxyz012345",
                "New conversation",
            ),
            ("sk-synthetic-token-123456789012345", "New conversation"),
            ("password: synthetic", "New conversation"),
            (
                "Make the sidebar easier to read with very long names",
                "Make the sidebar easier to read with",
            ),
        ] {
            assert_eq!(phrase(input), expected, "{input:?}");
            assert!(phrase(input).chars().count() <= 40);
        }
    }
}
