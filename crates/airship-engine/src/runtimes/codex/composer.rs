use super::super::composer::Scrolled;
use super::screen::status_footer;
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

pub(super) fn bordered_footer(rule: &str, first: &str, rest: &[&str]) -> bool {
    let wrapped = |(next, rest): (&&str, &[&str])| {
        let word = next.split_whitespace().next().unwrap_or_default();
        let first = first.trim_end();
        first.chars().count() + word.chars().count() > rule.chars().count()
            && status_footer(&format!("{first}{}", next.trim()), rest)
    };
    status_footer(first, rest) || rest.split_first().is_some_and(wrapped)
}
