use super::*;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Worktree,
    Home,
    Airship,
    Temporary,
    Private,
}

struct Places(Vec<(Kind, String)>);

impl<H: Host> Runner<'_, H> {
    pub(super) fn forge(&mut self, op: &str, mut data: Value) -> Result<Value> {
        if let Err(refusal) = self.screen(op, &mut data) {
            if let Some(state) = self.state.as_object_mut()
                && state.remove("pending_delivery").is_some()
            {
                save(&self.dir.join("runner.json"), &self.state)?;
            }
            return Err(refusal);
        }
        forge::call(self.host, op, &self.spec, data)
    }

    fn screen(&mut self, op: &str, data: &mut Value) -> Result<()> {
        let named = |key| std::env::var(key).unwrap_or_default();
        let places = Places::new(&[
            (Kind::Worktree, text(&self.spec, "cwd", "")),
            (Kind::Home, &named("HOME")),
            (Kind::Airship, &named("AIRSHIP_HOME")),
            (Kind::Private, &self.dir.to_string_lossy()),
            (Kind::Private, &named("TMPDIR")),
        ]);
        let mut published = vec![];
        for key in ["title", "body"] {
            if let Some(text) = data[key].as_str() {
                let text = places.rewrite(text);
                if places.exposed(&text) {
                    return Err(format!(
                        "{op} refused: the {key} still names a private directory after rewriting; nothing was posted"
                    ));
                }
                data[key] = json!(text);
                published.push(text);
            }
        }
        if published.is_empty() {
            return Ok(());
        }
        let path = self.dir.join("publish-text.md");
        write(&path, published.join("\n\n").as_bytes(), 0o600)?;
        let file = path.display().to_string();
        let hook = ["git", "hook", "run", "--ignore-missing", "commit-msg", "--"];
        let checked = self.execute(&[&hook[..], &[&file]].concat(), false);
        let _ = fs::remove_file(&path);
        match checked {
            Ok(output) if output.code == 0 => Ok(()),
            Ok(output) => Err(format!(
                "{op} refused: the repository's commit-msg hook rejected the text (exit {}); nothing was posted",
                output.code
            )),
            Err(failure) if failure == SERVICE_LOST => Err(failure),
            Err(_) => Err(format!(
                "{op} refused: the repository's commit-msg hook could not run; nothing was posted"
            )),
        }
    }
}

impl Places {
    fn new(named: &[(Kind, &str)]) -> Self {
        let temporary = "/tmp /private/tmp /var/folders /private/var/folders".split(' ');
        let mut roots = temporary
            .map(|root| (Kind::Temporary, root.to_owned()))
            .collect::<Vec<_>>();
        for (kind, path) in named.iter().filter(|(_, path)| path.starts_with('/')) {
            let path = Path::new(path);
            let resolved = path.canonicalize().unwrap_or_else(|_| path.into());
            for path in [path, &resolved] {
                let path = path.to_string_lossy();
                let path = path.trim_end_matches('/');
                roots.push((*kind, path.to_owned()));
                if let Some(short) = path.strip_prefix("/private") {
                    roots.push((*kind, short.to_owned()));
                }
            }
        }
        roots.retain(|(_, root)| root.len() > 1 && root.starts_with('/'));
        let absolute = roots.clone();
        for (_, home) in absolute.iter().filter(|(kind, _)| *kind == Kind::Home) {
            for (kind, path) in &absolute {
                if *kind != Kind::Temporary
                    && let Some(rest) = path.strip_prefix(home)
                    && (rest.is_empty() || rest.starts_with('/'))
                {
                    roots.push((*kind, format!("~{rest}")));
                }
            }
        }
        roots.sort_by_key(|(kind, root)| {
            (
                std::cmp::Reverse(root.len()),
                *kind != Kind::Temporary,
                *kind != Kind::Worktree,
            )
        });
        roots.dedup();
        Self(roots)
    }

