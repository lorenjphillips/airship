use super::rules::violating_comments;
use crate::lex::Lexed;

#[derive(Default)]
struct Line {
    text: String,
    ending: String,
    touched: bool,
    adjacent: bool,
}
#[derive(Default)]
struct Builder {
    lines: Vec<Line>,
    current: Line,
    gap: bool,
    adjacent: bool,
}
impl Builder {
    fn flush(&mut self) {
        let mut line = std::mem::take(&mut self.current);
        if line.touched {
            line.text.truncate(line.text.trim_end().len());
        }
        line.adjacent |= self.adjacent;
        if line.touched && line.text.trim().is_empty() {
            if let Some(previous) = self.lines.last_mut() {
                previous.adjacent = true;
            }
            self.adjacent = true;
        } else {
            self.lines.push(line);
            self.adjacent = false;
        }
        self.gap = false;
    }
    fn append(&mut self, text: &str) {
        for part in text.split_inclusive('\n') {
            let (body, ending) = if let Some(body) = part.strip_suffix("\r\n") {
                (body, "\r\n")
            } else if let Some(body) = part.strip_suffix('\n') {
                (body, "\n")
            } else {
                (part, "")
            };
            if self.gap {
                let trimmed = body.trim_start();
                if !self.current.text.trim().is_empty() {
                    if !trimmed.is_empty()
                        && !self
                            .current
                            .text
                            .chars()
                            .next_back()
                            .is_some_and(char::is_whitespace)
                    {
                        self.current.text.push(' ');
                    }
                    self.current.text.push_str(trimmed);
                } else if self.current.text.is_empty() {
                    self.current.text.push_str(body);
                } else {
                    self.current.text.push_str(trimmed);
                }
                if !trimmed.is_empty() {
                    self.gap = false;
                }
            } else {
                self.current.text.push_str(body);
            }
            if !ending.is_empty() {
                self.current.ending = ending.into();
                self.flush();
            }
        }
    }
    fn finish(mut self, src: &str) -> String {
        if !self.current.text.is_empty() || self.current.touched {
            self.flush();
        }
        let mut output = String::with_capacity(src.len());
        let mut i = 0;
        while i < self.lines.len() {
            if !self.lines[i].text.trim().is_empty() {
                output.push_str(&self.lines[i].text);
                output.push_str(&self.lines[i].ending);
                i += 1;
                continue;
            }
            let start = i;
            while i < self.lines.len() && self.lines[i].text.trim().is_empty() {
                i += 1;
            }
            let previous = start.checked_sub(1).and_then(|n| self.lines.get(n));
            let next = self.lines.get(i);
            let boundary = self.lines[start..i].iter().any(|l| l.touched || l.adjacent);
            let affected =
                boundary || previous.is_some_and(|l| l.touched) || next.is_some_and(|l| l.touched);
            let remove = affected
                && (start == 0
                    || previous.is_some_and(|l| l.text.trim_end().ends_with(['{', '(', '[']))
                    || next.is_some_and(|l| l.text.trim_start().starts_with(['}', ')', ']'])));
            if !remove {
                let end = if boundary { start + 1 } else { i };
                for line in &self.lines[start..end] {
                    output.push_str(&line.text);
                    output.push_str(&line.ending);
                }
            }
        }
        if src.ends_with('\n') && !output.ends_with('\n') {
            output.push_str(if src.ends_with("\r\n") { "\r\n" } else { "\n" });
        } else if !src.ends_with('\n') && output.ends_with('\n') {
            while output.ends_with('\n') {
                output.pop();
                if output.ends_with('\r') {
                    output.pop();
                }
            }
        }
        output
    }
}
pub(super) fn strip_lexed(src: &str, file_name: &str, lexed: &Lexed) -> Option<String> {
    let comments = violating_comments(src, file_name, lexed);
    if comments.is_empty() {
        return None;
    }
    let mut builder = Builder::default();
    let mut end = 0;
    for comment in comments {
        builder.append(&src[end..comment.start]);
        builder.current.touched = true;
        builder.gap = true;
        end = comment.end;
    }
    builder.append(&src[end..]);
    Some(builder.finish(src))
}
#[cfg(test)]
mod tests {
    use crate::{lex::Lang, lint::strip_comments};
    fn check(src: &str, expected: &str) {
        let stripped = strip_comments(src, Lang::Rust, "fixture.rs");
        assert_eq!(stripped.as_deref(), Some(expected));
        assert!(strip_comments(expected, Lang::Rust, "fixture.rs").is_none());
    }
    #[test]
    fn trailing_comment() {
        check("let x = 1; // note  \n", "let x = 1;\n");
    }
    #[test]
    fn full_line_between_statements() {
        check("a();\n  // note\nb();\n", "a();\nb();\n");
    }
    #[test]
    fn docs_above_function() {
        check("/// a\n/// b\nfn f() {}\n", "fn f() {}\n");
    }
    #[test]
    fn top_block_and_blank() {
        check("/* a\nb */\n\nfn f() {}\n", "fn f() {}\n");
    }
    #[test]
    fn tokens_remain_separated() {
        check("a/*x*/b", "a b");
        check("a /*x*/ b\n", "a b\n");
        check("a  /*x*/  b\n", "a  b\n");
        check("a/*x*//*y*/b\n", "a b\n");
    }
    #[test]
    fn multiline_block_joins_code() {
        check("a /* note\n note */ b\n", "a b\n");
    }
    #[test]
    fn block_after_open_brace() {
        check("fn f() {\n// note\n\n  a();\n}\n", "fn f() {\n  a();\n}\n");
    }
    #[test]
    fn inline_comment_after_open_brace() {
        check("fn f() { // note\n\n  a();\n}\n", "fn f() {\n  a();\n}\n");
    }
    #[test]
    fn strings_untouched() {
        assert!(strip_comments(r#"let x = "// note /* x */";"#, Lang::Rust, "a.rs").is_none());
    }
    #[test]
    fn legal_header_kept() {
        check(
            "// COPYRIGHT Example\n/* license */\n\nfn f() {} // note\n",
            "// COPYRIGHT Example\n/* license */\n\nfn f() {}\n",
        );
    }
    #[test]
    fn package_tools_directive_kept() {
        let src = "// swift-tools-version:6.0\nlet x = 1 // note\n";
        let expected = "// swift-tools-version:6.0\nlet x = 1\n";
        assert_eq!(
            strip_comments(src, Lang::Swift, "Package.swift").as_deref(),
            Some(expected)
        );
        assert!(strip_comments(expected, Lang::Swift, "Package.swift").is_none());
    }
    #[test]
    fn crlf_preserved() {
        check("a(); // note\r\n// note\r\nb();\r\n", "a();\r\nb();\r\n");
    }
    #[test]
    fn final_newline_state_preserved() {
        check("a();\n// note", "a();");
        check("a();\r\n// note", "a();");
        check("a();\n\n// note", "a();");
        check("a();\r\n\r\n// note", "a();");
        check("// note\n", "\n");
        check("// note", "");
    }
    #[test]
    fn blank_cleanup_is_local() {
        check(
            "a();\n\n// note\n\nb();\n\n\nc();  \n",
            "a();\n\nb();\n\n\nc();  \n",
        );
        check("a();\n\n// note\n}\n", "a();\n}\n");
        check("a();\n\n\nb(); // note\n", "a();\n\n\nb();\n");
    }
    #[test]
    fn block_lines_and_indentation() {
        check(
            "fn f() {\n    /* a\n    b */\n    x();\n}\n",
            "fn f() {\n    x();\n}\n",
        );
        check("    /* a\n    b */  x();\n", "    x();\n");
    }
    #[test]
    fn swift_interpolation_remains_code() {
        let src = "let x = \"a \\(f(/* note */ 1)) b\" // tail\n";
        let expected = "let x = \"a \\(f( 1)) b\"\n";
        assert_eq!(
            strip_comments(src, Lang::Swift, "a.swift").as_deref(),
            Some(expected)
        );
    }
    #[test]
    fn unicode_whitespace_on_touched_lines() {
        check("a\u{a0}/* x */\u{a0}b\u{a0}// y\n", "a\u{a0}b\n");
    }
    #[test]
    fn deletion_removes_blanks_at_each_delimiter() {
        for (open, close) in [("{", "}"), ("(", ")"), ("[", "]")] {
            let src = format!("{open}\n\n// x\n\na\n\n// y\n\n{close}\n");
            let expected = format!("{open}\na\n{close}\n");
            check(&src, &expected);
        }
    }
    #[test]
    fn unrelated_blank_lines_and_mixed_endings_stay() {
        check("a\r\n\r\n\r\nb\n// x\nc\r\n", "a\r\n\r\n\r\nb\nc\r\n");
    }
}
