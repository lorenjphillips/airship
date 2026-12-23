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
    pub(super) fn remember_roots(&mut self) -> Result<()> {
        let named = |key| std::env::var(key).unwrap_or_default();
        let mut roots = self
            .state
            .get("publication_roots")
            .cloned()
            .unwrap_or(json!({}));
        if !roots
            .as_object()
            .is_some_and(|groups| groups.values().all(Value::is_object))
        {
            return Err("cannot verify private paths in the runner checkpoint".into());
        }
        for (kind, path) in [
            ("worktree", text(&self.spec, "cwd", "")),
            ("home", &named("HOME")),
            ("airship", &named("AIRSHIP_HOME")),
            ("private", &self.dir.to_string_lossy()),
            ("private", &named("TMPDIR")),
        ] {
            let path = Path::new(path);
            if path.is_absolute() {
                let resolved = path.canonicalize().unwrap_or_else(|_| path.into());
                for path in [path, &resolved] {
                    roots[kind][path.to_string_lossy().as_ref()] = json!(true);
                }
            }
        }
        if roots != self.state["publication_roots"] {
            self.state["publication_roots"] = roots;
            save(&self.dir.join("runner.json"), &self.state)?;
        }
        Ok(())
    }

    pub(super) fn forge(
        &mut self,
        op: &str,
        mut data: Value,
        intent: Option<(&str, Value)>,
    ) -> Result<Value> {
        if data.get("title").is_some() || data.get("body").is_some() {
            self.screen(op, &mut data)?;
        }
        if let Some((key, value)) = intent {
            self.state[key] = value;
            save(&self.dir.join("runner.json"), &self.state)?;
        }
        forge::call(self.host, op, &self.spec, data)
    }

    fn screen(&mut self, op: &str, data: &mut Value) -> Result<()> {
        let places = Places::saved(&self.state["publication_roots"]);
        let mut published = vec![];
        for key in ["title", "body"] {
            if let Some(value) = data.get(key) {
                let input = value
                    .as_str()
                    .ok_or_else(|| format!("{op} refused: invalid {key}"))?;
                let text = places.rewrite(input);
                if places.exposed(&text) {
                    return Err(format!(
                        "{op} refused: the {key} still names a private directory after rewriting; nothing was posted"
                    ));
                }
                data[key] = json!(text);
                published.push(text);
            }
        }
        let hooks = self.trusted_hooks().map_err(|failure| {
            if failure == SERVICE_LOST {
                failure
            } else {
                format!("{op} refused: cannot verify a trusted commit-msg hook outside the worktree; nothing was posted")
            }
        })?;
        let path = self.dir.join("publish-text.md");
        write(&path, published.join("\n\n").as_bytes(), 0o600)
            .map_err(|_| format!("{op} refused: cannot prepare text for the commit-msg hook"))?;
        let file = path.display().to_string();
        let checked = self.execute(
            &[
                "git",
                "-c",
                &hooks,
                "hook",
                "run",
                "--ignore-missing",
                "commit-msg",
                "--",
                &file,
            ],
            false,
        );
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

    fn trusted_hooks(&mut self) -> Result<String> {
        let events = self.execute(
            &[
                "git",
                "config",
                "--get-regexp",
                r"^hook\..*\.event$",
                "^commit-msg$",
            ],
            false,
        )?;
        if events.code != 1 {
            return Err("cannot verify configured hook commands".into());
        }
        let paths = self.execute(
            &["git", "rev-parse", "--show-toplevel", "--git-path", "hooks"],
            true,
        )?;
        let mut lines = paths.stdout.split_terminator('\n');
        let tree = Path::new(lines.next().ok_or("unknown worktree")?)
            .canonicalize()
            .map_err(|e| e.to_string())?;
        let dir = Path::new(lines.next().ok_or("unknown hooks path")?);
        if lines.next().is_some() || !dir.is_absolute() && dir != Path::new(".git/hooks") {
            return Err("ambiguous or relative hooks path".into());
        }
        let controlled =
            |path: &Path| path.starts_with(&tree) && !path.starts_with(tree.join(".git"));
        let dir = tree.join(dir);
        if controlled(&dir) {
            return Err("worktree hooks path".into());
        }
        let dir = match dir.canonicalize() {
            Ok(dir) => dir,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => PathBuf::from("/dev/null"),
            Err(e) => return Err(e.to_string()),
        };
        if controlled(&dir) {
            return Err("worktree hooks directory".into());
        }
        match dir.join("commit-msg").symlink_metadata() {
            Ok(meta) if meta.is_file() => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound || dir == Path::new("/dev/null") => {
            }
            _ => return Err("unverified hook file".into()),
        }
        Ok(format!(
            "core.hooksPath={}",
            dir.to_str().ok_or("invalid hooks path")?
        ))
    }
}

