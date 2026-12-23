mod unnumbered;

use serde_json::Value;

use super::super::{
    Blocked, Observation,
    dialog_identity::{layout_lines, stable},
};
use super::{session, string};
use unnumbered::{trust_label, unnumbered_question, unnumbered_trust};

pub fn visible(frame: &str, drop_dim: bool) -> String {
    let frame = &super::composer::without_suggestion_cursor(frame, drop_dim);
    let mut output = String::new();
    let mut chars = frame.chars().peekable();
    let mut dim = false;
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            let mut parameters = String::new();
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    if c == 'm' {
                        let parts: Vec<_> = parameters.split([';', ':']).collect();
                        let mut i = 0;
                        while i < parts.len() {
                            match parts[i] {
                                "38" | "48" | "58" => {
                                    i += if parts.get(i + 1) == Some(&"5") { 2 } else { 4 }
                                }
                                "" | "0" | "22" => dim = false,
                                "2" => dim = true,
                                _ => {}
                            }
                            i += 1;
                        }
                    }
                    break;
                }
                parameters.push(c);
            }
        } else if !drop_dim || !dim || c == '\n' {
            output.push(c);
        }
    }
    output
}

pub(in crate::runtimes) fn pointer(line: &str) -> Option<&str> {
    line.strip_prefix(['❯', '›', '>']).map(str::trim)
}

pub(in crate::runtimes) fn option(line: &str) -> Option<(usize, &str)> {
    let s = pointer(line).unwrap_or(line);
    let digit_end = s.find(|c: char| !c.is_ascii_digit())?;
    if digit_end == 0 {
        return None;
    }
    let number = s[..digit_end].parse().ok()?;
    let rest = &s[digit_end..];
    let label = rest.strip_prefix(['.', ')'])?;
    if !label.starts_with(char::is_whitespace) {
        return None;
    }
    Some((number, label.trim()))
}

fn lines(frame: &str) -> Vec<String> {
    layout_lines(&visible(frame, false))
}

