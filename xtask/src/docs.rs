use airship_protocol::catalog::{self, ArgSpec};
use std::{fmt::Write, fs, io, path::Path};

fn cell(value: &str) -> String {
    value.replace('|', "\\|").replace('\n', " ")
}
fn arguments(out: &mut String, args: &[ArgSpec]) -> io::Result<()> {
    writeln!(out, "| Argument | Required | Meaning |\n|---|---|---|").map_err(io::Error::other)?;
    for arg in args {
        let name = if arg.flags.is_empty() {
            arg.name.to_owned()
        } else {
            arg.flags.join(", ")
        };
        writeln!(
            out,
            "| `{}` | {} | {} |",
            cell(&name),
            arg.required,
            cell(arg.help)
        )
        .map_err(io::Error::other)?;
    }
    writeln!(out).map_err(io::Error::other)
}
fn render() -> io::Result<String> {
    let mut out = String::from(
        "# airship CLI\n\nGenerated from `crates/airship-protocol/src/catalog_data.rs`. Regenerate with `cargo xtask docs --write`; verify with `cargo xtask docs --check`.\n\nEvery command accepts `--json`. Commands never prompt; `attach` is interactive. The owning behavior contract is [spec/cli.md](spec/cli.md); JSON output follows [protocol.md](protocol.md).\n\n## Global flags\n\n",
    );
    arguments(&mut out, catalog::GLOBAL_FLAGS)?;
    for spec in catalog::COMMANDS {
        writeln!(
            out,
            "## {}\n\n{}\n\nAgent safe: {}. Operator only: {}. Internal: {}. Output schema: {}.\n",
            spec.path.join(" "),
            spec.summary,
            spec.agent_safe,
            spec.operator_only,
            spec.internal,
            spec.output_schema.unwrap_or("none")
        )
        .map_err(io::Error::other)?;
        arguments(&mut out, spec.args)?;
    }
    while out.ends_with("\n\n") {
        out.pop();
    }
    Ok(out)
}
pub fn run(args: &[String]) -> io::Result<()> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/cli.md");
    let rendered = render()?;
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["--write"] => fs::write(path, rendered),
        ["--check"] if fs::read_to_string(&path)? == rendered => readmes(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .ok_or_else(|| io::Error::other("workspace missing"))?,
        ),
        ["--check"] => Err(io::Error::other(
            "CLI reference drift; run cargo xtask docs --write",
        )),
        _ => Err(io::Error::other("expected docs --write or docs --check")),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_command_and_argument_is_documented() -> io::Result<()> {
        let rendered = render()?;
        for spec in catalog::COMMANDS {
            assert!(rendered.contains(&format!("## {}\n", spec.path.join(" "))));
            for argument in spec.args {
                assert!(rendered.contains(&cell(argument.help)));
            }
        }
        Ok(())
    }
}

