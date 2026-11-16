#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Rust,
    Swift,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommentKind {
    Line,
    Doc,
    Block,
}
pub struct Comment {
    pub kind: CommentKind,
    pub start: usize,
    pub end: usize,
    pub line: usize,
}
pub struct Lexed {
    pub comments: Vec<Comment>,
    pub masked: String,
}
enum Frame {
    Code(usize),
    String { hashes: usize, quotes: usize },
    Regex(usize),
}
struct Lexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    masked: Vec<u8>,
    comments: Vec<Comment>,
    pos: usize,
    line: usize,
}
impl Lexer<'_> {
    fn at(&self, token: &[u8]) -> bool {
        self.bytes[self.pos..].starts_with(token)
    }
    fn hashes_at(&self, start: usize, count: usize) -> bool {
        self.bytes
            .get(start..)
            .and_then(|b| b.get(..count))
            .is_some_and(|b| b.iter().all(|b| *b == b'#'))
    }
    fn advance(&mut self, end: usize, mask: bool) {
        let end = end.min(self.bytes.len());
        for i in self.pos..end {
            if self.bytes[i] == b'\n' {
                self.line += 1;
            } else if mask && self.bytes[i] != b'\r' {
                self.masked[i] = b' ';
            }
        }
        self.pos = end;
    }
    fn scalar_end(&self, start: usize) -> usize {
        if self.bytes.get(start).is_some_and(u8::is_ascii) {
            return start + 1;
        }
        self.src
            .get(start..)
            .and_then(|s| s.chars().next())
            .map_or(start, |c| start + c.len_utf8())
    }
    fn comment(&mut self) -> bool {
        if self.bytes[self.pos] != b'/' {
            return false;
        }
        let start = self.pos;
        let line = self.line;
        let kind = if self.at(b"//") {
            if (self.at(b"///") && !self.at(b"////")) || self.at(b"//!") {
                CommentKind::Doc
            } else {
                CommentKind::Line
            }
        } else if self.at(b"/*") {
            CommentKind::Block
        } else {
            return false;
        };
        self.advance(start + 2, true);
        if kind == CommentKind::Block {
            let mut depth = 1;
            while self.pos < self.bytes.len() && depth > 0 {
                if self.at(b"/*") {
                    depth += 1;
                    self.advance(self.pos + 2, true);
                } else if self.at(b"*/") {
                    depth -= 1;
                    self.advance(self.pos + 2, true);
                } else {
                    self.advance(self.pos + 1, true);
                }
            }
        } else {
            while self.pos < self.bytes.len() && !matches!(self.bytes[self.pos], b'\n' | b'\r') {
                self.advance(self.pos + 1, true);
            }
        }
        self.comments.push(Comment {
            kind,
            start,
            end: self.pos,
            line,
        });
        true
    }
    fn quoted(&mut self, opening: usize, hashes: Option<usize>) {
        self.advance(opening + 1, false);
        while self.pos < self.bytes.len() {
            if self.bytes[self.pos] == b'"'
                && hashes.is_none_or(|n| self.hashes_at(self.pos + 1, n))
            {
                self.advance(self.pos + 1 + hashes.unwrap_or(0), false);
                return;
            }
            if hashes.is_none() && self.bytes[self.pos] == b'\\' {
                self.advance(self.pos + 1, true);
                self.advance(self.scalar_end(self.pos), true);
            } else {
                self.advance(self.pos + 1, true);
            }
        }
    }
    fn character(&mut self, quote: usize) -> bool {
        let mut end = quote + 1;
        if self.bytes.get(end) == Some(&b'\\') {
            end += 1;
            match self.bytes.get(end) {
                Some(b'u') if self.bytes.get(end + 1) == Some(&b'{') => {
                    end += 2;
                    while self
                        .bytes
                        .get(end)
                        .is_some_and(|b| b.is_ascii_hexdigit() || *b == b'_')
                    {
                        end += 1;
                    }
                    if self.bytes.get(end) != Some(&b'}') {
                        return false;
                    }
                    end += 1;
                }
                Some(b'x') => end = (end + 3).min(self.bytes.len()),
                Some(_) => end = self.scalar_end(end),
                None => return false,
            }
        } else {
            if self
                .bytes
                .get(end)
                .is_none_or(|b| matches!(b, b'\n' | b'\r' | b'\''))
            {
                return false;
            }
            end = self.scalar_end(end);
        }
        if self.bytes.get(end) != Some(&b'\'') {
            return false;
        }
        self.advance(quote + 1, false);
        self.advance(end, true);
        self.advance(end + 1, false);
        true
    }
    fn rust_literal(&mut self) -> bool {
        let start = self.pos;
        if self.at(b"\"") {
            self.quoted(start, None);
            return true;
        }
        if self.at(b"'") {
            return self.character(start);
        }
        if !matches!(self.bytes[start], b'b' | b'c' | b'r') {
            return false;
        }
        if self.src[..start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            return false;
        }
        let mut next = start;
        if matches!(self.bytes.get(next), Some(b'b' | b'c')) {
            next += 1;
            if self.bytes.get(next) == Some(&b'\'') && self.bytes[start] == b'b' {
                return self.character(next);
            }
            if self.bytes.get(next) == Some(&b'"') {
                self.quoted(next, None);
                return true;
            }
        }
        if self.bytes.get(next) != Some(&b'r') {
            return false;
        }
        next += 1;
        let hash_start = next;
        while self.bytes.get(next) == Some(&b'#') {
            next += 1;
        }
        if self.bytes.get(next) != Some(&b'"') {
            return false;
        }
        self.quoted(next, Some(next - hash_start));
        true
    }
    fn swift_literal(&mut self) -> Option<Frame> {
        let mut next = self.pos;
        while self.bytes.get(next) == Some(&b'#') {
            next += 1;
        }
        let hashes = next - self.pos;
        if self.bytes.get(next) == Some(&b'"') {
            let quotes = if self.bytes[next..].starts_with(b"\"\"\"") {
                3
            } else {
                1
            };
            self.advance(next + quotes, false);
            Some(Frame::String { hashes, quotes })
        } else if hashes > 0 && self.bytes.get(next) == Some(&b'/') {
            self.advance(next + 1, false);
            Some(Frame::Regex(hashes))
        } else {
            None
        }
    }
    fn swift_content(&mut self, hashes: usize, quotes: usize, frames: &mut Vec<Frame>) {
        let closing = if quotes == 3 {
            b"\"\"\"".as_slice()
        } else {
            b"\"".as_slice()
        };
        if self.at(closing) && self.hashes_at(self.pos + quotes, hashes) {
            self.advance(self.pos + quotes + hashes, false);
            frames.pop();
        } else if quotes == 1 && matches!(self.bytes[self.pos], b'\r' | b'\n') {
            frames.pop();
        } else if self.at(b"\\") && self.hashes_at(self.pos + 1, hashes) {
            let next = self.pos + 1 + hashes;
            if self.bytes.get(next) == Some(&b'(') {
                self.advance(next + 1, false);
                frames.push(Frame::Code(1));
            } else {
                self.advance(next, true);
                if quotes == 3
                    || !self
                        .bytes
                        .get(self.pos)
                        .is_some_and(|b| matches!(b, b'\r' | b'\n'))
                {
                    self.advance(self.scalar_end(self.pos), true);
                }
            }
        } else {
            self.advance(self.pos + 1, true);
        }
    }
}
pub fn lex(src: &str, lang: Lang) -> Lexed {
    let mut lexer = Lexer {
        src,
        bytes: src.as_bytes(),
        masked: src.as_bytes().to_vec(),
        comments: Vec::new(),
        pos: 0,
        line: 1,
    };
    if src.starts_with("#!") {
        lexer.advance(src.find('\n').unwrap_or(src.len()), false);
    }
    let mut frames = vec![Frame::Code(0)];
    while lexer.pos < src.len() {
        match frames.last() {
            Some(Frame::String { hashes, quotes }) => {
                lexer.swift_content(*hashes, *quotes, &mut frames);
            }
            Some(Frame::Regex(hashes)) => {
                if lexer.at(b"/") && lexer.hashes_at(lexer.pos + 1, *hashes) {
                    lexer.advance(lexer.pos + 1 + *hashes, false);
                    frames.pop();
                } else if lexer.at(b"\\") {
                    lexer.advance(lexer.pos + 1, true);
                    lexer.advance(lexer.scalar_end(lexer.pos), true);
                } else {
                    lexer.advance(lexer.pos + 1, true);
                }
            }
            _ => {
                if lexer.comment() || (lang == Lang::Rust && lexer.rust_literal()) {
                    continue;
                }
                if lang == Lang::Swift
                    && let Some(frame) = lexer.swift_literal()
                {
                    frames.push(frame);
                    continue;
                }
                if let Some(Frame::Code(depth)) = frames.last_mut()
                    && *depth > 0
                {
                    if lexer.at(b"(") {
                        *depth += 1;
                    } else if lexer.at(b")") {
                        *depth -= 1;
                        if *depth == 0 {
                            frames.pop();
                        }
                    }
                }
                lexer.advance(lexer.scalar_end(lexer.pos), false);
            }
        }
    }
    Lexed {
        comments: lexer.comments,
        masked: String::from_utf8(lexer.masked).unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn check(src: &str, lang: Lang, masked: &str, comments: &[(CommentKind, usize, &str)]) {
        let result = lex(src, lang);
        assert_eq!(result.masked, masked);
        assert_eq!(result.masked.len(), src.len());
        assert_eq!(
            result
                .masked
                .match_indices('\n')
                .map(|(i, _)| i)
                .collect::<Vec<_>>(),
            src.match_indices('\n').map(|(i, _)| i).collect::<Vec<_>>()
        );
        assert_eq!(
            result
                .comments
                .iter()
                .map(|c| (c.kind, c.line, &src[c.start..c.end]))
                .collect::<Vec<_>>(),
            comments
        );
    }
    #[test]
    fn url_in_string() {
        check(
            r#""https://example.test/a//b""#,
            Lang::Rust,
            &format!("\"{}\"", " ".repeat(25)),
            &[],
        );
    }
    #[test]
    fn nested_block() {
        check(
            "a/* x\n/* y */z*/b",
            Lang::Rust,
            "a    \n          b",
            &[(CommentKind::Block, 1, "/* x\n/* y */z*/")],
        );
    }
    #[test]
    fn raw_hashes() {
        check("r##\"a\"# // b\"##", Lang::Rust, "r##\"        \"##", &[]);
    }
    #[test]
    fn prefixed_strings() {
        check(
            "br#\"//\"# cr\"/*\" b\"x\" c\"y\" r\"z\"",
            Lang::Rust,
            "br#\"  \"# cr\"  \" b\" \" c\" \" r\" \"",
            &[],
        );
    }
    #[test]
    fn empty_byte_raw_string() {
        check("br#\"\"#", Lang::Rust, "br#\"\"#", &[]);
    }
    #[test]
    fn raw_identifier() {
        check("r#type; ar#name;", Lang::Rust, "r#type; ar#name;", &[]);
    }
    #[test]
    fn chars_and_lifetimes() {
        check(
            "fn f<'a>(x: &'a str) -> char { '\\'' } // c",
            Lang::Rust,
            "fn f<'a>(x: &'a str) -> char { '  ' }     ",
            &[(CommentKind::Line, 1, "// c")],
        );
        check(
            "'static 'outer: loop {} 'é' b'x' '\\\\' '\\n' '\\x41' '\\u{1F600}'",
            Lang::Rust,
            "'static 'outer: loop {} '  ' b' ' '  ' '  ' '    ' '         '",
            &[],
        );
    }
    #[test]
    fn quoted_char_does_not_open_string() {
        check(
            "'\"' '/' // c",
            Lang::Rust,
            "' ' ' '     ",
            &[(CommentKind::Line, 1, "// c")],
        );
    }
    #[test]
    fn swift_multiline_quotes() {
        check(
            "\"\"\"a\"\" // b\n\"c\"\"\"\"",
            Lang::Swift,
            "\"\"\"        \n  \"\"\"\"",
            &[],
        );
    }
    #[test]
    fn swift_extended_string() {
        check("#\"a\\\"b // c\"#", Lang::Swift, "#\"         \"#", &[]);
        check(
            "##\"a\\#(x) \\##(y)\"##",
            Lang::Swift,
            "##\"       \\##(y)\"##",
            &[],
        );
    }
    #[test]
    fn swift_interpolation_nested_string() {
        check(
            r#""a \(f("x)//y")) b" // tail"#,
            Lang::Swift,
            "\"  \\(f(\"     \"))  \"        ",
            &[(CommentKind::Line, 1, "// tail")],
        );
    }
    #[test]
    fn swift_multiline_interpolation() {
        check(
            "#\"\"\"a\n\\#(f(/* c */ (1)))\n\"\"\"#",
            Lang::Swift,
            "#\"\"\" \n\\#(f(        (1)))\n\"\"\"#",
            &[(CommentKind::Block, 2, "/* c */")],
        );
    }
    #[test]
    fn swift_extended_regex() {
        check(r"#/https?:\/\/x/#", Lang::Swift, "#/            /#", &[]);
    }
    #[test]
    fn swift_directives_are_code() {
        check(
            "#if X\n#available(x) #selector(f) #colorLiteral(x)",
            Lang::Swift,
            "#if X\n#available(x) #selector(f) #colorLiteral(x)",
            &[],
        );
    }
    #[test]
    fn comment_kinds() {
        check(
            "/// d\n//// l\n//! d\n/** b */ /*! c */",
            Lang::Rust,
            "     \n      \n     \n                 ",
            &[
                (CommentKind::Doc, 1, "/// d"),
                (CommentKind::Line, 2, "//// l"),
                (CommentKind::Doc, 3, "//! d"),
                (CommentKind::Block, 4, "/** b */"),
                (CommentKind::Block, 4, "/*! c */"),
            ],
        );
    }
    #[test]
    fn truncated_block() {
        check(
            "/* é\n/* x",
            Lang::Rust,
            "     \n    ",
            &[(CommentKind::Block, 1, "/* é\n/* x")],
        );
    }
    #[test]
    fn truncated_strings() {
        check("\"é//\n", Lang::Rust, "\"    \n", &[]);
        check(
            "\"x\n// y",
            Lang::Swift,
            "\" \n    ",
            &[(CommentKind::Line, 2, "// y")],
        );
        check("r##\"é//", Lang::Rust, "r##\"    ", &[]);
        check("\"\\", Lang::Rust, "\" ", &[]);
    }
    #[test]
    fn unicode_and_shebang() {
        check(
            "#!/bin/test\nlet é = \"☀\"; // 世界\n",
            Lang::Rust,
            "#!/bin/test\nlet é = \"   \";          \n",
            &[(CommentKind::Line, 2, "// 世界")],
        );
    }
    #[test]
    fn prefixes_need_boundaries() {
        check("bar\"x\"\n", Lang::Rust, "bar\" \"\n", &[]);
    }
    #[test]
    fn interpolation_comments_and_nested_interpolation() {
        check(
            "\"\\(f(\"\\(g())\") /* c */)\"",
            Lang::Swift,
            "\"\\(f(\"\\(g())\")        )\"",
            &[(CommentKind::Block, 1, "/* c */")],
        );
    }
    #[test]
    fn every_truncated_prefix_preserves_offsets() {
        for lang in [Lang::Rust, Lang::Swift] {
            for src in [
                "r###\"é \\\" // /* nested */\"###; // 世界\n",
                "br#\"x\"# '\\u{1F600}' '\\x41' '\\\\' '\\'' 'é' 'a\n",
                "#\"\"\"é \\#(f(\"x) //\", /* nested /* x */ */ 1))\n\"\"\"#",
                "##/é\\/x/## // tail\r\n",
                "\"x\\\n// tail\n",
            ] {
                for end in src
                    .char_indices()
                    .map(|(i, _)| i)
                    .chain(std::iter::once(src.len()))
                {
                    let src = &src[..end];
                    let result = lex(src, lang);
                    assert_eq!(result.masked.len(), src.len());
                    for (i, b) in src.bytes().enumerate() {
                        assert_eq!(b == b'\n', result.masked.as_bytes()[i] == b'\n');
                    }
                    let mut previous = 0;
                    for comment in result.comments {
                        assert!(comment.start >= previous && comment.end <= src.len());
                        assert!(src.get(comment.start..comment.end).is_some());
                        assert_eq!(
                            comment.line,
                            src[..comment.start].bytes().filter(|b| *b == b'\n').count() + 1
                        );
                        previous = comment.end;
                    }
                }
            }
        }
    }
    #[test]
    fn deeply_nested_interpolation_uses_heap_frames() {
        let src = format!("{}1{}", "\"\\(".repeat(2048), ")\"".repeat(2048));
        check(&src, Lang::Swift, &src, &[]);
    }
}
