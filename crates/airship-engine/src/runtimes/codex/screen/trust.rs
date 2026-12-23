use super::*;

const TRUST_DECLINES: [&str; 2] = ["Quit", "Back to Agent Command Center"];

pub fn move_trust_choice(frame: &str, directory: &std::path::Path) -> Option<usize> {
    let blocked = detect(frame, 0)?;
    if blocked.kind != "trust"
        || !TRUST_DECLINES
            .iter()
            .any(|decline| blocked.options == ["Trust and continue", decline])
        || dialog_key(frame, 1) != Some("Enter")
    {
        return None;
    }
    let visible = visible(frame, false);
    if visible.len() > 32 * 1024 || visible.contains(['…', '\u{fffd}']) {
        return None;
    }
    let lines: Vec<_> = visible
        .lines()
        .map(|line| line.trim_end_matches('\r'))
        .collect();
    let title = lines
        .iter()
        .position(|line| line.trim_start().starts_with("Trust this folder?"))?;
    let path_rows: Vec<_> = lines[..title]
        .iter()
        .copied()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let headed = path_rows.first() == Some(&"  Folder access");
    let path_rows = if headed { &path_rows[1..] } else { &path_rows };
    if path_rows.is_empty() || path_rows.len() > 64 || !path_rows[0].trim_start().starts_with('/') {
        return None;
    }
    let indent = &path_rows[0][..path_rows[0].len() - path_rows[0].trim_start().len()];
    let path = path_rows
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let row = row.strip_prefix(indent).unwrap_or(row);
            if headed && index + 1 == path_rows.len() {
                row.trim_end_matches(' ')
            } else {
                row
            }
        })
        .collect::<String>();
    if path.len() > 4096 || path.contains("...") || path.chars().any(char::is_control) {
        return None;
    }
    let menu = lines[title..]
        .iter()
        .position(|line| option(line.trim()).is_some())?
        + title;
    let description = lines[title..menu]
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if !description.contains("Your trust decision will be saved.") {
        return None;
    }
    let path = std::path::Path::new(&path).canonicalize().ok()?;
    (path == directory && directory.canonicalize().ok().as_deref() == Some(directory)).then_some(1)
}

#[cfg(test)]
#[test]
fn move_trust_requires_complete_exact_path_and_one_selected_accept()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!(
        "airship-trust-dialog-{}",
        crate::operations::random_hex(8)?
    ));
    std::fs::create_dir_all(root.join("workspace with spaces"))?;
    let path = root.join("workspace with spaces").canonicalize()?;
    let raw = path.to_str().ok_or("path encoding")?;
    let frame = |path: &str| {
        format!(
            "{path}\n\nTrust this folder?\nYour trust decision will be saved.\n› 1. Trust and continue\n  2. Quit\nEnter to select"
        )
    };
    assert_eq!(move_trust_choice(&frame(raw), &path), Some(1));
    let current = |path: &str, decline: &str| {
        format!(
            "\x1b[1m  Folder access\x1b[0m\n  \x1b[2m{path}   \x1b[0m\n\n  Trust this folder? Codex can read, edit, and run files here, subject to your permission\n  settings. Folder settings can run code automatically, even without a model request. Continue\n  only if you trust these files. Your trust decision will be saved.\n\n\x1b[1;7m› 1. Trust and continue\n\x1b[0m  2. {decline}\n\n  \x1b[1menter\x1b[0;2m continue · \x1b[0;1mesc\x1b[0;2m back · \x1b[0;1m⌃c\x1b[0;2m quit\x1b[0m\n"
        )
    };
    let back = "Back to Agent Command Center";
    assert_eq!(move_trust_choice(&current(raw, back), &path), Some(1));
    let wrapped = raw
        .as_bytes()
        .chunks(17)
        .map(std::str::from_utf8)
        .collect::<Result<Vec<_>, _>>()?
        .join("\n");
    assert_eq!(move_trust_choice(&frame(&wrapped), &path), Some(1));
    for rejected in [
        frame(root.canonicalize()?.to_str().ok_or("root encoding")?),
        frame(&format!("{raw}/missing")),
        frame(&format!("{}…", &raw[..raw.len() - 3])),
        frame(&format!("{}...", &raw[..raw.len() - 3])),
        frame(raw.trim_start_matches('/')),
        frame(&format!("{raw}\n/unrelated")),
        frame(raw).replace("Your trust decision will be saved.", ""),
        frame(raw).replace("› 1.", "  1.").replace("  2.", "› 2."),
        frame(raw).replace("Quit", "Yes, proceed"),
        current(raw, "Back"),
        current(&format!("{raw}/missing"), back),
        current(raw, back)
            .replace("› 1.", "  1.")
            .replace("  2.", "› 2."),
        frame(raw).replace("Trust this folder?", "Sign in with device code"),
        format!("older viewport\n{}", frame(raw)),
    ] {
        assert_eq!(move_trust_choice(&rejected, &path), None, "{rejected}");
    }
    std::fs::remove_dir_all(root)?;
    Ok(())
}