impl Places {
    fn saved(roots: &Value) -> Self {
        let mut named = vec![];
        for (key, kind) in [
            ("worktree", Kind::Worktree),
            ("home", Kind::Home),
            ("airship", Kind::Airship),
            ("private", Kind::Private),
        ] {
            if let Some(paths) = roots[key].as_object() {
                named.extend(paths.keys().map(|path| (kind, path.as_str())));
            }
        }
        Self::new(&named)
    }

    fn new(named: &[(Kind, &str)]) -> Self {
        let temporary = "/tmp /private/tmp /var/folders /private/var/folders".split(' ');
        let mut roots = temporary
            .map(|root| (Kind::Temporary, root.to_owned()))
            .collect::<Vec<_>>();
        for (kind, path) in named.iter().filter(|(_, path)| path.starts_with('/')) {
            let path = normalized(path, true);
            roots.push((*kind, path.clone()));
            if let Some(short) = path.strip_prefix("/private") {
                roots.push((*kind, short.to_owned()));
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

    fn matching(&self, path: &str) -> Option<(Kind, &str, usize)> {
        self.0.iter().find_map(|(kind, root)| {
            let end = spelled(path, 0, root)?;
            (!continues(&path[end..])).then_some((*kind, root.as_str(), end))
        })
    }

    fn path(&self, text: &str, at: usize) -> Option<(Kind, String, usize)> {
        let from = ["file://localhost", "file://"]
            .iter()
            .find(|scheme| text[at..].starts_with(**scheme))
            .map_or(at, |scheme| at + scheme.len());
        let rest = &text[from..];
        if spelled(rest, 0, "/").is_none()
            && !spelled(rest, 0, "~").is_some_and(|n| !continues(&rest[n..]))
        {
            return None;
        }
        let prefix = self.matching(&text[from..]).map_or(0, |(_, _, n)| n);
        let end = quoted_end(text, at).unwrap_or_else(|| token_end(text, from + prefix));
        let path = normalized(&text[from..end], true);
        let (kind, root, start) = self.matching(&path)?;
        let token = &path[start..];
        let core = token.trim_end_matches(['/', '.', ':', '!', '?', '*', '_']);
        let tail = token[core.len()..].trim_start_matches('/');
        let core = core.trim_matches('/');
        let name = match kind {
            Kind::Temporary if core.is_empty() => root,
            Kind::Worktree if core.is_empty() => "./",
            Kind::Home if core.is_empty() => "~",
            Kind::Worktree => core,
            _ if core.is_empty() => root.rsplit('/').next().unwrap_or(""),
            _ => core.rsplit('/').next().unwrap_or(""),
        };
        Some((kind, format!("{name}{tail}"), end))
    }

    fn exposed(&self, text: &str) -> bool {
        let simple = normalized(text, false);
        self.contains_home(&simple)
            || (simple.contains("..") || simple.contains("%2e") || simple.contains("%2E"))
                && self.contains_home(&normalized(&simple, true))
    }

    fn contains_home(&self, text: &str) -> bool {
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

fn quoted_end(text: &str, at: usize) -> Option<usize> {
    let close = match text[..at].chars().next_back()? {
        '<' => '>',
        ch @ ('"' | '\'' | '`') => ch,
        _ => return None,
    };
    let line = text[at..].lines().next()?;
    Some(at + line.find(close)?)
}

fn normalized(text: &str, parents: bool) -> String {
    let path = text.replace("%2F", "/").replace("%2f", "/");
    let mut parts = vec![];
    for (index, part) in path.split('/').enumerate() {
        if index == 0 {
            parts.push(part);
        } else if part.is_empty() || matches!(part, "." | "%2E" | "%2e") {
            continue;
        } else if parents && spelled(part, 0, "..") == Some(part.len()) {
            if parts.len() > 1 {
                parts.pop();
            }
        } else {
            parts.push(part);
        }
    }
    parts.join("/")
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
[report](/srv//sample/unit/report.md) [log](/./srv/./sample/log) => report log
[a](%2fsrv%2f%2F%2e%2fsample/a) /srv/other/%2E./sample/a/b => a b
`~/Project Files/private/report.md`, "/srv/sample/My Folder/a b.md:2" => `report.md`, "a b.md:2"
'/srv/sample/a b/(draft)/one.md' => 'one.md'
`/srv//sample/./.airship/worktrees/app/lane/src//./my file.rs` => `src/my file.rs`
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
https://example.invalid/?path=/srv//./sample/a
https://example.invalid/?path=%2fsrv%2F%2e%2Fsample
https://example.invalid/?path=/srv/folder/../sample/a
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
