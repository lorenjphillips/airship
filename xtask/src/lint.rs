use crate::lex::{Lang, Lexed, lex};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

mod fix;
mod rules;
mod sqlite;

pub fn strip_comments(src: &str, lang: Lang, file_name: &str) -> Option<String> {
    fix::strip_lexed(src, file_name, &lex(src, lang))
}

const RULES: [&str; 10] = [
    "comments",
    "file-size",
    "markers",
    "sqlite-open",
    "swift-force",
    "debug-output",
    "unchecked-sendable",
    "rust-unbounded",
    "drop-sites",
    "orphan-swift",
];
type Baseline = BTreeMap<String, BTreeMap<String, usize>>;
#[derive(Debug)]
struct Hit {
    path: String,
    line: usize,
    rule: &'static str,
    message: String,
    count: usize,
}
struct Source {
    path: String,
    src: String,
    lexed: Option<Lexed>,
}
fn language(path: &str) -> Option<Lang> {
    match Path::new(path).extension()?.to_str()? {
        "rs" => Some(Lang::Rust),
        "swift" => Some(Lang::Swift),
        _ => None,
    }
}
fn candidate(path: &str) -> bool {
    language(path).is_some()
        && ["crates/", "xtask/src/", "app/", "ios/"]
            .iter()
            .any(|p| path.starts_with(p))
        && !path.contains("/.build/")
}
fn reference(path: &str) -> bool {
    matches!(
        Path::new(path).extension().and_then(|s| s.to_str()),
        Some("sh" | "pbxproj")
    ) || matches!(
        Path::new(path).file_name().and_then(|s| s.to_str()),
        Some("Makefile" | "Package.swift")
    )
}
fn sources(root: &Path) -> io::Result<Vec<Source>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ));
    }
    let paths: BTreeSet<&str> = std::str::from_utf8(&output.stdout)
        .map_err(io::Error::other)?
        .split('\0')
        .filter(|p| !p.is_empty() && !p.contains("/.build/") && (candidate(p) || reference(p)))
        .collect();
    let mut files = Vec::new();
    for path in paths {
        let full = root.join(path);
        match fs::symlink_metadata(&full) {
            Ok(meta) if meta.file_type().is_file() => {}
            Ok(_) => continue,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        }
        let src = fs::read_to_string(full)?;
        let lexed = language(path).map(|lang| lex(&src, lang));
        files.push(Source {
            path: path.to_owned(),
            src,
            lexed,
        });
    }
    Ok(files)
}
fn counts(hits: &[Hit]) -> Baseline {
    let mut result: Baseline = RULES
        .iter()
        .map(|r| ((*r).to_owned(), BTreeMap::new()))
        .collect();
    for hit in hits {
        *result
            .entry(hit.rule.to_owned())
            .or_default()
            .entry(hit.path.clone())
            .or_default() += hit.count;
    }
    result
}
fn allowance(baseline: &Baseline, rule: &str, path: &str) -> usize {
    baseline
        .get(rule)
        .and_then(|paths| paths.get(path))
        .copied()
        .unwrap_or(0)
}
fn ratchet(existing: Option<&Baseline>, current: &Baseline) -> Baseline {
    RULES
        .iter()
        .map(|rule| {
            let paths = current
                .get(*rule)
                .into_iter()
                .flatten()
                .filter_map(|(path, count)| {
                    let value = existing.map_or(*count, |b| allowance(b, rule, path).min(*count));
                    (value > 0).then(|| (path.clone(), value))
                })
                .collect();
            ((*rule).to_owned(), paths)
        })
        .collect()
}
fn baseline(path: &Path, current: &Baseline, update: bool) -> io::Result<Baseline> {
    let existing: Option<Baseline> = match fs::read(path) {
        Ok(bytes) => Some(serde_json::from_slice(&bytes).map_err(io::Error::other)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    if update {
        let result = ratchet(existing.as_ref(), current);
        let mut text = serde_json::to_string_pretty(&result).map_err(io::Error::other)?;
        text.push('\n');
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, text)?;
        Ok(result)
    } else {
        existing.ok_or_else(|| {
            io::Error::other("lint baseline missing: run cargo xtask lint --update-baseline")
        })
    }
}
fn violations<'a>(hits: &'a [Hit], current: &Baseline, baseline: &Baseline) -> Vec<&'a Hit> {
    hits.iter()
        .filter(|hit| {
            allowance(current, hit.rule, &hit.path) > allowance(baseline, hit.rule, &hit.path)
        })
        .collect()
}
pub fn run(args: &[String]) -> io::Result<()> {
    let mut root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or_else(|| io::Error::other("workspace missing"))?
        .to_path_buf();
    let (mut fix, mut update) = (false, false);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--fix-comments" => fix = true,
            "--update-baseline" => update = true,
            "--root" => {
                root = PathBuf::from(
                    args.next()
                        .ok_or_else(|| io::Error::other("--root needs a directory"))?,
                )
            }
            _ => return Err(io::Error::other(format!("unknown lint argument: {arg}"))),
        }
    }
    let mut files = sources(&root)?;
    if fix {
        for file in files.iter_mut().filter(|f| candidate(&f.path)) {
            if let Some(lexed) = &file.lexed {
                let n = rules::violating_comments(&file.src, &file.path, lexed).len();
                if let Some(src) = language(&file.path)
                    .and_then(|lang| strip_comments(&file.src, lang, &file.path))
                {
                    fs::write(root.join(&file.path), &src)?;
                    println!("fixed: {} ({n} comments)", file.path);
                    file.lexed = language(&file.path).map(|lang| lex(&src, lang));
                    file.src = src;
                }
            }
        }
    }
    let mut hits = Vec::new();
    for file in files.iter().filter(|f| candidate(&f.path)) {
        if let Some(lexed) = &file.lexed {
            hits.extend(rules::scan(&file.path, &file.src, lexed));
        }
    }
    rules::tree(&files, &mut hits);
    hits.sort_by(|a, b| (&a.path, a.line, a.rule).cmp(&(&b.path, b.line, b.rule)));
    let current = counts(&hits);
    let baseline = baseline(
        &root.join("xtask/data/lint/baseline.json"),
        &current,
        update,
    )?;
    let failed = violations(&hits, &current, &baseline);
    for hit in &failed {
        println!(
            "{}:{}: {}: {} ({} found, baseline {})",
            hit.path,
            hit.line,
            hit.rule,
            hit.message,
            allowance(&current, hit.rule, &hit.path),
            allowance(&baseline, hit.rule, &hit.path)
        );
    }
    let debt = baseline
        .iter()
        .map(|(rule, paths)| {
            let debt = if rule == "file-size" {
                paths.len()
            } else {
                paths.values().sum()
            };
            format!("{rule} {debt}")
        })
        .collect::<Vec<_>>()
        .join(", ");
    let shrink = baseline.iter().any(|(rule, paths)| {
        paths
            .iter()
            .any(|(path, n)| *n > allowance(&current, rule, path))
    });
    let summary = format!(
        "lint: {} files, {} violations (baseline debt: {debt}){}",
        files.iter().filter(|f| candidate(&f.path)).count(),
        failed.len(),
        if shrink {
            "; baseline can shrink: run cargo xtask lint --update-baseline"
        } else {
            ""
        }
    );
    if failed.is_empty() {
        eprintln!("{summary}");
        Ok(())
    } else {
        Err(io::Error::other(summary))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hit() -> Hit {
        Hit {
            path: "xtask/src/fixture.rs".into(),
            line: 1,
            rule: "comments",
            message: "comment (line)".into(),
            count: 1,
        }
    }
    #[test]
    fn counts_above_baseline_report_every_hit() {
        let hits = vec![hit(), hit()];
        let current = counts(&hits);
        let equal = current.clone();
        assert!(violations(&hits, &current, &equal).is_empty());
        let lower = counts(&[hit()]);
        assert_eq!(violations(&hits, &current, &lower).len(), 2);
    }
    #[test]
    fn update_never_raises_or_adds_and_drops_zero() {
        let existing = counts(&[hit()]);
        let mut higher = counts(&[hit(), hit()]);
        higher
            .entry("comments".into())
            .or_default()
            .insert("new.rs".into(), 3);
        assert_eq!(ratchet(Some(&existing), &higher), existing);
        assert!(
            ratchet(Some(&existing), &counts(&[]))
                .values()
                .all(BTreeMap::is_empty)
        );
        assert_eq!(ratchet(None, &higher), higher);
    }
    #[test]
    fn missing_baseline_is_created() -> io::Result<()> {
        let directory = std::env::temp_dir().join(format!("airship-lint-{}", std::process::id()));
        fs::create_dir_all(&directory)?;
        let path = directory.join("baseline.json");
        let current = counts(&[hit()]);
        let result = (|| -> io::Result<()> {
            assert!(baseline(&path, &current, false).is_err());
            assert_eq!(baseline(&path, &current, true)?, current);
            assert_eq!(baseline(&path, &current, false)?, current);
            let text = fs::read_to_string(&path)?;
            assert!(text.ends_with('\n'));
            assert_eq!(baseline(&path, &counts(&[]), true)?, counts(&[]));
            Ok(())
        })();
        fs::remove_dir_all(directory)?;
        result
    }
    #[test]
    fn file_selection_is_scoped() {
        for path in [
            "crates/a/src/lib.rs",
            "xtask/src/lint.rs",
            "app/Sources/A.swift",
            "ios/Tests/A.swift",
        ] {
            assert!(candidate(path));
        }
        for path in [
            "xtask/data/a.rs",
            "xtask/fixtures/a.rs",
            "app/.build/a.swift",
            "other/a.swift",
            "crates/a.txt",
        ] {
            assert!(!candidate(path));
        }
    }
    #[test]
    fn public_comment_fixer_is_available() {
        assert_eq!(
            strip_comments("// x\nfn f() {}\n", Lang::Rust, "a.rs"),
            Some("fn f() {}\n".into())
        );
    }
}
