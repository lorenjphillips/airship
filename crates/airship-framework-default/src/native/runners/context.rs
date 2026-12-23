use super::*;

const INLINE_CHARS: usize = 20_000;
const START_CHARS: usize = 4_000;
const UNREAD: [&str; 7] = [
    "__typename",
    "id",
    "includesCreatedEdit",
    "is_bot",
    "isMinimized",
    "reactionGroups",
    "viewerDidAuthor",
];

fn compact(value: &Value) -> Value {
    let filled = |value: &Value| match value {
        Value::Null => false,
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
        _ => true,
    };
    match value {
        Value::Array(items) => items.iter().map(compact).filter(filled).collect(),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .filter(|(key, _)| !UNREAD.contains(&key.as_str()))
                .map(|(key, value)| {
                    let value = if key == "labels" {
                        rows(value)
                            .iter()
                            .map(|label| label.get("name").unwrap_or(label).clone())
                            .collect()
                    } else {
                        compact(value)
                    };
                    (key.clone(), value)
                })
                .filter(|(_, value)| filled(value))
                .collect(),
        ),
        _ => value.clone(),
    }
}

pub(super) fn message(dir: &Path, prompt: &str, metadata: &Value) -> Result<String> {
    let mut body = fs::read_to_string(prompt).map_err(|e| e.to_string())?;
    let metadata = compact(metadata);
    let context = metadata.to_string();
    if context.chars().count() <= INLINE_CHARS {
        body.push_str(&format!("\n\nTask context:\n{context}\n"));
    } else {
        let path = dir.join("task-context.json");
        save(&path, &metadata)?;
        let start: String = context.chars().take(START_CHARS).collect();
        body.push_str(&format!(
            "\n\nThe task context is too long to include here. All of it is in {}. Read that whole file before you start. It begins:\n{start}\n",
            path.display()
        ));
    }
    let path = dir.join("task.md");
    write(&path, body.as_bytes(), 0o600)?;
    Ok(path.display().to_string())
}
