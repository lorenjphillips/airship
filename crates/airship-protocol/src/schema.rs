macro_rules! schemas {
    ($($name:literal),+ $(,)?) => {
        &[$(($name, include_str!(concat!("../data/schemas/", $name, ".json")))),+]
    };
}

pub const SCHEMAS: &[(&str, &str)] = schemas![
    "checkpoint",
    "migrate-check",
    "migrate-apply",
    "migrate-status",
    "migrate-abort",
    "repair-operation-totals",
    "service-run",
    "service-status",
    "service-ensure",
    "service-stop",
    "operation-show",
    "operation-ls",
    "envelope",
    "event",
    "error-codes",
    "status",
    "host",
    "unit",
    "other",
    "decision",
    "history",
    "blocked",
    "check",
    "models",
    "models-defaults",
    "tiers",
    "roles",
    "framework-describe",
    "move-report",
    "move-result",
    "move-show",
    "manifest",
    "config",
    "folders",
    "framework",
    "hook-events",
    "providers",
    "commands",
    "queue",
    "interrupt",
    "send",
    "unit-commands",
    "whoami",
    "audit",
    "transcript",
    "search",
    "host-setup",
    "usage",
    "accounts",
    "sign-in",
    "sign-out",
    "mobile",
];

pub fn find(name: &str) -> Option<&'static str> {
    SCHEMAS
        .iter()
        .find(|(key, _)| *key == name)
        .map(|(_, data)| *data)
}
