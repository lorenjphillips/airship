use super::{InputRender, ReadAdapter};

pub(crate) struct Composer {
    pub text: String,
    pub cleared: String,
    pub scrolled: Option<Scrolled>,
}

#[derive(Clone, Copy)]
pub(crate) enum Scrolled {
    Counted { rows: usize, columns: usize },
    Uncounted,
}

impl Composer {
    pub(super) fn shows_tail_of(&self, text: &str) -> bool {
        let shown = display_characters(&self.text);
        !shown.is_empty()
            && display_characters(text).ends_with(&shown)
            && match self.scrolled {
                Some(Scrolled::Counted { rows, .. }) => self
                    .hidden_rows(text)
                    .is_some_and(|expected| rows <= expected + 1 + expected / 8),
                Some(Scrolled::Uncounted) => true,
                None => false,
            }
    }

    fn hidden_rows(&self, text: &str) -> Option<usize> {
        let Some(Scrolled::Counted { columns, .. }) = self.scrolled else {
            return None;
        };
        let mut ends = text
            .char_indices()
            .filter(|(_, character)| !character.is_whitespace())
            .map(|(index, character)| index + character.len_utf8());
        let shown = display_characters(&self.text).chars().count();
        let hidden = ends.clone().count().checked_sub(shown)?;
        let end = ends.nth(hidden.checked_sub(1)?)?;
        Some(wrapped_rows(&text[..end], columns.max(1)))
    }
}

pub(crate) fn display_characters(text: &str) -> String {
    text.split_whitespace().collect()
}

fn wrapped_rows(text: &str, columns: usize) -> usize {
    let wide = |character: char| matches!(character, '\u{1100}'..='\u{115f}' | '\u{2e80}'..='\u{a4cf}' | '\u{ac00}'..='\u{d7a3}' | '\u{f900}'..='\u{faff}' | '\u{ff00}'..='\u{ff60}' | '\u{1f300}'..='\u{1faff}');
    text.split('\n')
        .map(|line| {
            let (mut rows, mut used) = (1, 0);
            for word in line.split(' ') {
                let width = word.chars().count() + word.chars().filter(|c| wide(*c)).count();
                if used > 0 && used + width > columns {
                    rows += 1;
                    used = 0;
                }
                rows += width.saturating_sub(1) / columns;
                used += width % columns + 1;
            }
            rows
        })
        .sum()
}

impl ReadAdapter {
    pub fn shows_input_box(self, frame: &str) -> bool {
        self.composer_input(frame).is_some()
    }

    pub fn composer_holds_only(self, frame: &str, text: &str) -> bool {
        matches!(self.input_render(frame, text), InputRender::Ready(_))
            && self
                .composer_input(frame)
                .is_some_and(|composer| match composer.scrolled {
                    None => display_characters(&composer.text) == display_characters(text),
                    Some(Scrolled::Uncounted) => false,
                    Some(Scrolled::Counted { rows, .. }) => {
                        composer.hidden_rows(text) == Some(rows)
                    }
                })
    }
}

#[cfg(test)]
#[path = "composer_tests.rs"]
mod tests;
