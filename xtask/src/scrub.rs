use fancy_regex::Regex;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

#[derive(Deserialize)]
struct Entry {
    sha256: String,
    kind: String,
    #[serde(rename = "match")]
    mode: String,
    scope: String,
}
#[derive(Deserialize)]
struct Deny {
    salt: String,
    entries: Vec<Entry>,
}
#[derive(Deserialize)]
struct Pattern {
    id: String,
    kind: String,
    regex: String,
    flags: String,
    exempt: Vec<String>,
}
#[derive(Deserialize)]
struct Allow {
    path: String,
    line: String,
}
#[derive(Deserialize)]
struct Identity {
    name: String,
    email: String,
}
struct Rules {
    deny: Deny,
    patterns: Vec<(Pattern, Regex)>,
    allow: Vec<Allow>,
    retired: BTreeSet<String>,
    identity: Identity,
    extra: BTreeSet<String>,
    words: Regex,
    slugs: Regex,
    context: Regex,
    prefix: Regex,
}

fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
fn regex(pattern: &str) -> io::Result<Regex> {
    Regex::new(pattern).map_err(io::Error::other)
}
fn captures(pattern: &Regex, text: &str, group: usize) -> io::Result<Vec<String>> {
    pattern
        .captures_iter(text)
        .map(|value| {
            let value = value.map_err(io::Error::other)?;
            Ok(value
                .get(group)
                .map(|v| v.as_str())
                .unwrap_or_default()
                .to_owned())
        })
        .collect()
}
fn load<T: serde::de::DeserializeOwned>(root: &Path, name: &str) -> io::Result<T> {
    serde_json::from_slice(&fs::read(root.join(name))?).map_err(io::Error::other)
}
impl Rules {
    fn load(root: &Path) -> io::Result<Self> {
        #[derive(Deserialize)]
        struct Patterns {
            patterns: Vec<Pattern>,
        }
        #[derive(Deserialize)]
        struct Allows {
            allow: Vec<Allow>,
        }
        #[derive(Deserialize)]
        struct Binaries {
            retired: BTreeSet<String>,
        }
        let patterns: Patterns = load(root, "patterns.json")?;
        let mut compiled = Vec::new();
        for pattern in patterns.patterns {
            let expression = if pattern.flags.contains('i') {
                format!("(?i){}", pattern.regex)
            } else {
                pattern.regex.clone()
            };
            compiled.push((pattern, regex(&expression)?));
        }
        let extra = match std::env::var_os("AIRSHIP_SCRUB_EXTRA") {
            Some(path) => fs::read_to_string(path)?
                .lines()
                .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
                .map(|line| line.trim().to_lowercase())
                .collect(),
            None => BTreeSet::new(),
        };
        Ok(Self {
            deny: load(root, "denylist.json")?,
            patterns: compiled,
            allow: load::<Allows>(root, "allow.json")?.allow,
            retired: load::<Binaries>(root, "binaries.json")?.retired,
            identity: load(root, "identity.json")?,
            extra,
            words: regex("[a-z0-9]+")?,
            slugs: regex("[a-z0-9][a-z0-9._/-]*")?,
            context: regex(
                r#"(?:\bssh\s+(?:-\S+\s+)*|--host[ =]|"host"\s*:\s*"|^\s*host\s+|\b[a-z0-9._-]+@)([a-z0-9._-]+)"#,
            )?,
            prefix: regex(r"(?:^|[^a-z0-9])([.@]?)([a-z0-9]+)([-_/]?)")?,
        })
    }
    fn text(&self, path: &str, text: &str, hits: &mut BTreeSet<String>) -> io::Result<()> {
        if exempt(path) {
            return Ok(());
        }
        for (index, line) in text.lines().enumerate() {
            if self
                .allow
                .iter()
                .any(|allow| allow.path == path && allow.line == line.trim())
            {
                continue;
            }
            let low = line.to_lowercase();
            let words = captures(&self.words, &low, 0)?;
            let mut candidates: BTreeSet<String> = words.iter().cloned().collect();
            candidates.extend(
                captures(&self.slugs, &low, 0)?
                    .into_iter()
                    .map(|s| s.trim_end_matches(['.', '/', '-']).to_owned()),
            );
            let mut modes = vec![("token", candidates.into_iter().collect::<Vec<_>>())];
            modes.push((
                "bigram",
                words
                    .windows(2)
                    .map(|w| format!("{} {}", w[0], w[1]))
                    .collect(),
            ));
            modes.push(("context", captures(&self.context, &low, 1)?));
            modes.push((
                "prefix",
                self.prefix
                    .captures_iter(&low)
                    .filter_map(|result| match result {
                        Ok(c)
                            if c.get(1).is_some_and(|m| !m.as_str().is_empty())
                                || c.get(3).is_some_and(|m| !m.as_str().is_empty()) =>
                        {
                            Some(Ok(c
                                .get(2)
                                .map(|m| m.as_str())
                                .unwrap_or_default()
                                .to_owned()))
                        }
                        Ok(_) => None,
                        Err(error) => Some(Err(io::Error::other(error))),
                    })
                    .collect::<io::Result<Vec<_>>>()?,
            ));
            for (mode, values) in modes {
                for value in values {
                    let digest = hash(format!("{}{}", self.deny.salt, value).as_bytes());
                    for entry in &self.deny.entries {
                        if entry.mode == mode
                            && entry.sha256 == digest
                            && (entry.scope == "all" || shipped(path))
                        {
                            hits.insert(format!(
                                "{path}:{}: denylist-{mode} ({})",
                                index + 1,
                                entry.kind
                            ));
                        }
                    }
                    if matches!(mode, "token" | "bigram") && self.extra.contains(&value) {
                        hits.insert(format!("{path}:{}: denylist-{mode} (extra)", index + 1));
                    }
                }
            }
            for (pattern, expression) in &self.patterns {
                if pattern
                    .exempt
                    .iter()
                    .any(|p| glob::Pattern::new(p).is_ok_and(|p| p.matches(path)))
                {
                    continue;
                }
                if expression.is_match(line).map_err(io::Error::other)? {
                    hits.insert(format!(
                        "{path}:{}: {} ({})",
                        index + 1,
                        pattern.id,
                        pattern.kind
                    ));
                }
            }
        }
        Ok(())
    }
    fn blob(
        &self,
        path: &str,
        data: &[u8],
        hits: &mut BTreeSet<String>,
        depth: usize,
    ) -> io::Result<()> {
        if exempt(path) {
            return Ok(());
        }
        if depth > 16 || data.len() > 512 * 1024 * 1024 {
            return Err(io::Error::other("scrub archive resource limit exceeded"));
        }
        if self.retired.contains(&hash(data)) {
            hits.insert(format!("{path}: retired-binary"));
        }
        if data.starts_with(b"PK\x03\x04") || data.starts_with(b"PK\x05\x06") {
            let mut archive =
                zip::ZipArchive::new(io::Cursor::new(data)).map_err(io::Error::other)?;
            for i in 0..archive.len() {
                let mut member = archive.by_index(i).map_err(io::Error::other)?;
                let label = format!("{path}!{}", member.name());
                self.text(&label, member.name(), hits)?;
                let mut bytes = Vec::new();
                member
                    .by_ref()
                    .take(512 * 1024 * 1024 + 1)
                    .read_to_end(&mut bytes)?;
                self.blob(&label, &bytes, hits, depth + 1)?;
            }
            return Ok(());
        }
        let suffix = Path::new(path)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_lowercase();
        if suffix == "gz" || data.starts_with(&[0x1f, 0x8b]) {
            let mut bytes = Vec::new();
            flate2::read::GzDecoder::new(data)
                .take(512 * 1024 * 1024 + 1)
                .read_to_end(&mut bytes)?;
            return self.blob(&format!("{path}!gzip"), &bytes, hits, depth + 1);
        }
        if suffix == "tar" || data.get(257..262) == Some(b"ustar") {
            let mut archive = tar::Archive::new(data);
            for member in archive.entries()? {
                let mut member = member?;
                let label = format!("{path}!{}", member.path()?.display());
                self.text(&label, &member.path()?.to_string_lossy(), hits)?;
                let mut bytes = Vec::new();
                member
                    .by_ref()
                    .take(512 * 1024 * 1024 + 1)
                    .read_to_end(&mut bytes)?;
                self.blob(&label, &bytes, hits, depth + 1)?;
            }
            return Ok(());
        }
        if suffix == "plist" || data.starts_with(b"bplist") {
            let plist =
                plist::Value::from_reader(io::Cursor::new(data)).map_err(io::Error::other)?;
            self.text(path, &format!("{plist:?}"), hits)?;
        }
        let mut offset = 0;
        while let Some(found) = data[offset..]
            .windows(8)
            .position(|w| w == b"\x89PNG\r\n\x1a\n")
        {
            let start = offset + found;
            offset = start + 8;
            if data.get(offset..offset + 8) != Some(b"\0\0\0\rIHDR") {
                continue;
            }
            loop {
                let Some(header) = data.get(offset..offset + 8) else {
                    return Err(io::Error::other("truncated PNG metadata"));
                };
                let size =
                    u32::from_be_bytes(header[..4].try_into().map_err(io::Error::other)?) as usize;
                let end = offset
                    .checked_add(12)
                    .and_then(|n| n.checked_add(size))
                    .ok_or_else(|| io::Error::other("PNG size overflow"))?;
                let chunk = data
                    .get(offset..end)
                    .ok_or_else(|| io::Error::other("truncated PNG chunk"))?;
                let body = &chunk[8..chunk.len() - 4];
                match &header[4..8] {
                    b"tEXt" | b"eXIf" => {
                        self.text(path, &String::from_utf8_lossy(body), hits)?;
                    }
                    b"zTXt" => {
                        let split = body
                            .iter()
                            .position(|b| *b == 0)
                            .ok_or_else(|| io::Error::other("invalid PNG text"))?;
                        let compressed = body
                            .get(split + 2..)
                            .ok_or_else(|| io::Error::other("invalid PNG compression"))?;
                        let mut bytes = Vec::new();
                        flate2::read::ZlibDecoder::new(compressed)
                            .take(16 * 1024 * 1024 + 1)
                            .read_to_end(&mut bytes)?;
                        if bytes.len() > 16 * 1024 * 1024 {
                            return Err(io::Error::other("PNG metadata resource limit"));
                        }
                        self.text(
                            path,
                            &format!(
                                "{}: {}",
                                String::from_utf8_lossy(&body[..split]),
                                String::from_utf8_lossy(&bytes)
                            ),
                            hits,
                        )?;
                    }
                    b"iTXt" => {
                        let mut fields = body.splitn(2, |b| *b == 0);
                        let key = fields.next().unwrap_or_default();
                        self.text(path, &String::from_utf8_lossy(key), hits)?;
                        let rest = fields
                            .next()
                            .ok_or_else(|| io::Error::other("invalid PNG international text"))?;
                        let compressed = rest.first() == Some(&1);
                        let mut fields = rest
                            .get(2..)
                            .ok_or_else(|| io::Error::other("invalid PNG text flags"))?
                            .splitn(3, |b| *b == 0);
                        let language = fields.next().unwrap_or_default();
                        let translated = fields.next().unwrap_or_default();
                        self.text(path, &String::from_utf8_lossy(language), hits)?;
                        self.text(path, &String::from_utf8_lossy(translated), hits)?;
                        let text = fields
                            .next()
                            .ok_or_else(|| io::Error::other("invalid PNG text fields"))?;
                        let mut bytes = Vec::new();
                        if compressed {
                            flate2::read::ZlibDecoder::new(text)
                                .take(16 * 1024 * 1024 + 1)
                                .read_to_end(&mut bytes)?;
                        } else {
                            bytes.extend_from_slice(text);
                        }
                        if bytes.len() > 16 * 1024 * 1024 {
                            return Err(io::Error::other("PNG metadata resource limit"));
                        }
                        self.text(path, &String::from_utf8_lossy(&bytes), hits)?;
                    }
                    _ => {}
                }
                offset = end;
                if &header[4..8] == b"IEND" {
                    break;
                }
                if offset > data.len() {
                    return Err(io::Error::other("truncated PNG"));
                }
            }
            if offset >= data.len() {
                break;
            }
        }
        if matches!(
            suffix.as_str(),
            "png" | "icns" | "ico" | "jpg" | "jpeg" | "gif" | "webp" | "avif" | "heic"
        ) {
            return Ok(());
        }
        if data.contains(&0) || std::str::from_utf8(data).is_err() {
            for run in data.split(|b| !matches!(*b, 0x20..=0x7e)) {
                if run.len() >= 4 {
                    self.text(path, &String::from_utf8_lossy(run), hits)?;
                }
            }
        } else {
            self.text(path, &String::from_utf8_lossy(data), hits)?;
        }
        Ok(())
    }
    fn identity(&self, label: &str, name: &str, email: &str, hits: &mut BTreeSet<String>) {
        if name != self.identity.name || email != self.identity.email {
            hits.insert(format!("{label}: identity"));
        }
    }
}
fn exempt(path: &str) -> bool {
    ["xtask/data/scrub/", "tests/scrub/"].iter().any(|prefix| {
        path.strip_prefix(prefix).is_some_and(|name| {
            matches!(
                name,
                "denylist.json"
                    | "patterns.json"
                    | "allow.json"
                    | "identity.json"
                    | "binaries.json"
            )
        })
    })
}
fn shipped(path: &str) -> bool {
    !path.starts_with("docs/spec/")
        && ([
            "crates/",
            "xtask/",
            "airship/",
            "app/",
            "integrations/",
            "packaging/",
            "docs/",
        ]
        .iter()
        .any(|p| path.starts_with(p))
            || matches!(path, "README.md" | "install.sh"))
}
fn git(root: &Path, args: &[&str]) -> io::Result<Vec<u8>> {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "scrub git command failed: {args:?}"
        )));
    }
    Ok(output.stdout)
}
fn paths(bytes: &[u8]) -> io::Result<Vec<String>> {
    Ok(std::str::from_utf8(bytes)
        .map_err(io::Error::other)?
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect())
}
fn junk(path: &str, hits: &mut BTreeSet<String>) {
    if path.starts_with("dist/")
        || path.starts_with("app/.build/")
        || path.ends_with(".pyc")
        || path
            .split('/')
            .any(|part| matches!(part, "__pycache__" | ".ruff_cache" | ".DS_Store"))
    {
        hits.insert(format!("{path}: junk-path"));
    }
}
fn walk(rules: &Rules, path: &Path, hits: &mut BTreeSet<String>) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_symlink() {
        return Err(io::Error::other("scrub explicit input is a symlink"));
    }
    if metadata.is_dir() {
        for child in fs::read_dir(path)? {
            walk(rules, &child?.path(), hits)?;
        }
    } else {
        rules.blob(&path.to_string_lossy(), &fs::read(path)?, hits, 0)?;
    }
    Ok(())
}
pub fn run(args: &[String]) -> io::Result<()> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or_else(|| io::Error::other("workspace unavailable"))?
        .to_owned();
    let rules = Rules::load(&root.join("xtask/data/scrub"))?;
    let mut hits = BTreeSet::new();
    let mut args = args.iter().peekable();
    let mut selected = false;
    let mut json = false;
    let mut all_objects = false;
    let mut history = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--json" => json = true,
            "--all-objects" => all_objects = true,
            "--history" => {
                history = true;
                selected = true;
            }
            "--tree" => {
                selected = true;
                for path in paths(&git(
                    &root,
                    &[
                        "ls-files",
                        "-z",
                        "--cached",
                        "--others",
                        "--exclude-standard",
                    ],
                )?)? {
                    junk(&path, &mut hits);
                    let file = root.join(&path);
                    if file.is_file() && !file.is_symlink() {
                        rules.blob(&path, &fs::read(file)?, &mut hits, 0)?;
                    }
                }
            }
            "--staged" => {
                selected = true;
                for path in paths(&git(
                    &root,
                    &[
                        "diff",
                        "--cached",
                        "--name-only",
                        "-z",
                        "--diff-filter=ACMR",
                    ],
                )?)? {
                    junk(&path, &mut hits);
                    rules.blob(
                        &path,
                        &git(&root, &["show", &format!(":{path}")])?,
                        &mut hits,
                        0,
                    )?;
                }
            }
            "--commits" => {
                selected = true;
                let range = args
                    .next()
                    .ok_or_else(|| io::Error::other("--commits requires range"))?;
                commits(&rules, &root, range, true, &mut hits)?;
            }
            "--message" => {
                selected = true;
                let path = args
                    .next()
                    .ok_or_else(|| io::Error::other("--message requires file"))?;
                rules.text("commit message", &fs::read_to_string(path)?, &mut hits)?;
            }
            "--identity" => {
                selected = true;
                for key in ["GIT_AUTHOR_IDENT", "GIT_COMMITTER_IDENT"] {
                    let value =
                        String::from_utf8(git(&root, &["var", key])?).map_err(io::Error::other)?;
                    let (name, rest) = value
                        .split_once(" <")
                        .ok_or_else(|| io::Error::other("invalid git identity"))?;
                    let email = rest.split('>').next().unwrap_or_default();
                    rules.identity(key, name, email, &mut hits);
                }
            }
            "--paths" => {
                selected = true;
                let mut count = 0;
                while args.peek().is_some_and(|s| !s.starts_with("--")) {
                    if let Some(path) = args.next() {
                        walk(&rules, Path::new(path), &mut hits)?;
                        count += 1;
                    }
                }
                if count == 0 {
                    return Err(io::Error::other("--paths requires inputs"));
                }
            }
            _ => return Err(io::Error::other(format!("unknown scrub option {arg}"))),
        }
    }
    if !selected || (all_objects && !history) {
        return Err(io::Error::other(
            "select scrub input; --all-objects requires --history",
        ));
    }
    if history {
        commits(&rules, &root, "--all", false, &mut hits)?;
        rules.text(
            "refs",
            &String::from_utf8_lossy(&git(&root, &["for-each-ref", "--format=%(refname)"])?),
            &mut hits,
        )?;
        if all_objects {
            let objects = String::from_utf8(git(&root, &["rev-list", "--all", "--objects"])?)
                .map_err(io::Error::other)?;
            for line in objects.lines() {
                let (oid, path) = line.split_once(' ').unwrap_or((line, line));
                if git(&root, &["cat-file", "-t", oid])? == b"blob\n" {
                    rules.blob(path, &git(&root, &["cat-file", "blob", oid])?, &mut hits, 0)?;
                }
            }
        }
    }
    if json {
        println!("{}", serde_json::to_string(&hits)?);
    } else {
        for hit in &hits {
            println!("{hit}");
        }
    }
    if hits.is_empty() {
        Ok(())
    } else {
        Err(io::Error::other(format!("scrub: {} hit(s)", hits.len())))
    }
}
fn commits(
    rules: &Rules,
    root: &Path,
    range: &str,
    trees: bool,
    hits: &mut BTreeSet<String>,
) -> io::Result<()> {
    let bytes = git(
        root,
        &[
            "log",
            "--format=%H%x00%an%x00%ae%x00%cn%x00%ce%x00%B%x1e",
            range,
        ],
    )?;
    for record in String::from_utf8_lossy(&bytes).split('\x1e') {
        let parts: Vec<_> = record.trim_start_matches('\n').splitn(6, '\0').collect();
        if parts.len() != 6 {
            continue;
        }
        let label = format!("commit {}", parts[0]);
        rules.identity(&format!("{label} author"), parts[1], parts[2], hits);
        rules.identity(&format!("{label} committer"), parts[3], parts[4], hits);
        rules.text(&label, parts[5], hits)?;
        if trees {
            for entry in paths(&git(root, &["ls-tree", "-r", "-z", parts[0]])?)? {
                let (meta, path) = entry
                    .split_once('\t')
                    .ok_or_else(|| io::Error::other("invalid git tree"))?;
                junk(path, hits);
                let fields: Vec<_> = meta.split_whitespace().collect();
                if fields.len() == 3 && fields[1] == "blob" {
                    rules.blob(path, &git(root, &["cat-file", "blob", fields[2]])?, hits, 0)?;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> io::Result<Rules> {
        let mut rules = Rules::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("data/scrub"))?;
        rules.deny.salt = "synthetic:".into();
        rules.deny.entries = [
            ("token", "zorblax"),
            ("bigram", "quix vandle"),
            ("context", "boxmoxy"),
            ("prefix", "oldtool"),
        ]
        .into_iter()
        .map(|(mode, token)| Entry {
            sha256: hash(format!("synthetic:{token}").as_bytes()),
            kind: "fixture".into(),
            mode: mode.into(),
            scope: if mode == "prefix" { "shipped" } else { "all" }.into(),
        })
        .collect();
        Ok(rules)
    }
    #[test]
    fn hashed_modes_scope_and_exact_allowance() -> io::Result<()> {
        let mut rules = rules()?;
        for text in [
            "Zorblax!",
            "Quix  Vandle",
            "ssh boxmoxy uptime",
            "oldtool-status",
        ] {
            let mut hits = BTreeSet::new();
            rules.text("README.md", text, &mut hits)?;
            assert!(!hits.is_empty());
            assert!(
                hits.iter()
                    .all(|hit| !hit.to_lowercase().contains("zorblax"))
            );
        }
        let mut hits = BTreeSet::new();
        rules.text("docs/spec/porting-map.md", "oldtool-status", &mut hits)?;
        assert!(hits.is_empty());
        rules.allow.push(Allow {
            path: "README.md".into(),
            line: "zorblax".into(),
        });
        rules.text("README.md", "zorblax", &mut hits)?;
        assert!(hits.is_empty());
        rules.text("README.md", "zorblax extra", &mut hits)?;
        assert!(!hits.is_empty());
        Ok(())
    }
    #[test]
    fn binary_retirement_zip_and_plist() -> io::Result<()> {
        use std::io::Write;
        let mut rules = rules()?;
        let mut hits = BTreeSet::new();
        rules.blob("fixture.bin", b"\0zorblax\0", &mut hits, 0)?;
        assert!(!hits.is_empty());
        hits.clear();
        let mut zip = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        zip.start_file("fixture.txt", zip::write::FileOptions::default())
            .map_err(io::Error::other)?;
        zip.write_all(b"zorblax")?;
        let bytes = zip.finish().map_err(io::Error::other)?.into_inner();
        rules.blob("fixture.zip", &bytes, &mut hits, 0)?;
        assert!(hits.iter().any(|hit| hit.contains("!fixture.txt")));
        hits.clear();
        let value = plist::Value::String("zorblax".into());
        let mut bytes = Vec::new();
        value
            .to_writer_binary(&mut bytes)
            .map_err(io::Error::other)?;
        rules.blob("fixture.plist", &bytes, &mut hits, 0)?;
        assert!(!hits.is_empty());
        hits.clear();
        rules.retired.insert(hash(b"retired fixture"));
        rules.blob("fixture.png", b"retired fixture", &mut hits, 0)?;
        assert!(hits.iter().any(|hit| hit.contains("retired-binary")));
        Ok(())
    }
    #[test]
    fn unconfigured_name_is_rejected_with_the_configured_address() -> io::Result<()> {
        let rules = rules()?;
        let mut hits = BTreeSet::new();
        rules.identity("fixture", "Airship", &rules.identity.email, &mut hits);
        assert_eq!(hits.len(), 1);
        hits.clear();
        rules.identity("fixture", "Airship", "other@example.invalid", &mut hits);
        assert_eq!(hits.len(), 1);
        Ok(())
    }
    #[test]
    fn patterns_secrets_identity_and_junk() -> io::Result<()> {
        let rules = rules()?;
        let mut hits = BTreeSet::new();
        let key = format!("AKIA{}", "A".repeat(16));
        rules.text("fixture.env", &key, &mut hits)?;
        assert!(hits.iter().any(|hit| hit.contains("aws_key_id")));
        assert!(hits.iter().all(|hit| !hit.contains(&key)));
        rules.identity("fixture", "Other", "other@example.com", &mut hits);
        junk("a/__pycache__/fixture.pyc", &mut hits);
        assert!(hits.iter().any(|hit| hit.contains("identity")));
        assert!(hits.iter().any(|hit| hit.contains("junk-path")));
        Ok(())
    }
    #[test]
    fn compose_metadata_keys_are_not_application_bundle_identifiers() -> io::Result<()> {
        let rules = rules()?;
        for key in [
            "com.docker.compose.project",
            "com.docker.compose.project.working_dir",
        ] {
            let mut hits = BTreeSet::new();
            rules.text(
                "crates/airship-engine/src/moves/preflight.rs",
                &format!("{key:?}"),
                &mut hits,
            )?;
            assert!(hits.is_empty(), "{hits:?}");
        }
        for parts in [
            vec!["com", "docker", "compose"],
            vec!["com", "docker", "compose", "project", "unrelated"],
            vec!["com", "fixture", "application"],
        ] {
            let mut hits = BTreeSet::new();
            rules.text("fixture.rs", &format!("{:?}", parts.join(".")), &mut hits)?;
            assert!(hits.iter().any(|hit| hit.contains("bundle_id")));
        }
        Ok(())
    }
    pub(super) fn png_header() -> Vec<u8> {
        let mut data = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        data.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0]);
        data.extend_from_slice(&[0; 4]);
        data
    }
    #[test]
    fn executable_png_constants_keep_text_scanning() -> io::Result<()> {
        let rules = rules()?;
        for suffix in [
            b"".as_slice(),
            b"\0\0\0\rIDAT".as_slice(),
            b"\0\0\0\x0cIHDR".as_slice(),
            b"\xff\xff\xff\xffIHDR".as_slice(),
        ] {
            let mut data = b"\xcf\xfa\xed\xfe\0safe executable\0\x89PNG\r\n\x1a\n".to_vec();
            data.extend_from_slice(suffix);
            let mut hits = BTreeSet::new();
            rules.blob("fixture.bin", &data, &mut hits, 0)?;
            assert!(hits.is_empty());
            data.extend_from_slice(b"\0zorblax\0");
            rules.blob("fixture.bin", &data, &mut hits, 0)?;
            assert!(hits.iter().any(|hit| hit.contains("denylist-token")));
        }
        Ok(())
    }
    #[test]
    fn embedded_png_metadata_is_scanned() -> io::Result<()> {
        let rules = rules()?;
        for (kind, body) in [
            (b"tEXt", b"Comment\0zorblax".as_slice()),
            (b"iTXt", b"Comment\0\0\0\0\0zorblax".as_slice()),
            (b"eXIf", b"II\x2a\0\x08\0\0\0zorblax\0".as_slice()),
        ] {
            let mut data = b"\xcf\xfa\xed\xfe\0\x89PNG\r\n\x1a\nconstant\0".to_vec();
            data.extend_from_slice(&png_header());
            data.extend_from_slice(&(body.len() as u32).to_be_bytes());
            data.extend_from_slice(kind);
            data.extend_from_slice(body);
            data.extend_from_slice(&[0; 4]);
            data.extend_from_slice(b"\0\0\0\0IEND\0\0\0\0");
            data.extend_from_slice(b"\0executable suffix");
            let mut hits = BTreeSet::new();
            rules.blob("fixture.icns", &data, &mut hits, 0)?;
            assert!(hits.iter().any(|hit| hit.contains("denylist-token")));
            hits.clear();
            rules.blob("fixture.bin", &data, &mut hits, 0)?;
            assert!(hits.iter().any(|hit| hit.contains("denylist-token")));
        }
        Ok(())
    }
    #[test]
    fn ihdr_started_png_truncation_errors() -> io::Result<()> {
        let rules = rules()?;
        let header = png_header();
        for length in 16..=header.len() {
            let mut data = b"\xcf\xfa\xed\xfe\0".to_vec();
            data.extend_from_slice(&header[..length]);
            assert!(
                rules
                    .blob("fixture.bin", &data, &mut BTreeSet::new(), 0)
                    .is_err()
            );
        }
        let mut data = header.clone();
        data.extend_from_slice(b"\0\0\0\0IEND\0\0\0");
        assert!(
            rules
                .blob("fixture.bin", &data, &mut BTreeSet::new(), 0)
                .is_err()
        );
        let mut data = header;
        data.extend_from_slice(b"\0\0\0\x20tEXtshort");
        assert!(
            rules
                .blob("fixture.bin", &data, &mut BTreeSet::new(), 0)
                .is_err()
        );
        Ok(())
    }
    #[test]
    fn png_metadata_scanned_pixels_ignored() -> io::Result<()> {
        let rules = rules()?;
        let mut data = png_header();
        let text = b"Comment\0zorblax";
        data.extend_from_slice(&(text.len() as u32).to_be_bytes());
        data.extend_from_slice(b"tEXt");
        data.extend_from_slice(text);
        data.extend_from_slice(&[0; 4]);
        data.extend_from_slice(&[0; 4]);
        data.extend_from_slice(b"IEND");
        data.extend_from_slice(&[0; 4]);
        let mut hits = BTreeSet::new();
        rules.blob("fixture.png", &data, &mut hits, 0)?;
        assert!(!hits.is_empty());
        hits.clear();
        rules.blob("fixture.png", b"\0zorblax", &mut hits, 0)?;
        assert!(hits.is_empty());
        Ok(())
    }
}

#[cfg(test)]
mod archive_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn compressed_png_metadata_and_tar_members() -> io::Result<()> {
        let rules = Rules::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("data/scrub"))?;
        let secret = format!("AKIA{}", "A".repeat(16));
        let mut compressor =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        compressor.write_all(secret.as_bytes())?;
        let compressed = compressor.finish()?;
        let mut body = b"Comment\0\0".to_vec();
        body.extend_from_slice(&compressed);
        let mut png = super::tests::png_header();
        png.extend_from_slice(&(body.len() as u32).to_be_bytes());
        png.extend_from_slice(b"zTXt");
        png.extend_from_slice(&body);
        png.extend_from_slice(&[0; 4]);
        png.extend_from_slice(&[0; 4]);
        png.extend_from_slice(b"IEND");
        png.extend_from_slice(&[0; 4]);
        let mut archive = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(png.len() as u64);
        header.set_mode(0o600);
        header.set_cksum();
        archive.append_data(&mut header, "metadata.png", png.as_slice())?;
        let tar = archive.into_inner()?;
        let mut compressor =
            flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        compressor.write_all(&tar)?;
        let bytes = compressor.finish()?;
        let mut hits = BTreeSet::new();
        rules.blob("fixture.tar.gz", &bytes, &mut hits, 0)?;
        assert!(
            hits.iter()
                .any(|hit| hit.contains("!metadata.png") && hit.contains("aws_key_id"))
        );
        assert!(hits.iter().all(|hit| !hit.contains(&secret)));
        Ok(())
    }
    #[test]
    fn malformed_archives_fail_closed() -> io::Result<()> {
        let rules = Rules::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("data/scrub"))?;
        for bytes in [
            b"PK\x03\x04".as_slice(),
            b"\x1f\x8b".as_slice(),
            b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".as_slice(),
        ] {
            assert!(
                rules
                    .blob("fixture.bin", bytes, &mut BTreeSet::new(), 0)
                    .is_err()
            );
        }
        Ok(())
    }
}
