use crate::runtimes::{Blocked, Observation, ReadAdapter, ReadInput, ReadTurn, claude};

const SETUP: &str = "Antigravity's first-run setup covers this session. Finish agy's setup in Terminal: choose a color scheme, then answer its Terms of Service and data use page.";
const PAGES: [(&str, &str); 2] = [
    ("Choose your color scheme:", "Next"),
    ("Terms of Service & Data Use", "Done"),
];
const FOOTER: &str = "↑/↓ Navigate · enter ";
const STATUS_ROWS: usize = 2;

pub fn detect(frame: &str, now: i64) -> Option<Blocked> {
    let screen = claude::screen::visible(frame, false);
    let rows: Vec<_> = screen
        .lines()
        .map(str::trim)
        .filter(|row| !row.is_empty())
        .collect();
    let footer = rows.iter().rposition(|row| row.starts_with(FOOTER))?;
    let button = rows[..footer].last()?;
    let setup = rows.len() - footer - 1 <= STATUS_ROWS
        && PAGES.iter().any(|(heading, label)| {
            button.trim_end_matches(']').ends_with(label)
                && rows[..footer].iter().any(|row| row.starts_with(heading))
        });
    setup.then(|| Blocked {
        kind: "setup".into(),
        text: SETUP.into(),
        options: Vec::new(),
        fingerprint: claude::screen::sha1(b"setup\0antigravity"),
        since: now,
        source: "screen".into(),
    })
}

pub fn delivery_screen(frame: &str, observation: &mut Observation, now: i64) {
    observation.blocked = detect(frame, now);
    observation.activity = "unknown".into();
    observation.turn_active = None;
}

pub fn observe(input: &ReadInput<'_>) -> ReadTurn {
    let session_id = super::session::selected(input);
    let transcript = session_id
        .as_deref()
        .and_then(|id| super::session::path(input.config, id))
        .map(|path| path.display().to_string());
    let present = transcript.is_some();
    let diagnostic = "Antigravity activity and input readiness are unavailable; use Attach";
    let mut observation = Observation {
        activity: if input.running { "unknown" } else { "exited" }.into(),
        reason: diagnostic.into(),
        since: None,
        blocked: None,
        draft: String::new(),
        turn_active: None,
        session_id,
        transcript,
        ctx_tokens: None,
        last_message: String::new(),
        model_seen: None,
    };
    if input.running {
        ReadAdapter::Antigravity.observe_screen(input.frame, &mut observation, input.now);
    }
    ReadTurn {
        title: None,
        observation,
        events: Vec::new(),
        retained: None,
        continuation: false,
        complete: present,
        first_input_ready: false,
        source_present: present,
        input_error: Some(diagnostic.into()),
        history_seen: false,
        reconciliation: false,
        reset: false,
        diagnostic: Some(diagnostic.into()),
        window: None,
        tokens: None,
        usage: None,
        offset: 0,
    }
}
