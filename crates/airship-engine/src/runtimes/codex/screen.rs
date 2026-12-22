use super::RolloutState;
use crate::runtimes::{
    Blocked, Observation,
    composer::Composer,
    dialog_identity::{layout_lines, stable},
};
use serde_json::Value;

pub fn visible(frame: &str, hide_dim: bool) -> String {
    let mut out = String::new();
    let mut chars = frame.chars().peekable();
    let mut dim = false;
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            let mut codes = String::new();
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    if c == 'm' {
                        let parts: Vec<_> = codes.split([';', ':']).collect();
                        let mut i = 0;
                        while i < parts.len() {
                            match parts[i] {
                                "38" | "48" | "58" => {
                                    i += if parts.get(i + 1) == Some(&"5") { 2 } else { 4 }
                                }
                                "2" => dim = true,
                                "" | "0" | "22" => dim = false,
                                _ => (),
                            }
                            i += 1;
                        }
                    }
                    break;
                }
                codes.push(c);
            }
        } else if hide_dim && dim && !c.is_whitespace() {
            out.push(' ');
        } else {
            out.push(c);
        }
    }
    out
}

fn pointer(s: &str) -> Option<&str> {
    s.strip_prefix(['❯', '›', '>']).map(str::trim)
}
fn option(s: &str) -> Option<(usize, &str)> {
    let s = pointer(s).unwrap_or(s);
    let end = s.find(|c: char| !c.is_ascii_digit())?;
    let ordinal = s[..end].parse().ok()?;
    let label = s[end..].strip_prefix(['.', ')'])?;
    label
        .starts_with(char::is_whitespace)
        .then_some((ordinal, label.trim()))
}
fn lines(frame: &str) -> Vec<String> {
    layout_lines(&visible(frame, false))
}
fn composer(lines: &[String]) -> bool {
    let selected = lines
        .iter()
        .rposition(|s| pointer(s).is_some() && option(s).is_some());
    lines
        .iter()
        .enumerate()
        .skip(lines.len().saturating_sub(5))
        .any(|(i, s)| selected.is_none_or(|n| i > n) && pointer(s).is_some() && option(s).is_none())
}
fn footer(s: &str) -> bool {
    let s = s.to_lowercase();
    [
        "esc to ",
        "esc cancel",
        "esc quit",
        "enter to ",
        "enter select",
        "enter confirm",
        "enter continue",
        "return to ",
        "to navigate questions",
        "type your answer",
    ]
    .iter()
    .any(|k| s.contains(k))
}
fn menu(lines: &[String]) -> &[String] {
    if composer(lines) {
        return &[];
    }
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
fn options(region: &[String]) -> Vec<String> {
    let start = region
        .iter()
        .rposition(|line| option(line).is_some_and(|(n, _)| n == 1))
        .unwrap_or(0);
    let region = &region[start..];
    let mut out: Vec<String> = Vec::new();
    for s in region {
        if let Some((_, label)) = option(s) {
            out.push(label.into());
        } else if footer(s) {
            break;
        } else if let Some(last) = out.last_mut() {
            last.push(' ');
            last.push_str(s);
        }
    }
    out
}
pub fn input_draft(frame: &str) -> String {
    let dialog = !menu(&lines(frame)).is_empty();
    if !dialog
        && frame.contains('\x1b')
        && let Some(input) = composer_input(frame)
    {
        return input.text.trim().into();
    }
    for raw in visible(frame, true).lines().rev() {
        let s = raw.trim().trim_matches('│').trim();
        if let Some(draft) = pointer(s) {
            return if dialog && option(s).is_some() {
                String::new()
            } else {
                draft.into()
            };
        }
    }
    String::new()
}
pub fn busy(frame: &str) -> bool {
    visible(frame, false)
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
        || composer_input(frame).is_some_and(|composer| {
            composer
                .cleared
                .trim_end()
                .lines()
                .next_back()
                .is_some_and(queue_footer)
        })
}

fn block(kind: &str, text: String, options: Vec<String>, now: i64) -> Blocked {
    let text: String = text.chars().take(200).collect();
    Blocked {
        fingerprint: String::new(),
        kind: kind.into(),
        text,
        options,
        since: now,
        source: "screen".into(),
    }
}
pub fn detect(frame: &str, now: i64) -> Option<Blocked> {
    let heads = |s: &str| option(s).is_some_and(|(n, _)| n == 1);
    let screen = visible(frame, false);
    let lines = layout_lines(&screen);
    detect_layout(&lines, now).map(|found| stable(found, &lines, &screen, heads))
}
fn detect_layout(lines: &[String], now: i64) -> Option<Blocked> {
    let errors: Vec<_> = lines
        .iter()
        .filter(|s| {
            let s = s.strip_prefix('■').unwrap_or(s).trim().to_lowercase();
            ["invalid api key", "not logged in"]
                .iter()
                .any(|p| s.starts_with(p))
                || s.strip_prefix("your access token could not be refreshed")
                    .is_some_and(|rest| {
                        rest.is_empty() || rest.starts_with('.') || rest.starts_with(" because")
                    })
        })
        .cloned()
        .collect();
    if !errors.is_empty() {
        return Some(block("login", errors.join("\n"), Vec::new(), now));
    }
    let region = menu(lines);
    let tail = if composer(lines) {
        &lines[lines.len().saturating_sub(4)..]
    } else {
        lines
    };
    for kind in ["login", "trust", "picker"] {
        let matched: Vec<_> = tail
            .iter()
            .filter(|s| {
                let s = option(s)
                    .map(|(_, label)| label)
                    .unwrap_or(s)
                    .to_lowercase();
                match kind {
                    "login" => [
                        "sign in with chatgpt",
                        "sign in with device code",
                        "codex login",
                        "invalid api key",
                        "not logged in",
                    ]
                    .iter()
                    .any(|p| s.starts_with(p)),
                    "trust" => {
                        s.starts_with("trust this folder?")
                            || s.starts_with("do you trust the files in this folder")
                            || s.starts_with("do you trust this directory")
                            || s.starts_with("do you trust the contents of this directory")
                    }
                    _ => {
                        s.starts_with("working directory · resume")
                            || s.starts_with("select a session to resume")
                    }
                }
            })
            .cloned()
            .collect();
        if !matched.is_empty() && (!region.is_empty() || !composer(lines)) {
            return Some(block(kind, matched.join("\n"), options(region), now));
        }
    }
    if region.is_empty() {
        return None;
    }
    let joined = region.join("\n");
    let kind = if joined.contains("to navigate questions") || joined.contains("Type your answer") {
        "question"
    } else if [
        "Yes, proceed",
        "Yes, just this once",
        "No, and tell Codex what to do differently",
    ]
    .iter()
    .any(|s| joined.contains(s))
    {
        "permission"
    } else {
        return None;
    };
    let text = region
        .iter()
        .rev()
        .find(|s| s.ends_with('?'))
        .cloned()
        .unwrap_or_else(|| {
            if kind == "question" {
                "Choose an option"
            } else {
                "Permission required"
            }
            .into()
        });
    Some(block(kind, text, options(region), now))
}
pub fn dialog_key(frame: &str, choice: usize) -> Option<&'static str> {
    if detect(frame, 0).is_some_and(|found| found.kind == "permission" && found.options.is_empty())
    {
        return None;
    }
    let all = lines(frame);
    let region = menu(&all);
    if choice == 0 || choice > options(region).len() {
        return None;
    }
    let selected = region
        .iter()
        .rev()
        .find_map(|s| pointer(s).and_then(|_| option(s).map(|(n, _)| n)))?;
    Some(if selected == choice {
        "Enter"
    } else if selected < choice {
        "Down"
    } else {
        "Up"
    })
}

