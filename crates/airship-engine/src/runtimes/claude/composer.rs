use super::super::composer::{Composer, Scrolled};
use super::screen::{composer_footer, composer_prefix, visible};

pub(super) fn without_suggestion_cursor(frame: &str, drop_dim: bool) -> String {
    let mut parts = frame.split("\x1b[7m");
    let mut output = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let mut rest = part.chars();
        rest.next();
        let suggested = drop_dim
            && ["\x1b[0;2m", "\x1b[27;2m", "\x1b[27m\x1b[2m"]
                .iter()
                .any(|style| rest.as_str().starts_with(style));
        output.push_str(if suggested { rest.as_str() } else { part });
    }
    output
}

fn hidden_rows(line: &str) -> Option<usize> {
    let (left, rest) = line.split_once(" ↑ ")?;
    let (rows, right) = rest.split_once(" more ")?;
    let mut border = left.chars().chain(right.chars());
    (left.starts_with("───") && border.all(|character| character == '─'))
        .then(|| rows.parse().ok())
        .flatten()
}

fn scrolled(frame: &str) -> Option<Composer> {
    let screen = visible(frame, false);
    let lines: Vec<_> = screen.lines().collect();
    let start = lines.iter().rposition(|line| hidden_rows(line).is_some())?;
    if lines[start..]
        .iter()
        .any(|line| composer_prefix(line).is_some())
    {
        return None;
    }
    let end = (start + 1..lines.len())
        .find(|index| lines[*index].starts_with("───"))
        .filter(|end| composer_footer(&lines[*end..]));
    let Some(end) = end else {
        return Some(Composer {
            text: lines[start..].join("\n"),
            cleared: screen.clone(),
            scrolled: None,
        });
    };
    let cleared = [&lines[..start], &[lines[end], "❯ "], &lines[end..]].concat();
    Some(Composer {
        text: lines[start + 1..end].join("\n"),
        cleared: cleared.join("\n") + "\n",
        scrolled: Some(Scrolled::Counted {
            rows: hidden_rows(lines[start])?,
            columns: lines[end].chars().count().saturating_sub(3),
        }),
    })
}

pub(crate) fn composer_input(frame: &str) -> Option<Composer> {
    scrolled(frame).or_else(|| {
        super::super::delivery::composer_region(
            &visible(frame, true),
            composer_prefix,
            composer_footer,
        )
    })
}

pub(super) fn draft(frame: &str) -> Option<String> {
    let composer = composer_input(frame)?;
    let boxed = |row: &str| row.is_empty() || row.starts_with([' ', '│']) || row.starts_with("───");
    let rows = composer.text.lines().enumerate();
    let mut rows: Vec<_> = rows
        .take_while(|(index, row)| *index == 0 || boxed(row))
        .map(|(_, row)| row.trim().trim_matches('│').trim())
        .collect();
    while rows
        .last()
        .is_some_and(|row| row.chars().all(|character| character == '─'))
    {
        rows.pop();
    }
    Some(rows.join("\n").trim().into())
}
