pub const SCHEMAS: &[(&str, &str)] = &[
    (
        "checkpoint",
        include_str!("../data/schemas/checkpoint.json"),
    ),
    (
        "migrate-check",
        include_str!("../data/schemas/migrate-check.json"),
    ),
    (
        "migrate-apply",
        include_str!("../data/schemas/migrate-apply.json"),
    ),
    (
        "migrate-status",
        include_str!("../data/schemas/migrate-status.json"),
    ),
    (
        "migrate-abort",
        include_str!("../data/schemas/migrate-abort.json"),
    ),
    (
        "service-run",
        include_str!("../data/schemas/service-run.json"),
    ),
    (
        "service-status",
        include_str!("../data/schemas/service-status.json"),
    ),
    (
        "service-ensure",
        include_str!("../data/schemas/service-ensure.json"),
    ),
    (
        "service-stop",
        include_str!("../data/schemas/service-stop.json"),
    ),
    (
        "operation-show",
        include_str!("../data/schemas/operation-show.json"),
    ),
    (
        "operation-ls",
        include_str!("../data/schemas/operation-ls.json"),
    ),
    ("envelope", include_str!("../data/schemas/envelope.json")),
    ("event", include_str!("../data/schemas/event.json")),
    (
        "error-codes",
        include_str!("../data/schemas/error-codes.json"),
    ),
    ("status", include_str!("../data/schemas/status.json")),
    ("host", include_str!("../data/schemas/host.json")),
    ("unit", include_str!("../data/schemas/unit.json")),
    ("other", include_str!("../data/schemas/other.json")),
    ("decision", include_str!("../data/schemas/decision.json")),
    ("history", include_str!("../data/schemas/history.json")),
    ("blocked", include_str!("../data/schemas/blocked.json")),
    ("check", include_str!("../data/schemas/check.json")),
    ("models", include_str!("../data/schemas/models.json")),
    (
        "models-defaults",
        include_str!("../data/schemas/models-defaults.json"),
    ),
    ("tiers", include_str!("../data/schemas/tiers.json")),
    ("roles", include_str!("../data/schemas/roles.json")),
    (
        "framework-describe",
        include_str!("../data/schemas/framework-describe.json"),
    ),
    (
        "move-report",
        include_str!("../data/schemas/move-report.json"),
    ),
    (
        "move-result",
        include_str!("../data/schemas/move-result.json"),
    ),
    ("move-show", include_str!("../data/schemas/move-show.json")),
    ("manifest", include_str!("../data/schemas/manifest.json")),
    ("config", include_str!("../data/schemas/config.json")),
    ("folders", include_str!("../data/schemas/folders.json")),
    ("framework", include_str!("../data/schemas/framework.json")),
    (
        "hook-events",
        include_str!("../data/schemas/hook-events.json"),
    ),
    ("providers", include_str!("../data/schemas/providers.json")),
    ("commands", include_str!("../data/schemas/commands.json")),
    ("queue", include_str!("../data/schemas/queue.json")),
    ("interrupt", include_str!("../data/schemas/interrupt.json")),
    ("send", include_str!("../data/schemas/send.json")),
    (
        "unit-commands",
        include_str!("../data/schemas/unit-commands.json"),
    ),
    ("whoami", include_str!("../data/schemas/whoami.json")),
    ("audit", include_str!("../data/schemas/audit.json")),
    (
        "transcript",
        include_str!("../data/schemas/transcript.json"),
    ),
    ("search", include_str!("../data/schemas/search.json")),
    (
        "host-setup",
        include_str!("../data/schemas/host-setup.json"),
    ),
    ("usage", include_str!("../data/schemas/usage.json")),
    ("sign-in", include_str!("../data/schemas/sign-in.json")),
    ("mobile", include_str!("../data/schemas/mobile.json")),
];
pub fn find(name: &str) -> Option<&'static str> {
    SCHEMAS
        .iter()
        .find(|(key, _)| *key == name)
        .map(|(_, data)| *data)
}
