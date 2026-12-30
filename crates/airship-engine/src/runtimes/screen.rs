pub(super) fn pointer(s: &str) -> Option<&str> {
    s.strip_prefix(['❯', '›', '>']).map(str::trim)
}

pub(super) fn option(s: &str) -> Option<(usize, &str)> {
    let s = pointer(s).unwrap_or(s);
    let end = s.find(|c: char| !c.is_ascii_digit())?;
    let ordinal = s[..end].parse().ok()?;
    let label = s[end..].strip_prefix(['.', ')'])?;
    label
        .starts_with(char::is_whitespace)
        .then_some((ordinal, label.trim()))
}

pub(super) fn composer_prefix(line: &str) -> Option<(&str, &str)> {
    let line = line.strip_prefix("│ ").unwrap_or(line);
    let marker = line
        .chars()
        .next()
        .filter(|marker| matches!(marker, '❯' | '›' | '>'))?;
    if line.len() == marker.len_utf8() {
        return Some((line, ""));
    }
    let separator = composer_separator(line, marker)?;
    let end = marker.len_utf8() + separator.len_utf8();
    Some((&line[..end], &line[end..]))
}

fn composer_separator(line: &str, marker: char) -> Option<char> {
    line.strip_prefix(marker)?
        .chars()
        .next()
        .filter(|separator| matches!(separator, ' ' | '\u{a0}'))
}

pub(super) fn composer(lines: &[String]) -> bool {
    let selected = lines
        .iter()
        .rposition(|s| pointer(s).is_some() && option(s).is_some());
    lines
        .iter()
        .enumerate()
        .skip(lines.len().saturating_sub(5))
        .any(|(i, s)| selected.is_none_or(|n| i > n) && pointer(s).is_some() && option(s).is_none())
}

pub(super) fn numbered_menu(lines: &[String], footer: fn(&str) -> bool) -> &[String] {
    let Some(selected) = lines
        .iter()
        .rposition(|s| pointer(s).is_some() && option(s).is_some())
    else {
        return &[];
    };
    let Some(start) = (0..=selected)
        .rev()
        .find(|i| option(&lines[*i]).is_some_and(|(n, _)| n == 1))
    else {
        return &[];
    };
    let end = (selected + 1..lines.len())
        .find(|i| footer(&lines[*i]) && option(&lines[*i]).is_none())
        .unwrap_or(lines.len());
    let ordinals: Vec<_> = lines[start..end]
        .iter()
        .filter_map(|s| option(s).map(|(n, _)| n))
        .collect();
    if ordinals.len() < 2
        || ordinals.iter().copied().ne(1..=ordinals.len())
        || lines.len() - end > 3
        || lines[end..].iter().any(|s| !footer(s))
    {
        return &[];
    }
    &lines[start.saturating_sub(4)..]
}

pub(super) fn busy(visible: &str) -> bool {
    visible
        .lines()
        .rev()
        .filter(|s| !s.trim().is_empty())
        .take(12)
        .any(|s| {
            let line = s.to_lowercase();
            line.contains("esc to interrupt")
                || line
                    .trim_start_matches(|c: char| !c.is_alphanumeric())
                    .starts_with("compacting conversation")
        })
}
