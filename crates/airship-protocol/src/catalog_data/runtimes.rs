use super::*;

pub(super) const SIGN_IN_STATUS: CommandSpec = command! {
    RuntimesSignInStatus, ["runtimes", "sign-in-status"], "models", Read, Remote,
    "Check native sign-in and the current attempt on a host";
    args: &[
        arg!("runtime", [], String, "runtime", required: true, dynamic_choices: Some("runtimes")),
        arg!("account", ["--account"], String, "account name (defaults to the host default for this runtime)", metavar: Some("NAME")),
    ],
    output_schema: Some("sign-in"),
    exits: &[0, 4, 7],
};

pub(super) const SIGN_IN: CommandSpec = command! {
    RuntimesSignIn, ["runtimes", "sign-in"], "models", Write, Remote,
    "Start or repeat native account sign-in on a host, or update its active attempt";
    args: &[
        arg!("runtime", [], String, "runtime", required: true, dynamic_choices: Some("runtimes")),
        arg!("account", ["--account"], String, "account name (defaults to the host default for this runtime)", metavar: Some("NAME")),
        arg!(
            "attempt", ["--attempt"], String,
            "attempt returned by sign-in; required with --code or --cancel", metavar: Some("ID"),
        ),
        arg!(
            "code", ["--code"], String, "browser return code; sent only to the native login process",
            metavar: Some("CODE"), group: Some("operation"),
        ),
        arg!("cancel", ["--cancel"], Bool, "cancel the specified attempt", group: Some("operation")),
    ],
    dry_run: true,
    agent_safe: false,
    output_schema: Some("sign-in"),
    exits: &[0, 4, 5, 6, 7],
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