    fn rewrite(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut open = vec![];
        let mut at = 0;
        while let Some(ch) = text[at..].chars().next() {
            let rest = &text[at..];
            let starts = !text[..at].ends_with(|c: char| {
                c.is_alphanumeric() || matches!(c, '.' | '/' | ')' | ']' | '}')
            });
            let angled = usize::from(ch == '<' && !out.ends_with("]("));
            if ch == '[' {
                open.push(out.len());
            } else if ch == ']'
                && let Some(start) = open.pop()
                && let Some(end) = self.private_link(text, at + 1)
            {
                out.remove(start);
                if out[..start].ends_with('!') {
                    out.remove(start - 1);
                }
                at = end;
                continue;
            } else if starts && (rest.starts_with("http://") || rest.starts_with("https://")) {
                let scheme = rest.find("//").unwrap_or(0) + 2;
                let end = token_end(text, at + scheme);
                out.push_str(&text[at..end]);
                at = end;
                continue;
            } else if (starts || angled > 0)
                && let Some((_, name, end)) = self.path(text, at + angled)
                && (angled == 0 || text[end..].starts_with('>'))
            {
                out.push_str(&name);
                at = end + angled;
                continue;
            }
            out.push(ch);
            at += ch.len_utf8();
        }
        out
    }

    fn private_link(&self, text: &str, at: usize) -> Option<usize> {
        let target = text[at..].strip_prefix('(')?;
        let inner = target.trim_start_matches([' ', '<']);
        let private = inner.starts_with("file:")
            || self
                .path(text, text.len() - inner.len())
                .is_some_and(|(kind, _, _)| kind != Kind::Worktree);
        if !private {
            return None;
        }
        let mut depth = 0;
        for (offset, ch) in target.char_indices() {
            match ch {
                '\n' => return None,
                '(' => depth += 1,
                ')' if depth == 0 => return Some(at + offset + 2),
                ')' => depth -= 1,
                _ => {}
            }
        }
        None
    }

    fn path(&self, text: &str, at: usize) -> Option<(Kind, String, usize)> {
        let from = ["file://localhost", "file://"]
            .iter()
            .find(|scheme| text[at..].starts_with(**scheme))
            .map_or(at, |scheme| at + scheme.len());
        let (kind, root, start) = self.0.iter().find_map(|(kind, root)| {
            let end = spelled(text, from, root)?;
            (!continues(&text[end..])).then_some((*kind, root, end))
        })?;
        let end = token_end(text, start);
        let token = &text[start..end];
        let core = token.trim_end_matches(['/', '.', ':', '!', '?', '*', '_']);
        let tail = token[core.len()..].trim_start_matches('/');
        let core = core.replace("%2F", "/").replace("%2f", "/");
        let core = core.trim_matches('/');
        let name = match kind {
            Kind::Temporary if core.is_empty() => return Some((kind, text[from..end].into(), end)),
            Kind::Worktree if core.is_empty() => "./",
            Kind::Home if core.is_empty() => "~",
            Kind::Worktree => core,
            _ if core.is_empty() => root.rsplit('/').next().unwrap_or(""),
            _ => core.rsplit('/').next().unwrap_or(""),
        };
        Some((kind, format!("{name}{tail}"), end))
    }

    fn exposed(&self, text: &str) -> bool {
        self.0
            .iter()
            .filter(|(kind, root)| {
                matches!(kind, Kind::Home | Kind::Airship) && root.starts_with('/')
            })
            .any(|(_, root)| {
                text.char_indices().any(|(at, _)| {
                    spelled(text, at, root).is_some_and(|end| {
                        root[1..].contains('/')
                            || !continues(&text[end..])
                                && !text[..at].ends_with(|c: char| c.is_alphanumeric())
                    })
                })
            })
    }
}

