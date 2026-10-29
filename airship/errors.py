"""Error kinds, exit codes and the `error.code` registry (cli.md §3).

Library code raises `AirshipError`; only `cli/main.py` turns it into an envelope and an exit code.
"""

from __future__ import annotations

from typing import Any

# kind -> exit code (00-architecture.md §8.2, cli.md §3.1). Stable within airship/v1.
EXIT: dict[str, int] = {
    "ok": 0,
    "internal": 1,
    "usage": 2,
    "no_capacity": 3,
    "not_found": 4,
    "not_ready": 5,
    "refused": 6,
    "unreachable": 7,
    "partial": 8,
    "ambiguous": 9,
    "rolled_back": 10,
    "frozen": 11,
    "release_pending": 12,
    "in_progress": 13,
    "framework": 14,
}

KIND_BY_EXIT: dict[int, str] = {v: k for k, v in EXIT.items()}

# kind -> every error.code of that kind (cli.md §3.2). Each code belongs to exactly one kind.
CODES: dict[str, tuple[str, ...]] = {
    "usage": (
        "bad_args", "confirmation_required", "operator_flag_required", "as_required",
        "invalid_effort", "invalid_ctx_limit", "invalid_name", "invalid_ref", "reserved_name",
        "field_too_long", "no_tty", "unknown_key", "invalid_value", "role_requires_reparent",
        "stub_disabled", "config_invalid", "config_version", "upload_source_missing", "invalid_provider",
        "attachment_source_missing", "attachment_type_unsupported", "attachment_range_invalid", "attachment_changed",
    ),
    "not_found": (
        "unit_not_found", "host_not_found", "pane_not_found", "decision_not_found",
        "move_not_found", "history_not_found", "role_not_found", "tier_not_found",
        "runtime_not_installed", "provider_not_found", "queue_message_not_found",
    ),
    "not_ready": (
        "busy", "dialog_open", "draft_in_input", "not_running", "not_submitted", "starting",
        "refreshing", "unit_moving", "decision_moving", "idle_timeout", "blocked_wait",
        "move_cancelled", "dialog_changed", "dialog_closed", "dialog_unconfirmed", "dialog_unanswerable", "timeout", "not_answered", "sign_in_changed",
        "queue_changed", "queue_delivering", "interrupt_timeout", "decision_delivery_unknown", "decision_not_unknown",
    ),
    "refused": (
        "operator_only", "lane_cannot_ask", "ask_cap", "ask_cap_host", "answer_forgery",
        "outbox_full", "not_managed", "not_adoptable", "permissions_exceed_host",
        "needs_unattended", "requirement_missing", "role_refused", "role_not_accepted",
        "preflight_failed", "single_host", "past_freeze", "nested_attach", "protected_key",
        "not_controller", "version_skew", "runtime_logged_out", "exec_outside_runner",
        "already_exists", "worktree_in_use", "already_answered", "no_refresh_cap", "host_has_units",
        "units_running", "upload_too_large", "sign_in_unsupported",
        "provider_unsupported", "provider_key_missing",
        "provider_secret_unavailable", "provider_in_use", "provider_request_failed", "provider_unavailable", "interrupt_unsupported", "attachment_too_large", "attachment_upload_failed",
        "attachments_unsupported", "attachment_images_unsupported",
        "mobile_unauthorized", "mobile_request_refused", "mobile_token_invalid",
    ),
    "no_capacity": ("no_capacity",),
    "unreachable": ("unreachable", "mobile_outcome_unknown"),
    "partial": ("partial", "stale_hosts"),
    "ambiguous": ("ambiguous",),
    "rolled_back": ("move_rolled_back",),
    "frozen": ("move_frozen",),
    "release_pending": ("move_release_pending",),
    "in_progress": ("move_in_progress", "move_lease_held"),
    "framework": (
        "framework_missing", "framework_invalid", "framework_incompatible",
        "framework_hook_failed", "framework_checks_failed",
    ),
    "internal": ("internal", "not_implemented"),
}

KIND_OF_CODE: dict[str, str] = {code: kind for kind, codes in CODES.items() for code in codes}

# Warning codes (warnings[]; never change the exit code).
WARNING_CODES: tuple[str, ...] = (
    "framework_missing", "framework_invalid", "framework_incompatible", "framework_changed",
    "repo_overlay_unpinned", "model_unverified", "effort_clamped", "permissions_degraded", "hooks_unavailable",
    "session_missing", "adoption_remain_on_exit", "adoption_wrapper",
    "policy_stale", "config_stale", "as_ignored", "unknown_config_key",
)

