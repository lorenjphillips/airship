use crate::runtimes::roster::Model;
use serde_json::Value;

pub(crate) const PINLESS: &str = "default";

pub(crate) fn parse(output: &[u8]) -> Option<Value> {
    output
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .find(|message| {
            message["type"] == "control_response" && message["response"]["subtype"] == "success"
        })
        .map(|message| message["response"]["response"]["models"].clone())
        .filter(|models| models.as_array().is_some_and(|rows| !rows.is_empty()))
}

pub(crate) fn model(id: &str, source: &str, efforts: Vec<String>) -> Option<Model> {
    if id.is_empty() || id.len() > 1024 || id.starts_with('<') || id.chars().any(char::is_control) {
        return None;
    }
    let window = super::usage::context_window(Some(id), None);
    Some(Model {
        provider: None,
        provider_name: None,
        id: id.into(),
        label: id.into(),
        window: Some(window),
        max_window: Some(window),
        window_source: Some(
            if id.ends_with("[1m]") {
                "id"
            } else {
                "assumed"
            }
            .into(),
        ),
        compact_pct: None,
        efforts,
        default_effort: None,
        hidden: false,
        priority: i64::MAX,
        sources: vec![source.into()],
    })
}

pub(crate) fn offered(native: Option<&Value>) -> Vec<Model> {
    let entries = || {
        native
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .take(256)
    };
    let mut models: Vec<Model> = Vec::new();
    for field in ["value", "resolvedModel"] {
        for entry in entries() {
            let Some(id) = entry[field].as_str().filter(|id| *id != PINLESS) else {
                continue;
            };
            if models.iter().any(|model| model.id == id) {
                continue;
            }
            let efforts = entry["supportedEffortLevels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect();
            let Some(mut model) = model(id, "roster", efforts) else {
                continue;
            };
            if field == "value"
                && let Some(label) = entry["displayName"].as_str().filter(|label| {
                    !label.trim().is_empty()
                        && label.len() <= 128
                        && !label.chars().any(char::is_control)
                })
            {
                model.label = label.into();
            }
            model.priority = i64::try_from(models.len()).unwrap_or(i64::MAX);
            models.push(model);
        }
    }
    models
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn handshake_lists_aliases_before_the_models_they_resolve_to() {
        let models = json!([
            {"value":"default","resolvedModel":"synthetic-large-9","displayName":"Default"},
            {"value":"large","resolvedModel":"synthetic-large-9","displayName":"Large",
             "supportedEffortLevels":["low","high"]},
            {"value":"small","resolvedModel":"synthetic-small-9","displayName":"Small"}
        ]);
        let output = format!(
            "{}\nnot json\n{}\n",
            json!({"type":"system"}),
            json!({"type":"control_response","response":{"subtype":"success","response":{"models":models}}})
        );
        let parsed = parse(output.as_bytes());
        let rows = offered(parsed.as_ref());
        let ids: Vec<_> = rows.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(
            ids,
            ["large", "small", "synthetic-large-9", "synthetic-small-9"]
        );
        assert_eq!(rows[0].label, "Large");
        assert_eq!(rows[0].efforts, ["low", "high"]);
        assert!(rows.iter().all(|row| !row.hidden));
        assert!(parse(b"{\"type\":\"system\"}\n").is_none());
        assert!(offered(None).is_empty());
    }
}
