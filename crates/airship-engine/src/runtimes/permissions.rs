use serde_json::{Value, json};

pub fn permission_flags() -> Value {
    let adapter = super::claude::Claude {
        capabilities: Default::default(),
        efforts: Vec::new(),
        effort_source: super::claude::EffortSource::Explicit,
        hook_command: Vec::new(),
        statusline_settings: Value::Null,
    };
    let other = super::codex::Codex::default();
    let mut flags = json!({});
    for mode in ["ask", "auto", "unattended"] {
        flags["antigravity"][mode] = super::antigravity::Antigravity
            .permission_argv(mode)
            .map(|v| json!(v))
            .unwrap_or(Value::Null);
        flags["claude"][mode] = adapter
            .permission_argv(mode, false)
            .map(|v| json!(v))
            .unwrap_or(Value::Null);
        flags["codex"][mode] = other
            .permission_argv(mode, "tui")
            .map(|v| json!(v))
            .unwrap_or(Value::Null);
    }
    flags
}