# The code used when a kind is raised without one. Kinds whose codes are all specific have no
# default: raising them without a code is a programming error.
DEFAULT_CODE: dict[str, str] = {
    "usage": "bad_args",
    "internal": "internal",
    "no_capacity": "no_capacity",
    "unreachable": "unreachable",
    "partial": "partial",
    "ambiguous": "ambiguous",
    "rolled_back": "move_rolled_back",
    "frozen": "move_frozen",
    "release_pending": "move_release_pending",
    "in_progress": "move_in_progress",
}


class AirshipError(Exception):
    """A definite, user-facing failure: one error kind (exit code) plus one registered code.

    `data` carries partial results for the kinds that keep them (partial, wait timeouts,
    move outcomes; cli.md §2.3). It is not part of `error` in the envelope.
    """

    def __init__(self, kind: str, message: str, *, code: str | None = None,
                 hint: str | None = None, details: dict[str, Any] | None = None,
                 data: Any = None) -> None:
        if kind not in EXIT or kind == "ok":
            raise ValueError(f"unknown error kind: {kind!r}")
        if code is None:
            if kind not in DEFAULT_CODE:
                raise ValueError(f"error kind {kind!r} needs an explicit code")
            code = DEFAULT_CODE[kind]
        if KIND_OF_CODE.get(code) != kind:
            raise ValueError(f"error code {code!r} is not registered under kind {kind!r}")
        super().__init__(message)
        self.kind = kind
        self.code = code
        self.message = message
        self.hint = hint
        self.details = dict(details or {})
        self.data = data

    @property
    def exit_code(self) -> int:
        return EXIT[self.kind]

    def to_json(self) -> dict[str, Any]:
        return {"kind": self.kind, "code": self.code, "message": self.message,
                "hint": self.hint, "details": self.details}

    @classmethod
    def from_json(cls, d: dict[str, Any], *, data: Any = None) -> "AirshipError":
        """Rebuild an error from an envelope's `error` object (e.g. a remote envelope)."""
        kind = d.get("kind") or "internal"
        code = d.get("code")
        if kind not in EXIT or kind == "ok":
            kind, code = "internal", "internal"
        if code is not None and KIND_OF_CODE.get(code) != kind:
            code = None if kind in DEFAULT_CODE else CODES[kind][0]
        return cls(kind, str(d.get("message") or ""), code=code, hint=d.get("hint"),
                   details=d.get("details") or {}, data=data)

    def __repr__(self) -> str:
        return f"AirshipError({self.kind!r}, {self.message!r}, code={self.code!r})"


def kind_for_code(code: str) -> str:
    """The kind a registered code belongs to; raises KeyError for an unknown code."""
    return KIND_OF_CODE[code]


def usage(message: str, code: str = "bad_args", *, hint: str | None = None,
          details: dict | None = None) -> AirshipError:
    return AirshipError("usage", message, code=code, hint=hint, details=details)


def not_found(message: str, code: str, *, hint: str | None = None,
              details: dict | None = None) -> AirshipError:
    return AirshipError("not_found", message, code=code, hint=hint, details=details)


def not_ready(message: str, code: str, *, hint: str | None = None,
              details: dict | None = None, data: Any = None) -> AirshipError:
    return AirshipError("not_ready", message, code=code, hint=hint, details=details, data=data)


def refused(message: str, code: str, *, hint: str | None = None,
            details: dict | None = None) -> AirshipError:
    return AirshipError("refused", message, code=code, hint=hint, details=details)


def no_capacity(message: str, *, hint: str | None = None,
                details: dict | None = None) -> AirshipError:
    return AirshipError("no_capacity", message, hint=hint, details=details)


def unreachable(message: str, *, hint: str | None = None,
                details: dict | None = None) -> AirshipError:
    return AirshipError("unreachable", message, hint=hint, details=details)


def ambiguous(message: str, matches: list[str], *, hint: str | None = None) -> AirshipError:
    return AirshipError("ambiguous", message, hint=hint, details={"matches": list(matches)})


def internal(message: str, *, code: str = "internal", hint: str | None = None,
             details: dict | None = None) -> AirshipError:
    return AirshipError("internal", message, code=code, hint=hint, details=details)


def not_implemented(what: str) -> AirshipError:
    return AirshipError("internal", f"{what} is not implemented", code="not_implemented")


def confirmation_required(message: str, phrase: str, *, details: dict | None = None) -> AirshipError:
    d = {"phrase": phrase}
    d.update(details or {})
    return AirshipError("usage", message, code="confirmation_required",
                        hint=f'add --confirm "{phrase}"', details=d)
