use serde::{Deserialize, Serialize};
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CommandId {
    #[serde(rename = "checkpoint ls")]
    CheckpointLs,
    #[serde(rename = "checkpoint capture")]
    CheckpointCapture,
    #[serde(rename = "checkpoint sync")]
    CheckpointSync,
    #[serde(rename = "checkpoint restore")]
    CheckpointRestore,
    #[serde(rename = "_checkpoint export")]
    InternalCheckpointExport,

    #[serde(rename = "guide")]
    Guide,
    #[serde(rename = "migrate check")]
    MigrateCheck,
    #[serde(rename = "migrate apply")]
    MigrateApply,
    #[serde(rename = "migrate status")]
    MigrateStatus,
    #[serde(rename = "migrate abort")]
    MigrateAbort,
    #[serde(rename = "service run")]
    ServiceRun,
    #[serde(rename = "service status")]
    ServiceStatus,
    #[serde(rename = "service ensure")]
    ServiceEnsure,
    #[serde(rename = "service stop")]
    ServiceStop,
    #[serde(rename = "operation show")]
    OperationShow,
    #[serde(rename = "operation ls")]
    OperationLs,
    #[serde(rename = "commands")]
    Commands,
    #[serde(rename = "unit-commands")]
    UnitCommands,
    #[serde(rename = "help")]
    Help,
    #[serde(rename = "schema")]
    Schema,
    #[serde(rename = "whoami")]
    Whoami,
    #[serde(rename = "version")]
    Version,
    #[serde(rename = "doctor")]
    Doctor,
    #[serde(rename = "init")]
    Init,
    #[serde(rename = "uninstall")]
    Uninstall,
    #[serde(rename = "tour")]
    Tour,
    #[serde(rename = "host setup-prompt")]
    HostSetupPrompt,
    #[serde(rename = "host propose")]
    HostPropose,
    #[serde(rename = "host approve")]
    HostApprove,
    #[serde(rename = "host add")]
    HostAdd,
    #[serde(rename = "host ls")]
    HostLs,
    #[serde(rename = "host show")]
    HostShow,
    #[serde(rename = "host check")]
    HostCheck,
    #[serde(rename = "host deploy")]
    HostDeploy,
    #[serde(rename = "host set")]
    HostSet,
    #[serde(rename = "host permissions")]
    HostPermissions,
    #[serde(rename = "host rm")]
    HostRm,
    #[serde(rename = "config get")]
    ConfigGet,
    #[serde(rename = "config set")]
    ConfigSet,
    #[serde(rename = "config unset")]
    ConfigUnset,
    #[serde(rename = "config push")]
    ConfigPush,
    #[serde(rename = "config validate")]
    ConfigValidate,
    #[serde(rename = "repo ls")]
    RepoLs,
    #[serde(rename = "folders")]
    Folders,
    #[serde(rename = "projects")]
    Projects,
    #[serde(rename = "launch-options")]
    LaunchOptions,
    #[serde(rename = "repo trust")]
    RepoTrust,
    #[serde(rename = "repo untrust")]
    RepoUntrust,
    #[serde(rename = "skill install")]
    SkillInstall,
    #[serde(rename = "server status")]
    ServerStatus,
    #[serde(rename = "server ensure")]
    ServerEnsure,
    #[serde(rename = "server rehost")]
    ServerRehost,
    #[serde(rename = "mobile serve")]
    MobileServe,
    #[serde(rename = "runtimes ls")]
    RuntimesLs,
    #[serde(rename = "runtimes sign-in-status")]
    RuntimesSignInStatus,
    #[serde(rename = "runtimes sign-in")]
    RuntimesSignIn,
    #[serde(rename = "runtimes update")]
    RuntimesUpdate,
    #[serde(rename = "accounts ls")]
    AccountsLs,
    #[serde(rename = "accounts add")]
    AccountsAdd,
    #[serde(rename = "accounts default")]
    AccountsDefault,
    #[serde(rename = "accounts rm")]
    AccountsRm,
    #[serde(rename = "accounts sign-in")]
    AccountsSignIn,
    #[serde(rename = "_sign-in")]
    InternalSignIn,
    InternalRuntimeHelper,
    #[serde(rename = "models ls")]
    ModelsLs,
    #[serde(rename = "models defaults")]
    ModelsDefaults,
    #[serde(rename = "models use")]
    ModelsUse,
    #[serde(rename = "models ctx")]
    ModelsCtx,
    #[serde(rename = "providers add")]
    ProvidersAdd,
    #[serde(rename = "providers ls")]
    ProvidersLs,
    #[serde(rename = "providers rm")]
    ProvidersRm,
    #[serde(rename = "providers key")]
    ProvidersKey,
    #[serde(rename = "providers test")]
    ProvidersTest,
    #[serde(rename = "providers models")]
    ProvidersModels,
    #[serde(rename = "_provider-exec")]
    InternalProviderExec,
    InternalProviderInUse,
    #[serde(rename = "tiers ls")]
    TiersLs,
    #[serde(rename = "tiers set")]
    TiersSet,
    #[serde(rename = "tiers rm")]
    TiersRm,
    #[serde(rename = "tiers role")]
    TiersRole,
    #[serde(rename = "role ls")]
    RoleLs,
    #[serde(rename = "framework ls")]
    FrameworkLs,
    #[serde(rename = "framework show")]
    FrameworkShow,
    #[serde(rename = "framework describe")]
    FrameworkDescribe,
    #[serde(rename = "framework use")]
    FrameworkUse,
    #[serde(rename = "framework new")]
    FrameworkNew,
    #[serde(rename = "framework eject")]
    FrameworkEject,
    #[serde(rename = "framework diff")]
    FrameworkDiff,
    #[serde(rename = "framework validate")]
    FrameworkValidate,
    #[serde(rename = "framework settings")]
    FrameworkSettings,
    #[serde(rename = "usage")]
    Usage,
    #[serde(rename = "status")]
    Status,
    #[serde(rename = "ls")]
    Ls,
    #[serde(rename = "show")]
    Show,
    #[serde(rename = "peek")]
    Peek,
    #[serde(rename = "transcript")]
    Transcript,
    #[serde(rename = "search")]
    Search,
    #[serde(rename = "wait")]
    Wait,
    #[serde(rename = "history ls")]
    HistoryLs,
    #[serde(rename = "decisions ls")]
    DecisionsLs,
    #[serde(rename = "decisions get")]
    DecisionsGet,
    #[serde(rename = "decisions resolve")]
    DecisionsResolve,
    #[serde(rename = "dialog")]
    Dialog,
    #[serde(rename = "start")]
    Start,
    #[serde(rename = "adopt")]
    Adopt,
    #[serde(rename = "release")]
    Release,
    #[serde(rename = "send")]
    Send,
    #[serde(rename = "interrupt")]
    Interrupt,
    #[serde(rename = "queue ls")]
    QueueLs,
    #[serde(rename = "queue cancel")]
    QueueCancel,
    #[serde(rename = "queue edit")]
    QueueEdit,
    #[serde(rename = "queue reorder")]
    QueueReorder,
    #[serde(rename = "upload")]
    Upload,
    #[serde(rename = "attach")]
    Attach,
    #[serde(rename = "stop")]
    Stop,
    #[serde(rename = "restart")]
    Restart,
    #[serde(rename = "refresh")]
    Refresh,
    #[serde(rename = "close")]
    Close,
    #[serde(rename = "rename")]
    Rename,
    #[serde(rename = "title")]
    Title,
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "set")]
    Set,
    #[serde(rename = "history resume")]
    HistoryResume,
    #[serde(rename = "history forget")]
    HistoryForget,
    #[serde(rename = "reap")]
    Reap,
    #[serde(rename = "lane")]
    Lane,
    #[serde(rename = "lane run")]
    LaneRun,
    #[serde(rename = "lane ls")]
    LaneLs,
    #[serde(rename = "lane stop")]
    LaneStop,
    #[serde(rename = "lane reap")]
    LaneReap,
    #[serde(rename = "ask")]
    Ask,
    #[serde(rename = "answer")]
    Answer,
    #[serde(rename = "move")]
    Move,
    #[serde(rename = "move check")]
    MoveCheck,
    #[serde(rename = "move ls")]
    MoveLs,
    #[serde(rename = "move show")]
    MoveShow,
    #[serde(rename = "move wait")]
    MoveWait,
    #[serde(rename = "move resume")]
    MoveResume,
    #[serde(rename = "move cancel")]
    MoveCancel,
    #[serde(rename = "move rollback")]
    MoveRollback,
    #[serde(rename = "evacuate")]
    Evacuate,
    #[serde(rename = "exec")]
    Exec,
    #[serde(rename = "hook")]
    Hook,
    #[serde(rename = "tick")]
    Tick,
    #[serde(rename = "_clear")]
    InternalClear,
    #[serde(rename = "_finish")]
    InternalFinish,
    #[serde(rename = "_lane-done")]
    InternalLaneDone,
    #[serde(rename = "_rehydrate")]
    InternalRehydrate,
    #[serde(rename = "_host apply")]
    InternalHostApply,
    #[serde(rename = "_upload")]
    InternalUpload,
    #[serde(rename = "_move check-source")]
    InternalMoveCheckSource,
    #[serde(rename = "_move check-dest")]
    InternalMoveCheckDest,
    #[serde(rename = "_move reserve")]
    InternalMoveReserve,
    #[serde(rename = "_move export")]
    InternalMoveExport,
    #[serde(rename = "_move send")]
    InternalMoveSend,
    #[serde(rename = "_move recv")]
    InternalMoveRecv,
    #[serde(rename = "_move prepare")]
    InternalMovePrepare,
    #[serde(rename = "_move fence")]
    InternalMoveFence,
    #[serde(rename = "_move commit")]
    InternalMoveCommit,
    #[serde(rename = "_move release")]
    InternalMoveRelease,
    #[serde(rename = "_move finalize")]
    InternalMoveFinalize,
    #[serde(rename = "_move abort")]
    InternalMoveAbort,
    #[serde(rename = "_move rollback")]
    InternalMoveRollback,
    #[serde(rename = "_move cancel")]
    InternalMoveCancel,
    #[serde(rename = "_move show")]
    InternalMoveShow,
    #[serde(rename = "_move units")]
    InternalMoveUnits,
    #[serde(rename = "_move gc")]
    InternalMoveGc,
    #[serde(rename = "_stub-tui")]
    InternalStubTui,
}
impl CommandId {
    pub const ALL: &[Self] = &[
        Self::CheckpointLs,
        Self::CheckpointCapture,
        Self::CheckpointSync,
        Self::CheckpointRestore,
        Self::InternalCheckpointExport,
        Self::Guide,
        Self::MigrateCheck,
        Self::MigrateApply,
        Self::MigrateStatus,
        Self::MigrateAbort,
        Self::ServiceRun,
        Self::ServiceStatus,
        Self::ServiceEnsure,
        Self::ServiceStop,
        Self::OperationShow,
        Self::OperationLs,
        Self::Commands,
        Self::UnitCommands,
        Self::Help,
        Self::Schema,
        Self::Whoami,
        Self::Version,
        Self::Doctor,
        Self::Init,
        Self::Uninstall,
        Self::Tour,
        Self::HostSetupPrompt,
        Self::HostPropose,
        Self::HostApprove,
        Self::HostAdd,
        Self::HostLs,
        Self::HostShow,
        Self::HostCheck,
        Self::HostDeploy,
        Self::HostSet,
        Self::HostPermissions,
        Self::HostRm,
        Self::ConfigGet,
        Self::ConfigSet,
        Self::ConfigUnset,
        Self::ConfigPush,
        Self::ConfigValidate,
        Self::RepoLs,
        Self::Folders,
        Self::Projects,
        Self::LaunchOptions,
        Self::RepoTrust,
        Self::RepoUntrust,
        Self::SkillInstall,
        Self::ServerStatus,
        Self::ServerEnsure,
        Self::ServerRehost,
        Self::MobileServe,
        Self::RuntimesLs,
        Self::RuntimesSignInStatus,
        Self::RuntimesSignIn,
        Self::RuntimesUpdate,
        Self::AccountsLs,
        Self::AccountsAdd,
        Self::AccountsDefault,
        Self::AccountsRm,
        Self::AccountsSignIn,
        Self::InternalSignIn,
        Self::InternalRuntimeHelper,
        Self::ModelsLs,
        Self::ModelsDefaults,
        Self::ModelsUse,
        Self::ModelsCtx,
        Self::ProvidersAdd,
        Self::ProvidersLs,
        Self::ProvidersRm,
        Self::ProvidersKey,
        Self::ProvidersTest,
        Self::ProvidersModels,
        Self::InternalProviderExec,
        Self::InternalProviderInUse,
        Self::TiersLs,
        Self::TiersSet,
        Self::TiersRm,
        Self::TiersRole,
        Self::RoleLs,
        Self::FrameworkLs,
        Self::FrameworkShow,
        Self::FrameworkDescribe,
        Self::FrameworkUse,
        Self::FrameworkNew,
        Self::FrameworkEject,
        Self::FrameworkDiff,
        Self::FrameworkValidate,
        Self::FrameworkSettings,
        Self::Usage,
        Self::Status,
        Self::Ls,
        Self::Show,
        Self::Peek,
        Self::Transcript,
        Self::Search,
        Self::Wait,
        Self::HistoryLs,
        Self::DecisionsLs,
        Self::DecisionsGet,
        Self::DecisionsResolve,
        Self::Dialog,
        Self::Start,
        Self::Adopt,
        Self::Release,
        Self::Send,
        Self::Interrupt,
        Self::QueueLs,
        Self::QueueCancel,
        Self::QueueEdit,
        Self::QueueReorder,
        Self::Upload,
        Self::Attach,
        Self::Stop,
        Self::Restart,
        Self::Refresh,
        Self::Close,
        Self::Title,
        Self::Rename,
        Self::Auto,
        Self::Set,
        Self::HistoryResume,
        Self::HistoryForget,
        Self::Reap,
        Self::Lane,
        Self::LaneRun,
        Self::LaneLs,
        Self::LaneStop,
        Self::LaneReap,
        Self::Ask,
        Self::Answer,
        Self::Move,
        Self::MoveCheck,
        Self::MoveLs,
        Self::MoveShow,
        Self::MoveWait,
        Self::MoveResume,
        Self::MoveCancel,
        Self::MoveRollback,
        Self::Evacuate,
        Self::Exec,
        Self::Hook,
        Self::Tick,
        Self::InternalClear,
        Self::InternalFinish,
        Self::InternalLaneDone,
        Self::InternalRehydrate,
        Self::InternalHostApply,
        Self::InternalUpload,
        Self::InternalMoveCheckSource,
        Self::InternalMoveCheckDest,
        Self::InternalMoveReserve,
        Self::InternalMoveExport,
        Self::InternalMoveSend,
        Self::InternalMoveRecv,
        Self::InternalMovePrepare,
        Self::InternalMoveFence,
        Self::InternalMoveCommit,
        Self::InternalMoveRelease,
        Self::InternalMoveFinalize,
        Self::InternalMoveAbort,
        Self::InternalMoveRollback,
        Self::InternalMoveCancel,
        Self::InternalMoveShow,
        Self::InternalMoveUnits,
        Self::InternalMoveGc,
        Self::InternalStubTui,
    ];
    pub const fn wire(self) -> &'static str {
        match self {
            Self::CheckpointLs => "checkpoint ls",
            Self::CheckpointCapture => "checkpoint capture",
            Self::CheckpointSync => "checkpoint sync",
            Self::CheckpointRestore => "checkpoint restore",
            Self::InternalCheckpointExport => "_checkpoint export",

            Self::Guide => "guide",
            Self::MigrateCheck => "migrate check",
            Self::MigrateApply => "migrate apply",
            Self::MigrateStatus => "migrate status",
            Self::MigrateAbort => "migrate abort",
            Self::ServiceRun => "service run",
            Self::ServiceStatus => "service status",
            Self::ServiceEnsure => "service ensure",
            Self::ServiceStop => "service stop",
            Self::OperationShow => "operation show",
            Self::OperationLs => "operation ls",
            Self::Commands => "commands",
            Self::UnitCommands => "unit-commands",
            Self::Help => "help",
            Self::Schema => "schema",
            Self::Whoami => "whoami",
            Self::Version => "version",
            Self::Doctor => "doctor",
            Self::Init => "init",
            Self::Uninstall => "uninstall",
            Self::Tour => "tour",
            Self::HostSetupPrompt => "host setup-prompt",
            Self::HostPropose => "host propose",
            Self::HostApprove => "host approve",
            Self::HostAdd => "host add",
            Self::HostLs => "host ls",
            Self::HostShow => "host show",
            Self::HostCheck => "host check",
            Self::HostDeploy => "host deploy",
            Self::HostSet => "host set",
            Self::HostPermissions => "host permissions",
            Self::HostRm => "host rm",
            Self::ConfigGet => "config get",
            Self::ConfigSet => "config set",
            Self::ConfigUnset => "config unset",
            Self::ConfigPush => "config push",
            Self::ConfigValidate => "config validate",
            Self::RepoLs => "repo ls",
            Self::Folders => "folders",
            Self::Projects => "projects",
            Self::LaunchOptions => "launch-options",
            Self::RepoTrust => "repo trust",
            Self::RepoUntrust => "repo untrust",
            Self::SkillInstall => "skill install",
            Self::ServerStatus => "server status",
            Self::ServerEnsure => "server ensure",
            Self::ServerRehost => "server rehost",
            Self::MobileServe => "mobile serve",
            Self::RuntimesLs => "runtimes ls",
            Self::RuntimesSignInStatus => "runtimes sign-in-status",
            Self::RuntimesSignIn => "runtimes sign-in",
            Self::RuntimesUpdate => "runtimes update",
            Self::AccountsLs => "accounts ls",
            Self::AccountsAdd => "accounts add",
            Self::AccountsDefault => "accounts default",
            Self::AccountsRm => "accounts rm",
            Self::AccountsSignIn => "accounts sign-in",
            Self::InternalSignIn => "_sign-in",
            Self::InternalRuntimeHelper => "_runtime-helper",
            Self::ModelsLs => "models ls",
            Self::ModelsDefaults => "models defaults",
            Self::ModelsUse => "models use",
            Self::ModelsCtx => "models ctx",
            Self::ProvidersAdd => "providers add",
            Self::ProvidersLs => "providers ls",
            Self::ProvidersRm => "providers rm",
            Self::ProvidersKey => "providers key",
            Self::ProvidersTest => "providers test",
            Self::ProvidersModels => "providers models",
            Self::InternalProviderExec => "_provider-exec",
            Self::InternalProviderInUse => "_provider-in-use",
            Self::TiersLs => "tiers ls",
            Self::TiersSet => "tiers set",
            Self::TiersRm => "tiers rm",
            Self::TiersRole => "tiers role",
            Self::RoleLs => "role ls",
            Self::FrameworkLs => "framework ls",
            Self::FrameworkShow => "framework show",
            Self::FrameworkDescribe => "framework describe",
            Self::FrameworkUse => "framework use",
            Self::FrameworkNew => "framework new",
            Self::FrameworkEject => "framework eject",
            Self::FrameworkDiff => "framework diff",
            Self::FrameworkValidate => "framework validate",
            Self::FrameworkSettings => "framework settings",
            Self::Usage => "usage",
            Self::Status => "status",
            Self::Ls => "ls",
            Self::Show => "show",
            Self::Peek => "peek",
            Self::Transcript => "transcript",
            Self::Search => "search",
            Self::Wait => "wait",
            Self::HistoryLs => "history ls",
            Self::DecisionsLs => "decisions ls",
            Self::DecisionsGet => "decisions get",
            Self::DecisionsResolve => "decisions resolve",
            Self::Dialog => "dialog",
            Self::Start => "start",
            Self::Adopt => "adopt",
            Self::Release => "release",
            Self::Send => "send",
            Self::Interrupt => "interrupt",
            Self::QueueLs => "queue ls",
            Self::QueueCancel => "queue cancel",
            Self::QueueEdit => "queue edit",
            Self::QueueReorder => "queue reorder",
            Self::Upload => "upload",
            Self::Attach => "attach",
            Self::Stop => "stop",
            Self::Restart => "restart",
            Self::Refresh => "refresh",
            Self::Close => "close",
            Self::Rename => "rename",
            Self::Title => "title",
            Self::Auto => "auto",
            Self::Set => "set",
            Self::HistoryResume => "history resume",
            Self::HistoryForget => "history forget",
            Self::Reap => "reap",
            Self::Lane => "lane",
            Self::LaneRun => "lane run",
            Self::LaneLs => "lane ls",
            Self::LaneStop => "lane stop",
            Self::LaneReap => "lane reap",
            Self::Ask => "ask",
            Self::Answer => "answer",
            Self::Move => "move",
            Self::MoveCheck => "move check",
            Self::MoveLs => "move ls",
            Self::MoveShow => "move show",
            Self::MoveWait => "move wait",
            Self::MoveResume => "move resume",
            Self::MoveCancel => "move cancel",
            Self::MoveRollback => "move rollback",
            Self::Evacuate => "evacuate",
            Self::Exec => "exec",
            Self::Hook => "hook",
            Self::Tick => "tick",
            Self::InternalClear => "_clear",
            Self::InternalFinish => "_finish",
            Self::InternalLaneDone => "_lane-done",
            Self::InternalRehydrate => "_rehydrate",
            Self::InternalHostApply => "_host apply",
            Self::InternalUpload => "_upload",
            Self::InternalMoveCheckSource => "_move check-source",
            Self::InternalMoveCheckDest => "_move check-dest",
            Self::InternalMoveReserve => "_move reserve",
            Self::InternalMoveExport => "_move export",
            Self::InternalMoveSend => "_move send",
            Self::InternalMoveRecv => "_move recv",
            Self::InternalMovePrepare => "_move prepare",
            Self::InternalMoveFence => "_move fence",
            Self::InternalMoveCommit => "_move commit",
            Self::InternalMoveRelease => "_move release",
            Self::InternalMoveFinalize => "_move finalize",
            Self::InternalMoveAbort => "_move abort",
            Self::InternalMoveRollback => "_move rollback",
            Self::InternalMoveCancel => "_move cancel",
            Self::InternalMoveShow => "_move show",
            Self::InternalMoveUnits => "_move units",
            Self::InternalMoveGc => "_move gc",
            Self::InternalStubTui => "_stub-tui",
        }
    }
}