const LANGUAGES: &[(&str, &str)] = &[
    ("en", "English"),
    ("zh-CN", "简体中文"),
    ("zh-TW", "繁體中文"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("es", "Español"),
    ("pt-BR", "Português"),
    ("de", "Deutsch"),
    ("fr", "Français"),
    ("ru", "Русский"),
    ("vi", "Tiếng Việt"),
    ("tr", "Türkçe"),
];
fn captures(pattern: &str, text: &str, group: usize) -> io::Result<Vec<String>> {
    fancy_regex::Regex::new(pattern)
        .map_err(io::Error::other)?
        .captures_iter(text)
        .map(|value| {
            let value = value.map_err(io::Error::other)?;
            Ok(value
                .get(group)
                .map(|value| value.as_str())
                .unwrap_or_default()
                .to_owned())
        })
        .collect()
}
fn fences(text: &str) -> io::Result<Vec<String>> {
    let mut blocks = Vec::new();
    let mut block = String::new();
    let mut open = false;
    for line in text.split_inclusive('\n') {
        if line.starts_with("```") {
            open = !open;
            block.push_str(line);
            if !open {
                blocks.push(std::mem::take(&mut block));
            }
        } else if open {
            block.push_str(line);
        }
    }
    if open {
        Err(io::Error::other("unclosed README fence"))
    } else {
        Ok(blocks)
    }
}
fn anchors(text: &str) -> io::Result<std::collections::BTreeSet<String>> {
    let mut result = std::collections::BTreeSet::new();
    let mut counts = std::collections::BTreeMap::new();
    for heading in captures(r"(?m)^ {0,3}#{1,6}\s+(.+?)\s*#*\s*$", text, 1)? {
        let base = heading
            .to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '_' | '-'))
            .collect::<String>()
            .replace(' ', "-");
        let count = counts.entry(base.clone()).or_insert(0);
        result.insert(if *count == 0 {
            base
        } else {
            format!("{base}-{count}")
        });
        *count += 1;
    }
    for id in captures(r#"(?:id|name)=["']([^"']+)["']"#, text, 1)? {
        result.insert(id);
    }
    Ok(result)
}
fn readmes(root: &Path) -> io::Result<()> {
    let source = fs::read_to_string(root.join("README.md"))?;
    let source_fences = fences(&source)?;
    let levels = captures(r"(?m)^(#{2,6}) ", &source, 1)?;
    let base = "https://github.com/marker-ai/airship/blob/main/";
    let mut expected_files = std::collections::BTreeSet::new();
    for (code, _) in LANGUAGES {
        let relative = if *code == "en" {
            "README.md".to_owned()
        } else {
            format!("docs/i18n/README.{code}.md")
        };
        if *code != "en" {
            expected_files.insert(format!("README.{code}.md"));
        }
        let path = root.join(&relative);
        let text = fs::read_to_string(&path)?;
        let links = LANGUAGES
            .iter()
            .map(|(language, label)| {
                let target = if *language == "en" {
                    "README.md".to_owned()
                } else {
                    format!("docs/i18n/README.{language}.md")
                };
                let link = format!("[{label}]({base}{target})");
                if language == code {
                    format!("**{link}**")
                } else {
                    link
                }
            })
            .collect::<Vec<_>>()
            .join(" · ");
        if !text.lines().any(|line| line == links)
            || fences(&text)? != source_fences
            || captures(r"(?m)^(#{2,6}) ", &text, 1)? != levels
        {
            return Err(io::Error::other(format!(
                "README navigation/examples/structure drift: {relative}"
            )));
        }
        let mut prose = text.clone();
        for block in fences(&text)? {
            prose = prose.replace(&block, "");
        }
        let mut targets = captures(r"\]\(<?([^\s)>]+)>?(?:\s+[^)]*)?\)", &prose, 1)?;
        targets.extend(captures(r#"(?:href|src|srcset)="([^" ]+)""#, &prose, 1)?);
        for target in targets {
            if target.contains("://") || target.starts_with("mailto:") {
                continue;
            }
            let (name, fragment) = target.split_once('#').unwrap_or((&target, ""));
            let destination = if name.is_empty() {
                path.clone()
            } else if name.starts_with('/') {
                root.join(name.trim_start_matches('/'))
            } else {
                path.parent()
                    .ok_or_else(|| io::Error::other("README parent missing"))?
                    .join(name)
            };
            if !destination.exists()
                || (!fragment.is_empty()
                    && destination.extension().is_some_and(|ext| ext == "md")
                    && !anchors(&fs::read_to_string(&destination)?)?.contains(fragment))
            {
                return Err(io::Error::other(format!(
                    "broken README link: {relative}: {target}"
                )));
            }
        }
    }
    let files = fs::read_dir(root.join("docs/i18n"))?
        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect::<io::Result<Vec<_>>>()?
        .into_iter()
        .filter(|name| name.starts_with("README.") && name.ends_with(".md"))
        .collect::<std::collections::BTreeSet<_>>();
    if files != expected_files {
        return Err(io::Error::other("README language roster drift"));
    }
    Ok(())
}

#[cfg(test)]
mod readme_tests {
    use super::*;
    #[test]
    fn fences_preserve_bytes_and_reject_truncation() -> io::Result<()> {
        assert_eq!(
            fences("text\n```sh\necho fixture\n```\n")?,
            vec!["```sh\necho fixture\n```\n"]
        );
        assert!(fences("```sh\nmissing close\n").is_err());
        Ok(())
    }
    #[test]
    fn anchors_keep_duplicates_and_explicit_ids() -> io::Result<()> {
        let values = anchors("## Fixture\n## Fixture\n<a id=\"explicit\"></a>\n")?;
        for value in ["fixture", "fixture-1", "explicit"] {
            assert!(values.contains(value));
        }
        Ok(())
    }
}
