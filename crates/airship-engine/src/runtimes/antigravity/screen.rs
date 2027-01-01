use crate::runtimes::{Blocked, Observation, ReadAdapter, ReadInput, ReadTurn, claude};

const SETUP: &str = "Antigravity's first-run setup covers this session. Finish agy's setup in Terminal: choose a color scheme, then answer its Terms of Service and data use page.";
const WELCOME: &str = "WelcometoAntigravityCLI!";
const FOOTER: &str = "↑/↓Navigate·enter";
const STATUS_ROWS: usize = 4;

struct Page {
    heading: &'static str,
    button: &'static str,
    body: &'static [&'static str],
    choices: &'static [&'static str],
}

const PAGES: [Page; 2] = [
    Page {
        heading: "Chooseyourcolorscheme:",
        button: "Next",
        body: &[
            "solarizedlight",
            "colorblind-friendlylight",
            "solarizeddark",
            "colorblind-friendlydark",
            "tokyonight",
        ],
        choices: &[
            "terminal",
            "light",
            "solarized",
            "colorblind",
            "dark",
            "tokyo",
            "Next",
            "[Next",
            "you:",
        ],
    },
    Page {
        heading: "TermsofService&DataUse",
        button: "Done",
        body: &[
            "AIcodingagentsareknowntohavecertainsecurityrisks",
            "IagreetohelpimproveAntigravityCLI",
            "https://antigravity.google/terms",
            "https://policies.google.com/privacy",
        ],
        choices: &["[", "Previous", "Done"],
    },
];

fn squeeze(text: &str) -> String {
    text.split_whitespace().collect()
}

fn footer(rows: &[String]) -> Option<usize> {
    (0..rows.len())
        .rev()
        .find(|&start| rows[start].starts_with('↑') && rows[start..].concat().starts_with(FOOTER))
}

impl Page {
    fn shows_body(&self, text: &str) -> bool {
        self.body.iter().any(|part| text.contains(part))
    }

    fn above_footer(&self, text: &str) -> bool {
        text.trim_end_matches(']').ends_with(self.button)
            && (text.contains(self.heading) || self.shows_body(text))
    }

    fn cut_off_below(&self, rows: &[String], text: &str) -> bool {
        text.strip_prefix(WELCOME)
            .unwrap_or(text)
            .starts_with(self.heading)
            && self.shows_body(text)
            && rows
                .iter()
                .filter_map(|row| row.strip_prefix('>'))
                .all(|row| self.choices.iter().any(|choice| row.starts_with(choice)))
    }
}

pub fn detect(frame: &str, now: i64) -> Option<Blocked> {
    let screen = claude::screen::visible(frame, false);
    let rows: Vec<_> = screen
        .lines()
        .map(squeeze)
        .filter(|row| !row.is_empty())
        .collect();
    let setup = if let Some(footer) = footer(&rows) {
        let text = rows[..footer].concat();
        let below = &rows[footer + 1..];
        below.len() <= STATUS_ROWS
            && !below.iter().any(|row| row.starts_with('>'))
            && PAGES.iter().any(|page| page.above_footer(&text))
    } else {
        let text = rows.concat();
        PAGES.iter().any(|page| page.cut_off_below(&rows, &text))
    };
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
