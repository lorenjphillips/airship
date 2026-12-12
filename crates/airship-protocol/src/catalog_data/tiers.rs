use super::*;

pub(super) const LIST: CommandSpec = command! {
    TiersLs, ["tiers", "ls"], "models", Read, Local,
    "List effective tiers, ordered model options and role defaults";
    output_schema: Some("tiers"),
};

pub(super) const SET: CommandSpec = command! {
    TiersSet, ["tiers", "set"], "models", Write, Local,
    "Add or replace a tier. Omitted records from 'models use --tier' are deleted (units propose changes)";
    args: &[
        arg!("name", [], String, "tier name", required: true),
        arg!("definition", [], Json, "object with use, effort by runtime and ordered options [{runtime, model, provider?, effort?}]", required: true),
    ],
    host_flag: HostFlag::None, agent_safe: false, dry_run: true,
    output_schema: Some("config"), exits: &[0, 4, 6, 8],
};

pub(super) const REMOVE: CommandSpec = command! {
    TiersRm, ["tiers", "rm"], "models", Write, Local,
    "Remove a custom tier or restore a framework tier. This deletes its 'models use --tier' records (units propose changes)";
    args: &[arg!("name", [], String, "tier name", required: true, dynamic_choices: Some("tiers"))],
    host_flag: HostFlag::None, agent_safe: false, dry_run: true,
    output_schema: Some("config"), exits: &[0, 4, 6, 8],
};

pub(super) const ROLE: CommandSpec = command! {
    TiersRole, ["tiers", "role"], "models", Write, Local,
    "Set a role's default tier or omit the tier to reset it (units propose changes)";
    args: &[
        arg!("role", [], String, "role name", required: true, dynamic_choices: Some("roles")),
        arg!("tier", [], String, "tier name", nargs: Some("?"), dynamic_choices: Some("tiers")),
    ],
    host_flag: HostFlag::None, agent_safe: false, dry_run: true,
    output_schema: Some("config"), exits: &[0, 4, 6, 8],
};

pub(super) const ROLES: CommandSpec = command! {
    RoleLs, ["role", "ls"], "models", Read, Local,
    "The framework's roles";
    output_schema: Some("roles"),
};
