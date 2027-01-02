use super::{ArgSpec, ArgType, CommandSpec, DefaultValue, Effect, HostFlag, Scope, Streaming};
use crate::CommandId;
macro_rules! arg {
    ($name:literal, [$($flag:literal),*], $kind:ident, $help:literal $(, $field:ident: $value:expr)* $(,)?) => {
        ArgSpec {
            $($field: $value,)*
            ..ArgSpec {
                name: $name,
                flags: &[$($flag),*],
                kind: ArgType::$kind,
                help: $help,
                required: false,
                repeatable: false,
                choices: None,
                dynamic_choices: None,
                default: DefaultValue::None,
                metavar: None,
                nargs: None,
                group: None,
                operator_only: false,
                operator_only_values: &[],
                agent_safe: true,
            }
        }
    };
}

macro_rules! command {
    ($id:ident, [$($path:literal),+], $group:literal, $effect:ident, $scope:ident, $summary:literal; $($field:ident: $value:expr),* $(,)?) => {
        CommandSpec {
            $($field: $value,)*
            ..CommandSpec {
                id: CommandId::$id,
                path: &[$($path),+],
                summary: $summary,
                group: $group,
                effects: Effect::$effect,
                scope: Scope::$scope,
                args: &[],
                agent_safe: true,
                streaming: Streaming::Never,
                envelope: true,
                output_schema: None,
                exits: &[0],
                internal: false,
                operator_only: false,
                operator_flag: false,
                host_flag: HostFlag::Route,
                dry_run: false,
                defaults: &[],
                alias_of: None,
                passthrough: false,
                reads_stdin: false,
                required_groups: &[],
            }
        }
    };
}
macro_rules! offline_write {
    ($id:ident, [$group:literal, $action:literal], $summary:literal, $schema:literal,) => {
        command! {
            $id, [$group, $action], "setup", Write, Local,
            $summary;
            args: &[
                arg!("operator", ["--operator"], Bool, "Confirm an operator action from a verified external caller"),
            ],
            host_flag: HostFlag::None,
            agent_safe: false,
            output_schema: Some($schema),
            exits: &[0, 1, 2, 5, 6],
            operator_only: true,
            operator_flag: true,
        }
    };
}

#[path = "catalog_data/runtimes.rs"]
mod runtimes;
#[path = "catalog_data/tiers.rs"]
mod tiers;
#[path = "catalog_data/titles.rs"]
mod titles;

