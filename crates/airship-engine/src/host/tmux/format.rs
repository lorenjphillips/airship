use super::{Error, Result, pane_id};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pane {
    pub id: String,
    pub pid: u32,
    pub command: String,
    pub dead: bool,
    pub exit_status: Option<i32>,
    pub session: String,
    pub window: String,
    pub unit: String,
    pub launch: String,
    pub activity_at: Option<u64>,
    pub width: u32,
    pub height: u32,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Session {
    pub id: String,
    pub name: String,
}
fn fields(names: &[&str]) -> String {
    names
        .iter()
        .map(|name| format!("#{{q:{name}}}"))
        .collect::<Vec<_>>()
        .join("|")
}
pub(super) fn pane_format() -> String {
    fields(&[
        "pane_id",
        "pane_pid",
        "pane_current_command",
        "pane_dead",
        "pane_dead_status",
        "session_name",
        "window_name",
        "@airship_unit",
        "@airship_launch",
        "window_activity",
        "pane_width",
        "pane_height",
    ])
}
pub(super) fn session_format() -> String {
    fields(&["session_id", "session_name"])
}
fn rows(text: &str, columns: usize) -> Result<Vec<Vec<String>>> {
    let mut result = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut escaped = false;
    for ch in text.chars() {
        if escaped {
            field.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '|' | '\n' => {
                row.push(std::mem::take(&mut field));
                if ch == '\n' {
                    if row.len() != columns {
                        return Err(Error::Invalid("invalid tmux format column count"));
                    }
                    result.push(std::mem::take(&mut row));
                }
            }
            ch => field.push(ch),
        }
    }
    if escaped || !field.is_empty() || !row.is_empty() {
        return Err(Error::Invalid("incomplete tmux format record"));
    }
    Ok(result)
}
pub(super) fn panes(text: &str) -> Result<Vec<Pane>> {
    rows(text, 12)?
        .into_iter()
        .map(|row| {
            pane_id(&row[0])?;
            let pid = row[1]
                .parse()
                .map_err(|_| Error::Invalid("invalid pane pid"))?;
            if pid == 0 {
                return Err(Error::Invalid("invalid pane pid"));
            }
            let dead = match row[3].as_str() {
                "0" => false,
                "1" => true,
                _ => return Err(Error::Invalid("invalid dead flag")),
            };
            let exit_status = if row[4].is_empty() {
                None
            } else {
                Some(
                    row[4]
                        .parse()
                        .map_err(|_| Error::Invalid("invalid exit status"))?,
                )
            };
            Ok(Pane {
                id: row[0].clone(),
                pid,
                command: row[2].clone(),
                dead,
                exit_status,
                session: row[5].clone(),
                window: row[6].clone(),
                unit: row[7].clone(),
                launch: row[8].clone(),
                width: row[10]
                    .parse()
                    .map_err(|_| Error::Invalid("invalid pane width"))?,
                height: row[11]
                    .parse()
                    .map_err(|_| Error::Invalid("invalid pane height"))?,
                activity_at: if row[9].is_empty() {
                    None
                } else {
                    Some(
                        row[9]
                            .parse()
                            .map_err(|_| Error::Invalid("invalid activity timestamp"))?,
                    )
                },
            })
        })
        .collect()
}
pub(super) fn sessions(text: &str) -> Result<Vec<Session>> {
    rows(text, 2)?
        .into_iter()
        .map(|row| {
            if !row[0]
                .strip_prefix('$')
                .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
            {
                return Err(Error::Invalid("invalid session id"));
            }
            Ok(Session {
                id: row[0].clone(),
                name: row[1].clone(),
            })
        })
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_preserve_spaces_tabs_unicode_and_escapes() -> Result<()> {
        let rows = panes(
            "%12|42|fake\\ runtime|0||unit\\ name|窓\tname\\|name\\\\end|unit|launch|1000|80|24\n",
        )?;
        assert_eq!(rows[0].activity_at, Some(1000));
        assert_eq!(rows[0].command, "fake runtime");
        assert_eq!(rows[0].session, "unit name");
        assert_eq!(rows[0].window, "窓\tname|name\\end");
        assert_eq!(sessions("$2|unit\\ name\tλ\n")?[0].name, "unit name\tλ");
        Ok(())
    }
    #[test]
    fn malformed_rows_refuse() {
        for value in [
            "%1|4|sh|2||x|y|||1000|80|24\n",
            "%x|4|sh|0||x|y|||1000|80|24\n",
            "%1|0|sh|0||x|y|||1000|80|24\n",
            "%1|4|sh|0||x|y||",
            "%1|4|sh|0|bad|x|y|||1000|80|24\n",
            "%1|4|sh|0||x|y|||bad|80|24\n",
        ] {
            assert!(panes(value).is_err());
        }
    }
}
