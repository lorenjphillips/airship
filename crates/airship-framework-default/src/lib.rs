pub mod native;

pub struct Resource {
    pub path: &'static str,
    pub bytes: &'static [u8],
    pub executable: bool,
}

pub const RESOURCES: &[Resource] = &[
    Resource {
        path: "default/README.md",
        executable: false,
        bytes: include_bytes!("../data/default/README.md"),
    },
    Resource {
        path: "default/brief/10-role.md",
        executable: false,
        bytes: include_bytes!("../data/default/brief/10-role.md"),
    },
    Resource {
        path: "default/brief/15-lane-rules.md",
        executable: false,
        bytes: include_bytes!("../data/default/brief/15-lane-rules.md"),
    },
    Resource {
        path: "default/brief/20-pipeline.md",
        executable: false,
        bytes: include_bytes!("../data/default/brief/20-pipeline.md"),
    },
    Resource {
        path: "default/brief/30-lanes.md",
        executable: false,
        bytes: include_bytes!("../data/default/brief/30-lanes.md"),
    },
    Resource {
        path: "default/brief/40-tiers.md",
        executable: false,
        bytes: include_bytes!("../data/default/brief/40-tiers.md"),
    },
    Resource {
        path: "default/brief/50-judgment.md",
        executable: false,
        bytes: include_bytes!("../data/default/brief/50-judgment.md"),
    },
    Resource {
        path: "default/brief/60-decisions.md",
        executable: false,
        bytes: include_bytes!("../data/default/brief/60-decisions.md"),
    },
    Resource {
        path: "default/brief/70-context.md",
        executable: false,
        bytes: include_bytes!("../data/default/brief/70-context.md"),
    },
    Resource {
        path: "default/brief/80-loop.md",
        executable: false,
        bytes: include_bytes!("../data/default/brief/80-loop.md"),
    },
    Resource {
        path: "default/brief/90-safety.md",
        executable: false,
        bytes: include_bytes!("../data/default/brief/90-safety.md"),
    },
    Resource {
        path: "default/brief/95-restricted.md",
        executable: false,
        bytes: include_bytes!("../data/default/brief/95-restricted.md"),
    },
    Resource {
        path: "default/brief/96-auto.md",
        executable: false,
        bytes: include_bytes!("../data/default/brief/96-auto.md"),
    },
    Resource {
        path: "default/framework.json",
        executable: false,
        bytes: include_bytes!("../data/default/framework.json"),
    },
    Resource {
        path: "default/prompts/build.md",
        executable: false,
        bytes: include_bytes!("../data/default/prompts/build.md"),
    },
    Resource {
        path: "default/prompts/kickoff.md",
        executable: false,
        bytes: include_bytes!("../data/default/prompts/kickoff.md"),
    },
    Resource {
        path: "default/prompts/moved-note.md",
        executable: false,
        bytes: include_bytes!("../data/default/prompts/moved-note.md"),
    },
    Resource {
        path: "default/prompts/refresh-request.md",
        executable: false,
        bytes: include_bytes!("../data/default/prompts/refresh-request.md"),
    },
    Resource {
        path: "default/prompts/refresh-resume.md",
        executable: false,
        bytes: include_bytes!("../data/default/prompts/refresh-resume.md"),
    },
    Resource {
        path: "default/prompts/resolve.md",
        executable: false,
        bytes: include_bytes!("../data/default/prompts/resolve.md"),
    },
    Resource {
        path: "default/prompts/review.md",
        executable: false,
        bytes: include_bytes!("../data/default/prompts/review.md"),
    },
    Resource {
        path: "default/prompts/tick-gate-due.md",
        executable: false,
        bytes: include_bytes!("../data/default/prompts/tick-gate-due.md"),
    },
    Resource {
        path: "default/prompts/tick-idle.md",
        executable: false,
        bytes: include_bytes!("../data/default/prompts/tick-idle.md"),
    },
    Resource {
        path: "default/prompts/tick-stall.md",
        executable: false,
        bytes: include_bytes!("../data/default/prompts/tick-stall.md"),
    },
    Resource {
        path: "default/skills/handoff/SKILL.md",
        executable: false,
        bytes: include_bytes!("../data/default/skills/handoff/SKILL.md"),
    },
    Resource {
        path: "none/README.md",
        executable: false,
        bytes: include_bytes!("../data/none/README.md"),
    },
    Resource {
        path: "none/framework.json",
        executable: false,
        bytes: include_bytes!("../data/none/framework.json"),
    },
    Resource {
        path: "examples/quickfix/bin/fix.sh",
        executable: true,
        bytes: include_bytes!("../data/examples/quickfix/bin/fix.sh"),
    },
    Resource {
        path: "examples/quickfix/framework.json",
        executable: false,
        bytes: include_bytes!("../data/examples/quickfix/framework.json"),
    },
    Resource {
        path: "examples/quickfix/prompts/fix.md",
        executable: false,
        bytes: include_bytes!("../data/examples/quickfix/prompts/fix.md"),
    },
    Resource {
        path: "examples/quickfix/rules.md",
        executable: false,
        bytes: include_bytes!("../data/examples/quickfix/rules.md"),
    },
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
