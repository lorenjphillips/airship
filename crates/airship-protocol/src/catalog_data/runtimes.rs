use super::*;

pub(super) const SIGN_IN_STATUS: CommandSpec = command! {
    RuntimesSignInStatus, ["runtimes", "sign-in-status"], "models", Read, Fanout,
    "Check native sign-in and the current attempt on one host or all hosts";
    args: &[
        arg!("runtime", [], String, "runtime", required: true, dynamic_choices: Some("runtimes")),
        arg!("account", ["--account"], String, "account name (defaults to the host default for this runtime)", metavar: Some("NAME")),
    ],
    defaults: &[("aggregate_fields", DefaultValue::Strings(&["hosts"]))],
    output_schema: Some("sign-in"),
    exits: &[0, 4, 7, 8],
};

pub(super) const SIGN_IN: CommandSpec = command! {
    RuntimesSignIn, ["runtimes", "sign-in"], "models", Write, Fanout,
    "Start or repeat native sign-in on one host, or start missing sign-ins with --host all";
    args: &[
        arg!("runtime", [], String, "runtime", required: true, dynamic_choices: Some("runtimes")),
        arg!("account", ["--account"], String, "account name (defaults to the host default for this runtime)", metavar: Some("NAME")),
        arg!(
            "attempt", ["--attempt"], String,
            "single-host attempt returned by sign-in, required with --code or --cancel", metavar: Some("ID"),
        ),
        arg!(
            "code", ["--code"], String, "browser return code; sent only to the native login process",
            metavar: Some("CODE"), group: Some("operation"),
        ),
        arg!("cancel", ["--cancel"], Bool, "cancel the specified attempt", group: Some("operation")),
    ],
    dry_run: true,
    agent_safe: false,
    defaults: &[("aggregate_fields", DefaultValue::Strings(&["hosts"]))],
    output_schema: Some("sign-in"),
    exits: &[0, 4, 5, 6, 7, 8],
};

pub(super) const UPDATE: CommandSpec = command! {
    RuntimesUpdate, ["runtimes", "update"], "models", Write, Fanout,
    "Update runtime CLIs with their own updater and report old and new versions";
    args: &[
        arg!("runtime", [], String, "only this runtime", nargs: Some("?"), dynamic_choices: Some("runtimes")),
    ],
    dry_run: true,
    agent_safe: false,
    operator_only: true,
    defaults: &[("aggregate_fields", DefaultValue::Strings(&["updates"]))],
    exits: &[0, 4, 6, 7, 8],
};