fn composer(lines: &[String]) -> bool {
    if !unnumbered_trust(lines).is_empty() {
        return false;
    }
    let selected = lines
        .iter()
        .rposition(|s| pointer(s).is_some() && option(s).is_some());
    lines
        .iter()
        .enumerate()
        .skip(lines.len().saturating_sub(5))
        .any(|(i, s)| selected.is_none_or(|j| i > j) && pointer(s).is_some() && option(s).is_none())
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

pub(crate) fn composer_separator(line: &str, marker: char) -> Option<char> {
    line.strip_prefix(marker)?
        .chars()
        .next()
        .filter(|separator| matches!(separator, ' ' | '\u{a0}'))
}

pub(crate) fn pasted_summary(displayed: &str, text: &str) -> bool {
    displayed
        .strip_prefix("[Pasted text #")
        .and_then(|value| value.strip_suffix(']'))
        .is_some_and(|value| {
            let (id, count) = value
                .split_once(" +")
                .map_or((value, None), |(id, count)| (id, Some(count)));
            id.parse::<u32>().is_ok_and(|id| id > 0)
                && match count {
                    Some(count) => {
                        count
                            .strip_suffix(" lines")
                            .and_then(|value| value.parse::<usize>().ok())
                            == Some(text.bytes().filter(|byte| *byte == b'\n').count())
                    }
                    None => !text.contains('\n'),
                }
        })
}

pub(crate) fn composer_footer(lines: &[&str]) -> bool {
    let mut rows = lines.iter().filter(|line| !line.trim().is_empty());
    let Some(first) = rows.next() else {
        return true;
    };
    let rule = |line: &str| {
        !line.starts_with(' ') && line.chars().all(|character| "─━═└┘╰╯│".contains(character))
    };
    let hint = |line: &str| {
        line.trim_start().starts_with("? for shortcuts")
            || (line.trim_start().starts_with("⏵") && line.contains("shift+tab"))
    };
    if rule(first) {
        rows.all(|line| line.starts_with("  ") || hint(line))
    } else {
        hint(first) && rows.next().is_none()
    }
}

pub(crate) fn has_composer(frame: &str) -> bool {
    unnumbered_question(&visible(frame, false)).is_none() && composer(&lines(frame))
}

pub(crate) fn first_input_ready(frame: &str) -> bool {
    has_composer(frame)
        && !busy(frame)
        && detect(frame, 0).is_none()
        && !lines(frame).iter().any(|line| {
            let line = line.to_lowercase();
            [
                "connecting to",
                "discovering tools",
                "loading tools",
                "starting mcp",
            ]
            .iter()
            .any(|marker| line.contains(marker))
        })
}

fn footer(line: &str) -> bool {
    let lower = line.to_lowercase();
    [
        "esc to ",
        "esc cancel",
        "esc quit",
        "enter to ",
        "enter select",
        "enter confirm",
        "enter continue",
        "return to ",
        "return select",
        "return confirm",
        "to navigate questions",
        "type your answer",
    ]
    .iter()
    .any(|s| lower.contains(s))
}

fn menu(lines: &[String]) -> &[String] {
    let trust = unnumbered_trust(lines);
    if !trust.is_empty() {
        return &lines[lines.len().saturating_sub(trust.len()).saturating_sub(4)..];
    }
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
    let trust = unnumbered_trust(region);
    if !trust.is_empty() {
        return trust
            .iter()
            .take(2)
            .map(|line| pointer(line).unwrap_or(line).into())
            .collect();
    }
    let start = region
        .iter()
        .rposition(|line| option(line).is_some_and(|(n, _)| n == 1))
        .unwrap_or(0);
    let region = &region[start..];
    let mut output: Vec<String> = Vec::new();
    for line in region {
        if trust_label(line) {
            output.push(pointer(line).unwrap_or(line).into());
        } else if let Some((_, label)) = option(line) {
            output.push(label.into());
        } else if !output.is_empty() {
            if footer(line) {
                break;
            }
            if let Some(last) = output.last_mut() {
                last.push(' ');
                last.push_str(line);
            }
        }
    }
    output
}

pub fn input_draft(frame: &str) -> String {
    if unnumbered_question(&visible(frame, false)).is_some() {
        return String::new();
    }
    let dialog = !menu(&lines(frame)).is_empty();
    if !dialog && let Some(draft) = super::composer::draft(frame) {
        return draft;
    }
    for line in frame.lines().rev() {
        let undimmed = visible(line, true);
        let clean = undimmed.trim().trim_matches('│').trim();
        if let Some(draft) = pointer(clean) {
            return if dialog && (option(clean).is_some() || trust_label(clean)) {
                String::new()
            } else {
                draft.into()
            };
        }
    }
    String::new()
}

pub fn last_line(frame: &str) -> String {
    visible(frame, false)
        .lines()
        .rev()
        .map(|s| {
            s.trim()
                .trim_matches(['│', '╭', '╮', '╰', '╯', '─', '┌', '┐', '└', '┘', ' '])
                .trim()
        })
        .find(|s| {
            !s.is_empty()
                && !s.starts_with("Pane is dead")
                && s.chars().any(|c| !"─━═-_>›❯ .·".contains(c))
        })
        .unwrap_or_default()
        .chars()
        .take(160)
        .collect()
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
}

fn login_error(line: &str) -> bool {
    let lower = line.to_lowercase();
    let mut line = lower.trim();
    if let Some(s) = line.strip_prefix('⎿') {
        line = s.trim();
    }
    if let Some(s) = line.strip_prefix("api error:") {
        line = s.trim();
        if let Some(s) = line.strip_prefix("401") {
            line = s.trim();
        }
    }
    if line == "not logged in · please run /login" {
        return true;
    }
    if let Some(rest) = line.strip_prefix("login expired") {
        return ["", ".", "!", " · please run /login"].contains(&rest);
    }
    for prefix in [
        "oauth token unavailable",
        "oauth token has expired",
        "oauth token is expired",
    ] {
        if let Some(rest) = line.strip_prefix(prefix) {
            return rest.is_empty()
                || rest.starts_with(['.', '!'])
                || rest == " · please run /login";
        }
    }
    false
}

fn blocked(kind: &str, text: String, options: Vec<String>, now: i64, source: &str) -> Blocked {
    let text: String = text.chars().take(200).collect();
    Blocked {
        kind: kind.into(),
        fingerprint: String::new(),
        text,
        options,
        since: now,
        source: source.into(),
    }
}

pub fn detect(frame: &str, now: i64) -> Option<Blocked> {
    let heads = |s: &str| option(s).is_some_and(|(n, _)| n == 1) || trust_label(s);
    let screen = visible(frame, false);
    let lines = layout_lines(&screen);
    if let Some(question) = unnumbered_question(&screen) {
        let body: String = question.body.concat().split_whitespace().collect();
        let found = blocked("question", question.title, question.options, now, "screen");
        let mut found = stable(found, &lines, &screen, |_| false);
        found.fingerprint = sha1(format!("{}\0{body}", found.fingerprint).as_bytes());
        return Some(found);
    }
    detect_layout(&lines, now).map(|found| stable(found, &lines, &screen, heads))
}
fn detect_layout(lines: &[String], now: i64) -> Option<Blocked> {
    let errors: Vec<_> = lines.iter().filter(|s| login_error(s)).cloned().collect();
    if !errors.is_empty() {
        return Some(blocked(
            "login",
            errors.join("\n"),
            Vec::new(),
            now,
            "screen",
        ));
    }
    let region = menu(lines);
    let tail = if !region.is_empty() {
        region
    } else if composer(lines) {
        &lines[lines.len().saturating_sub(4)..]
    } else {
        lines
    };
    for kind in ["login", "trust", "picker", "bypass_confirm"] {
        let matching: Vec<_> = tail
            .iter()
            .filter(|s| {
                let s = s.to_lowercase();
                let prefixes: &[&str] = match kind {
                    "login" => &[
                        "select login method:",
                        "not logged in",
                        "invalid api key",
                        "please log in",
                        "please sign in",
                        "/login",
                    ],
                    "trust" => &[
                        "do you trust",
                        "trust this",
                        "trust the",
                        "quick safety check:",
                        "is this a project you created or one you trust?",
                    ],
                    "picker" => &["select a conversation", "resume session"],
                    _ => &[
                        "enable bypass permissions",
                        "bypass permissions",
                        "enable dangerous mode",
                        "do you want to enable dangerous mode",
                        "do you want to use dangerous mode",
                    ],
                };
                prefixes.iter().any(|p| s.starts_with(p))
            })
            .cloned()
            .collect();
        if !matching.is_empty() && (!region.is_empty() || !composer(lines)) {
            return Some(blocked(
                kind,
                matching.join("\n"),
                options(region),
                now,
                "screen",
            ));
        }
    }
    if region.is_empty() {
        return None;
    }
    if !unnumbered_trust(lines).is_empty() {
        return Some(blocked(
            "trust",
            "Trust this folder?".into(),
            options(region),
            now,
            "screen",
        ));
    }
    let text = if let Some(index) = region.iter().rposition(|s| s.ends_with('?')) {
        let reason = index
            .checked_sub(1)
            .map(|i| region[i].as_str())
            .filter(|s| !s.ends_with('?') && !s.starts_with(['⏺', '●', '•', '❯', '›', '>']))
            .unwrap_or_default();
        if reason.is_empty() {
            region[index].clone()
        } else {
            format!("{reason} — {}", region[index])
        }
    } else {
        "Permission required".into()
    };
    let combined = region.join("\n").to_lowercase();
    let kind = if [
        "type your answer",
        "what would you",
        "which ",
        "how should",
        "enter to select",
    ]
    .iter()
    .any(|s| combined.contains(s))
    {
        "question"
    } else {
        "permission"
    };
    Some(blocked(kind, text, options(region), now, "screen"))
}

pub fn dialog_key(frame: &str, choice: usize) -> Option<&'static str> {
    if detect(frame, 0).is_some_and(|found| found.kind == "permission" && found.options.is_empty())
    {
        return None;
    }
    if let Some(question) = unnumbered_question(&visible(frame, false)) {
        return match choice {
            _ if !(1..=question.options.len()).contains(&choice) => None,
            _ if choice == question.selected => Some("Enter"),
            _ if choice < question.selected => Some("Up"),
            _ => Some("Down"),
        };
    }
    let lines = lines(frame);
    let trust = unnumbered_trust(&lines);
    if !trust.is_empty() {
        let selected = trust.iter().take(2).position(|s| pointer(s).is_some())? + 1;
        return match choice {
            1 | 2 if selected == choice => Some("Enter"),
            1 => Some("Up"),
            2 => Some("Down"),
            _ => None,
        };
    }
    menu(&lines)
        .iter()
        .rev()
        .filter(|s| pointer(s).is_some())
        .find_map(|s| {
            option(s).map(|(selected, _)| {
                if selected == choice {
                    "Enter"
                } else if selected < choice {
                    "Down"
                } else {
                    "Up"
                }
            })
        })
}

