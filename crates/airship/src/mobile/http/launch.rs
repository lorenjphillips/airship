use super::*;

pub(super) const ENDPOINTS: &[Endpoint] = &[
    Endpoint {
        group: Some("framework-read"),
        ..Endpoint::base("GET", "/v1/roles", Operation::Controller(CommandId::RoleLs))
    },
    Endpoint {
        group: Some("framework-read"),
        ..Endpoint::base(
            "GET",
            "/v1/tiers",
            Operation::Controller(CommandId::TiersLs),
        )
    },
    Endpoint::launch_read(
        "/v1/launch-options",
        Operation::All(CommandId::LaunchOptions),
    ),
    Endpoint::launch_read("/v1/projects", Operation::All(CommandId::Projects)),
    Endpoint::launch_read("/v1/accounts", Operation::Accounts),
    Endpoint {
        group: Some("folders-read"),
        ..Endpoint::base("GET", "/v1/folders", Operation::Folders)
    },
];
