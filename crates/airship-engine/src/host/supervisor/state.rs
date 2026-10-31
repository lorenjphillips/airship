use super::*;
use std::collections::VecDeque;

pub(super) struct State {
    pub parser: vt100::Parser,
    replay: VecDeque<u8>,
    offset: u64,
    pub dead: bool,
    pub drained: bool,
    pub exit_status: Option<i32>,
}

impl State {
    pub fn new() -> Self {
        Self {
            parser: vt100::Parser::new(24, 80, SCROLLBACK_LINES),
            replay: VecDeque::new(),
            offset: 0,
            dead: false,
            drained: false,
            exit_status: None,
        }
    }

    pub fn output(&mut self, bytes: &[u8]) {
        self.parser.process(bytes);
        self.offset += bytes.len() as u64;
        self.replay.extend(bytes);
        let excess = self.replay.len().saturating_sub(REPLAY_BYTES);
        self.replay.drain(..excess);
    }

    pub fn read(&self, offset: Option<u64>) -> Reply {
        let start = self.offset - self.replay.len() as u64;
        let reset = offset.is_none_or(|offset| offset < start || offset > self.offset);
        let (bytes, offset) = if reset {
            (self.parser.screen().state_formatted(), self.offset)
        } else {
            let requested = offset.unwrap_or(self.offset);
            let bytes: Vec<_> = self
                .replay
                .iter()
                .skip((requested - start) as usize)
                .take(32768)
                .copied()
                .collect();
            let next = requested + bytes.len() as u64;
            (bytes, next)
        };
        Reply {
            bytes,
            offset,
            reset,
            dead: self.dead && self.drained && offset == self.offset,
            exit_status: self.exit_status,
            ..Reply::default()
        }
    }

    pub fn screen(&self, offset: Option<u64>) -> Reply {
        let reset = offset != Some(self.offset);
        Reply {
            bytes: if reset {
                self.parser.screen().state_formatted()
            } else {
                Vec::new()
            },
            offset: self.offset,
            reset,
            dead: self.dead && self.drained,
            exit_status: self.exit_status,
            ..Reply::default()
        }
    }

    pub fn capture_screen(&mut self, escapes: bool) -> io::Result<Reply> {
        self.capture(usize::from(self.parser.screen().size().0), escapes)
    }

    pub fn capture(&mut self, lines: usize, escapes: bool) -> io::Result<Reply> {
        if !(1..=50_000).contains(&lines) {
            return Err(invalid("invalid capture bound"));
        }
        let (height, width) = self.parser.screen().size();
        let mut rows = Vec::new();
        self.parser.screen_mut().set_scrollback(usize::MAX);
        let history = self.parser.screen().scrollback();
        let first = (history + usize::from(height)).saturating_sub(lines);
        for row in first..history + usize::from(height) {
            self.parser
                .screen_mut()
                .set_scrollback(history.saturating_sub(row));
            let screen = self.parser.screen();
            let index = if row < history { 0 } else { row - history };
            let text = if escapes {
                screen
                    .rows_formatted(0, width)
                    .nth(index)
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                    .unwrap_or_default()
            } else {
                screen.rows(0, width).nth(index).unwrap_or_default()
            };
            rows.push(text);
        }
        self.parser.screen_mut().set_scrollback(0);
        while rows.last().is_some_and(|row| row.trim().is_empty()) {
            rows.pop();
        }
        Ok(Reply {
            bytes: rows.join("\n").into_bytes(),
            ..Reply::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_bounds_offsets_and_snapshot_recovery() {
        let mut state = State::new();
        for _ in 0..300 {
            state.output(&[b'x'; 4096]);
        }
        assert_eq!(state.replay.len(), REPLAY_BYTES);
        assert!(state.read(Some(0)).reset);
        let snapshot = state.read(None);
        assert!(snapshot.reset);
        state.output(b"\r\nnew");
        let incremental = state.read(Some(snapshot.offset));
        assert!(!incremental.reset);
        assert_eq!(incremental.bytes, b"\r\nnew");
        assert_eq!(incremental.offset, snapshot.offset + 5);
        assert!(state.read(Some(u64::MAX)).reset);
    }

    #[test]
    fn dim_placeholder_attributes_survive_capture() -> io::Result<()> {
        let mut state = State::new();
        state.output(b"> \x1b[2mplaceholder\x1b[0m");
        assert!(
            state
                .parser
                .screen()
                .cell(0, 2)
                .is_some_and(|cell| cell.dim())
        );
        let capture = String::from_utf8(state.capture(24, true)?.bytes).map_err(invalid)?;
        assert!(capture.contains("\x1b[2m"));
        assert!(crate::runtimes::claude::screen::input_draft(&capture).is_empty());
        Ok(())
    }

    #[test]
    fn viewport_capture_excludes_cleared_scrollback() -> io::Result<()> {
        let mut state = State::new();
        state.parser.screen_mut().set_size(3, 60);
        state.output(b"Working (esc to interrupt)\r\nold dialog\r\nold footer\r\nnext");
        state.output(b"\x1b[2J\x1b[H> ready");
        let history = String::from_utf8(state.capture(20, false)?.bytes).map_err(invalid)?;
        assert!(history.contains("esc to interrupt"));
        let screen = String::from_utf8(state.capture_screen(false)?.bytes).map_err(invalid)?;
        assert!(screen.contains("> ready"));
        assert!(!screen.contains("esc to interrupt"));
        assert!(!screen.contains("old dialog"));
        Ok(())
    }

    #[test]
    fn screen_unicode_alternate_resize_and_scrollback() -> io::Result<()> {
        let mut state = State::new();
        state.parser.screen_mut().set_size(3, 20);
        state.output("one\r\ntwo\r\n三\r\nfour".as_bytes());
        let capture = String::from_utf8(state.capture(20, false)?.bytes).map_err(invalid)?;
        assert!(capture.contains("one") && capture.contains("三") && capture.contains("four"));
        state.output(b"\x1b[?1049h\x1b[2J\x1b[Hdialog");
        assert!(state.parser.screen().alternate_screen());
        let screen = state.screen(None);
        assert!(!String::from_utf8_lossy(&screen.bytes).contains("\x1b[?1049"));
        assert!(state.screen(Some(screen.offset)).bytes.is_empty());
        assert_eq!(state.parser.screen().contents(), "dialog");
        state.output(b"\x1b[?1049l");
        assert!(!state.parser.screen().alternate_screen());
        assert!(state.parser.screen().contents().contains("four"));
        state.parser.screen_mut().set_size(4, 30);
        assert_eq!(state.parser.screen().size(), (4, 30));
        state.dead = true;
        assert!(!state.read(None).dead);
        state.drained = true;
        assert!(state.read(None).dead);
        Ok(())
    }
}