fn spelled(text: &str, mut at: usize, root: &str) -> Option<usize> {
    for wanted in root.bytes() {
        let found = *text.as_bytes().get(at)?;
        let escaped = || u8::from_str_radix(text.get(at + 1..at + 3)?, 16).ok();
        at += if found == wanted {
            1
        } else if found == b'%' && escaped() == Some(wanted) {
            3
        } else {
            return None;
        };
    }
    Some(at)
}

fn continues(rest: &str) -> bool {
    let name = rest.trim_start_matches(['.', '_', '-', '~', '+', '@']);
    let separated = rest.starts_with("%2F") || rest.starts_with("%2f");
    name.starts_with(|c: char| c.is_alphanumeric() || c == '%') && !separated
}

fn token_end(text: &str, from: usize) -> usize {
    let mut depth = 0;
    for (offset, ch) in text[from..].char_indices() {
        let end = from + offset;
        match ch {
            '"' | '\'' | '`' | '<' | '>' | '|' | ',' | ';' => return end,
            ':' if text[end + 1..].starts_with(['/', '~']) => return end,
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' if depth == 0 => return end,
            ')' | ']' | '}' => depth -= 1,
            _ if ch.is_whitespace() => return end,
            _ => {}
        }
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    const REWRITTEN: &str = r#"See [the report](/srv/sample/.airship/units/lane/report.md). => See the report.
[`a.md`](</srv/sample/My Files/a (1).md> "A"), ![shot](~/shot.png) => `a.md`, shot
[a](file:///usr/share/a) [b](%2Fsrv%2Fsample%2Fb.md) [c](/private/tmp/c) => a b c
[![shot](/tmp/shot.png)](https://example.invalid/tmp/x) => [shot](https://example.invalid/tmp/x)
[lib](/srv/sample/.airship/worktrees/app/lane/src/lib.rs:4) => [lib](src/lib.rs:4)
`~/.airship/worktrees/app/lane/a.rs`, /srv/sample/.airship/worktrees/app/lane. => `a.rs`, ./.
`/srv/sample/a.md:12`, (/tmp/x/b.log); **/var/folders/ab/T/c.txt**! => `a.md:12`, (b.log); **c.txt**!
<file:///srv/sample/a%20b.md> home=/srv/sample. -v ~/data:/srv => a%20b.md home=~. -v data:/srv
/srv/sample/dir/ and /srv/sample/a:/srv/sample/b => dir and a:b"#;
    const KEPT: &str =
        "[site](https://example.invalid/tmp/a_(b)/tmp/c?d=1), https://example.invalid/tmp/x.
[doc](docs/cli.md#tmp), src/tmp/a.rs, ../tmp/b, ${ROOT}/tmp/c, [x] and [y][z]
/usr/bin/env, /tmp, ~5 minutes, ~~old~~, /srv/samples/a, a/b\n<!-- marker:1-2 -->";
    const REFUSED: &str = "https://example.invalid/?path=/srv/sample/a
https://example.invalid/?path=%2Fsrv%2Fsample
x/srv/sample/a";

    #[test]
    fn only_private_paths_are_rewritten() {
        let places = Places::new(&[
            (Kind::Worktree, "/srv/sample/.airship/worktrees/app/lane"),
            (Kind::Home, "/srv/sample"),
            (Kind::Airship, "/srv/sample/.airship"),
        ]);
        for (text, expected) in REWRITTEN.lines().filter_map(|line| line.split_once(" => ")) {
            assert_eq!(places.rewrite(text), expected, "{text}");
            assert!(!places.exposed(expected), "{text}");
        }
        assert_eq!(places.rewrite(KEPT), KEPT);
        for text in REFUSED.lines() {
            assert!(places.exposed(&places.rewrite(text)), "{text}");
        }
        let shallow = Places::new(&[(Kind::Home, "/root"), (Kind::Airship, "/")]);
        assert!(!shallow.exposed("docs/root/a.md and /rooted"));
        assert!(shallow.exposed("https://example.invalid/?path=/root/a"));
    }
}
