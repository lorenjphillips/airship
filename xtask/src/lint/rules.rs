use super::{Hit, Source, candidate, language, reference};
use crate::lex::{Comment, CommentKind, Lang, Lexed};
use std::path::{Component, Path, PathBuf};

fn ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}
pub(super) fn boundary(text: &str, start: usize, len: usize) -> bool {
    !text
        .as_bytes()
        .get(start.wrapping_sub(1))
        .is_some_and(|b| ident(*b))
        && !text.as_bytes().get(start + len).is_some_and(|b| ident(*b))
}
pub(super) fn test_file(path: &str) -> bool {
    ["/tests/", "/Tests/", "/benches/"]
        .iter()
        .any(|s| path.contains(s))
        || path.starts_with("crates/airship-fake-runtime/")
        || Path::new(path)
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s == "tests.rs" || s.ends_with("_tests.rs"))
}
pub(super) fn violating_comments<'a>(src: &str, path: &str, lexed: &'a Lexed) -> Vec<&'a Comment> {
    let mut end = if src.starts_with("#!") {
        src.find('\n').map_or(src.len(), |i| i + 1)
    } else {
        0
    };
    let mut header = Vec::new();
    for c in &lexed.comments {
        if c.start < end || !src[end..c.start].trim().is_empty() {
            break;
        }
        header.push(c);
        end = c.end;
    }
    let text = header
        .iter()
        .map(|c| &src[c.start..c.end])
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let legal = [
        "copyright",
        "spdx-license-identifier",
        "licensed under",
        "all rights reserved",
        "permission is hereby granted",
    ]
    .iter()
    .any(|s| text.contains(s));
    let header_end = if legal { end } else { 0 };
    lexed
        .comments
        .iter()
        .filter(|c| {
            c.start >= header_end
                && !(c.line == 1
                    && Path::new(path)
                        .file_name()
                        .is_some_and(|n| n == "Package.swift")
                    && src[c.start..c.end].starts_with("// swift-tools-version"))
        })
        .collect()
}
struct Scanner<'a> {
    path: &'a str,
    text: &'a str,
    lines: Vec<usize>,
    hits: Vec<Hit>,
}
impl Scanner<'_> {
    fn hit(&mut self, offset: usize, rule: &'static str, message: impl Into<String>) {
        self.hits.push(Hit {
            path: self.path.into(),
            line: self.lines.partition_point(|i| *i <= offset),
            rule,
            message: message.into(),
            count: 1,
        });
    }
    fn swift(&mut self, non_test: bool) {
        let text = self.text;
        if non_test {
            for name in ["print", "debugPrint", "dump", "NSLog"] {
                for (i, _) in text.match_indices(name) {
                    let before = &text[..i];
                    let token = before
                        .trim_end()
                        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                        .next_back();
                    if boundary(text, i, name.len())
                        && !before.ends_with('.')
                        && token != Some("func")
                        && text[i + name.len()..].trim_start().starts_with('(')
                    {
                        self.hit(i, "debug-output", format!("{name}("));
                    }
                }
            }
            if ["app/Sources/", "ios/Sources/", "ios/App/"]
                .iter()
                .any(|p| self.path.starts_with(p))
            {
                for (i, _) in text.match_indices('!') {
                    if text.as_bytes().get(i + 1) == Some(&b'=') {
                        continue;
                    }
                    let before = &text[..i];
                    if before
                        .as_bytes()
                        .last()
                        .is_some_and(|b| ident(*b) || matches!(b, b')' | b']'))
                    {
                        let token = before
                            .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                            .next()
                            .unwrap_or("");
                        self.hit(
                            i,
                            "swift-force",
                            match token {
                                "try" => "try!",
                                "as" => "as!",
                                _ => "force unwrap",
                            },
                        );
                    }
                }
            }
        }
        for (i, _) in text.match_indices("@unchecked") {
            let tail = &text[i + 10..];
            let rest = tail.trim_start();
            if rest.len() < tail.len() && rest.starts_with("Sendable") && boundary(rest, 0, 8) {
                self.hit(i, "unchecked-sendable", "@unchecked Sendable");
            }
        }
        for (i, _) in text.match_indices("nonisolated") {
            let tail = text[i + 11..].trim_start();
            if boundary(text, i, 11)
                && let Some(tail) = tail.strip_prefix('(')
                && let Some(tail) = tail.trim_start().strip_prefix("unsafe")
                && tail.trim_start().starts_with(')')
            {
                self.hit(i, "unchecked-sendable", "nonisolated(unsafe)");
            }
        }
        if self.path.starts_with("app/Sources/") {
            for needle in [".onDrop(", ".dropDestination(", "registerForDraggedTypes"] {
                for (i, _) in text.match_indices(needle) {
                    if needle.starts_with('.') || boundary(text, i, needle.len()) {
                        self.hit(
                            i,
                            "drop-sites",
                            "file-drop decoder site (keep them in one file)",
                        );
                    }
                }
            }
        }
    }
    fn rust(&mut self, end: usize) {
        let text = &self.text[..end];
        for (i, _) in text.match_indices("dbg!") {
            if i == 0 || !ident(text.as_bytes()[i - 1]) {
                self.hit(i, "debug-output", "dbg!");
            }
        }
        for needle in ["unbounded_channel", "mpsc::channel", "::unbounded"] {
            for (i, _) in text.match_indices(needle) {
                let tail = text[i + needle.len()..].trim_start();
                let matched = match needle {
                    "unbounded_channel" => boundary(text, i, needle.len()),
                    "mpsc::channel" => {
                        boundary(text, i, needle.len())
                            && tail
                                .strip_prefix('(')
                                .is_some_and(|s| s.trim_start().starts_with(')'))
                    }
                    _ => {
                        !text
                            .as_bytes()
                            .get(i + needle.len())
                            .is_some_and(|b| ident(*b))
                            && tail.starts_with('(')
                    }
                };
                if matched {
                    self.hit(i, "rust-unbounded", needle);
                }
            }
        }
    }
}
pub(super) fn scan(path: &str, src: &str, lexed: &Lexed) -> Vec<Hit> {
    let mut scanner = Scanner {
        path,
        text: &lexed.masked,
        lines: std::iter::once(0)
            .chain(src.match_indices('\n').map(|(i, _)| i + 1))
            .collect(),
        hits: Vec::new(),
    };
    for c in violating_comments(src, path, lexed) {
        let kind = match c.kind {
            CommentKind::Line => "line",
            CommentKind::Doc => "doc",
            CommentKind::Block => "block",
        };
        scanner.hit(c.start, "comments", format!("comment ({kind})"));
    }
    let lang = language(path);
    let test = test_file(path);
    let limit = if test {
        1500
    } else if lang == Some(Lang::Swift) {
        600
    } else {
        800
    };
    let lines = src.lines().count();
    if lines > limit {
        scanner.hit(0, "file-size", format!("{lines} lines, limit {limit}"));
        if let Some(hit) = scanner.hits.last_mut() {
            hit.count = lines;
        }
    }
    for parts in [["TO", "DO"], ["FIX", "ME"], ["X", "XX"], ["HA", "CK"]] {
        let needle = parts.concat();
        for (i, _) in src.match_indices(&needle) {
            if boundary(src, i, needle.len()) {
                scanner.hit(i, "markers", &needle);
            }
        }
    }
    match lang {
        Some(Lang::Swift) => scanner.swift(!test),
        Some(Lang::Rust) if !test => {
            let end = lexed
                .masked
                .split_inclusive('\n')
                .scan(0, |offset, line| {
                    let start = *offset;
                    *offset += line.len();
                    Some((start, line))
                })
                .find(|(_, line)| line.trim() == "#[cfg(test)]")
                .map_or(src.len(), |(i, _)| i);
            scanner.rust(end);
        }
        _ => {}
    }
    scanner.hits
}
fn literal(src: &str, masked: &str, start: usize) -> Option<String> {
    let rest = masked.get(start..)?.trim_start();
    let start = masked.len() - rest.len();
    let hashes = rest.bytes().take_while(|b| *b == b'#').count();
    let rest = rest.get(hashes..)?;
    let quotes = if rest.starts_with("\"\"\"") {
        3
    } else if rest.starts_with('"') {
        1
    } else {
        return None;
    };
    let begin = start + hashes + quotes;
    let closing = format!("{}{}", "\"".repeat(quotes), "#".repeat(hashes));
    let end = begin + masked.get(begin..)?.find(&closing)?;
    let value = src.get(begin..end)?;
    if hashes == 0 && quotes == 1 {
        serde_json::from_str(src.get(start..end + 1)?).ok()
    } else {
        Some(value.to_owned())
    }
}
fn argument(src: &str, masked: &str, key: &str) -> Option<String> {
    for (i, _) in masked.match_indices(key) {
        if !boundary(masked, i, key.len()) {
            continue;
        }
        let rest = masked[i + key.len()..].trim_start();
        if let Some(rest) = rest.strip_prefix(':') {
            return literal(src, masked, masked.len() - rest.len());
        }
    }
    None
}
fn normalized(path: PathBuf) -> String {
    let mut parts = Vec::new();
    for part in path.components() {
        match part {
            Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
            Component::ParentDir => {
                parts.pop();
            }
            _ => {}
        }
    }
    parts.join("/")
}
fn targets(files: &[Source]) -> Vec<String> {
    let mut dirs = Vec::new();
    for file in files.iter().filter(|f| {
        Path::new(&f.path)
            .file_name()
            .is_some_and(|n| n == "Package.swift")
    }) {
        let Some(lexed) = &file.lexed else {
            continue;
        };
        for call in [".target(", ".executableTarget(", ".testTarget("] {
            for (i, _) in lexed.masked.match_indices(call) {
                let start = i + call.len();
                let mut depth = 1;
                let mut end = start;
                for b in lexed.masked[start..].bytes() {
                    match b {
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        _ => {}
                    }
                    if depth == 0 {
                        break;
                    }
                    end += 1;
                }
                let masked = &lexed.masked[start..end];
                let src = &file.src[start..end];
                if let Some(name) = argument(src, masked, "name") {
                    let path = argument(src, masked, "path").unwrap_or_else(|| {
                        format!(
                            "{}/{name}",
                            if call == ".testTarget(" {
                                "Tests"
                            } else {
                                "Sources"
                            }
                        )
                    });
                    let parent = Path::new(&file.path).parent().unwrap_or(Path::new(""));
                    let directory = normalized(parent.join(path));
                    dirs.push(if directory.is_empty() {
                        directory
                    } else {
                        format!("{directory}/")
                    });
                }
            }
        }
    }
    dirs
}
pub(super) fn tree(files: &[Source], hits: &mut Vec<Hit>) {
    super::sqlite::check(files, hits);
    let drop_files = hits
        .iter()
        .filter(|h| h.rule == "drop-sites")
        .map(|h| &h.path)
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    if drop_files <= 1 {
        hits.retain(|h| h.rule != "drop-sites");
    }
    let targets = targets(files);
    for file in files
        .iter()
        .filter(|f| candidate(&f.path) && language(&f.path) == Some(Lang::Swift))
    {
        let path = Path::new(&file.path);
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let stem = path.file_stem().and_then(|n| n.to_str()).unwrap_or("");
        let quoted = format!("\"{stem}\"");
        let referenced = name == "Package.swift"
            || targets.iter().any(|d| file.path.starts_with(d))
            || files.iter().any(|other| {
                other.path != file.path
                    && if reference(&other.path) {
                        other.src.contains(name)
                            || other.src.match_indices(stem).any(|(i, _)| {
                                other
                                    .src
                                    .as_bytes()
                                    .get(i + stem.len())
                                    .is_none_or(|b| !ident(*b))
                            })
                    } else {
                        language(&other.path) == Some(Lang::Swift)
                            && (other.src.contains(name) || other.src.contains(&quoted))
                    }
            });
        if !referenced {
            hits.push(Hit {
                path: file.path.clone(),
                line: 1,
                rule: "orphan-swift",
                message: "Swift file is not in a package target and nothing references it".into(),
                count: 1,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lex::lex;
    fn check(path: &str, src: &str, rule: &str) -> Vec<Hit> {
        scan(path, src, &lex(src, language(path).unwrap_or(Lang::Rust)))
            .into_iter()
            .filter(|h| h.rule == rule)
            .collect()
    }
    fn tree_hits(fixtures: &[(&str, &str)]) -> Vec<Hit> {
        let files = fixtures
            .iter()
            .map(|(path, src)| Source {
                path: (*path).into(),
                src: (*src).into(),
                lexed: language(path).map(|lang| lex(src, lang)),
            })
            .collect::<Vec<_>>();
        let mut hits = files
            .iter()
            .flat_map(|f| {
                f.lexed
                    .as_ref()
                    .into_iter()
                    .flat_map(|l| scan(&f.path, &f.src, l))
            })
            .collect();
        tree(&files, &mut hits);
        hits
    }
    #[test]
    fn comments_allow_only_legal_headers_and_package_directive() {
        let src = "// Copyright Example\n/* terms */\nfn f() {} // other\n";
        let hits = check("crates/a/src/lib.rs", src, "comments");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line, 3);
        assert_eq!(
            check(
                "app/Package.swift",
                "// swift-tools-version:6.0\n// extra",
                "comments"
            )
            .len(),
            1
        );
        assert_eq!(
            check(
                "crates/a.rs",
                "let s = 1;\n// Copyright Example",
                "comments"
            )
            .len(),
            1
        );
        assert!(
            check(
                "crates/a.rs",
                "#!/bin/test\n\n// Licensed under Example\n// terms\nfn f() {}",
                "comments"
            )
            .is_empty()
        );
    }
    #[test]
    fn file_size_uses_language_and_test_limits() {
        for (path, limit) in [
            ("crates/a.rs", 800),
            ("app/Sources/a.swift", 600),
            ("app/Tests/a.swift", 1500),
            ("crates/a/benches/b.rs", 1500),
            ("crates/airship-fake-runtime/src/lib.rs", 1500),
            ("xtask/src/tests.rs", 1500),
            ("xtask/src/unit_tests.rs", 1500),
        ] {
            assert!(check(path, &"x\n".repeat(limit), "file-size").is_empty());
            let hits = check(path, &"x\n".repeat(limit + 1), "file-size");
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].count, limit + 1);
        }
    }
    #[test]
    fn markers_scan_raw_text_with_boundaries() {
        let words = [["TO", "DO"], ["FIX", "ME"], ["X", "XX"], ["HA", "CK"]].map(|p| p.concat());
        let src = format!(
            "{} // {}\n\"{}\" {} _{} {}x",
            words[0], words[1], words[2], words[3], words[0], words[1]
        );
        assert_eq!(check("crates/a.rs", &src, "markers").len(), 4);
    }
    #[test]
    fn swift_force_excludes_operators_and_test_files() {
        let src = "try! f(); x as! Foo; a!; f()!; a[0]!; var x: Foo!; !x; x != y; a>!; a?!; retry!; \"x!\"";
        let hits = check("app/Sources/a.swift", src, "swift-force");
        assert_eq!(hits.len(), 7);
        assert_eq!(hits[0].message, "try!");
        assert_eq!(hits[1].message, "as!");
        assert!(check("app/Tests/a.swift", src, "swift-force").is_empty());
        assert!(check("app/Other/a.swift", src, "swift-force").is_empty());
    }
    #[test]
    fn debug_output_excludes_methods_declarations_and_test_code() {
        let src = "print(1); debugPrint(2); dump(3); NSLog(4); x.print(5); sprint(6); func print(x: Int) {}";
        assert_eq!(check("app/Sources/a.swift", src, "debug-output").len(), 4);
        assert!(check("app/Tests/a.swift", src, "debug-output").is_empty());
        assert_eq!(
            check(
                "crates/a.rs",
                "dbg!(1); adbg!(2);\n#[cfg(test)]\nmod tests { dbg!(3); }",
                "debug-output"
            )
            .len(),
            1
        );
    }
    #[test]
    fn unchecked_sendable_applies_to_tests_too() {
        assert_eq!(check("app/Tests/a.swift", "@unchecked\nSendable; nonisolated(unsafe) var x: Int; \"@unchecked Sendable\"; @unchecked SendableOther", "unchecked-sendable").len(), 2);
    }
    #[test]
    fn rust_unbounded_distinguishes_bounded_channels() {
        let src = "unbounded_channel(); mpsc::channel( ); mpsc::channel(4); x::unbounded(); my_unbounded_channel(); \"mpsc::channel()\";\n#[cfg(test)]\nmod tests { unbounded_channel(); }";
        assert_eq!(check("crates/a.rs", src, "rust-unbounded").len(), 3);
        assert!(check("crates/a/tests/a.rs", src, "rust-unbounded").is_empty());
    }
    #[test]
    fn sqlite_opens_require_the_store_helper_only_in_production() {
        let open = "fn open_connection() { Connection::open(path); }";
        let hits = tree_hits(&[
            (
                "crates/a/src/lib.rs",
                r#"
                #[cfg(test)] mod fixtures;
                #[cfg(test)] mod db;
                #[cfg(test)] use rusqlite::Connection as TestDb;
                #[cfg(test)] impl Db { fn run() { Connection::open(path); } }
                impl Prod { #[cfg(test)] fn run() { Connection::open(path); } }
                use other::Connection as Other;
                use rusqlite::Connection;
                #[cfg(test)] mod tests { fn run() { Connection::open(path); } }
                fn run() {
                    Connection::open_in_memory();
                    Connection::open(":memory:");
                    rusqlite::Connection::open_with_flags(path, flags);
                }
            "#,
            ),
            ("crates/a/src/main.rs", "mod db;"),
            ("crates/a/src/fixtures.rs", "mod nested;"),
            ("crates/a/src/fixtures/nested/mod.rs", "mod deep;"),
            ("crates/a/src/fixtures/nested/deep.rs", open),
            ("crates/a/src/direct.rs", "use rusqlite::Connection as Db;"),
            (
                "crates/a/src/group.rs",
                "use rusqlite::{params, Connection as Db};",
            ),
            (
                "crates/a/src/vfs.rs",
                "fn connect() { Connection :: open_with_flags_and_vfs (path, flags, vfs); }",
            ),
            ("crates/a/src/tests.rs", open),
            ("crates/a/src/db_tests.rs", open),
            ("crates/a/tests/db.rs", open),
            ("crates/a/src/db.rs", open),
            (
                "crates/airship-engine/src/storage/mod.rs",
                "fn open_connection() { Connection::open_with_flags(path, flags); }
                 fn other() { rusqlite::Connection::open(path); }",
            ),
        ]);
        let paths = hits
            .iter()
            .filter(|h| h.rule == "sqlite-open")
            .map(|h| h.path.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            paths,
            [
                "crates/a/src/lib.rs",
                "crates/a/src/direct.rs",
                "crates/a/src/group.rs",
                "crates/a/src/vfs.rs",
                "crates/a/src/db.rs",
                "crates/airship-engine/src/storage/mod.rs"
            ]
        );
    }
    #[test]
    fn drop_sites_pass_only_when_concentrated() {
        let one = [(
            "app/Sources/a.swift",
            ".onDrop(); .dropDestination(); registerForDraggedTypes(x)",
        )];
        assert!(tree_hits(&one).iter().all(|h| h.rule != "drop-sites"));
        let many = [one[0], ("app/Sources/b.swift", ".onDrop()")];
        assert_eq!(
            tree_hits(&many)
                .iter()
                .filter(|h| h.rule == "drop-sites")
                .count(),
            4
        );
    }
    #[test]
    fn orphan_swift_finds_targets_and_external_references() {
        let fixtures = [
            (
                "app/Package.swift",
                r#".target(name: "A"), .executableTarget(name: "B", path: "Custom"), .testTarget(name: "C"), .target(name: "D")"#,
            ),
            ("app/Sources/A/a.swift", ""),
            ("app/Custom/b.swift", ""),
            ("app/Tests/C/c.swift", ""),
            ("app/Sources/D/d.swift", ""),
            ("app/Checks/NativeChecks.swift", ""),
            ("app/Checks/ScriptCheck.swift", ""),
            ("app/Checks/EofCheck.swift", ""),
            ("app/Checks/ProjectCheck.swift", ""),
            ("app/Checks/MakeCheck.swift", ""),
            ("app/Checks/Unreferenced.swift", ""),
            ("app/Checks/Prefix.swift", ""),
            ("app/Checks/Quoted.swift", ""),
            ("app/Checks/Runner.swift", r#"compile(harness("Quoted"))"#),
            (
                "scripts/check.sh",
                "ScriptCheck.swift Runner.swift EofCheck",
            ),
            ("app/project.pbxproj", "ProjectCheck.swift"),
            ("Makefile", "MakeCheck "),
            (
                "ios/Package.swift",
                r#"let checks = "NativeChecks.swift PrefixOther""#,
            ),
        ];
        let hits = tree_hits(&fixtures);
        let paths = hits
            .iter()
            .filter(|h| h.rule == "orphan-swift")
            .map(|h| h.path.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            paths,
            ["app/Checks/Unreferenced.swift", "app/Checks/Prefix.swift"]
        );
    }
    #[test]
    fn package_targets_resolve_dot_and_parent_paths() {
        let fixtures = [
            ("Package.swift", r#".target(name: "Root", path: ".")"#),
            ("app/Anywhere.swift", ""),
        ];
        assert!(
            tree_hits(&fixtures)
                .iter()
                .all(|h| h.rule != "orphan-swift")
        );
        let fixtures = [
            (
                "app/Package.swift",
                r##".target(name: "A", path: #"../ios/Custom"#), .target(name: "B")"##,
            ),
            ("ios/Custom/a.swift", ""),
            ("app/Sources/B/b.swift", ""),
            ("app/Sources/BExtra/c.swift", ""),
            ("scripts/ignored.txt", "c.swift"),
        ];
        let hits = tree_hits(&fixtures);
        let paths = hits
            .iter()
            .filter(|h| h.rule == "orphan-swift")
            .map(|h| h.path.as_str())
            .collect::<Vec<_>>();
        assert_eq!(paths, ["app/Sources/BExtra/c.swift"]);
    }
}