pub fn move_trust_choice(frame: &str, directory: &std::path::Path) -> Option<usize> {
    let blocked = detect(frame, 0)?;
    if blocked.kind != "trust"
        || blocked.options != ["Trust and continue", "Quit"]
        || dialog_key(frame, 1) != Some("Enter")
    {
        return None;
    }
    let visible = visible(frame, false);
    if visible.len() > 32 * 1024 || visible.contains(['…', '\u{fffd}']) {
        return None;
    }
    let lines: Vec<_> = visible
        .lines()
        .map(|line| line.trim_end_matches('\r'))
        .collect();
    let title = lines
        .iter()
        .position(|line| line.trim_start().starts_with("Trust this folder?"))?;
    let path_rows: Vec<_> = lines[..title]
        .iter()
        .copied()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let headed = path_rows.first() == Some(&"  Folder access");
    let path_rows = if headed { &path_rows[1..] } else { &path_rows };
    if path_rows.is_empty() || path_rows.len() > 64 || !path_rows[0].trim_start().starts_with('/') {
        return None;
    }
    let indent = &path_rows[0][..path_rows[0].len() - path_rows[0].trim_start().len()];
    let path = path_rows
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let row = row.strip_prefix(indent).unwrap_or(row);
            if headed && index + 1 == path_rows.len() {
                row.trim_end_matches(' ')
            } else {
                row
            }
        })
        .collect::<String>();
    if path.len() > 4096 || path.contains("...") || path.chars().any(char::is_control) {
        return None;
    }
    let menu = lines[title..]
        .iter()
        .position(|line| option(line.trim()).is_some())?
        + title;
    let description = lines[title..menu]
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if !description.contains("Your trust decision will be saved.") {
        return None;
    }
    let path = std::path::Path::new(&path).canonicalize().ok()?;
    (path == directory && directory.canonicalize().ok().as_deref() == Some(directory)).then_some(1)
}