pub static GLOBAL_FLAGS: &[ArgSpec] = &[
    arg!("json", ["--json"], Bool, "JSON envelope on stdout"),
    arg!(
        "host", ["--host"], Host, "where to run: a host id, auto (placement) or all (fan-out)",
        dynamic_choices: Some("hosts+auto+all"), metavar: Some("ID|auto|all"),
    ),
    arg!(
        "dry_run",
        ["--dry-run"],
        Bool,
        "validate and plan; change nothing (write commands)"
    ),
    arg!(
        "quiet",
        ["-q", "--quiet"],
        Bool,
        "text mode: only the essential line"
    ),
    arg!(
        "verbose",
        ["-v", "--verbose"],
        Bool,
        "text mode: include passing checks, sources and timings"
    ),
    arg!(
        "version",
        ["-V", "--version"],
        Bool,
        "print the version and exit (alias of `airship version`)"
    ),
];
pub static GROUPS: &[(&str, &str)] = &[
    ("checkpoint", "Work recovery"),
    ("discover", "Discover"),
    ("setup", "Setup"),
    ("models", "Models and frameworks"),
    ("read", "Read"),
    ("sessions", "Sessions"),
    ("lanes", "Lanes"),
    ("decide", "Decide"),
    ("move", "Move"),
    ("runner", "Runner (inside lane panes)"),
    ("internal", "Internal"),
];
pub static COMMANDS: &[CommandSpec] = &[
    command! {
        CheckpointLs, ["checkpoint", "ls"], "checkpoint", Read, Local,
        "List retained work-only recovery checkpoints";
        args: &[
            arg!("operator", ["--operator"], Bool, "explicit operator authority", agent_safe: false),
        ],
        agent_safe: false,
        output_schema: Some("checkpoint"),
        exits: &[0, 2, 4, 5, 6, 7],
        operator_only: true,
        operator_flag: true,
    },
    command! {
        CheckpointCapture, ["checkpoint", "capture"], "checkpoint", Write, Local,
        "Capture a bounded work-only Git checkpoint";
        args: &[
            arg!("operator", ["--operator"], Bool, "explicit operator authority", agent_safe: false),
            arg!("target", [], String, "Local unit whose Git workspace is captured", required: true, agent_safe: false),
        ],
        host_flag: HostFlag::None,
        agent_safe: false,
        output_schema: Some("checkpoint"),
        exits: &[0, 2, 4, 5, 6, 7],
        operator_only: true,
        operator_flag: true,
    },
    command! {
        CheckpointSync, ["checkpoint", "sync"], "checkpoint", Write, Local,
        "Pull retained checkpoints over the authenticated service bridge";
        args: &[
            arg!("operator", ["--operator"], Bool, "explicit operator authority", agent_safe: false),
            arg!(
                "source", [], Host, "Enrolled source host to pull retained checkpoints from", required: true,
                agent_safe: false,
            ),
        ],
        host_flag: HostFlag::None,
        agent_safe: false,
        output_schema: Some("checkpoint"),
        exits: &[0, 2, 4, 5, 6, 7],
        operator_only: true,
        operator_flag: true,
    },
    command! {
        CheckpointRestore, ["checkpoint", "restore"], "checkpoint", Write, Local,
        "Restore work into a fresh directory without launching a session";
        args: &[
            arg!("operator", ["--operator"], Bool, "explicit operator authority", agent_safe: false),
            arg!("id", [], String, "Retained checkpoint identity", required: true, agent_safe: false),
            arg!(
                "destination", [], Path, "Absolute fresh workspace destination; never overwritten",
                required: true, agent_safe: false,
            ),
        ],
        host_flag: HostFlag::None,
        agent_safe: false,
        output_schema: Some("checkpoint"),
        exits: &[0, 2, 4, 5, 6, 7],
        operator_only: true,
        operator_flag: true,
    },
    command! {
        InternalCheckpointExport, ["_checkpoint", "export"], "checkpoint", Read, Local,
        "Export checkpoint inventory or a bounded artifact chunk";
        args: &[
            arg!("id", [], String, "Checkpoint identity", required: true, agent_safe: false),
            arg!("file", ["--file"], Int, "Artifact index for bounded chunk export", agent_safe: false),
            arg!("offset", ["--offset"], Int, "Artifact byte offset", agent_safe: false),
        ],
        agent_safe: false,
        exits: &[0, 2, 4, 5, 6, 7],
        internal: true,
        operator_only: true,
    },
    command! {
        MigrateCheck, ["migrate", "check"], "setup", Read, Local,
        "Inspect offline migration prerequisites and blockers";
        host_flag: HostFlag::None,
        output_schema: Some("migrate-check"),
        exits: &[0, 1, 2, 6],
    },
    offline_write!(
        MigrateApply,
        ["migrate", "apply"],
        "Import an offline legacy home and accept the native generation",
        "migrate-apply",
    ),
    command! {
        MigrateStatus, ["migrate", "status"], "setup", Read, Local,
        "Read the offline migration phase and rollback boundary";
        host_flag: HostFlag::None,
        output_schema: Some("migrate-status"),
        exits: &[0, 1, 2],
    },
    offline_write!(
        MigrateAbort,
        ["migrate", "abort"],
        "Restore verified legacy selection before native acceptance",
        "migrate-abort",
    ),
    offline_write!(
        RepairOperationTotals,
        ["repair", "operation-totals"],
        "Rebuild operation totals by generation while the host service is stopped",
        "repair-operation-totals",
    ),
    command! {
        ServiceRun, ["service", "run"], "setup", Write, Local,
        "Run the foreground host service in verified external operator context";
        host_flag: HostFlag::None,
        dry_run: true,
        agent_safe: false,
        output_schema: Some("service-run"),
        exits: &[0, 1, 2, 5, 6],
        operator_only: true,
    },
    command! {
        ServiceStatus, ["service", "status"], "setup", Read, Local,
        "Read offline host service liveness";
        host_flag: HostFlag::None,
        output_schema: Some("service-status"),
        exits: &[0, 1, 2],
    },
    command! {
        ServiceEnsure, ["service", "ensure"], "setup", Write, Local,
        "Connect to or start the recorded owned host service";
        args: &[
            arg!("operator", ["--operator"], Bool, "Confirm service recovery from a verified external caller"),
        ],
        host_flag: HostFlag::None,
        dry_run: true,
        agent_safe: false,
        output_schema: Some("service-ensure"),
        exits: &[0, 1, 2, 5, 6, 7],
        operator_only: true,
        operator_flag: true,
    },
    command! {
        ServiceStop, ["service", "stop"], "setup", Write, Local,
        "Stop the host service while preserving units";
        args: &[
            arg!("operator", ["--operator"], Bool, "Confirm an operator action from a verified external caller"),
        ],
        host_flag: HostFlag::None,
        dry_run: true,
        agent_safe: false,
        output_schema: Some("service-stop"),
        exits: &[0, 1, 2, 5, 6, 7],
        operator_only: true,
        operator_flag: true,
    },
    command! {
        OperationShow, ["operation", "show"], "read", Read, Remote,
        "Inspect a stored operation within the verified principal scope";
        args: &[
            arg!("operation_id", [], String, "Operation inspection ID", required: true),
            arg!(
                "operator", ["--operator"], Bool, "Inspect any host operation as a verified external operator",
                operator_only: true, agent_safe: false,
            ),
        ],
        output_schema: Some("operation-show"),
        exits: &[0, 1, 2, 4, 6, 7],
    },
    command! {
        OperationLs, ["operation", "ls"], "read", Read, Remote,
        "List stored operations within the verified principal scope";
        args: &[
            arg!(
                "state", ["--state"], Enum, "Operation state filter",
                choices: Some(&["unknown", "running", "all"]), default: DefaultValue::String("unknown"),
            ),
            arg!("unit", ["--unit"], String, "Narrow the authorized set to a unit name", metavar: Some("NAME")),
            arg!(
                "operator", ["--operator"], Bool, "Inspect any host operation as a verified external operator",
                operator_only: true, agent_safe: false,
            ),
        ],
        output_schema: Some("operation-ls"),
        exits: &[0, 1, 2, 6, 7],
    },
    command! {
        Guide, ["guide"], "discover", Read, Local,
        "Agent-facing guide to airship, rendered for the caller";
        args: &[
            arg!(
                "for_", ["--for"], Enum, "audience (auto picks from whoami)",
                choices: Some(&["auto", "external", "orchestrator", "lane"]),
                default: DefaultValue::String("auto"),
            ),
            arg!(
                "format", ["--format"], Enum, "output format", choices: Some(&["md", "skill", "agents-md"]),
                default: DefaultValue::String("md"),
            ),
        ],
        output_schema: Some("commands"),
    },
    command! {
        Commands, ["commands"], "discover", Read, Local,
        "The command catalog (machine-readable with --json)";
        args: &[
            arg!("all", ["--all"], Bool, "include runner and internal commands"),
        ],
        output_schema: Some("commands"),
    },
    command! {
        UnitCommands, ["unit-commands"], "discover", Read, Remote,
        "Commands and skills available to a unit on its host";
        args: &[
            arg!("target", [], Target, "unit target", required: true, dynamic_choices: Some("units")),
            arg!("refresh", ["--refresh"], Bool, "reload runtime command metadata instead of the 30-second cache"),
        ],
        output_schema: Some("unit-commands"),
        exits: &[0, 3, 4, 7, 9],
    },
    command! {
        Help, ["help"], "discover", Read, Local,
        "Help for one command";
        args: &[
            arg!("command", [], String, "command path, e.g. `move check`", nargs: Some("*")),
        ],
        output_schema: Some("commands"),
    },
    command! {
        Schema, ["schema"], "discover", Read, Local,
        "JSON Schemas for envelopes and outputs";
        args: &[
            arg!(
                "name", [], String, "schema name (omit to list)",
                choices: Some(&[
                    "checkpoint",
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
                    "service-run",
                    "service-status",
                    "service-ensure",
                    "service-stop",
                    "operation-show",
                    "operation-ls",
                    "migrate-check",
                    "migrate-apply",
                    "migrate-status",
                    "migrate-abort",
                    "repair-operation-totals",
                ]),
                nargs: Some("?"),
            ),
            arg!("raw", ["--raw"], Bool, "print the bare schema document with no envelope"),
        ],
        output_schema: Some("commands"),
    },
    command! {
        Whoami, ["whoami"], "discover", Read, Local,
        "Who is calling, and what that caller may do";
        output_schema: Some("whoami"),
    },
    command! {
        Version, ["version"], "discover", Read, Remote,
        "Version, schema and API levels of this host";
        output_schema: Some("host"),
        exits: &[0, 7],
    },
    command! {
        Doctor, ["doctor"], "discover", Read, Fanout,
        "Check this host (and the mesh) for problems";
        args: &[
            arg!("mesh", ["--mesh"], Bool, "check every host reaches every other"),
            arg!("canary", ["--canary"], Bool, "start a throwaway stub unit end to end"),
            arg!("live", ["--live"], Bool, "with --canary: use the real runtimes"),
            arg!("repair", ["--repair"], Bool, "rebuild missing state from tmux tags", agent_safe: false),
            arg!("strict", ["--strict"], Bool, "treat warnings as failures"),
        ],
        output_schema: Some("check"),
        exits: &[0, 6, 7, 8],
    },
    command! {
        Init, ["init"], "setup", Write, Local,
        "Set up airship on this host (home, frameworks, scheduler, tmux service)";
        args: &[
            arg!(
                "framework", ["--framework"], String, "default | none | PATH",
                default: DefaultValue::String("default"), metavar: Some("default|none|PATH"),
            ),
            arg!(
                "permissions", ["--permissions"], Enum, "permission mode for this host",
                choices: Some(&["ask", "auto", "unattended"]), default: DefaultValue::String("ask"),
                operator_only_values: &["!ask"],
            ),
            arg!("unattended", ["--unattended"], Bool, "Full Access (= --permissions unattended)", operator_only: true),
            arg!("confirm", ["--confirm"], String, "typed confirmation phrase for a looser mode", metavar: Some("PHRASE")),
            arg!(
                "no_scheduler", ["--no-scheduler"], Bool,
                "skip the scheduler and tmux service (CI, containers); a later init keeps that choice",
            ),
            arg!(
                "scheduler", ["--scheduler"], Bool,
                "install the scheduler and tmux service even though an earlier init skipped them",
            ),
            arg!(
                "host_mode", ["--host-mode"], Bool,
                "worker maintenance: preserve pushed settings (used by host deploy and installer)",
            ),
        ],
        dry_run: true,
        agent_safe: false,
        exits: &[0, 6, 13, 14],
    },
    command! {
        Uninstall, ["uninstall"], "setup", Write, Fanout,
        "Remove airship from this host (refused from inside a unit)";
        args: &[
            arg!("keep_data", ["--keep-data"], Bool, "keep config, decisions, history, worktrees and audit"),
            arg!("stop_units", ["--stop-units"], Bool, "stop and archive live units first"),
        ],
        dry_run: true,
        agent_safe: false,
        exits: &[0, 6, 7, 8, 13],
        operator_only: true,
    },
    command! {
        Tour, ["tour"], "setup", Write, Local,
        "Throwaway walkthrough and live smoke test";
        args: &[
            arg!(
                "runtime", ["--runtime"], Enum, "runtime for the tour units",
                choices: Some(&["stub", "claude", "codex"]), default: DefaultValue::String("stub"),
            ),
            arg!("keep", ["--keep"], Bool, "keep the tour units afterwards"),
        ],
        streaming: Streaming::Always,
        dry_run: true,
        exits: &[0, 3, 4, 5, 6, 7],
    },
    command! {
        HostSetupPrompt, ["host", "setup-prompt"], "setup", Read, Local,
        "Render a self-contained agent brief for connecting a machine";
        args: &[
            arg!("target", [], String, "optional machine name or address hint", nargs: Some("?")),
            arg!(
                "runtime", ["--runtime"], Enum, "setup assistant", choices: Some(&["claude", "codex", "antigravity"]),
                default: DefaultValue::String("claude"),
            ),
        ],
        host_flag: HostFlag::None,
        output_schema: Some("host-setup"),
    },
    command! {
        HostPropose, ["host", "propose"], "setup", Write, Controller,
        "Check a connection and request operator approval to add it";
        args: &[
            arg!("id", [], String, "new host id", required: true),
            arg!("ssh", ["--ssh"], String, "existing SSH config alias", required: true, metavar: Some("ALIAS")),
            arg!("note", ["--note"], String, "context for the user", metavar: Some("TEXT")),
            arg!("as_", ["--as"], String, "external asker label", metavar: Some("LABEL")),
        ],
        host_flag: HostFlag::None,
        dry_run: true,
        output_schema: Some("decision"),
        exits: &[0, 6, 7],
    },
    command! {
        HostApprove, ["host", "approve"], "setup", Write, Controller,
        "Approve a machine proposal, deploy and return health to its agent";
        args: &[
            arg!("id", [], String, "machine proposal decision id", required: true),
            arg!("operator", ["--operator"], Bool, "confirm an operator action from an external caller"),
        ],
        host_flag: HostFlag::None,
        dry_run: true,
        agent_safe: false,
        exits: &[0, 4, 5, 6, 7, 8],
        operator_only: true,
        operator_flag: true,
    },
    command! {
        HostAdd, ["host", "add"], "setup", Write, Local,
        "Add a host to the inventory and deploy to it";
        args: &[
            arg!("id", [], Host, "host id", required: true, dynamic_choices: Some("hosts")),
            arg!("ssh", ["--ssh"], String, "ssh alias from ~/.ssh/config", required: true, metavar: Some("ALIAS")),
            arg!("label", ["--label"], String, "display name (≤32 chars; empty means none)", metavar: Some("L")),
            arg!(
                "slots", ["--slots"], Int,
                "max live units of all roles, including in-place adoptees; reservations also occupy slots",
                metavar: Some("N"),
            ),
            arg!("min_free_pct", ["--min-free-pct"], Int, "skip placement below this free memory %", metavar: Some("N")),
            arg!("min_disk_gb", ["--min-disk-gb"], Int, "skip placement below this free disk", metavar: Some("N")),
            arg!("tags", ["--tags"], String, "comma-separated host tags", metavar: Some("a,b")),
            arg!("accepts", ["--accepts"], String, "roles this host runs", metavar: Some("orchestrator,lane,agent")),
            arg!(
                "evacuate_target", ["--evacuate-target"], Enum, "whether evacuate may move units here",
                choices: Some(&["on", "off"]),
            ),
            arg!("extra_path", ["--extra-path"], String, "dirs prepended to PATH on this host", metavar: Some("DIR,…")),
            arg!(
                "permissions", ["--permissions"], Enum, "permission mode for the new host",
                choices: Some(&["ask", "auto", "unattended"]), operator_only_values: &["!ask"],
            ),
            arg!("confirm", ["--confirm"], String, "typed confirmation phrase for a looser mode", metavar: Some("PHRASE")),
            arg!("no_deploy", ["--no-deploy"], Bool, "only write the inventory entry"),
        ],
        dry_run: true,
        agent_safe: false,
        exits: &[0, 6, 7, 13],
        operator_only: true,
    },
    command! {
        HostLs, ["host", "ls"], "setup", Read, Local,
        "List hosts (config only, no ssh)";
        output_schema: Some("host"),
    },
    command! {
        HostShow, ["host", "show"], "setup", Read, Local,
        "One host: config, permissions, affected units, audit tail";
        args: &[
            arg!("id", [], Host, "host id", required: true, dynamic_choices: Some("hosts")),
        ],
        output_schema: Some("host"),
        exits: &[0, 4],
    },
    command! {
        HostCheck, ["host", "check"], "setup", Read, Local,
        "Reachability, tmux, runtimes, scheduler, version skew";
        args: &[
            arg!("id", [], Host, "host id", dynamic_choices: Some("hosts"), nargs: Some("?")),
            arg!("all_hosts", ["--all"], Bool, "check every host"),
            arg!("ssh", ["--ssh"], String, "check an alias before adding it (read-only)", metavar: Some("ALIAS")),
        ],
        output_schema: Some("check"),
        exits: &[0, 4, 6, 7],
    },
    command! {
        HostDeploy, ["host", "deploy"], "setup", Write, Local,
        "Install or update airship on a host";
        args: &[
            arg!("id", [], Host, "host id, or `all`", required: true, dynamic_choices: Some("hosts+all")),
        ],
        dry_run: true,
        agent_safe: false,
        exits: &[0, 4, 7, 8, 13],
        operator_only: true,
    },
    command! {
        HostSet, ["host", "set"], "setup", Write, Local,
        "Change host options or its permission mode; a unit or another host files a proposal instead";
        args: &[
            arg!("id", [], Host, "host id", required: true, dynamic_choices: Some("hosts")),
            arg!("label", ["--label"], String, "display name (≤32 chars; empty resets to the id)", metavar: Some("L")),
            arg!(
                "slots", ["--slots"], Int,
                "max live units of all roles, including in-place adoptees; reservations also occupy slots",
                metavar: Some("N"),
            ),
            arg!("min_free_pct", ["--min-free-pct"], Int, "skip placement below this free memory %", metavar: Some("N")),
            arg!("min_disk_gb", ["--min-disk-gb"], Int, "skip placement below this free disk", metavar: Some("N")),
            arg!("tags", ["--tags"], String, "comma-separated host tags", metavar: Some("a,b")),
            arg!("accepts", ["--accepts"], String, "roles this host runs", metavar: Some("orchestrator,lane,agent")),
            arg!(
                "evacuate_target", ["--evacuate-target"], Enum, "whether evacuate may move units here",
                choices: Some(&["on", "off"]),
            ),
            arg!("extra_path", ["--extra-path"], String, "dirs prepended to PATH on this host", metavar: Some("DIR,…")),
            arg!(
                "permissions", ["--permissions"], Enum, "new permission mode",
                choices: Some(&["ask", "auto", "unattended"]), group: Some("perm"), operator_only: true,
            ),
            arg!(
                "unattended", ["--unattended"], Enum,
                "alias: on = Full Access (--permissions unattended), off = Asks first (--permissions ask)",
                choices: Some(&["on", "off"]), group: Some("perm"), operator_only: true,
            ),
            arg!("confirm", ["--confirm"], String, "typed confirmation phrase when loosening", metavar: Some("PHRASE")),
            arg!(
                "apply", ["--apply"], Enum, "when running units pick up a mode change",
                choices: Some(&["next-restart", "idle", "now"]),
            ),
        ],
        dry_run: true,
        agent_safe: false,
        exits: &[0, 4, 6, 8],
    },
    command! {
        HostPermissions, ["host", "permissions"], "setup", Read, Local,
        "Permission mode of every host";
        output_schema: Some("host"),
    },
    command! {
        HostRm, ["host", "rm"], "setup", Write, Local,
        "Remove a host from the inventory";
        args: &[
            arg!("id", [], Host, "host id", required: true, dynamic_choices: Some("hosts")),
            arg!("force", ["--force"], Bool, "forget it even with live units (never stops them)"),
            arg!("uninstall", ["--uninstall"], Bool, "run uninstall on that host first"),
        ],
        dry_run: true,
        agent_safe: false,
        exits: &[0, 4, 6, 7],
    },
    command! {
        ConfigGet, ["config", "get"], "setup", Read, Local,
        "Read config (one key, or all)";
        args: &[
            arg!("key", [], String, "dotted key", nargs: Some("?")),
            arg!("resolved", ["--resolved"], Bool, "apply defaults and the --host overlay"),
            arg!("raw", ["--raw"], Bool, "the file as is (works even when it doesn't validate)"),
        ],
        host_flag: HostFlag::Param,
        output_schema: Some("config"),
        exits: &[0, 4],
    },
    command! {
        ConfigSet, ["config", "set"], "setup", Write, Local,
        "Set a config key and push host.json; a unit or another host files a proposal instead";
        args: &[
            arg!("key", [], String, "dotted key", required: true),
            arg!("value", [], String, "JSON when it parses, else a string", required: true),
        ],
        host_flag: HostFlag::Param,
        dry_run: true,
        agent_safe: false,
        output_schema: Some("config"),
        exits: &[0, 4, 6, 8],
    },
    command! {
        ConfigUnset, ["config", "unset"], "setup", Write, Local,
        "Remove a config key; a unit or another host files a proposal instead";
        args: &[
            arg!("key", [], String, "dotted key", required: true),
        ],
        host_flag: HostFlag::Param,
        dry_run: true,
        agent_safe: false,
        output_schema: Some("config"),
        exits: &[0, 4, 6, 8],
    },
    command! {
        ConfigPush, ["config", "push"], "setup", Write, Local,
        "Push host.json to hosts (applies hand edits)";
        host_flag: HostFlag::Param,
        dry_run: true,
        agent_safe: false,
        output_schema: Some("config"),
        exits: &[0, 4, 6, 8],
    },
    command! {
        ConfigValidate, ["config", "validate"], "setup", Read, Local,
        "Validate config.json";
        output_schema: Some("config"),
    },
    command! {
        Folders, ["folders"], "setup", Read, Remote,
        "List the folders inside one directory on a selected host";
        args: &[
            arg!("path", ["--path"], Path, "folder on the selected host; empty or ~ selects its home"),
            arg!("prefix", ["--prefix"], String, "only folders whose name starts with this text, ignoring case"),
            arg!("limit", ["--limit"], Int, "maximum folders, from 1 to 200", default: DefaultValue::Integer(200)),
        ],
        agent_safe: false,
        output_schema: Some("folders"),
        exits: &[0, 2, 6, 7],
        operator_only: true,
    },
    command! {
        Projects, ["projects"], "setup", Read, Fanout,
        "Project folders known on each host: repositories, session folders and recents";
        args: &[
            arg!("refresh", ["--refresh"], Bool, "rescan the host before answering"),
        ],
        defaults: &[("aggregate_fields", DefaultValue::Strings(&["projects"]))],
        agent_safe: false,
        exits: &[0, 7, 8],
        operator_only: true,
    },
    command! {
        LaunchOptions, ["launch-options"], "setup", Read, Fanout,
        "Everything a new session can choose per host, served from the service cache";
        defaults: &[("aggregate_fields", DefaultValue::Strings(&["hosts"]))],
        agent_safe: false,
        exits: &[0, 7, 8],
    },
    command! {
        RepoLs, ["repo", "ls"], "setup", Read, Local,
        "Repos and whether their .airship executables may run here";
        output_schema: Some("config"),
    },
    command! {
        RepoTrust, ["repo", "trust"], "setup", Write, Local,
        "Allow a repo's .airship executables to run on this host";
        args: &[
            arg!("dir", [], Path, "repo directory", required: true),
            arg!("operator", ["--operator"], Bool, "confirm an operator action from an external caller"),
        ],
        dry_run: true,
        agent_safe: false,
        exits: &[0, 4, 6],
        operator_only: true,
        operator_flag: true,
    },
    command! {
        RepoUntrust, ["repo", "untrust"], "setup", Write, Local,
        "Stop trusting a repo's .airship executables";
        args: &[
            arg!("dir", [], Path, "repo directory", required: true),
        ],
        dry_run: true,
        agent_safe: false,
        exits: &[0, 4],
    },
    command! {
        SkillInstall, ["skill", "install"], "setup", Write, Local,
        "Install the generated airship skill";
        args: &[
            arg!("claude", ["--claude"], Bool, "for Claude Code", group: Some("target")),
            arg!("codex", ["--codex"], Bool, "for Codex", group: Some("target")),
            arg!("print_", ["--print"], Bool, "print it instead", group: Some("target")),
        ],
        dry_run: true,
        agent_safe: false,
        required_groups: &["target"],
    },
    command! {
        ServerStatus, ["server", "status"], "setup", Read, Local,
        "The managed tmux server";
        output_schema: Some("host"),
    },
    command! {
        ServerEnsure, ["server", "ensure"], "setup", Write, Local,
        "Start the managed tmux server if needed";
        dry_run: true,
    },
    command! {
        ServerRehost, ["server", "rehost"], "setup", Write, Local,
        "Change what hosts the managed tmux server";
        args: &[
            arg!(
                "owner", [], String, "who hosts the server", required: true,
                choices: Some(&["app", "launchd", "systemd", "cli"]),
            ),
            arg!(
                "app", ["--app"], Path,
                "with `app`: the Airship.app bundle to use instead of the Applications folders",
                metavar: Some("PATH"),
            ),
        ],
        dry_run: true,
        agent_safe: false,
        output_schema: Some("host"),
        exits: &[0, 6],
    },
    command! {
        MobileServe, ["mobile", "serve"], "setup", Write, Local,
        "Serve the mobile companion through a trusted HTTPS proxy (foreground)";
        args: &[
            arg!("https_origin", ["--https-origin"], String, "trusted HTTPS origin (no path)", required: true, metavar: Some("URL")),
            arg!("port", ["--port"], Int, "loopback HTTP port", default: DefaultValue::Integer(8765), metavar: Some("N")),
            arg!(
                "enable", ["--enable"], Enum, "allow implemented routes in one mobile feature group (repeatable, default none)",
                choices: Some(super::MOBILE_GROUPS), repeatable: true, operator_only: true, agent_safe: false,
            ),
            arg!("operator", ["--operator"], Bool, "confirm an operator action from an external caller"),
        ],
        host_flag: HostFlag::None,
        streaming: Streaming::Always,
        dry_run: true,
        agent_safe: false,
        output_schema: Some("mobile"),
        exits: &[0, 6, 7, 130],
        operator_only: true,
        operator_flag: true,
    },
    command! {
        RuntimesLs, ["runtimes", "ls"], "models", Read, Remote,
        "Installed runtimes, versions, logins and capabilities";
        output_schema: Some("models"),
        exits: &[0, 7],
    },
    runtimes::SIGN_IN_STATUS,
    runtimes::SIGN_IN,
    runtimes::UPDATE,
    command! {
        AccountsLs, ["accounts", "ls"], "models", Read, Fanout,
        "Runtime accounts on one host or all hosts with identity, plan, usage windows and limits";
        args: &[
            arg!("refresh", ["--refresh"], Bool, "probe native sign-in state now"),
        ],
        defaults: &[("aggregate_fields", DefaultValue::Strings(&["hosts"]))],
        output_schema: Some("accounts"),
        exits: &[0, 7, 8],
    },
    command! {
        AccountsAdd, ["accounts", "add"], "models", Write, Fanout,
        "Create a named account home on one host or ensure it exists on all hosts";
        args: &[
            arg!("runtime", [], String, "runtime", required: true, dynamic_choices: Some("runtimes")),
            arg!("name", [], String, "account name (lowercase letters, digits, dashes)", required: true),
        ],
        agent_safe: false,
        defaults: &[("aggregate_fields", DefaultValue::Strings(&["hosts"]))],
        output_schema: Some("accounts"),
        exits: &[0, 4, 6, 7, 8],
    },
    command! {
        AccountsDefault, ["accounts", "default"], "models", Write, Remote,
        "Use an account for new sessions of its runtime on a host";
        args: &[
            arg!("id", [], String, "account id (runtime:name)", required: true),
        ],
        agent_safe: false,
        exits: &[0, 4, 6, 7],
    },
    command! {
        AccountsRm, ["accounts", "rm"], "models", Write, Remote,
        "Remove a named account and its home (refused while a live unit uses it)";
        args: &[
            arg!("id", [], String, "account id (runtime:name)", required: true),
        ],
        agent_safe: false,
        exits: &[0, 4, 5, 6, 7],
    },
    command! {
        AccountsSignOut, ["accounts", "sign-out"], "models", Write, Fanout,
        "Sign an account out with its native runtime and verify the result";
        args: &[
            arg!("id", [], String, "account id (runtime:name)", required: true),
            arg!("force", ["--force"], Bool, "cancel pending sign-in and sign out even while live units use the account"),
        ],
        agent_safe: false,
        operator_only: true,
        output_schema: Some("sign-out"),
        defaults: &[("aggregate_fields", DefaultValue::Strings(&["hosts"]))],
        exits: &[0, 4, 5, 6, 7, 8],
    },
    command! {
        AccountsSignIn, ["accounts", "sign-in"], "models", Write, Remote,
        "Run the native login for an account in a managed pane and return its unit";
        args: &[
            arg!("id", [], String, "account id (runtime:name)", required: true),
        ],
        agent_safe: false,
        exits: &[0, 4, 5, 6, 7],
    },
    command! {
        InternalRuntimeHelper, ["_runtime-helper"], "models", Write, Local,
        "Run a bounded service-owned runtime helper";
        args: &[
            arg!("socket", [], String, "private helper socket", required: true),
            arg!("nonce", [], String, "helper nonce", required: true),
        ],
        agent_safe: false,
        internal: true,
    },
    command! {
        InternalSignIn, ["_sign-in"], "models", Write, Local,
        "Drive one native sign-in attempt without recording native output";
        args: &[
            arg!("runtime", [], String, "runtime", required: true, dynamic_choices: Some("runtimes")),
            arg!("attempt", [], String, "attempt id", required: true),
            arg!("account", ["--account"], String, "account for this attempt", metavar: Some("NAME")),
        ],
        dry_run: true,
        agent_safe: false,
        internal: true,
    },
    command! {
        ModelsLs, ["models", "ls"], "models", Read, Fanout,
        "Model roster per runtime per host";
        args: &[
            arg!("runtime", ["--runtime"], Enum, "only this runtime", choices: Some(&["claude", "codex", "antigravity"])),
            arg!("all", ["--all"], Bool, "include hidden entries"),
            arg!("refresh", ["--refresh"], Bool, "bypass the 10-minute roster cache"),
        ],
        defaults: &[("aggregate_fields", DefaultValue::Strings(&["hosts"]))],
        output_schema: Some("models"),
        exits: &[0, 7, 8],
    },
    command! {
        ModelsDefaults, ["models", "defaults"], "models", Read, Remote,
        "Effective model, effort and ctx limit per runtime × role";
        output_schema: Some("models-defaults"),
        exits: &[0, 7],
    },
    command! {
        ModelsUse, ["models", "use"], "models", Write, Local,
        "Set the default model for a runtime (role, tier or host); a unit or another host files a proposal instead";
        args: &[
            arg!("runtime", [], String, "runtime", required: true, choices: Some(&["claude", "codex", "antigravity"])),
            arg!(
                "model", [], String, "model id, or `default` to inherit the next configured value",
                required: true, dynamic_choices: Some("models"),
            ),
            arg!(
                "role", ["--role"], Enum, "which role default",
                choices: Some(&["default", "orchestrator", "lane", "agent"]),
                default: DefaultValue::String("default"),
            ),
            arg!(
                "tier", ["--tier"], String, "write the tier's model instead", dynamic_choices: Some("tiers"),
                metavar: Some("T"),
            ),
            arg!("effort", ["--effort"], String, "also set the effort", metavar: Some("E")),
            arg!("provider", ["--provider"], String, "custom provider id"),
        ],
        host_flag: HostFlag::Param,
        dry_run: true,
        agent_safe: false,
        output_schema: Some("models-defaults"),
        exits: &[0, 4, 6, 8, 14],
    },
    command! {
        ModelsCtx, ["models", "ctx"], "models", Write, Local,
        "Set the context limit for a runtime; a unit or another host files a proposal instead";
        args: &[
            arg!("runtime", [], String, "runtime", required: true, choices: Some(&["claude", "codex", "antigravity"])),
            arg!("limit", [], Tokens, "tokens (350k), a share (70%), or auto", required: true, metavar: Some("N|PCT|auto")),
        ],
        host_flag: HostFlag::Param,
        dry_run: true,
        agent_safe: false,
        output_schema: Some("models-defaults"),
        exits: &[0, 4, 6, 8],
    },
    command! {
        ProvidersAdd, ["providers", "add"], "models", Write, Controller,
        "Configure a Responses or Anthropic-compatible endpoint";
        args: &[
            arg!("id", [], String, "", required: true),
            arg!("name", ["--name"], String, "", required: true),
            arg!("base_url", ["--base-url"], String, "", required: true),
            arg!(
                "wire_api", ["--wire-api"], Enum, "chat requires a Responses-compatible gateway", choices: Some(&["responses", "anthropic", "chat"]),
                default: DefaultValue::String("responses"),
            ),
            arg!("header", ["--header"], String, "nonsecret header NAME=VALUE", repeatable: true),
            arg!("model", ["--model"], String, "manual model id", repeatable: true),
            arg!("stdin", ["--stdin"], Bool, "read API key from stdin"),
        ],
        host_flag: HostFlag::Param,
        dry_run: true,
        agent_safe: false,
        output_schema: Some("providers"),
        exits: &[0, 4, 6, 7, 8],
        operator_only: true,
        reads_stdin: true,
    },
    command! {
        ProvidersLs, ["providers", "ls"], "models", Read, Remote,
        "Configured providers and host key availability";
        output_schema: Some("providers"),
        exits: &[0, 7],
    },
    command! {
        ProvidersRm, ["providers", "rm"], "models", Write, Controller,
        "Remove a provider and its key on the selected host";
        args: &[
            arg!("id", [], String, "", required: true),
        ],
        host_flag: HostFlag::Param,
        dry_run: true,
        agent_safe: false,
        output_schema: Some("providers"),
        exits: &[0, 4, 6, 7, 8],
        operator_only: true,
    },
    command! {
        ProvidersKey, ["providers", "key"], "models", Write, Remote,
        "Store or remove a host-local API key";
        args: &[
            arg!("id", [], String, "", required: true),
            arg!("stdin", ["--stdin"], Bool, "read key from stdin", group: Some("key")),
            arg!("remove", ["--remove"], Bool, "", group: Some("key")),
        ],
        dry_run: true,
        agent_safe: false,
        output_schema: Some("providers"),
        exits: &[0, 6, 7],
        operator_only: true,
        reads_stdin: true,
        required_groups: &["key"],
    },
    command! {
        ProvidersTest, ["providers", "test"], "models", Read, Remote,
        "Test the connection with one GET models request";
        args: &[
            arg!("id", [], String, "", required: true),
        ],
        agent_safe: false,
        output_schema: Some("providers"),
        exits: &[0, 4, 6, 7],
    },
    command! {
        InternalProviderInUse, ["_provider-in-use"], "models", Read, Remote,
        "Inspect saved provider references before metadata removal";
        args: &[
            arg!("id", [], String, "", required: true),
        ],
        agent_safe: false,
        output_schema: Some("providers"),
        exits: &[0, 4, 6, 7],
        internal: true,
    },
    command! {
        ProvidersModels, ["providers", "models"], "models", Write, Remote,
        "List manual and fetched provider models";
        args: &[
            arg!("id", [], String, "", required: true),
            arg!("refresh", ["--refresh"], Bool, "fetch GET models now"),
        ],
        dry_run: true,
        output_schema: Some("providers"),
        exits: &[0, 4, 6, 7],
    },
    command! {
        InternalProviderExec, ["_provider-exec"], "models", Interactive, Local,
        "Execute the unit saved provider launch";
        args: &[
            arg!("id", [], String, "", required: true),
            arg!("key", ["--key"], String, "saved runner step"),
            arg!("argv", [], Argv, "", nargs: Some("*")),
        ],
        host_flag: HostFlag::None,
        envelope: false,
        exits: &[0, 6],
        internal: true,
    },
    tiers::LIST,
    tiers::SET,
    tiers::REMOVE,
    tiers::ROLE,
    tiers::ROLES,
    command! {
        FrameworkLs, ["framework", "ls"], "models", Read, Local,
        "Available frameworks";
        output_schema: Some("framework"),
    },
    command! {
        FrameworkShow, ["framework", "show"], "models", Read, Remote,
        "A framework's README, blocks and provenance";
        args: &[
            arg!("name", [], String, "framework name or path", nargs: Some("?")),
            arg!("resolved", ["--resolved"], Bool, "the merged framework.json with $from provenance"),
            arg!(
                "render", ["--render"], String, "preview the launch brief for this role without running hooks",
                metavar: Some("ROLE"),
            ),
            arg!("block", ["--block"], String, "only this block (roles.<name>, brief.<id>, tiers, …)", metavar: Some("B")),
        ],
        output_schema: Some("framework"),
        exits: &[0, 4, 7, 14],
    },
    command! {
        FrameworkDescribe, ["framework", "describe"], "models", Read, Local,
        "Roles, tiers, settings and ticks (the app and guide feed)";
        output_schema: Some("framework-describe"),
    },
    command! {
        FrameworkUse, ["framework", "use"], "models", Write, Local,
        "Switch the active framework";
        args: &[
            arg!("name", [], String, "framework name or path", required: true, metavar: Some("NAME|PATH")),
        ],
        host_flag: HostFlag::Param,
        dry_run: true,
        agent_safe: false,
        output_schema: Some("framework"),
        exits: &[0, 4, 6, 8, 14],
    },
    command! {
        FrameworkNew, ["framework", "new"], "models", Write, Local,
        "Scaffold a child framework";
        args: &[
            arg!("name", [], String, "new framework name", required: true),
            arg!(
                "extends", ["--extends"], String, "parent framework", default: DefaultValue::String("default"),
                metavar: Some("NAME"),
            ),
            arg!("block", ["--block"], String, "copy this block from the parent", repeatable: true, metavar: Some("B")),
        ],
        dry_run: true,
        agent_safe: false,
        output_schema: Some("framework"),
        exits: &[0, 4, 6, 14],
    },
    command! {
        FrameworkEject, ["framework", "eject"], "models", Write, Local,
        "Flatten the framework chain into one standalone directory";
        args: &[
            arg!("name", [], String, "framework to eject (default: active)", nargs: Some("?")),
            arg!("to", ["--to"], Path, "target directory", metavar: Some("DIR")),
            arg!("use", ["--use"], Bool, "switch to the ejected framework"),
        ],
        dry_run: true,
        agent_safe: false,
        output_schema: Some("framework"),
        exits: &[0, 4, 6, 14],
    },
    command! {
        FrameworkDiff, ["framework", "diff"], "models", Read, Local,
        "Changes against the parent or the ejected-from framework";
        args: &[
            arg!("name", [], String, "framework name", nargs: Some("?")),
        ],
        output_schema: Some("framework"),
        exits: &[0, 4, 14],
    },
    command! {
        FrameworkValidate, ["framework", "validate"], "models", Read, Fanout,
        "Validate a framework";
        args: &[
            arg!("name", [], String, "framework name or path", metavar: Some("NAME|PATH"), nargs: Some("?")),
            arg!("deep", ["--deep"], Bool, "also run every hook in dry-run mode"),
            arg!("strict", ["--strict"], Bool, "unknown keys become errors"),
        ],
        output_schema: Some("check"),
        exits: &[0, 4, 7, 8, 14],
    },
    command! {
        FrameworkSettings, ["framework", "settings"], "models", Read, Local,
        "Get or set framework settings";
        args: &[
            arg!("key", [], String, "dotted setting key", nargs: Some("?")),
            arg!("value", [], String, "new value (setting is a write)", nargs: Some("?")),
        ],
        dry_run: true,
        agent_safe: false,
        output_schema: Some("config"),
        exits: &[0, 4, 6, 8, 14],
    },
    command! {
        Usage, ["usage"], "read", Read, Fanout,
        "Local plan limits and retained session token spend";
        defaults: &[("aggregate_fields", DefaultValue::Strings(&["hosts"]))],
        output_schema: Some("usage"),
        exits: &[0, 5, 6, 7, 8],
    },
    command! {
        Status, ["status"], "read", Read, Fanout,
        "Full view of every host";
        args: &[
            titles::ALL,
            arg!("brief", ["--brief"], Bool, "only capacity and metrics (no screen captures)"),
            arg!("no_history", ["--no-history"], Bool, "omit closed-unit history rows and report history_count (read rows with history ls)"),
            arg!("watch", ["--watch"], Bool, "stream status events until killed"),
            arg!(
                "interval", ["--interval"], Duration, "seconds between --watch frames (min 2)",
                default: DefaultValue::Integer(5), metavar: Some("S"),
            ),
        ],
        streaming: Streaming::Flag("--watch"),
        output_schema: Some("status"),
        exits: &[0, 7, 8],
    },
    command! {
        Ls, ["ls"], "read", Read, Fanout,
        "Flat unit list across hosts";
        args: &[
            titles::ALL,
            arg!("role", ["--role"], Enum, "only this role", choices: Some(&["orchestrator", "lane", "agent"])),
            arg!("parent", ["--parent"], String, "only units launched by this unit", dynamic_choices: Some("units"), metavar: Some("UNIT")),
            arg!("other", ["--other"], Bool, "include panes airship doesn't manage"),
            arg!("dead", ["--dead"], Bool, "only dead and stopped units"),
        ],
        output_schema: Some("unit"),
        exits: &[0, 7, 8],
    },
    command! {
        Show, ["show"], "read", Read, Remote,
        "One unit in full, including observed exit status";
        args: &[
            arg!("target", [], Target, "[host:]name", required: true, dynamic_choices: Some("units")),
        ],
        output_schema: Some("unit"),
        exits: &[0, 4, 7, 9],
    },
    command! {
        Peek, ["peek"], "read", Read, Remote,
        "The tail of a unit's screen";
        args: &[
            arg!(
                "target", [], Target, "[host:]name, or a pane ([host:]server:%pane)", required: true,
                dynamic_choices: Some("units"),
            ),
            arg!(
                "lines", ["--lines"], Int, "lines to return (max 2000)", default: DefaultValue::Integer(40),
                metavar: Some("N"),
            ),
            arg!("escapes", ["--escapes"], Bool, "keep SGR escape sequences"),
        ],
        output_schema: Some("unit"),
        exits: &[0, 4, 7, 9],
    },
    command! {
        Transcript, ["transcript"], "read", Read, Remote,
        "Structured conversation events for a unit";
        args: &[
            arg!("target", [], Target, "[host:]name", required: true, dynamic_choices: Some("units")),
            arg!("tail", ["--tail"], Int, "last N events", default: DefaultValue::Integer(200), metavar: Some("N")),
            arg!("before", ["--before"], String, "page before this opaque cursor", metavar: Some("CURSOR")),
            arg!("after", ["--after"], String, "only events added or changed after this opaque cursor", metavar: Some("CURSOR")),
            arg!("follow", ["--follow"], Bool, "print the page, then only new or changed events until stdin closes"),
            arg!("session", ["--session"], String, "read a retained session id", metavar: Some("SESSION_ID")),
            arg!("around", ["--around"], String, "context centered on this event", metavar: Some("EVENT_ID")),
            arg!("full", ["--full"], String, "one event with untruncated text and diff", metavar: Some("EVENT_ID")),
        ],
        streaming: Streaming::Flag("--follow"),
        output_schema: Some("transcript"),
        exits: &[0, 2, 4, 5, 6, 7, 9],
        reads_stdin: true,
    },
    command! {
        Search, ["search"], "read", Read, Fanout,
        "Search retained conversation history, newest first";
        args: &[
            arg!("query", [], String, "literal case-insensitive substring", required: true),
            arg!("target", [], String, "unit name or host:unit (omit for all units)", nargs: Some("?")),
            arg!(
                "limit", ["--limit"], Int, "results per page (1–100)", default: DefaultValue::Integer(30),
                metavar: Some("N"),
            ),
            arg!("before", ["--before"], String, "continue this query with an opaque cursor", metavar: Some("CURSOR")),
        ],
        host_flag: HostFlag::Param,
        output_schema: Some("search"),
        exits: &[0, 2, 4, 5, 7, 8],
    },
    command! {
        Wait, ["wait"], "read", Read, Remote,
        "Block until a unit reaches a condition";
        args: &[
            arg!("target", [], Target, "[host:]name", required: true, dynamic_choices: Some("units")),
            arg!(
                "until", ["--until"], Enum, "condition", required: true,
                choices: Some(&["idle", "ready", "exited", "needs_you", "answered"]),
            ),
            arg!("timeout", ["--timeout"], Duration, "seconds", default: DefaultValue::Integer(600), metavar: Some("S")),
        ],
        streaming: Streaming::Always,
        output_schema: Some("unit"),
        exits: &[0, 4, 5, 7, 9],
    },
    command! {
        HistoryLs, ["history", "ls"], "read", Read, Fanout,
        "Closed sessions, newest first";
        args: &[
            arg!("limit", ["--limit"], Int, "how many", default: DefaultValue::Integer(60), metavar: Some("N")),
            arg!("name", ["--name"], String, "only this unit name", metavar: Some("NAME")),
            arg!("owner", ["--owner"], String, "only units this unit ID launched, or operator", metavar: Some("ID")),
        ],
        defaults: &[("aggregate_fields", DefaultValue::Strings(&["records"]))],
        output_schema: Some("history"),
        exits: &[0, 7, 8],
    },
    command! {
        DecisionsLs, ["decisions", "ls"], "read", Read, Fanout,
        "The decisions inbox";
        args: &[
            arg!(
                "status", ["--status"], Enum, "which decisions (open includes uncertain deliveries)",
                choices: Some(&["open", "answered", "delivery_unknown", "resolved", "all"]),
                default: DefaultValue::String("open"),
            ),
            arg!("asker", ["--asker"], String, "only this asker (unit or --as label)", metavar: Some("A")),
        ],
        defaults: &[("aggregate_fields", DefaultValue::Strings(&["decisions"]))],
        output_schema: Some("decision"),
        exits: &[0, 7, 8],
    },
    command! {
        DecisionsGet, ["decisions", "get"], "read", Read, Remote,
        "One decision (with --wait: poll until answered)";
        args: &[
            arg!("id", [], String, "decision id", required: true, dynamic_choices: Some("decisions")),
            arg!("wait", ["--wait"], Duration, "poll every 2 s up to S seconds", metavar: Some("S")),
        ],
        output_schema: Some("decision"),
        exits: &[0, 4, 5, 7, 9],
    },
    command! {
        DecisionsResolve, ["decisions", "resolve"], "read", Write, Remote,
        "Close an uncertain answer after checking Terminal; sends no input";
        args: &[
            arg!("id", [], String, "decision id", required: true, dynamic_choices: Some("decisions")),
            arg!("operator", ["--operator"], Bool, "confirm an operator action from an external caller"),
        ],
        dry_run: true,
        agent_safe: false,
        output_schema: Some("decision"),
        exits: &[0, 4, 5, 6, 7, 9],
        operator_only: true,
        operator_flag: true,
    },
    command! {
        Dialog, ["dialog"], "read", Read, Remote,
        "Read a unit's blocking dialog, or (operator) choose an option";
        args: &[
            arg!(
                "target", [], Target, "[host:]name, or a pane ([host:]server:%pane)", required: true,
                dynamic_choices: Some("units"),
            ),
            arg!(
                "choose", ["--choose"], Int, "choose highlighted option N once (operator only)",
                metavar: Some("N"), operator_only: true,
            ),
            arg!(
                "fingerprint", ["--fingerprint"], String, "the dialog fingerprint the choice was made for",
                metavar: Some("F"),
            ),
            arg!("review", ["--review"], Enum, "restrict to a managed unit ID and a single reviewed dialog",
                choices: Some(&["read", "permission", "question"])),
            arg!("operator", ["--operator"], Bool, "confirm an operator action from an external caller"),
        ],
        dry_run: true,
        agent_safe: false,
        output_schema: Some("blocked"),
        exits: &[0, 4, 5, 6, 7, 9],
        operator_flag: true,
    },
    command! {
        Start, ["start"], "sessions", Write, Auto,
        "Start a managed unit in its own tmux session (default host: local; use --host auto for placement)";
        args: &[
            arg!("name", [], String, "unit name (omitted: role template or role-N)", nargs: Some("?")),
            arg!("idle", ["--idle"], Bool, "wait at the runtime prompt without a framework kickoff", group: Some("prompt")),
            arg!(
                "role", ["--role"], String, "orchestrator | lane | agent | a framework role",
                dynamic_choices: Some("roles"), default: DefaultValue::String("agent"), metavar: Some("ROLE"),
            ),
            arg!(
                "runtime", ["--runtime"], String, "agent runtime", dynamic_choices: Some("runtimes"),
                metavar: Some("claude|codex|antigravity"),
            ),
            arg!("cwd", ["--cwd"], Path, "working directory on the target host", metavar: Some("DIR")),
            arg!("worktree", ["--worktree"], Bool, "new git worktree under $AIRSHIP_HOME/worktrees"),
            arg!(
                "allow_shared_worktree", ["--allow-shared-worktree"], Bool,
                "allow a directory inside a live unit-owned worktree",
            ),
            arg!(
                "base", ["--base"], String, "worktree base ref (default: the remote's default branch)",
                metavar: Some("REF"),
            ),
            arg!("branch", ["--branch"], String, "worktree branch name", metavar: Some("B")),
            arg!("prompt", ["--prompt"], String, "first message", metavar: Some("T"), group: Some("prompt")),
            arg!(
                "prompt_file", ["--prompt-file"], Path, "first message from a file", metavar: Some("F"),
                group: Some("prompt"),
            ),
            arg!("tier", ["--tier"], String, "model tier", dynamic_choices: Some("tiers"), metavar: Some("T")),
            arg!("provider", ["--provider"], String, "custom provider id", metavar: Some("ID")),
            arg!("model", ["--model"], String, "model id", dynamic_choices: Some("models"), metavar: Some("M")),
            arg!("effort", ["--effort"], String, "effort level", metavar: Some("E")),
            arg!("ctx_limit", ["--ctx-limit"], Tokens, "refresh/compact point (350k, 70%)", metavar: Some("N|PCT")),
            arg!("permissions", ["--permissions"], Enum, "stricter than the host only", choices: Some(&["ask", "auto"])),
            arg!("tag", ["--tag"], String, "framework tag k=v", repeatable: true, metavar: Some("k=v")),
            arg!(
                "cap", ["--cap"], String, "add capabilities to an agent (+inbox,+refresh,+restart)",
                metavar: Some("+cap,…"),
            ),
            arg!("set", ["--set"], String, "framework setting for this unit", repeatable: true, metavar: Some("key=value")),
            arg!("resume", ["--resume"], String, "start on an existing session id", metavar: Some("SID")),
            arg!(
                "account", ["--account"], String, "runtime account (default: the host default for the runtime)",
                metavar: Some("NAME"),
            ),
            arg!(
                "request_id", ["--request-id"], String,
                "caller-chosen id; repeating it returns the unit the first request started (a retry reads --prompt-file again, so keep the file until the start is confirmed)",
                metavar: Some("ID"),
            ),
        ],
        dry_run: true,
        output_schema: Some("unit"),
        exits: &[0, 3, 4, 6, 7, 14],
    },
    command! {
        Adopt, ["adopt"], "sessions", Write, Remote,
        "Bring a hand-started Claude or Codex pane under management";
        args: &[
            arg!("pane", [], Target, "[host:]server:%pane", required: true, dynamic_choices: Some("panes")),
            arg!("as_", ["--as"], String, "unit name", metavar: Some("NAME")),
            arg!(
                "runtime_home", ["--runtime-home"], Path,
                "explicit runtime configuration home owned by the pane user", metavar: Some("PATH"),
            ),
            arg!(
                "role", ["--role"], Enum, "role after adopting", choices: Some(&["agent", "orchestrator"]),
                default: DefaultValue::String("agent"),
            ),
            arg!("in_place", ["--in-place"], Bool, "tag the pane where it is (default for agent)", group: Some("mode")),
            arg!("reparent", ["--reparent"], Bool, "resume the same session on the airship server", group: Some("mode")),
            arg!(
                "wait", ["--wait"], Duration, "reparent: wait up to S seconds for readiness (max 14400)",
                metavar: Some("S"),
            ),
            arg!("force", ["--force"], Bool, "reparent without waiting (loses the turn in flight)"),
        ],
        streaming: Streaming::Flag("--wait"),
        dry_run: true,
        output_schema: Some("unit"),
        exits: &[0, 4, 5, 6, 7, 9],
    },
    command! {
        Release, ["release"], "sessions", Write, Remote,
        "Undo an in-place adopt (nothing is killed)";
        args: &[
            arg!("target", [], Target, "[host:]name", required: true, dynamic_choices: Some("units")),
        ],
        dry_run: true,
        exits: &[0, 4, 6, 7, 9],
    },
    command! {
        Send, ["send"], "sessions", Write, Remote,
        "Type a message into a unit through the ready gate";
        args: &[
            arg!(
                "conversation_revision", ["--conversation-revision"], Int,
                "require this conversation revision before accepting input", metavar: Some("N"),
            ),
            arg!("launch_id", ["--launch-id"], String, "require this launch before accepting input", metavar: Some("ID")),
            arg!(
                "target", [], Target, "[host:]name, or a pane ([host:]server:%pane)", required: true,
                dynamic_choices: Some("units"),
            ),
            arg!("text", ["--text"], String, "message text", metavar: Some("T"), group: Some("input")),
            arg!("file", ["--file"], Path, "message from a file (- = stdin)", metavar: Some("F"), group: Some("input")),
            arg!("stdin", ["--stdin"], Bool, "message from stdin", group: Some("input")),
            arg!(
                "attach", ["--attach"], Path, "local-host file reference (20 MiB each, 50 MiB total, 10 files)",
                repeatable: true, metavar: Some("PATH"),
            ),
            arg!(
                "attach_range", ["--attach-range"], String,
                "local-host text file and inclusive line range PATH:START:END", repeatable: true,
                metavar: Some("REF"),
            ),
            arg!(
                "attachment", ["--attachment"], String,
                "already staged host descriptor as JSON; validated on the unit host", repeatable: true,
                metavar: Some("JSON"),
            ),
            arg!("queue", ["--queue"], Bool, "if not ready, deliver at the next ready point"),
            arg!("draft", ["--draft"], Bool, "type without Return through the ready gate; cannot be queued"),
        ],
        dry_run: true,
        output_schema: Some("send"),
        exits: &[0, 4, 5, 6, 7, 9],
        reads_stdin: true,
        required_groups: &["input"],
    },
    command! {
        Interrupt, ["interrupt"], "sessions", Write, Remote,
        "Interrupt the current turn, keeping the session";
        args: &[
            arg!("target", [], Target, "[host:]name", required: true, dynamic_choices: Some("units")),
            arg!("launch_id", ["--launch-id"], String, "require this live launch", metavar: Some("ID")),
            arg!("conversation_revision", ["--conversation-revision"], Int, "require this conversation revision", metavar: Some("N")),
            arg!("turn_id", ["--turn-id"], String, "require this working turn", metavar: Some("ID")),
        ],
        dry_run: true, output_schema: Some("interrupt"), exits: &[0, 4, 5, 6, 7, 9],
    },
    command! {
        QueueLs, ["queue", "ls"], "sessions", Read, Remote,
        "List pending and recently delivered messages";
        args: &[
            arg!("target", [], Target, "[host:]name", required: true, dynamic_choices: Some("units")),
        ],
        defaults: &[("action", DefaultValue::String("ls"))],
        output_schema: Some("queue"),
        exits: &[0, 4, 6, 7, 9],
    },
    command! {
        QueueCancel, ["queue", "cancel"], "sessions", Write, Remote,
        "Cancel pending messages or dismiss uncertain delivery at a known revision";
        args: &[
            arg!("target", [], Target, "[host:]name", required: true, dynamic_choices: Some("units")),
            arg!("message_id", [], String, "queued message id", required: true),
            arg!("revision", ["--revision"], Int, "queue revision returned by queue ls", required: true),
        ],
        dry_run: true,
        defaults: &[("action", DefaultValue::String("cancel"))],
        output_schema: Some("queue"),
        exits: &[0, 4, 5, 6, 7, 9],
    },
    command! {
        QueueEdit, ["queue", "edit"], "sessions", Write, Remote,
        "Edit queued messages at a known revision";
        args: &[
            arg!("target", [], Target, "[host:]name", required: true, dynamic_choices: Some("units")),
            arg!("message_id", [], String, "queued message id", required: true),
            arg!("revision", ["--revision"], Int, "queue revision returned by queue ls", required: true),
            arg!("text", ["--text"], String, "replacement message text", required: true),
        ],
        dry_run: true,
        defaults: &[("action", DefaultValue::String("edit"))],
        output_schema: Some("queue"),
        exits: &[0, 4, 5, 6, 7, 9],
    },
    command! {
        QueueReorder, ["queue", "reorder"], "sessions", Write, Remote,
        "Reorder queued messages at a known revision";
        args: &[
            arg!("target", [], Target, "[host:]name", required: true, dynamic_choices: Some("units")),
            arg!("message_ids", [], String, "all pending ids in the new order", required: true, nargs: Some("+")),
            arg!("revision", ["--revision"], Int, "queue revision returned by queue ls", required: true),
        ],
        dry_run: true,
        defaults: &[("action", DefaultValue::String("reorder"))],
        output_schema: Some("queue"),
        exits: &[0, 4, 5, 6, 7, 9],
    },
    command! {
        Upload, ["upload"], "sessions", Write, Controller,
        "Copy local files to a host and print their paths there";
        args: &[
            arg!("files", [], Path, "local files or directories", required: true, metavar: Some("file"), nargs: Some("+")),
        ],
        host_flag: HostFlag::Param,
        dry_run: true,
        exits: &[0, 4, 6, 7, 9],
    },
    command! {
        Attach, ["attach"], "sessions", Interactive, Remote,
        "Attach a terminal to a unit or pane (the only interactive command)";
        args: &[
            arg!(
                "target", [], Target, "[host:]name, or a pane ([host:]server:%pane)", required: true,
                dynamic_choices: Some("units"),
            ),
            arg!("nest", ["--nest"], Bool, "attach inside another tmux (TMUX unset)"),
            arg!("shell", ["--shell"], Bool, "open a plain login shell in the managed unit working directory"),
        ],
        dry_run: true,
        agent_safe: false,
        envelope: false,
        exits: &[0, 4, 6, 7, 9],
    },
    command! {
        Stop, ["stop"], "sessions", Write, Remote,
        "Kill a unit's process tree (the unit stays; restart resumes it)";
        args: titles::STOP_OR_CLOSE,
        dry_run: true,
        exits: &[0, 4, 5, 6, 7, 9],
    },
    command! {
        Restart, ["restart"], "sessions", Write, Remote,
        "Respawn a unit on the same session id";
        args: &[
            arg!(
                "target", [], Target, "[host:]name, or a pane ([host:]server:%pane)", required: true,
                dynamic_choices: Some("units"),
            ),
            arg!("expected_session", ["--expected-session"], String, "require this native session", metavar: Some("ID")),
            arg!("expected_phase", ["--expected-phase"], Enum, "require this session phase", choices: Some(&["live", "stopped"])),
            arg!("launch_id", ["--launch-id"], String, "require this launch", metavar: Some("ID")),
            arg!("conversation_revision", ["--conversation-revision"], Int, "require this conversation revision", metavar: Some("N")),
            arg!("message", ["--message"], String, "send this once ready", metavar: Some("T")),
            arg!("fresh", ["--fresh"], Bool, "start a new session instead"),
            arg!("account", ["--account"], String, "continue the same conversation under another account", metavar: Some("NAME")),
        ],
        dry_run: true,
        exits: &[0, 4, 5, 6, 7, 9],
    },
    command! {
        Refresh, ["refresh"], "sessions", Write, Remote,
        "Request a context refresh now";
        args: &[
            arg!(
                "target", [], Target, "[host:]name, or a pane ([host:]server:%pane)", required: true,
                dynamic_choices: Some("units"),
            ),
            arg!("launch_id", ["--launch-id"], String, "require this live launch", metavar: Some("ID")),
            arg!("conversation_revision", ["--conversation-revision"], Int, "require this conversation revision", metavar: Some("N")),
            arg!("queue", ["--queue"], Bool, "if the gate is closed, refresh at the next ready point"),
        ],
        dry_run: true,
        exits: &[0, 4, 5, 6, 7, 9],
    },
    command! {
        Close, ["close"], "sessions", Write, Remote,
        "Archive a unit to history and remove it";
        args: titles::STOP_OR_CLOSE,
        dry_run: true,
        output_schema: Some("history"),
        exits: &[0, 4, 5, 6, 7, 9],
    },
    titles::TITLE,
    titles::RENAME,
    command! {
        Auto, ["auto"], "sessions", Write, Remote,
        "Turn tick nudges and restarts on or off for a unit";
        args: &[
            arg!(
                "target", [], Target, "[host:]name, or a pane ([host:]server:%pane)", required: true,
                dynamic_choices: Some("units"),
            ),
            arg!("launch_id", ["--launch-id"], String, "require this live launch", metavar: Some("ID")),
            arg!("conversation_revision", ["--conversation-revision"], Int, "require this conversation revision", metavar: Some("N")),
            arg!("state", [], String, "on or off", required: true, choices: Some(&["on", "off"])),
        ],
        dry_run: true,
        exits: &[0, 4, 6, 7, 9],
    },
    command! {
        Set, ["set"], "sessions", Write, Remote,
        "Change model, effort or ctx limit of a running unit";
        args: &[
            arg!("target", [], Target, "[host:]name, or a pane ([host:]server:%pane)",
                 required: true, dynamic_choices: Some("units")),
            arg!("provider", ["--provider"], String, "custom provider id", metavar: Some("ID")),
            arg!("model", ["--model"], String, "model id", dynamic_choices: Some("models"), metavar: Some("M")),
            arg!("effort", ["--effort"], String, "effort level", metavar: Some("E")),
            arg!("launch_id", ["--launch-id"], String, "require this live launch", metavar: Some("ID")),
            arg!("conversation_revision", ["--conversation-revision"], Int, "require this conversation revision", metavar: Some("N")),
            arg!("ctx_limit", ["--ctx-limit"], Tokens, "refresh/compact point", metavar: Some("N|PCT")),
            arg!(
                "apply", ["--apply"], Enum, "when to restart for the change",
                choices: Some(&["next-restart", "idle", "now"]), default: DefaultValue::String("idle"),
            ),
        ],
        dry_run: true,
        exits: &[0, 4, 5, 6, 7, 9],
    },
    command! {
        HistoryResume, ["history", "resume"], "sessions", Write, Remote,
        "Start a new unit on an archived session";
        args: &[
            arg!("id", [], String, "history id", required: true),
            arg!("as_", ["--as"], String, "unit name (default: the original name)", metavar: Some("NAME")),
        ],
        dry_run: true,
        output_schema: Some("unit"),
        exits: &[0, 3, 4, 6, 7],
    },
    command! {
        HistoryForget, ["history", "forget"], "sessions", Write, Local,
        "Delete a history record";
        args: &[
            arg!("id", [], String, "history id", required: true),
        ],
        dry_run: true,
        exits: &[0, 4],
    },
    command! {
        Reap, ["reap"], "sessions", Write, Fanout,
        "Close finished oneshot units and dead agent panes into history";
        args: &[
            arg!("role", ["--role"], Enum, "only this role", choices: Some(&["orchestrator", "lane", "agent"])),
        ],
        dry_run: true,
        defaults: &[( "aggregate_fields", DefaultValue::Strings(&["reaped", "skipped"]), )],
        exits: &[0, 7, 8],
    },
    command! {
        Lane, ["lane"], "lanes", Write, Auto,
        "Start a framework role as a lane";
        args: &[
            arg!("role", [], String, "framework role", required: true, dynamic_choices: Some("roles")),
            arg!("ref", [], String, "the role's reference (issue, PR, text)", nargs: Some("?")),
            arg!("flags", [], Flags, "After the role and optional ref, use --FLAG for true. Use --FLAG VALUE or --FLAG=VALUE for text, booleans and comma-separated lists. Run airship role ls --json on the target host to see declared flags."),
            arg!("tier", ["--tier"], String, "model tier", dynamic_choices: Some("tiers"), metavar: Some("T")),
            arg!(
                "runtime", ["--runtime"], String, "agent runtime", dynamic_choices: Some("runtimes"),
                metavar: Some("claude|codex|antigravity"),
            ),
            arg!("provider", ["--provider"], String, "custom provider id", metavar: Some("ID")),
            arg!("model", ["--model"], String, "model id", dynamic_choices: Some("models"), metavar: Some("M")),
            arg!("effort", ["--effort"], String, "effort level", metavar: Some("E")),
            arg!("permissions", ["--permissions"], Enum, "stricter than the host only", choices: Some(&["ask", "auto"])),
            arg!("set", ["--set"], String, "framework setting for this lane", repeatable: true, metavar: Some("k=v")),
            arg!("prompt", ["--prompt"], String, "extra task text", metavar: Some("T")),
            arg!("name", ["--name"], String, "override the role's name template", metavar: Some("NAME")),
            arg!("cwd", ["--cwd"], Path, "working directory on the selected host (~ for its home)", metavar: Some("D")),
        ],
        dry_run: true,
        output_schema: Some("unit"),
        exits: &[0, 2, 3, 4, 6, 7, 14],
    },
    command! {
        LaneRun, ["lane", "run"], "lanes", Write, Auto,
        "Run a plain command as a oneshot lane";
        args: &[
            arg!("name", [], String, "unit name", required: true),
            arg!("tag", ["--tag"], String, "framework tag k=v", repeatable: true, metavar: Some("k=v")),
            arg!("cwd", ["--cwd"], Path, "working directory on the selected host (~ for its home)", metavar: Some("D"), group: Some("cwd")),
            arg!("worktree", ["--worktree"], Bool, "new git worktree", group: Some("cwd")),
            arg!("base", ["--base"], String, "worktree base ref", metavar: Some("REF")),
            arg!("argv", [], Argv, "command to run, after --", nargs: Some("*")),
        ],
        dry_run: true,
        output_schema: Some("unit"),
        exits: &[0, 3, 4, 6, 7],
    },
    command! {
        LaneLs, ["lane", "ls"], "lanes", Read, Fanout,
        "List lanes (= ls --role lane)";
        args: &[titles::ALL],
        defaults: &[
            ("role", DefaultValue::String("lane")),
            ("parent", DefaultValue::None),
            ("other", DefaultValue::Bool(false)),
            ("dead", DefaultValue::Bool(false)),
        ],
        output_schema: Some("unit"),
        exits: &[0, 7, 8],
        alias_of: Some(&["ls"]),
    },
    command! {
        LaneStop, ["lane", "stop"], "lanes", Write, Remote,
        "Stop a lane (= stop)";
        args: &[
            arg!("target", [], Target, "[host:]name", required: true, dynamic_choices: Some("units")),
            titles::WITH_LANES,
        ],
        dry_run: true,
        exits: &[0, 4, 5, 6, 7, 9],
        alias_of: Some(&["stop"]),
    },
    command! {
        LaneReap, ["lane", "reap"], "lanes", Write, Fanout,
        "Reap one finished lane by name or all finished lanes";
        args: &[
            arg!("name", [], String, "exact lane name", nargs: Some("?")),
        ],
        dry_run: true,
        defaults: &[
            ("role", DefaultValue::String("lane")),
            ("aggregate_fields", DefaultValue::Strings(&["reaped", "skipped"])),
        ],
        exits: &[0, 7, 8],
        alias_of: Some(&["reap"]),
    },
    command! {
        Ask, ["ask"], "decide", Write, Local,
        "File a decision for the operator";
        args: &[
            arg!("question", ["--question"], String, "the question (≤200 chars)", required: true, metavar: Some("Q")),
            arg!(
                "rec", ["--rec"], String, "your recommendation, correct if accepted verbatim (≤600)",
                required: true, metavar: Some("R"),
            ),
            arg!("option", ["--option"], String, "an answer option (≤6, each ≤200)", repeatable: true, metavar: Some("O")),
            arg!("context", ["--context"], String, "context for the operator (≤400)", metavar: Some("C")),
            arg!("as_", ["--as"], String, "asker label for outside callers", metavar: Some("LABEL")),
        ],
        dry_run: true,
        output_schema: Some("decision"),
        exits: &[0, 6],
    },
    command! {
        Answer, ["answer"], "decide", Write, Remote,
        "Answer a decision (operator only; delivered verbatim)";
        args: &[
            arg!("id", [], String, "decision id", dynamic_choices: Some("decisions"), nargs: Some("?")),
            arg!("text", ["--text"], String, "the answer text", metavar: Some("T"), group: Some("answer")),
            arg!("accept", ["--accept"], Bool, "accept the recommendation verbatim; applies a settings proposal", group: Some("answer")),
            arg!("choose", ["--choose"], Int, "choose option N verbatim", metavar: Some("N"), group: Some("answer")),
            arg!(
                "accept_all", ["--accept-all"], Bool, "accept every open recommendation (or --ids / --asker)",
                group: Some("answer"),
            ),
            arg!("ids", ["--ids"], String, "with --accept-all: only these ids", metavar: Some("ID,…")),
            arg!("asker", ["--asker"], String, "with --accept-all: only this asker", metavar: Some("A")),
            arg!("operator", ["--operator"], Bool, "confirm an operator action from an external caller"),
        ],
        dry_run: true,
        agent_safe: false,
        output_schema: Some("decision"),
        exits: &[0, 4, 5, 6, 7, 8, 9],
        operator_only: true,
        operator_flag: true,
    },
    command! {
        Move, ["move"], "move", Write, Controller,
        "Move a running unit to another host";
        args: &[
            arg!(
                "target", [], Target, "[host:]name, or a pane ([host:]server:%pane)", required: true,
                dynamic_choices: Some("units"),
            ),
            arg!(
                "to", ["--to"], String, "destination host, or auto", required: true,
                dynamic_choices: Some("hosts+auto"), metavar: Some("HOST|auto"),
            ),
            arg!(
                "workspace", ["--workspace"], Path,
                "new or empty destination checkout folder; checked on destination", metavar: Some("PATH"),
            ),
            arg!(
                "when", ["--when"], Enum, "idle: wait for the next idle point; now: interrupt",
                choices: Some(&["idle", "now"]), default: DefaultValue::String("idle"),
            ),
            arg!("after_blockers", ["--after-blockers"], Bool, "wait for declared blockers instead of failing"),
            arg!("leave", ["--leave"], String, "turn these leavable fails into warns", metavar: Some("ID[,ID]")),
            arg!(
                "carry", ["--carry"], Enum, "session strategy", choices: Some(&["auto", "resume", "handoff"]),
                default: DefaultValue::String("auto"),
            ),
            arg!(
                "model", ["--model"], String, "model on the destination", dynamic_choices: Some("models"),
                metavar: Some("M"),
            ),
            arg!("effort", ["--effort"], String, "effort on the destination", metavar: Some("E")),
            arg!("ctx_limit", ["--ctx-limit"], Tokens, "ctx limit on the destination", metavar: Some("N")),
            arg!("rename", ["--rename"], String, "destination name when taken", metavar: Some("NEW")),
            arg!("note", ["--note"], String, "added to the resume prompt", metavar: Some("TEXT")),
            arg!("strict", ["--strict"], Bool, "every warn becomes a fail"),
            arg!("detach", ["--detach"], Bool, "return at once with {move_id, log}"),
        ],
        host_flag: HostFlag::None,
        streaming: Streaming::Always,
        dry_run: true,
        output_schema: Some("move-result"),
        exits: &[0, 3, 4, 5, 6, 7, 9, 10, 11, 12, 13],
    },
    command! {
        MoveCheck, ["move", "check"], "move", Read, Controller,
        "Read-only move preflight";
        args: &[
            arg!(
                "target", [], Target, "[host:]name, or a pane ([host:]server:%pane)", required: true,
                dynamic_choices: Some("units"),
            ),
            arg!(
                "to", ["--to"], String, "destination", required: true, dynamic_choices: Some("hosts+auto+all"),
                metavar: Some("HOST|auto|all"),
            ),
            arg!(
                "workspace", ["--workspace"], Path,
                "new or empty destination checkout folder; checked on destination", metavar: Some("PATH"),
            ),
            arg!(
                "when", ["--when"], Enum, "idle or now", choices: Some(&["idle", "now"]),
                default: DefaultValue::String("idle"),
            ),
            arg!("leave", ["--leave"], String, "turn these leavable fails into warns", metavar: Some("ID,…")),
            arg!("fresh", ["--fresh"], Bool, "ignore cached facts"),
        ],
        host_flag: HostFlag::None,
        output_schema: Some("move-report"),
        exits: &[0, 4, 6, 7, 9],
    },
    command! {
        MoveLs, ["move", "ls"], "move", Read, Fanout,
        "Active, attention and recent moves";
        args: &[
            arg!("active", ["--active"], Bool, "only active moves", group: Some("which")),
            arg!("attention", ["--attention"], Bool, "only moves that need attention", group: Some("which")),
            arg!("recent", ["--recent"], Bool, "add the last 7 days", group: Some("which")),
        ],
        defaults: &[("aggregate_fields", DefaultValue::Strings(&["moves"]))],
        output_schema: Some("move-show"),
        exits: &[0, 7, 8],
    },
    command! {
        MoveShow, ["move", "show"], "move", Read, Local,
        "One move: records, report, events, recovery commands, folders kept";
        args: &[
            arg!("id", [], String, "move id", required: true, dynamic_choices: Some("moves")),
        ],
        output_schema: Some("move-show"),
        exits: &[0, 4, 7],
    },
    command! {
        MoveWait, ["move", "wait"], "move", Read, Local,
        "Follow a move until terminal; exits with its terminal code";
        args: &[
            arg!("id", [], String, "move id", required: true, dynamic_choices: Some("moves")),
            arg!("timeout", ["--timeout"], Duration, "seconds (timeout exits 13)", metavar: Some("S")),
        ],
        streaming: Streaming::Always,
        output_schema: Some("move-result"),
        exits: &[0, 3, 4, 5, 6, 7, 10, 11, 12, 13],
    },
    command! {
        MoveResume, ["move", "resume"], "move", Write, Controller,
        "Continue or finish a move (idempotent)";
        args: &[
            arg!("id", [], String, "move id", required: true, dynamic_choices: Some("moves")),
            arg!("take_over", ["--take-over"], Bool, "override a stale driver lease"),
        ],
        host_flag: HostFlag::None,
        dry_run: true,
        output_schema: Some("move-result"),
        exits: &[0, 4, 7, 10, 11, 12, 13],
    },
    command! {
        MoveCancel, ["move", "cancel"], "move", Write, Local,
        "Cancel a move before freeze";
        args: &[
            arg!("id", [], String, "move id", required: true, dynamic_choices: Some("moves")),
        ],
        dry_run: true,
        output_schema: Some("move-result"),
        exits: &[0, 4, 6],
    },
    command! {
        MoveRollback, ["move", "rollback"], "move", Write, Local,
        "Roll a move back to its source";
        args: &[
            arg!("id", [], String, "move id", required: true, dynamic_choices: Some("moves")),
            arg!(
                "dest_down", ["--dest-down"], String, "the destination is known dead (operator only)",
                dynamic_choices: Some("hosts"), metavar: Some("HOST"), operator_only: true,
            ),
            arg!("operator", ["--operator"], Bool, "confirm an operator action from an external caller"),
        ],
        dry_run: true,
        agent_safe: false,
        output_schema: Some("move-result"),
        exits: &[0, 4, 6, 7, 10, 11, 13],
        operator_flag: true,
    },
    command! {
        Evacuate, ["evacuate"], "move", Write, Controller,
        "Move every movable unit off a host";
        args: &[
            arg!("source", [], Host, "host to empty", required: true, dynamic_choices: Some("hosts"), metavar: Some("host")),
            arg!(
                "to", ["--to"], String, "destination hosts, or auto", default: DefaultValue::String("auto"),
                metavar: Some("h1,h2|auto"),
            ),
            arg!(
                "when", ["--when"], Enum, "idle, or now (operator only)", choices: Some(&["idle", "now"]),
                default: DefaultValue::String("idle"), operator_only_values: &["now"],
            ),
            arg!("only", ["--only"], String, "only these units", metavar: Some("a,b")),
            arg!("include_orchestrators", ["--include-orchestrators"], Bool, "also move orchestrators"),
            arg!("after_blockers", ["--after-blockers"], Bool, "wait for declared blockers instead of failing"),
            arg!("parallel", ["--parallel"], Int, "moves in flight per destination", metavar: Some("N")),
            arg!("operator", ["--operator"], Bool, "confirm an operator action from an external caller"),
        ],
        host_flag: HostFlag::None,
        streaming: Streaming::Always,
        dry_run: true,
        agent_safe: false,
        output_schema: Some("move-result"),
        exits: &[0, 3, 4, 6, 7, 8, 11, 12],
        operator_flag: true,
    },
    command! {
        Exec, ["exec"], "runner", Write, Local,
        "Run one headless agent turn (framework runners only)";
        args: &[
            arg!("key", ["--key"], String, "resumable step key", metavar: Some("K")),
            arg!("prompt_file", ["--prompt-file"], Path, "prompt from a file", metavar: Some("F"), group: Some("prompt")),
            arg!("prompt", ["--prompt"], String, "prompt text", metavar: Some("T"), group: Some("prompt")),
            arg!("access", ["--access"], Enum, "read or write", choices: Some(&["read", "write"])),
            arg!("runtime", ["--runtime"], String, "agent runtime", dynamic_choices: Some("runtimes"), metavar: Some("R")),
            arg!("provider", ["--provider"], String, "custom provider id", metavar: Some("ID")),
            arg!("model", ["--model"], String, "model id", dynamic_choices: Some("models"), metavar: Some("M")),
            arg!("effort", ["--effort"], String, "effort level", metavar: Some("E")),
            arg!("last_message", ["--last-message"], Path, "write the final message here", metavar: Some("F")),
            arg!("again", ["--again"], Bool, "re-run a finished key", group: Some("attempt")),
            arg!("recover_only", ["--recover-only"], String, "recover a structured turn from this launch without resubmitting", metavar: Some("LAUNCH"), group: Some("attempt")),
        ],
        host_flag: HostFlag::None,
        dry_run: true,
        agent_safe: false,
        exits: &[0, 4, 5, 6, 7],
        required_groups: &["prompt"],
    },
    command! {
        Hook, ["hook"], "internal", Write, Local,
        "Runtime hook or statusline entry (native stdin and stdout)";
        args: &[
            arg!("runtime", [], String, "runtime", required: true, choices: Some(&["claude", "stub"])),
            arg!("event", [], String, "native event name", required: true),
            arg!(
                "statusline_command", ["--statusline-command"], String,
                "original statusline shell command (StatusLine only)", metavar: Some("COMMAND"),
            ),
        ],
        host_flag: HostFlag::None,
        dry_run: true,
        envelope: false,
        internal: true,
        reads_stdin: true,
    },
    command! {
        Tick, ["tick"], "internal", Write, Local,
        "One health tick";
        args: &[
            arg!("fast", ["--fast"], Bool, "the 60-second fast tick"),
        ],
        host_flag: HostFlag::None,
        dry_run: true,
        internal: true,
    },
    command! {
        InternalClear, ["_clear"], "internal", Write, Local,
        "Clear watcher for one unit";
        args: &[
            arg!("unit", [], String, "unit name", required: true),
        ],
        host_flag: HostFlag::None,
        dry_run: true,
        internal: true,
    },
    command! {
        InternalFinish, ["_finish"], "internal", Write, Local,
        "Record a oneshot unit's finish";
        args: &[
            arg!("unit", [], String, "unit name", required: true),
        ],
        host_flag: HostFlag::None,
        dry_run: true,
        internal: true,
    },
    command! {
        InternalLaneDone, ["_lane-done"], "internal", Write, Local,
        "Queue remote lane completions for their owner";
        args: &[
            arg!("target", [], String, "owner unit ID", required: true),
        ],
        host_flag: HostFlag::None,
        internal: true,
        reads_stdin: true,
    },
    command! {
        InternalRehydrate, ["_rehydrate"], "internal", Write, Local,
        "Rebuild dependencies in a workspace";
        args: &[
            arg!("dir", [], Path, "workspace root", required: true),
        ],
        host_flag: HostFlag::None,
        dry_run: true,
        internal: true,
    },
    command! {
        InternalHostApply, ["_host", "apply"], "internal", Write, Local,
        "Apply host.json pushed on stdin";
        host_flag: HostFlag::None,
        dry_run: true,
        agent_safe: false,
        exits: &[0, 6],
        internal: true,
        reads_stdin: true,
    },
    command! {
        InternalUpload, ["_upload"], "internal", Write, Local,
        "Extract an upload tar stream from stdin into uploads/";
        host_flag: HostFlag::None,
        dry_run: true,
        exits: &[0, 6],
        internal: true,
        reads_stdin: true,
    },
    command! {
        InternalMoveCheckSource, ["_move", "check-source"], "internal", Write, Local,
        "Move host op: check-source";
        args: &[
            arg!("id", [], String, "move id", required: true),
            arg!("rest", [], String, "op arguments", nargs: Some("*")),
        ],
        host_flag: HostFlag::None,
        dry_run: true,
        defaults: &[("op", DefaultValue::String("check-source"))],
        internal: true,
        reads_stdin: true,
    },
    command! {
        InternalMoveCheckDest, ["_move", "check-dest"], "internal", Write, Local,
        "Move host op: check-dest";
        args: &[
            arg!("id", [], String, "move id", required: true),
            arg!("rest", [], String, "op arguments", nargs: Some("*")),
        ],
        host_flag: HostFlag::None,
        defaults: &[("op", DefaultValue::String("check-dest"))],
        internal: true,
        reads_stdin: true,
    },
    command! {
        InternalMoveReserve, ["_move", "reserve"], "internal", Write, Local,
        "Move host op: reserve";
        args: &[
            arg!("id", [], String, "move id", required: true),
            arg!("rest", [], String, "op arguments", nargs: Some("*")),
        ],
        host_flag: HostFlag::None,
        defaults: &[("op", DefaultValue::String("reserve"))],
        internal: true,
        reads_stdin: true,
    },
    command! {
        InternalMoveExport, ["_move", "export"], "internal", Write, Local,
        "Move host op: export";
        args: &[
            arg!("id", [], String, "move id", required: true),
            arg!("rest", [], String, "op arguments", nargs: Some("*")),
        ],
        host_flag: HostFlag::None,
        defaults: &[("op", DefaultValue::String("export"))],
        internal: true,
        reads_stdin: true,
    },
    command! {
        InternalMoveSend, ["_move", "send"], "internal", Write, Local,
        "Move host op: send";
        args: &[
            arg!("id", [], String, "move id", required: true),
            arg!("rest", [], String, "op arguments", nargs: Some("*")),
        ],
        host_flag: HostFlag::None,
        defaults: &[("op", DefaultValue::String("send"))],
        envelope: false,
        internal: true,
    },
    command! {
        InternalMoveRecv, ["_move", "recv"], "internal", Write, Local,
        "Move host op: recv";
        args: &[
            arg!("id", [], String, "move id", required: true),
            arg!("rest", [], String, "op arguments", nargs: Some("*")),
        ],
        host_flag: HostFlag::None,
        defaults: &[("op", DefaultValue::String("recv"))],
        internal: true,
        reads_stdin: true,
    },
    command! {
        InternalMovePrepare, ["_move", "prepare"], "internal", Write, Local,
        "Move host op: prepare";
        args: &[
            arg!("id", [], String, "move id", required: true),
            arg!("rest", [], String, "op arguments", nargs: Some("*")),
        ],
        host_flag: HostFlag::None,
        defaults: &[("op", DefaultValue::String("prepare"))],
        internal: true,
        reads_stdin: true,
    },
    command! {
        InternalMoveFence, ["_move", "fence"], "internal", Write, Local,
        "Move host op: fence";
        args: &[
            arg!("id", [], String, "move id", required: true),
            arg!("rest", [], String, "op arguments", nargs: Some("*")),
        ],
        host_flag: HostFlag::None,
        defaults: &[("op", DefaultValue::String("fence"))],
        internal: true,
        reads_stdin: true,
    },
    command! {
        InternalMoveCommit, ["_move", "commit"], "internal", Write, Local,
        "Move host op: commit";
        args: &[
            arg!("id", [], String, "move id", required: true),
            arg!("rest", [], String, "op arguments", nargs: Some("*")),
        ],
        host_flag: HostFlag::None,
        defaults: &[("op", DefaultValue::String("commit"))],
        internal: true,
        reads_stdin: true,
    },
    command! {
        InternalMoveRelease, ["_move", "release"], "internal", Write, Local,
        "Move host op: release";
        args: &[
            arg!("id", [], String, "move id", required: true),
            arg!("rest", [], String, "op arguments", nargs: Some("*")),
        ],
        host_flag: HostFlag::None,
        defaults: &[("op", DefaultValue::String("release"))],
        internal: true,
        reads_stdin: true,
    },
    command! {
        InternalMoveFinalize, ["_move", "finalize"], "internal", Write, Local,
        "Move host op: finalize";
        args: &[
            arg!("id", [], String, "move id", required: true),
            arg!("rest", [], String, "op arguments", nargs: Some("*")),
        ],
        host_flag: HostFlag::None,
        defaults: &[("op", DefaultValue::String("finalize"))],
        internal: true,
        reads_stdin: true,
    },
    command! {
        InternalMoveAbort, ["_move", "abort"], "internal", Write, Local,
        "Move host op: abort";
        args: &[
            arg!("id", [], String, "move id", required: true),
            arg!("rest", [], String, "op arguments", nargs: Some("*")),
        ],
        host_flag: HostFlag::None,
        defaults: &[("op", DefaultValue::String("abort"))],
        internal: true,
        reads_stdin: true,
    },
    command! {
        InternalMoveRollback, ["_move", "rollback"], "internal", Write, Local,
        "Move host op: rollback";
        args: &[
            arg!("id", [], String, "move id", required: true),
            arg!("rest", [], String, "op arguments", nargs: Some("*")),
        ],
        host_flag: HostFlag::None,
        defaults: &[("op", DefaultValue::String("rollback"))],
        internal: true,
        reads_stdin: true,
    },
    command! {
        InternalMoveCancel, ["_move", "cancel"], "internal", Write, Local,
        "Move host op: cancel";
        args: &[
            arg!("id", [], String, "move id", required: true),
            arg!("rest", [], String, "op arguments", nargs: Some("*")),
        ],
        host_flag: HostFlag::None,
        defaults: &[("op", DefaultValue::String("cancel"))],
        internal: true,
        reads_stdin: true,
    },
    command! {
        InternalMoveShow, ["_move", "show"], "internal", Read, Local,
        "Move host op: show";
        args: &[
            arg!("id", [], String, "move id", required: true),
            arg!("rest", [], String, "op arguments", nargs: Some("*")),
        ],
        host_flag: HostFlag::None,
        defaults: &[("op", DefaultValue::String("show"))],
        internal: true,
        reads_stdin: true,
    },
    command! {
        InternalMoveUnits, ["_move", "units"], "internal", Read, Local,
        "Move host op: units";
        args: &[
            arg!("id", [], String, "move id", nargs: Some("?")),
            arg!("rest", [], String, "op arguments", nargs: Some("*")),
        ],
        host_flag: HostFlag::None,
        defaults: &[("op", DefaultValue::String("units"))],
        internal: true,
        reads_stdin: true,
    },
    command! {
        InternalMoveGc, ["_move", "gc"], "internal", Write, Local,
        "Move host op: gc";
        args: &[
            arg!("id", [], String, "move id", nargs: Some("?")),
            arg!("rest", [], String, "op arguments", nargs: Some("*")),
        ],
        host_flag: HostFlag::None,
        defaults: &[("op", DefaultValue::String("gc"))],
        internal: true,
        reads_stdin: true,
    },
    command! {
        InternalStubTui, ["_stub-tui"], "internal", Interactive, Local,
        "The scripted fake TUI (stub runtime; --emulate for test fakes)";
        args: &[
            arg!("emulate", ["--emulate"], Enum, "imitate a real CLI", choices: Some(&["claude", "codex", "antigravity"])),
        ],
        host_flag: HostFlag::None,
        dry_run: true,
        envelope: false,
        internal: true,
        passthrough: true,
    },
];
