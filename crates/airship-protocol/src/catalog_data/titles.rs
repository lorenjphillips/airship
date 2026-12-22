use super::*;

pub(super) const TITLE: CommandSpec = command! {
    Title, ["title"], "sessions", Write, Remote,
    "Set a conversation display title, or restore automatic naming";
    args: &[
        arg!("target", [], Target, "stable unit target", required: true, dynamic_choices: Some("units")),
        arg!("text", [], String, "display title"),
        arg!("launch_id", ["--launch-id"], String, "expected launch identifier"),
        arg!("conversation_revision", ["--conversation-revision"], Int, "expected conversation revision"),
        arg!("expected_session", ["--expected-session"], String, "expected native session; empty before binding"),
        arg!("clear", ["--clear"], Bool, "restore automatic naming"),
    ],
    dry_run: true,
    output_schema: Some("unit"),
    exits: &[0, 4, 5, 6, 7, 9],
};

pub(super) const RENAME: CommandSpec = command! {
    Rename,["rename"], "sessions", Write, Remote,
    "Rename a unit";
    args: &[
        arg!(
            "target", [], Target, "[host:]name, or a pane ([host:]server:%pane)", required: true,
            dynamic_choices: Some("units"),
        ),
        arg!("new", [], String, "new unit name", required: true),
    ],
    dry_run: true,
    output_schema: Some("unit"),
    exits: &[0, 4, 5, 6, 7, 9],
};

pub(super) const STOP_OR_CLOSE: &[ArgSpec] = &[
    arg!(
        "target", [], Target, "[host:]name, or a pane ([host:]server:%pane)", required: true,
        dynamic_choices: Some("units"),
    ),
    arg!("launch_id", ["--launch-id"], String, "require this launch", metavar: Some("ID")),
    arg!("conversation_revision", ["--conversation-revision"], Int, "require this conversation revision", metavar: Some("N")),
    arg!("expected_session", ["--expected-session"], String, "require this native session", metavar: Some("ID")),
    arg!("expected_phase", ["--expected-phase"], Enum, "require this session phase", choices: Some(&["live", "stopped"])),
    WITH_LANES,
];
pub(super) const WITH_LANES: ArgSpec = arg!(
    "with_lanes",
    ["--with-lanes"],
    Bool,
    "also stop the unit's running lanes"
);
pub(super) const ALL: ArgSpec = arg!("all", ["--all"], Bool, "include stopped units");