pub struct PaneEvidence<'a> {
    pub frame: &'a str,
    pub running: bool,
    pub binding: Option<&'a super::session::Binding>,
    pub rollout: Option<&'a super::session::BoundRollout>,
    pub recent: bool,
    pub now: i64,
}

#[cfg(test)]
#[test]
fn move_trust_requires_complete_exact_path_and_one_selected_accept()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!(
        "airship-trust-dialog-{}",
        crate::operations::random_hex(8)?
    ));
    std::fs::create_dir_all(root.join("workspace with spaces"))?;
    let path = root.join("workspace with spaces").canonicalize()?;
    let raw = path.to_str().ok_or("path encoding")?;
    let frame = |path: &str| {
        format!(
            "{path}\n\nTrust this folder?\nYour trust decision will be saved.\n› 1. Trust and continue\n  2. Quit\nEnter to select"
        )
    };
    assert_eq!(move_trust_choice(&frame(raw), &path), Some(1));
    let wrapped = raw
        .as_bytes()
        .chunks(17)
        .map(std::str::from_utf8)
        .collect::<Result<Vec<_>, _>>()?
        .join("\n");
    assert_eq!(move_trust_choice(&frame(&wrapped), &path), Some(1));
    for rejected in [
        frame(root.canonicalize()?.to_str().ok_or("root encoding")?),
        frame(&format!("{raw}/missing")),
        frame(&format!("{}…", &raw[..raw.len() - 3])),
        frame(&format!("{}...", &raw[..raw.len() - 3])),
        frame(raw.trim_start_matches('/')),
        frame(&format!("{raw}\n/unrelated")),
        frame(raw).replace("Your trust decision will be saved.", ""),
        frame(raw).replace("› 1.", "  1.").replace("  2.", "› 2."),
        frame(raw).replace("Quit", "Yes, proceed"),
        frame(raw).replace("Trust this folder?", "Sign in with device code"),
        format!("older viewport\n{}", frame(raw)),
    ] {
        assert_eq!(move_trust_choice(&rejected, &path), None, "{rejected}");
    }
    std::fs::remove_dir_all(root)?;
    Ok(())
}
pub fn observe(pane: &PaneEvidence<'_>, state: &Value) -> Observation {
    let empty = RolloutState::default();
    let bound = pane
        .binding
        .and_then(|b| pane.rollout.and_then(|r| r.for_pane(b)));
    let rollout = bound.map(|(state, _)| state).unwrap_or(&empty);
    let blocked = detect(pane.frame, pane.now);
    let bullets: Vec<_> = visible(pane.frame, false)
        .lines()
        .filter_map(|s| s.trim().strip_prefix("• "))
        .filter(|s| !s.starts_with("Working"))
        .map(String::from)
        .collect();
    let last = if !rollout.last_message.is_empty() {
        rollout.last_message.clone()
    } else {
        bullets
            .iter()
            .rev()
            .find(|s| {
                !["Ran", "Explored", "Edited", "Read", "Search", "Waited"]
                    .contains(&s.split_whitespace().next().unwrap_or_default())
            })
            .or(bullets.last())
            .cloned()
            .unwrap_or_default()
    };
    let (activity, reason) = if let Some(b) = &blocked {
        ("needs_you", b.text.clone())
    } else if pane.rollout.is_some() && bound.is_none() {
        ("unknown", "runtime evidence binding mismatch".into())
    } else if rollout.turn_active == Some(true) || busy(pane.frame) {
        ("working", String::new())
    } else if rollout.turn_active.is_none()
        && last.is_empty()
        && state["session_id"].is_null()
        && composer(&lines(pane.frame))
    {
        ("idle", "Ready for first message".into())
    } else if bound.is_none() && state["session_id"].as_str().is_some() {
        ("unknown", "waiting for exact rollout".into())
    } else if rollout.turn_active.is_none() && pane.recent {
        ("working", String::new())
    } else if bound.is_none()
        && state["started"].as_i64().is_some_and(|t| pane.now - t < 60)
        && !composer(&lines(pane.frame))
    {
        ("starting", "waiting for input box".into())
    } else if bound.is_none() && !pane.running && pane.frame.is_empty() {
        ("unknown", "runtime process not found".into())
    } else if bound.is_none() && !composer(&lines(pane.frame)) {
        ("unknown", "waiting for input box".into())
    } else if last.trim_end().ends_with('?') {
        ("asked", last.lines().next_back().unwrap_or_default().into())
    } else {
        ("idle", String::new())
    };
    Observation {
        activity: activity.into(),
        reason,
        since: rollout
            .completed
            .or(rollout.started.map(|n| n as i64))
            .or(state["updated"].as_i64()),
        blocked,
        draft: input_draft(pane.frame),
        turn_active: rollout.turn_active,
        session_id: rollout.session_id.clone(),
        transcript: bound.map(|(_, path)| path.to_string_lossy().into_owned()),
        ctx_tokens: rollout.ctx_tokens,
        last_message: last,
        model_seen: rollout.model.clone(),
    }
}
pub fn idle_reason(obs: &Observation, running: bool, recent: bool) -> &'static str {
    if !running {
        "not running"
    } else if obs.blocked.is_some() {
        "dialog open"
    } else if obs.activity == "starting" {
        "starting"
    } else if ["working", "unknown"].contains(&obs.activity.as_str())
        || obs.turn_active == Some(true)
        || recent && obs.reason != "Ready for first message"
    {
        "busy"
    } else {
        ""
    }
}
pub fn ready_reason(obs: &Observation, running: bool, state: &Value, recent: bool) -> &'static str {
    if !running {
        return "not running";
    }
    if ["moving", "move", "move_id"]
        .iter()
        .any(|key| truthy(&state[*key]))
    {
        return "moving";
    }
    if truthy(&state["refreshing"]) || truthy(&state["phase"]) {
        return "refreshing";
    }
    let gate = idle_reason(obs, running, recent);
    if !gate.is_empty() {
        gate
    } else if !obs.draft.is_empty() {
        "draft in input"
    } else {
        ""
    }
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

