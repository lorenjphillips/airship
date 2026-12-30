pub mod native;

pub struct Resource {
    pub path: &'static str,
    pub bytes: &'static [u8],
    pub executable: bool,
}

macro_rules! resource {
    ($path:literal) => {
        resource!($path, false)
    };
    ($path:literal, $executable:literal) => {
        Resource {
            path: $path,
            bytes: include_bytes!(concat!("../data/", $path)),
            executable: $executable,
        }
    };
}

pub const RESOURCES: &[Resource] = &[
    resource!("default/README.md"),
    resource!("default/brief/10-role.md"),
    resource!("default/brief/15-lane-rules.md"),
    resource!("default/brief/20-pipeline.md"),
    resource!("default/brief/30-lanes.md"),
    resource!("default/brief/40-tiers.md"),
    resource!("default/brief/50-judgment.md"),
    resource!("default/brief/60-decisions.md"),
    resource!("default/brief/70-context.md"),
    resource!("default/brief/80-loop.md"),
    resource!("default/brief/90-safety.md"),
    resource!("default/brief/95-restricted.md"),
    resource!("default/brief/96-auto.md"),
    resource!("default/framework.json"),
    resource!("default/prompts/build.md"),
    resource!("default/prompts/kickoff.md"),
    resource!("default/prompts/moved-note.md"),
    resource!("default/prompts/refresh-request.md"),
    resource!("default/prompts/refresh-resume.md"),
    resource!("default/prompts/resolve.md"),
    resource!("default/prompts/review.md"),
    resource!("default/prompts/tick-gate-due.md"),
    resource!("default/prompts/tick-idle.md"),
    resource!("default/prompts/tick-stall.md"),
    resource!("default/skills/handoff/SKILL.md"),
    resource!("none/README.md"),
    resource!("none/framework.json"),
    resource!("examples/quickfix/bin/fix.sh", true),
    resource!("examples/quickfix/framework.json"),
    resource!("examples/quickfix/prompts/fix.md"),
    resource!("examples/quickfix/rules.md"),
];

pub const NATIVE_MODES: &[&str] = &[
    "default.build",
    "default.gate",
    "default.move",
    "default.probe",
    "default.resolve",
    "default.review",
    "default.roles",
    "default.status",
    "default.ticks",
];
