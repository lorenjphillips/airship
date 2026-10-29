"""Host-local provider credentials; no credential-bearing argv or diagnostics."""
from __future__ import annotations

import hashlib
import os
import re
import sys

from . import errors, paths, store, util

_values: set[str] = set()


def validate_id(provider: str) -> str:
    if not isinstance(provider, str) or not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,31}", provider):
        raise errors.usage("provider id must contain lowercase letters, digits or hyphens", "invalid_provider")
    return provider


def _service():
    return "airship.providers." + hashlib.sha256(str(paths.home().resolve()).encode()).hexdigest()[:24]


def _security(argv, *, input=None):
    try:
        return util.run(["/usr/bin/security", *argv], input=input, timeout=5)
    except OSError:
        raise errors.refused("credential storage is unavailable", "provider_secret_unavailable") from None


def get(provider: str) -> str:
    validate_id(provider)
    if sys.platform == "darwin":
        result = _security(["find-generic-password", "-s", _service(), "-a", provider, "-w"])
        value = result.out.rstrip("\r\n") if result.ok else ""
    else:
        file = paths.provider_secret(provider)
        try:
            if file.is_symlink() or file.stat().st_mode & 0o077:
                raise errors.refused("provider credential must be a private regular file", "provider_secret_unavailable")
            value = file.read_text(encoding="utf-8")
        except FileNotFoundError:
            value = ""
        except OSError:
            raise errors.refused("credential storage is unavailable", "provider_secret_unavailable") from None
    if not value:
        raise errors.refused("provider key is missing on this host", "provider_key_missing",
                             hint=f"airship providers key {provider} --stdin")
    _values.add(value)
    return value


def set_(provider: str, value: str) -> None:
    validate_id(provider)
    if not isinstance(value, str) or not value or len(value) > 16384 or any(ord(c) < 32 or ord(c) == 127 for c in value):
        raise errors.usage("provide a nonempty, single-line API key on stdin", "invalid_provider")
    _values.add(value)
    if sys.platform == "darwin":
        arguments = ["add-generic-password", "-U", "-s", _service(), "-a", provider, "-w", value]
        command = " ".join('"' + item.replace("\\", "\\\\").replace('"', '\\"') + '"' for item in arguments)
        if len(command.encode("utf-8")) >= 4094:
            raise errors.usage("API key exceeds Keychain command input capacity", "invalid_provider")
        result = _security(["-i"], input=command + "\n")
        if not result.ok or "error:" in result.err.lower() or "failed" in result.err.lower():
            raise errors.refused("could not save provider key", "provider_secret_unavailable")
    else:
        directory = paths.secrets_dir()
        directory.mkdir(parents=True, exist_ok=True, mode=0o700)
        directory.chmod(0o700)
        with store.locked(store.lock_path(paths.provider_secret(provider))):
            store.write_bytes(paths.provider_secret(provider), value.encode("utf-8"), mode=0o600)


def remove(provider: str) -> None:
    validate_id(provider)
    if sys.platform == "darwin":
        result = _security(["delete-generic-password", "-s", _service(), "-a", provider])
        if result.rc not in (0, 44):
            raise errors.refused("could not remove provider key", "provider_secret_unavailable")
    else:
        with store.locked(store.lock_path(paths.provider_secret(provider))):
            paths.provider_secret(provider).unlink(missing_ok=True)


def available(provider: str) -> bool:
    try:
        get(provider)
        return True
    except errors.AirshipError:
        return False


def redact(value):
    if isinstance(value, str):
        for secret in sorted(_values, key=len, reverse=True):
            value = value.replace(secret, "[redacted]")
        return value
    if isinstance(value, list):
        return [redact(item) for item in value]
    if isinstance(value, dict):
        return {redact(key): redact(item) for key, item in value.items()}
    return value


def remember(value: str) -> None:
    if value:
        _values.add(value)