pub(crate) fn composer_input(frame: &str) -> Option<Composer> {
    let screen = visible(frame, false);
    let rows: Vec<_> = screen.lines().collect();
    let undimmed = frame.contains('\x1b').then(|| visible(frame, true));
    let plain: Vec<_> = undimmed.as_deref().unwrap_or(&screen).lines().collect();
    if screen.contains("───") {
        for (index, [rule, next]) in rows.array_windows().enumerate() {
            if !rule.starts_with("───") || !rule.chars().all(|c| c == '─') {
                continue;
            }
            if composer_prefix(next).is_some() {
                let start = index + 1;
                let end = start + rows[start..].iter().position(|row| row == rule)?;
                if !super::composer::bordered_footer(rule, rows.get(end + 1)?, &rows[end + 2..]) {
                    return None;
                }
                return composer_body(rows, plain, start, end);
            }
            if status_footer(next, &[]) {
                return None;
            }
        }
    }
    let mut start = plain
        .iter()
        .rposition(|row| composer_prefix(row).is_some())?;
    while start > 0 && composer_prefix(rows[start - 1]).is_some() {
        start -= 1;
    }
    let end = (start + 1..rows.len())
        .find(|&i| {
            rows[i..].iter().any(|row| !row.trim().is_empty()) && composer_footer(&rows[i..])
        })
        .unwrap_or(rows.len());
    composer_body(rows, plain, start, end)
}

