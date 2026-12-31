use super::super::composer::Scrolled;
use super::screen::{status_footer, status_hints, wrapped_title_footer};
use crate::runtimes::screen::composer_prefix;

pub(super) fn first_row<'a>(
    row: &'a str,
    undimmed: &str,
) -> Option<(&'a str, &'a str, Option<Scrolled>)> {
    let (marker, text) = composer_prefix(row)?;
    Some(match text.trim_end().strip_suffix('↑') {
        Some(text) if !undimmed.trim_end().ends_with('↑') => {
            (marker, text, Some(Scrolled::Uncounted))
        }
        _ => (marker, text, None),
    })
}

pub(super) fn bordered_footer(rule: &str, lines: &[&str]) -> bool {
    let [first, rest @ ..] = lines else {
        return false;
    };
    match first.trim() {
        "" => return false,
        "Main [default]" | "Main [default] · ← for agents" => return status_hints(rest),
        _ => (),
    }
    let wrapped = |(next, rest): (&&str, &[&str])| {
        let first = first.trim_end();
        let word = next.split_whitespace().next().unwrap_or_default();
        let columns = rule.chars().count();
        let used = first.chars().count() + word.chars().count();
        if first.split(" · ").nth(2).is_some() {
            let right_margin = 2;
            return used + 1 > columns.saturating_sub(right_margin)
                && next
                    .strip_prefix("  ")
                    .is_some_and(|s| s.starts_with(char::is_alphanumeric))
                && !status_hints(&[next])
                && wrapped_title_footer(first, rest);
        }
        used > columns && status_footer(&format!("{first}{}", next.trim()), rest)
    };
    status_hints(lines) || status_footer(first, rest) || rest.split_first().is_some_and(wrapped)
}