pub struct PaneEvidence<'a> {
    pub frame: &'a str,
    pub running: bool,
    pub record: Option<&'a Value>,
    pub records: &'a [Value],
    pub recent: bool,
    pub now: i64,
}

pub fn observe(pane: &PaneEvidence<'_>, state: &Value) -> Observation {
    observe_with_source(pane, state, false)
}

pub(crate) fn observe_with_source(
    pane: &PaneEvidence<'_>,
    state: &Value,
    source_complete: bool,
) -> Observation {
    let record = pane.record.unwrap_or(&Value::Null);
    let frame = pane.frame;
    let hook = if state["hooks_disabled"] == true {
        ""
    } else {
        string(&state["state"])
    };
    let native = string(&record["status"]);
    let sid = record
        .get("sessionId")
        .or_else(|| state.get("session_id"))
        .and_then(Value::as_str)
        .map(String::from);
    let mut last = string(&state["last_message"]).to_string();
    if last.is_empty() {
        last = session::last_assistant_text(pane.records);
    }
    let mut block = detect(frame, pane.now);
    if block.is_none() && !has_composer(frame) {
        if hook == "waiting"
            && !["idle_prompt", "auth_success"].contains(&string(&state["notify_type"]))
        {
            block = state
                .get("blocked")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .or_else(|| {
                    Some(blocked(
                        "permission",
                        if last.is_empty() {
                            "Waiting for input".into()
                        } else {
                            last.clone()
                        },
                        Vec::new(),
                        pane.now,
                        "hook",
                    ))
                });
        } else if native == "waiting" && record["waitingFor"] != "idle_prompt" {
            let reason = record["waitingFor"].as_str().unwrap_or("Waiting for input");
            block = Some(blocked(
                if reason.to_lowercase().contains("question") {
                    "question"
                } else {
                    "permission"
                },
                reason.into(),
                Vec::new(),
                pane.now,
                "session",
            ));
        }
    }
    let (activity, reason, active) = if let Some(block) = &block {
        ("needs_you", block.text.clone(), Some(false))
    } else if busy(frame)
        || matches!(hook, "working" | "compacting" | "ended")
        || (!["idle", "waiting"].contains(&hook) && native == "busy")
        || (native.is_empty()
            && !["idle", "waiting"].contains(&hook)
            && (busy(frame) || pane.recent))
    {
        ("working", String::new(), Some(true))
    } else if record.is_null()
        && !(source_complete && pane.running && has_composer(frame))
        && state["hooks_disabled"] != true
        && !["idle", "waiting"].contains(&hook)
        && state["started"].as_i64().is_some_and(|t| pane.now - t < 60)
    {
        ("starting", "waiting for session start".into(), None)
    } else if !pane.running && record.is_null() && frame.is_empty() {
        ("unknown", "runtime process not found".into(), None)
    } else if state["transcript"].is_null() && !has_composer(frame) {
        ("unknown", "waiting for input box".into(), None)
    } else if last.trim_end().ends_with('?') {
        (
            "asked",
            last.lines().next_back().unwrap_or_default().into(),
            Some(false),
        )
    } else {
        (
            "idle",
            if native == "shell" {
                "a background shell is running".into()
            } else {
                String::new()
            },
            Some(false),
        )
    };
    Observation {
        activity: activity.into(),
        reason,
        since: super::usage::epoch_seconds(&record["statusUpdatedAt"])
            .or_else(|| state["updated"].as_i64()),
        blocked: block,
        draft: input_draft(frame),
        turn_active: active,
        session_id: sid,
        transcript: state["transcript"].as_str().map(String::from),
        ctx_tokens: session::ctx_tokens(pane.records),
        last_message: if last.is_empty() {
            last_line(frame)
        } else {
            last
        },
        model_seen: pane
            .records
            .iter()
            .rev()
            .find_map(|r| r["message"]["model"].as_str().map(String::from)),
    }
}