fn composer_body(
    mut rows: Vec<&str>,
    mut plain: Vec<&str>,
    start: usize,
    end: usize,
) -> Option<Composer> {
    plain[start] = composer_prefix(plain[start])?.1;
    let (marker, first, scrolled) = super::composer::first_row(rows[start], plain[start])?;
    rows[start] = first;
    let text = if plain[start..end].iter().all(|row| row.trim().is_empty()) {
        String::new()
    } else {
        rows[start..end].join("\n")
    };
    rows.splice(start..end, [marker]);
    Some(Composer {
        text,
        cleared: rows.join("\n") + "\n",
        scrolled,
    })
}

pub(crate) fn composer_separator(line: &str, marker: char) -> Option<char> {
    line.strip_prefix(marker)?
        .chars()
        .next()
        .filter(|separator| matches!(separator, ' ' | '\u{a0}'))
}

pub(crate) fn pasted_summary(displayed: &str, text: &str) -> bool {
    displayed
        .strip_prefix("[Pasted Content ")
        .and_then(|value| value.strip_suffix(" chars]"))
        .and_then(|value| value.parse::<usize>().ok())
        .is_some_and(|count| count == text.chars().count())
}

fn warning_footer(line: &str) -> bool {
    let Some((count, hint)) = line
        .trim()
        .strip_prefix("⚠ ")
        .and_then(|value| value.split_once(" · "))
    else {
        return false;
    };
    let Some((number, noun)) = count.split_once(' ') else {
        return false;
    };
    number
        .parse::<u32>()
        .is_ok_and(|number| number > 0 && noun == if number == 1 { "warning" } else { "warnings" })
        && hint.eq_ignore_ascii_case("f2 to view")
}

fn hint_tail(tail: &str) -> bool {
    tail.is_empty()
        || (tail.starts_with("  ")
            && (warning_footer(tail)
                || tail
                    .trim()
                    .strip_suffix("% context left")
                    .is_some_and(|percent| {
                        !percent.is_empty()
                            && percent.bytes().all(|byte| byte.is_ascii_digit())
                            && percent.parse::<u8>().is_ok_and(|value| value <= 100)
                    })))
}

