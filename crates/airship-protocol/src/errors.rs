use serde::{Deserialize, Serialize};
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum ExitKind {
    Ok = 0,
    Internal = 1,
    Usage = 2,
    NoCapacity = 3,
    NotFound = 4,
    NotReady = 5,
    Refused = 6,
    Unreachable = 7,
    Partial = 8,
    Ambiguous = 9,
    RolledBack = 10,
    Frozen = 11,
    ReleasePending = 12,
    InProgress = 13,
    Framework = 14,
}
impl ExitKind {
    pub const fn code(self) -> u8 {
        self as u8
    }
}
#[derive(Clone, Copy, Debug)]
pub struct ErrorSpec {
    pub code: &'static str,
    pub kind: ExitKind,
}
pub const ERRORS: &[ErrorSpec] = &[
    ErrorSpec {
        code: "sign_out_failed",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "sign_out_unconfirmed",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "operation_not_found",
        kind: ExitKind::NotFound,
    },
    ErrorSpec {
        code: "service_stopping",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "queue_full",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "cursor_expired",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "resync_required",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "store_busy",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "caller_unverified",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "delegation_invalid",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "idempotency_conflict",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "migration_required",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "migration_blocked",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "store_version",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "hook_interpreter_missing",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "content_too_large",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "service_unavailable",
        kind: ExitKind::Unreachable,
    },
    ErrorSpec {
        code: "operation_outcome_unknown",
        kind: ExitKind::Unreachable,
    },
    ErrorSpec {
        code: "bad_args",
        kind: ExitKind::Usage,
    },
    ErrorSpec {
        code: "confirmation_required",
        kind: ExitKind::Usage,
    },
    ErrorSpec {
        code: "operator_flag_required",
        kind: ExitKind::Usage,
    },
    ErrorSpec {
        code: "as_required",
        kind: ExitKind::Usage,
    },
    ErrorSpec {
        code: "invalid_effort",
        kind: ExitKind::Usage,
    },
    ErrorSpec {
        code: "invalid_ctx_limit",
        kind: ExitKind::Usage,
    },
    ErrorSpec {
        code: "invalid_name",
        kind: ExitKind::Usage,
    },
    ErrorSpec {
        code: "invalid_ref",
        kind: ExitKind::Usage,
    },
    ErrorSpec {
        code: "reserved_name",
        kind: ExitKind::Usage,
    },
    ErrorSpec {
        code: "field_too_long",
        kind: ExitKind::Usage,
    },
    ErrorSpec {
        code: "no_tty",
        kind: ExitKind::Usage,
    },
    ErrorSpec {
        code: "unknown_key",
        kind: ExitKind::Usage,
    },
    ErrorSpec {
        code: "invalid_value",
        kind: ExitKind::Usage,
    },
    ErrorSpec {
        code: "role_requires_reparent",
        kind: ExitKind::Usage,
    },
    ErrorSpec {
        code: "stub_disabled",
        kind: ExitKind::Usage,
    },
    ErrorSpec {
        code: "config_invalid",
        kind: ExitKind::Usage,
    },
    ErrorSpec {
        code: "config_version",
        kind: ExitKind::Usage,
    },
    ErrorSpec {
        code: "upload_source_missing",
        kind: ExitKind::Usage,
    },
    ErrorSpec {
        code: "invalid_provider",
        kind: ExitKind::Usage,
    },
    ErrorSpec {
        code: "attachment_source_missing",
        kind: ExitKind::Usage,
    },
    ErrorSpec {
        code: "attachment_type_unsupported",
        kind: ExitKind::Usage,
    },
    ErrorSpec {
        code: "attachment_range_invalid",
        kind: ExitKind::Usage,
    },
    ErrorSpec {
        code: "attachment_changed",
        kind: ExitKind::Usage,
    },
    ErrorSpec {
        code: "unit_not_found",
        kind: ExitKind::NotFound,
    },
    ErrorSpec {
        code: "host_not_found",
        kind: ExitKind::NotFound,
    },
    ErrorSpec {
        code: "pane_not_found",
        kind: ExitKind::NotFound,
    },
    ErrorSpec {
        code: "decision_not_found",
        kind: ExitKind::NotFound,
    },
    ErrorSpec {
        code: "move_not_found",
        kind: ExitKind::NotFound,
    },
    ErrorSpec {
        code: "history_not_found",
        kind: ExitKind::NotFound,
    },
    ErrorSpec {
        code: "role_not_found",
        kind: ExitKind::NotFound,
    },
    ErrorSpec {
        code: "tier_not_found",
        kind: ExitKind::NotFound,
    },
    ErrorSpec {
        code: "unknown_account",
        kind: ExitKind::NotFound,
    },
    ErrorSpec {
        code: "runtime_not_installed",
        kind: ExitKind::NotFound,
    },
    ErrorSpec {
        code: "provider_not_found",
        kind: ExitKind::NotFound,
    },
    ErrorSpec {
        code: "queue_message_not_found",
        kind: ExitKind::NotFound,
    },
    ErrorSpec {
        code: "busy",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "dialog_open",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "draft_in_input",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "not_running",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "not_submitted",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "runtime_observation_unavailable",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "starting",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "refreshing",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "unit_moving",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "decision_moving",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "idle_timeout",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "blocked_wait",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "move_cancelled",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "dialog_changed",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "dialog_closed",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "dialog_unconfirmed",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "dialog_unanswerable",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "timeout",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "not_answered",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "sign_in_changed",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "queue_changed",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "queue_delivering",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "interrupt_timeout",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "decision_delivery_unknown",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "decision_not_unknown",
        kind: ExitKind::NotReady,
    },
    ErrorSpec {
        code: "operator_only",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "lane_cannot_ask",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "lane_cannot_receive",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "ask_cap",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "ask_cap_host",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "answer_forgery",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "outbox_full",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "not_managed",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "not_adoptable",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "permissions_exceed_host",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "needs_unattended",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "requirement_missing",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "role_refused",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "role_not_accepted",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "preflight_failed",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "single_host",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "past_freeze",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "nested_attach",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "protected_key",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "not_controller",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "version_skew",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "runtime_logged_out",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "exec_outside_runner",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "already_exists",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "worktree_in_use",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "already_answered",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "no_refresh_cap",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "host_has_units",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "units_running",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "upload_too_large",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "sign_in_unsupported",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "provider_unsupported",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "provider_key_missing",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "provider_secret_unavailable",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "provider_in_use",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "provider_request_failed",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "provider_unavailable",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "interrupt_unsupported",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "attachment_too_large",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "attachment_upload_failed",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "attachments_unsupported",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "attachment_images_unsupported",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "mobile_unauthorized",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "mobile_request_refused",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "mobile_token_invalid",
        kind: ExitKind::Refused,
    },
    ErrorSpec {
        code: "no_capacity",
        kind: ExitKind::NoCapacity,
    },
    ErrorSpec {
        code: "unreachable",
        kind: ExitKind::Unreachable,
    },
    ErrorSpec {
        code: "mobile_outcome_unknown",
        kind: ExitKind::Unreachable,
    },
    ErrorSpec {
        code: "partial",
        kind: ExitKind::Partial,
    },
    ErrorSpec {
        code: "stale_hosts",
        kind: ExitKind::Partial,
    },
    ErrorSpec {
        code: "ambiguous",
        kind: ExitKind::Ambiguous,
    },
    ErrorSpec {
        code: "move_rolled_back",
        kind: ExitKind::RolledBack,
    },
    ErrorSpec {
        code: "move_frozen",
        kind: ExitKind::Frozen,
    },
    ErrorSpec {
        code: "move_release_pending",
        kind: ExitKind::ReleasePending,
    },
    ErrorSpec {
        code: "move_in_progress",
        kind: ExitKind::InProgress,
    },
    ErrorSpec {
        code: "move_lease_held",
        kind: ExitKind::InProgress,
    },
    ErrorSpec {
        code: "framework_missing",
        kind: ExitKind::Framework,
    },
    ErrorSpec {
        code: "framework_invalid",
        kind: ExitKind::Framework,
    },
    ErrorSpec {
        code: "framework_incompatible",
        kind: ExitKind::Framework,
    },
    ErrorSpec {
        code: "framework_hook_failed",
        kind: ExitKind::Framework,
    },
    ErrorSpec {
        code: "framework_checks_failed",
        kind: ExitKind::Framework,
    },
    ErrorSpec {
        code: "internal",
        kind: ExitKind::Internal,
    },
    ErrorSpec {
        code: "not_implemented",
        kind: ExitKind::Internal,
    },
];
pub const WARNING_CODES: &[&str] = &[
    "framework_missing",
    "framework_invalid",
    "framework_incompatible",
    "framework_changed",
    "repo_overlay_unpinned",
    "model_unverified",
    "effort_clamped",
    "permissions_degraded",
    "hooks_unavailable",
    "session_missing",
    "adoption_remain_on_exit",
    "adoption_wrapper",
    "policy_stale",
    "config_stale",
    "as_ignored",
    "unknown_config_key",
];
pub fn kind_for_code(code: &str) -> Option<ExitKind> {
    ERRORS
        .iter()
        .find(|entry| entry.code == code)
        .map(|entry| entry.kind)
}
