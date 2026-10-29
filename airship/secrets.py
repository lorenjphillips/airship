"""Host-local provider credentials; no credential-bearing argv or diagnostics."""
from __future__ import annotations

import base64
import hashlib
import html
import json
import os
import re
import sys
import stat
from functools import lru_cache
from urllib.parse import quote, quote_plus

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
        try:
            directory = os.open(paths.secrets_dir(), os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_NONBLOCK)
            try:
                directory_stat = os.fstat(directory)
                if directory_stat.st_uid != os.getuid() or stat.S_IMODE(directory_stat.st_mode) != 0o700:
                    raise OSError("unsafe secrets directory")
                descriptor = os.open(paths.provider_secret(provider).name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK,
                                     dir_fd=directory)
                try:
                    file_stat = os.fstat(descriptor)
                    if not stat.S_ISREG(file_stat.st_mode) or file_stat.st_uid != os.getuid() or stat.S_IMODE(file_stat.st_mode) != 0o600:
                        raise OSError("unsafe credential file")
                    data = os.read(descriptor, 16385)
                    if len(data) > 16384:
                        raise OSError("oversized credential file")
                    value = data.decode("utf-8")
                finally:
                    os.close(descriptor)
            finally:
                os.close(directory)
        except FileNotFoundError:
            value = ""
        except (OSError, UnicodeError):
            raise errors.refused("credential storage is unavailable or unsafe", "provider_secret_unavailable") from None
    if not value:
        raise errors.refused("provider key is missing on this host", "provider_key_missing",
                             hint=f"airship providers key {provider} --stdin")
    _values.add(value)
    return value


def set_(provider: str, value: str) -> None:
    validate_id(provider)
    if not isinstance(value, str) or not value or len(value.encode("utf-8")) > 16384 or any(ord(c) < 32 or ord(c) == 127 for c in value):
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


@lru_cache(maxsize=128)
def _encoded_forms(secret):
    encoded = secret.encode("utf-8")
    forms = {secret, quote(secret, safe=""), quote_plus(secret, safe=""), html.escape(secret),
             encoded.hex(), encoded.hex().upper(), encoded.decode("utf-8").encode("unicode_escape").decode("ascii")}
    for encoder in (base64.b64encode, base64.urlsafe_b64encode):
        value = encoder(encoded).decode("ascii")
        forms.update((value, value.rstrip("=")))
    for _ in range(3):
        forms.update(json.dumps(value, ensure_ascii=ascii_only)[1:-1]
                     for value in tuple(forms) for ascii_only in (True, False))
    return tuple(sorted(forms, key=len, reverse=True))


def redact(value):
    if isinstance(value, str):
        forms = {form for secret in tuple(_values) for form in _encoded_forms(secret)}
        for form in sorted(forms, key=len, reverse=True):
            value = value.replace(form, "[redacted]")
        return value
    if isinstance(value, (list, tuple)):
        return [redact(item) for item in value]
    if isinstance(value, dict):
        return {redact(key): redact(item) for key, item in value.items()}
    return value


def redact_line(line: str) -> str:
    try:
        value = json.loads(line)
    except (ValueError, TypeError):
        return redact(line)
    return json.dumps(redact(value), ensure_ascii=False, separators=(",", ":")) + ("\n" if line.endswith("\n") else "")


def remember(value: str) -> None:
    if value:
        _values.add(value)