fn status_hint(line: &str) -> &str {
    let line = line.trim();
    line.strip_prefix("← for agents · ").unwrap_or(line)
}

fn shortcut_footer(line: &str) -> bool {
    line.trim()
        .strip_prefix("? for shortcuts")
        .is_some_and(hint_tail)
}

fn queue_footer(line: &str) -> bool {
    status_hint(line)
        .strip_prefix("tab to queue message")
        .is_some_and(hint_tail)
}

pub(crate) fn composer_footer(lines: &[&str]) -> bool {
    let Some((index, first)) = lines
        .iter()
        .enumerate()
        .find(|(_, line)| !line.trim().is_empty())
    else {
        return true;
    };
    if shortcut_footer(first)
        || first
            .trim()
            .chars()
            .all(|character| "─━═└┘╰╯│ ".contains(character))
    {
        return lines[index + 1..]
            .iter()
            .all(|line| line.trim().is_empty() || warning_footer(line));
    }
    index > 0 && status_footer(first, &lines[index + 1..])
}

pub(super) fn status_footer(first: &str, rest: &[&str]) -> bool {
    if !first.starts_with("  ") {
        return false;
    }
    let mut segments = first.trim().split(" · ");
    let (Some(model), Some(location)) = (segments.next(), segments.next()) else {
        return false;
    };
    if model.trim().is_empty()
        || !["/", "~/", "./", "../"]
            .iter()
            .any(|prefix| location.starts_with(prefix))
        || segments.any(|segment| segment.trim().is_empty())
        || first.trim_end().ends_with(" ·")
    {
        return false;
    }
    let mut remaining = rest.iter().filter(|line| !line.trim().is_empty());
    remaining.next().is_none_or(|line| {
        warning_footer(line) || shortcut_footer(status_hint(line)) || queue_footer(line)
    }) && remaining.next().is_none()
}

pub(crate) fn empty_composer(frame: &str) -> bool {
    composer(&lines(frame))
        && input_draft(frame).is_empty()
        && !busy(frame)
        && detect(frame, 0).is_none()
}

pub(crate) fn first_input_ready(frame: &str) -> bool {
    let observation = observe(
        &PaneEvidence {
            frame,
            running: true,
            binding: None,
            rollout: None,
            recent: false,
            now: 0,
        },
        &serde_json::json!({}),
    );
    observation.activity == "idle"
        && observation.reason == "Ready for first message"
        && observation.last_message.is_empty()
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
        Value::Number(n) => n.as_f64() != Some(0.0),
        _ => true,
    }
}

#[cfg(test)]
mod bordered_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocking_screens_override_working_evidence() -> Result<(), Box<dyn std::error::Error>> {
        for (fixture, kind) in [
            ("trust--folder-files", "trust"),
            ("login", "login"),
            ("picker", "picker"),
        ] {
            let fixture: Value = serde_json::from_str(&std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
                    "tests/fixtures/runtimes/screens/codex/{fixture}.json"
                )),
            )?)?;
            let frame = fixture["screen"].as_str().ok_or("screen missing")?;
            let observation = observe(
                &PaneEvidence {
                    frame,
                    running: true,
                    binding: None,
                    rollout: None,
                    recent: true,
                    now: 100,
                },
                &serde_json::json!({"state":"working","session_id":"fixture-session"}),
            );
            assert_eq!(observation.activity, "needs_you", "{kind}");
            let blocked = observation.blocked.ok_or("block missing")?;
            assert_eq!(blocked.kind, kind);
            assert_eq!(observation.reason, blocked.text);
            assert!(!observation.reason.is_empty());
            assert_ne!(observation.turn_active, Some(true));
            if kind == "trust" {
                assert_eq!(observation.reason, "Do you trust the files in this folder?");
                assert!(detect(&format!("{frame}\n❯ "), 100).is_none());
            }
        }
        Ok(())
    }
}
