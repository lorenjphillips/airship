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
        "# airship CLI\n\nGenerated from `crates/airship-protocol/src/catalog_data.rs`. Regenerate with `cargo xtask docs --write`; verify with `cargo xtask docs --check`.\n\nEvery command accepts `--json`. Commands never prompt; `attach` is interactive. JSON output follows [protocol.md](protocol.md).\n\n## Global flags\n\n",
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
        ["--check"] if fs::read_to_string(&path)? == rendered => Ok(()),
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