pub fn idle_reason(observation: &Observation, running: bool) -> &'static str {
    if !running {
        "not running"
    } else if observation.blocked.is_some() {
        "dialog open"
    } else if observation.activity == "starting" {
        "starting"
    } else if observation.turn_active != Some(false) {
        "busy"
    } else {
        ""
    }
}

pub fn ready_reason(observation: &Observation, running: bool) -> &'static str {
    let idle = idle_reason(observation, running);
    if !idle.is_empty() {
        idle
    } else if !observation.draft.is_empty() {
        "draft in input"
    } else {
        ""
    }
}

pub(crate) fn sha1(bytes: &[u8]) -> String {
    let mut padded = bytes.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&(bytes.len() as u64 * 8).to_be_bytes());
    let mut state = [
        0x67452301u32,
        0xefcdab89,
        0x98badcfe,
        0x10325476,
        0xc3d2e1f0,
    ];
    for block in padded.as_chunks::<64>().0 {
        let mut words = [0u32; 80];
        for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            words[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        for i in 16..80 {
            words[i] = (words[i - 3] ^ words[i - 8] ^ words[i - 14] ^ words[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = state;
        for (i, word) in words.iter().enumerate() {
            let (f, k) = match i {
                0..20 => ((b & c) | ((!b) & d), 0x5a827999u32),
                20..40 => (b ^ c ^ d, 0x6ed9eba1),
                40..60 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc),
                _ => (b ^ c ^ d, 0xca62c1d6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = next;
        }
        for (slot, value) in state.iter_mut().zip([a, b, c, d, e]) {
            *slot = slot.wrapping_add(value);
        }
    }
    state.iter().map(|v| format!("{v:08x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verified_source_replaces_startup_hook_without_opening_busy_input() {
        let mut pane = PaneEvidence {
            frame: "❯ ",
            running: true,
            record: None,
            records: &[],
            recent: false,
            now: 100,
        };
        let startup = serde_json::json!({"started":99,"session_id":"fixture-session"});
        assert_eq!(
            observe_with_source(&pane, &startup, false).activity,
            "starting"
        );
        let ready = observe_with_source(&pane, &startup, true);
        assert_eq!(ready_reason(&ready, true), "");
        assert_eq!(ready.turn_active, Some(false));
        pane.recent = true;
        assert_eq!(
            ready_reason(&observe_with_source(&pane, &startup, true), true),
            "busy"
        );
        pane.recent = false;
        for hook in ["working", "compacting", "ended"] {
            let state = serde_json::json!({"started":99,"state":hook});
            assert_eq!(
                ready_reason(&observe_with_source(&pane, &state, true), true),
                "busy"
            );
        }
        let busy = serde_json::json!({"status":"busy"});
        pane.record = Some(&busy);
        assert_eq!(
            ready_reason(&observe_with_source(&pane, &startup, true), true),
            "busy"
        );
        pane.record = None;
        pane.frame = "Starting tools";
        assert_ne!(
            ready_reason(&observe_with_source(&pane, &startup, true), true),
            ""
        );
    }

    #[test]
    fn blocking_screens_override_working_evidence() -> Result<(), Box<dyn std::error::Error>> {
        for (fixture, kind) in [
            ("trust--folder-files", "trust"),
            ("login", "login"),
            ("picker", "picker"),
            ("bypass_confirm", "bypass_confirm"),
        ] {
            let fixture: Value = serde_json::from_str(&std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
                    "tests/fixtures/runtimes/screens/claude/{fixture}.json"
                )),
            )?)?;
            let frame = fixture["screen"].as_str().ok_or("screen missing")?;
            let observation = observe(
                &PaneEvidence {
                    frame,
                    running: true,
                    record: None,
                    records: &[],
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

    #[test]
    fn workspace_safety_trust_blocks_start_and_supports_choices()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/runtimes/screens/claude/trust--workspace-safety.json"
        ))?;
        let frame = fixture["screen"].as_str().ok_or("screen missing")?;
        let observation = observe(
            &PaneEvidence {
                frame,
                running: true,
                record: None,
                records: &[],
                recent: false,
                now: 100,
            },
            &serde_json::json!({"started":99}),
        );
        assert_eq!(observation.activity, "needs_you");
        let block = observation.blocked.ok_or("trust missing")?;
        assert_eq!(block.kind, "trust");
        assert_eq!(block.options, ["Yes, I trust this folder", "No, exit"]);
        assert_eq!(dialog_key(frame, 1), Some("Enter"));
        assert_eq!(dialog_key(frame, 2), Some("Down"));
        let moved = frame.replace("❯ 1.", "  1.").replace("  2.", "❯ 2.");
        assert_eq!(dialog_key(&moved, 2), Some("Enter"));
        assert_eq!(dialog_key(&moved, 1), Some("Up"));
        assert_eq!(
            detect(&moved, 101).ok_or("trust missing")?.fingerprint,
            block.fingerprint
        );
        assert!(detect(&format!("{frame}\n❯ "), 101).is_none());
        Ok(())
    }

    #[test]
    fn dialog_navigation_uses_the_latest_menu_selection() {
        let frame = "Do you want to proceed?\n❯ 1. Yes, proceed\n  2. No, cancel\nEnter to confirm · Esc to cancel\nBash command\n  cargo test\nDo you want to proceed?\n  1. Yes, proceed\n❯ 2. No, cancel\nEnter to confirm · Esc to cancel";
        assert_eq!(dialog_key(frame, 2), Some("Enter"));
        assert_eq!(dialog_key(frame, 1), Some("Up"));
    }
}
