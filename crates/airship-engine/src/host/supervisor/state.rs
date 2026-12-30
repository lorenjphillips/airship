use super::*;
use std::collections::VecDeque;

pub(super) struct State {
    pub parser: vt100::Parser,
    replay: VecDeque<u8>,
    offset: u64,
    pub revision: u64,
    history: u64,
    escape_pending: bool,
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
            revision: 0,
            history: 0,
            escape_pending: false,
            dead: false,
            drained: false,
            exit_status: None,
        }
    }

    pub fn output(&mut self, bytes: &[u8]) {
        let mut start = 0;
        for (index, &byte) in bytes.iter().enumerate() {
            match byte {
                0x1b => self.escape_pending = true,
                b'[' if self.escape_pending => {}
                b'@'..=b'~' if self.escape_pending => {
                    self.escape_pending = false;
                    if matches!(byte, b'h' | b'l' | b'c' | b'S') {
                        self.process_run(&bytes[start..index]);
                        self.process_run(&bytes[index..=index]);
                        start = index + 1;
                    }
                }
                b'\n' | 0x0b | 0x0c => {
                    self.process_run(&bytes[start..=index]);
                    start = index + 1;
                }
                _ => {}
            }
        }
        self.process_run(&bytes[start..]);
        self.parser.screen_mut().set_scrollback(0);
        self.offset += bytes.len() as u64;
        self.revision = self.revision.wrapping_add(1);
        self.replay.extend(bytes);
        let excess = self.replay.len().saturating_sub(REPLAY_BYTES);
        self.replay.drain(..excess);
    }

    fn process_run(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(SCROLLBACK_LINES - 1) {
            let screen = self.parser.screen_mut();
            if screen.alternate_screen() {
                self.parser.process(chunk);
                continue;
            }
            screen.set_scrollback(1);
            let anchor = screen.scrollback();
            self.parser.process(chunk);
            let screen = self.parser.screen_mut();
            if anchor == 0 {
                screen.set_scrollback(SCROLLBACK_LINES);
            }
            self.history += screen.scrollback().saturating_sub(anchor) as u64;
        }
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

    fn append_history(&mut self, since: u64, bytes: &mut Vec<u8>) {
        let screen = self.parser.screen_mut();
        let (_, width) = screen.size();
        screen.set_scrollback(self.history.saturating_sub(since) as usize);
        for row in (1..=screen.scrollback()).rev() {
            screen.set_scrollback(row);
            bytes.extend_from_slice(b"\x1b[0m\x1b[H\x1b[2K");
            if let Some(text) = screen.rows(0, width).next() {
                bytes.extend_from_slice(text.as_bytes());
            }
            bytes.extend_from_slice(b"\x1b[9999;1H\n");
        }
        screen.set_scrollback(0);
    }

    pub fn screen(&mut self, revision: Option<u64>, history: Option<u64>) -> Reply {
        let reset = revision != Some(self.revision);
        let mut bytes = Vec::new();
        if reset {
            if let Some(since) = history {
                self.append_history(since, &mut bytes);
            }
            bytes.extend(self.parser.screen().state_formatted());
        }
        Reply {
            bytes,
            history: if self.parser.screen().alternate_screen() {
                history.unwrap_or_default()
            } else {
                self.history
            },
            offset: self.revision,
            reset,
            dead: self.dead && self.drained,
            exit_status: self.exit_status,
            ..Reply::default()
        }
    }

    pub fn capture_screen(&self, escapes: bool) -> Reply {
        let screen = self.parser.screen();
        let bytes = if escapes {
            let (height, width) = screen.size();
            let mut bytes = Vec::new();
            for (index, row) in (0..height).zip(screen.rows_formatted(0, width)) {
                bytes.extend(row);
                if !screen.row_wrapped(index) {
                    bytes.push(b'\n');
                }
            }
            while bytes.last() == Some(&b'\n') {
                bytes.pop();
            }
            bytes
        } else {
            screen.contents().into_bytes()
        };
        Reply {
            bytes,
            ..Reply::default()
        }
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
            let index = row.saturating_sub(history);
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
    fn history_is_independent_of_read_boundaries() {
        let stream = "abcde界xyz\r\n\x1b[?25;47hhidden\r\nmore\x1b[?47l123456789\x1b[?1049h\
                      alt\r\nalt\r\n\x1b[?1049l\x1b[2Safter\r\n";
        assert_read_boundaries(stream);
        assert_read_boundaries(&format!("{stream}\x1bc1234567890123\r\n"));
    }

    fn assert_read_boundaries(stream: &str) {
        let mut reference = State::new();
        reference.parser.screen_mut().set_size(2, 4);
        for byte in stream.as_bytes() {
            reference.output(std::slice::from_ref(byte));
        }
        for split in 0..=stream.len() {
            let mut state = State::new();
            state.parser.screen_mut().set_size(2, 4);
            let (first, second) = stream.as_bytes().split_at(split);
            state.output(first);
            state.output(second);
            assert_eq!(state.history, reference.history, "split at {split}");
            assert_eq!(state.parser.screen().scrollback(), 0);
            assert_eq!(state.read(Some(0)).bytes, stream.as_bytes());
            assert_eq!(
                state.screen(None, Some(0)).bytes,
                reference.screen(None, Some(0)).bytes
            );
        }
    }

    #[test]
    fn history_counts_wraps_and_scroll_commands_beyond_capacity() {
        let mut state = State::new();
        state.parser.screen_mut().set_size(2, 2);
        let rows = SCROLLBACK_LINES * 3;
        state.output(&vec![b'x'; rows * 2]);
        assert_eq!(state.history, (rows - 2) as u64);
        state.parser.screen_mut().set_size(10, 2);
        state.output(&b"\x1b[10S".repeat(SCROLLBACK_LINES));
        assert_eq!(state.history, (rows - 2 + 10 * SCROLLBACK_LINES) as u64);
    }

    #[test]
    #[ignore = "run with --release --ignored --nocapture to measure supervisor throughput"]
    fn output_throughput() {
        let mut state = State::new();
        let line = b"\x1b[32mfinished\x1b[0m processing a synthetic task with a line of output\r\n";
        let burst = line.repeat(128);
        state.output(&burst.repeat(16));
        let before = state.history;
        let start = Instant::now();
        for _ in 0..1024 {
            state.output(&burst);
        }
        let elapsed = start.elapsed();
        assert_eq!(state.history - before, 128 * 1024);
        eprintln!(
            "supervisor output: {:.2} MiB/s",
            burst.len() as f64 / 1024.0 / elapsed.as_secs_f64()
        );
    }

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
    fn app_snapshot_scrolls_only_new_history_into_the_primary_screen() {
        let mut state = State::new();
        state.parser.screen_mut().set_size(3, 20);
        let mut client = vt100::Parser::new(3, 20, 20);
        state.output(b"first\r\nsecond\r\nthird\r\nfourth");
        let first = state.screen(None, Some(0));
        client.process(&first.bytes);
        assert_eq!(client.screen().contents(), "second\nthird\nfourth");
        assert!(
            !state
                .screen(None, None)
                .bytes
                .windows(5)
                .any(|w| w == b"first")
        );

        state.output(b"\x1b[?1049hstart");
        let alternate = state.screen(Some(first.offset), Some(first.history));
        client.process(&alternate.bytes);
        state.output(b"\x1b[?1049l\r\nfifth");
        let next = state.screen(Some(alternate.offset), Some(alternate.history));
        client.process(&next.bytes);
        client.process(&state.screen(None, Some(next.history)).bytes);
        assert_eq!(client.screen().contents(), "third\nfourth\nfifth");
        client.screen_mut().set_scrollback(20);
        assert_eq!(client.screen().scrollback(), 2);
        assert_eq!(client.screen().contents(), "first\nsecond\nthird");
        assert_eq!(state.parser.screen().scrollback(), 0);
    }

    #[test]
    fn app_history_keeps_advancing_after_the_scrollback_buffer_fills() {
        let mut state = State::new();
        state.parser.screen_mut().set_size(2, 20);
        state.output(&b"old\r\n".repeat(SCROLLBACK_LINES + 1));
        let first = state.screen(None, None);
        assert_eq!(first.history, SCROLLBACK_LINES as u64);
        state.output(&b"old\r\n".repeat(SCROLLBACK_LINES + 10));
        let burst = state.screen(None, None);
        assert_eq!(burst.history, first.history + SCROLLBACK_LINES as u64 + 10);
        state.output(b"new\r\n");
        let next = state.screen(Some(burst.offset), Some(burst.history));
        assert_eq!(next.history, burst.history + 1);
        assert_eq!(
            String::from_utf8_lossy(&next.bytes).matches("old").count(),
            1
        );
    }

    #[test]
    fn full_history_counts_primary_rows_across_alternate_screen_transitions() {
        let mut state = State::new();
        state.parser.screen_mut().set_size(2, 20);
        state.output(&b"old\r\n".repeat(SCROLLBACK_LINES + 1));
        let first = state.screen(None, None);
        state.output(b"before\r\n\x1b[?1049hhidden\r\nmore\r\n\x1b[?1049");
        let alternate = state.screen(Some(first.offset), Some(first.history));
        assert_eq!(alternate.history, first.history);
        state.output(b"lafter\r\nlast\r\n");
        let next = state.screen(Some(alternate.offset), Some(alternate.history));
        assert_eq!(next.history, first.history + 3);
        let mut client = vt100::Parser::new(2, 20, 10);
        client.process(&next.bytes);
        client.screen_mut().set_scrollback(10);
        assert_eq!(client.screen().scrollback(), 3);
        assert_eq!(client.screen().contents(), "old\nbefore");
        client.screen_mut().set_scrollback(1);
        assert_eq!(client.screen().contents(), "after\nlast");
    }

    #[test]
    fn each_client_scrolls_at_its_own_bottom_row() {
        let mut state = State::new();
        let mut tall = vt100::Parser::new(40, 80, 10);
        let mut short = vt100::Parser::new(24, 80, 10);
        state.parser.screen_mut().set_size(40, 80);
        let first = state.screen(None, Some(0));
        tall.process(&first.bytes);
        state.parser.screen_mut().set_size(24, 80);
        let second = state.screen(None, Some(0));
        short.process(&second.bytes);
        state.output(b"history\r\n");
        state.output(&b"line\r\n".repeat(23));
        for (client, cursor) in [(&mut short, second), (&mut tall, first)] {
            let next = state.screen(Some(cursor.offset), Some(cursor.history));
            client.process(&next.bytes);
            client.process(&state.screen(None, Some(next.history)).bytes);
            client.screen_mut().set_scrollback(10);
            assert_eq!(client.screen().scrollback(), 1);
            assert!(client.screen().contents().starts_with("history\n"));
        }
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
        let screen = String::from_utf8(state.capture_screen(false).bytes).map_err(invalid)?;
        assert!(screen.contains("> ready"));
        assert!(!screen.contains("esc to interrupt"));
        assert!(!screen.contains("old dialog"));
        Ok(())
    }

    #[test]
    fn screen_capture_joins_only_terminal_wraps() {
        let mut state = State::new();
        state.parser.screen_mut().set_size(8, 10);
        state.output(b"echo hello  pwd\r\necho hello\r\n  pwd");
        for escapes in [false, true] {
            assert_eq!(
                state.capture_screen(escapes).bytes,
                b"echo hello  pwd\necho hello\n  pwd"
            );
        }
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
        let screen = state.screen(None, None);
        assert!(!String::from_utf8_lossy(&screen.bytes).contains("\x1b[?1049"));
        assert!(state.screen(Some(screen.offset), None).bytes.is_empty());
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
