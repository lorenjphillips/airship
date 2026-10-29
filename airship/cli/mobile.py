"""Opt-in foreground HTTP adapter over the existing CLI, never a service.

Only a trusted HTTPS reverse proxy should reach this IPv4 loopback listener. HTTP parsing,
credentials and subprocess limits stay at L7; commands retain their own policy and envelopes.
The private runner seam permits protocol tests without runtimes, ssh or operator actions.
"""

from __future__ import annotations

import argparse
import hmac
import json
import os
import re
import secrets
import selectors
import signal
import socketserver
import stat
import subprocess
import threading
from collections.abc import Callable
from urllib.parse import parse_qsl, urlsplit

from .. import SCHEMA, errors, paths, store, util
from ..context import Ctx
from ..core import policy
from ..model import DECISION_ID_RE, HOST_ID_RE, UNIT_NAME_RE, Envelope
from . import catalog, envelope

_HEADER_LIMIT = 8192
_BODY_LIMIT = 32768
_TEXT_LIMIT = 16384
_OUTPUT_LIMIT = 2 * 1024 * 1024
_REQUEST_SECONDS = 5.0
_COMMAND_SECONDS = 45.0
_WORKERS = 4
_TOKEN_RE = re.compile(rb"[A-Za-z0-9_-]{43}\n?")
_HEADER_NAME = re.compile(r"[!#$%&'*+.^_`|~0-9A-Za-z-]+")
_ROUTES = {
    "/v1/status": ("GET", "status"),
    "/v1/decisions": ("GET", "decisions ls"),
    "/v1/peek": ("GET", "peek"),
    "/v1/send": ("POST", "send"),
    "/v1/answer": ("POST", "answer"),
}


class _RequestError(Exception):
    def __init__(self, status: int, error: errors.AirshipError):
        self.status, self.error = status, error


def _bad_request(status: int = 400) -> _RequestError:
    # Never reflect request paths, headers, credentials, bodies or parser exceptions.
    return _RequestError(status, errors.usage("invalid mobile request", "bad_args"))


def _refused_request() -> _RequestError:
    return _RequestError(403, errors.refused("mobile request refused", "mobile_request_refused"))


def _origin(value: str) -> str:
    try:
        if any(ord(c) <= 32 or ord(c) >= 127 for c in value) or "?" in value or "#" in value:
            raise ValueError
        parsed = urlsplit(value)
        if (parsed.scheme != "https" or not parsed.hostname or parsed.username is not None
                or parsed.password is not None or parsed.path not in ("", "/")
                or parsed.query or parsed.fragment or parsed.port == 0 or len(parsed.netloc) > 253
                or not re.fullmatch(r"[A-Za-z0-9.-]+(?::[0-9]{1,5})?", parsed.netloc)
                or any(not part or len(part) > 63 or part.startswith("-") or part.endswith("-")
                       for part in parsed.hostname.split("."))):
            raise ValueError
        authority = parsed.hostname.lower()
        if parsed.port not in (None, 443):
            authority += f":{parsed.port}"
        return "https://" + authority
    except (ValueError, TypeError):
        raise errors.usage("--https-origin needs an HTTPS origin with no path or credentials",
                           "invalid_value") from None


def _token() -> str:
    path = paths.mobile_token_file()
    paths.ensure_layout()
    with store.locked(store.lock_path(path)):
        if not path.exists() and not path.is_symlink():
            store.write_text(path, secrets.token_urlsafe(32) + "\n")
        try:
            fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
            with os.fdopen(fd, "rb") as source:
                info = os.fstat(source.fileno())
                if (not stat.S_ISREG(info.st_mode) or stat.S_IMODE(info.st_mode) != 0o600
                        or info.st_uid != os.getuid() or info.st_nlink != 1):
                    raise ValueError
                raw = source.read(64)
            if not _TOKEN_RE.fullmatch(raw):
                raise ValueError
            return raw.rstrip(b"\n").decode("ascii")
        except (OSError, ValueError):
            raise errors.refused("mobile token must be a private, owner-only regular file",
                                 "mobile_token_invalid",
                                 hint="stop the bridge, remove mobile.token, then restart to rotate it") from None


def _unknown() -> errors.AirshipError:
    return errors.AirshipError(
        "unreachable", "mobile command result is unknown; inspect state before sending again",
        code="mobile_outcome_unknown", details={"outcome": "unknown", "retry": False})


def _run_cli(argv: list[str]) -> Envelope:
    """One bounded child, closed stdin, discarded stderr; never retry a command."""
    child_env = dict(os.environ)
    child_env["AIRSHIP_CLIENT"] = "app"
    # Preserve identity hints and ancestry. Never manufacture an external/operator caller.
    process = None
    try:
        process = subprocess.Popen(
            [*paths.self_argv(), *argv], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL, env=child_env, start_new_session=True, close_fds=True)
        deadline = util.monotonic() + _COMMAND_SECONDS
        output = bytearray()
        assert process.stdout is not None
        with selectors.DefaultSelector() as selector:
            selector.register(process.stdout, selectors.EVENT_READ)
            while selector.get_map():
                remaining = deadline - util.monotonic()
                if remaining <= 0:
                    raise _unknown()
                for key, _ in selector.select(remaining):
                    part = os.read(key.fd, min(65536, _OUTPUT_LIMIT + 1 - len(output)))
                    if not part:
                        selector.unregister(key.fileobj)
                    else:
                        output.extend(part)
                        if len(output) > _OUTPUT_LIMIT:
                            raise _unknown()
        rc = process.wait(timeout=max(0.001, deadline - util.monotonic()))
        document = json.loads(output.decode("utf-8"), object_pairs_hook=_object,
                              parse_constant=_reject_constant)
        if util.schema_errors(catalog.load_schema("envelope"), document):
            raise _unknown()
        result = Envelope.from_json(document)
        if (type(result.ok) is not bool or result.exit_code != rc
                or (not result.ok and errors.KIND_OF_CODE.get((result.error or {}).get("code"))
                    != (result.error or {}).get("kind"))):
            raise _unknown()
        return result
    except errors.AirshipError:
        raise
    except (OSError, ValueError, TypeError, RecursionError, subprocess.TimeoutExpired):
        raise _unknown() from None
    finally:
        if process is not None:
            # Only this newly created process group, including children holding stdout open.
            if process.returncode is None:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            process.wait(timeout=5)
            if process.stdout is not None:
                process.stdout.close()


def _host(value: object) -> bool:
    return isinstance(value, str) and bool(HOST_ID_RE.fullmatch(value)) and value not in ("all", "auto")


def _target(value: object) -> str:
    if not isinstance(value, str) or value.count(":") != 1:
        raise _bad_request()
    host, unit = value.split(":")
    if not _host(host) or not UNIT_NAME_RE.fullmatch(unit):
        raise _bad_request()
    return value


def _text(value: object) -> str:
    if not isinstance(value, str) or not value.strip() or "\0" in value:
        raise _bad_request()
    try:
        if len(value.encode("utf-8")) > _TEXT_LIMIT:
            raise _bad_request(413)
    except UnicodeError:
        raise _bad_request() from None
    return value


def _object(pairs: list[tuple[str, object]]) -> dict:
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate key")
        result[key] = value
    return result


def _reject_constant(value: str):
    raise ValueError("non-JSON constant")


def _argv(path: str, query: str, body: bytes) -> list[str]:
    if path == "/v1/peek":
        try:
            if re.search(r"%(?![0-9A-Fa-f]{2})", query):
                raise ValueError
            pairs = parse_qsl(query, keep_blank_values=True, strict_parsing=True,
                              max_num_fields=1, encoding="utf-8", errors="strict")
        except (ValueError, UnicodeError):
            raise _bad_request() from None
        if len(pairs) != 1 or pairs[0][0] != "target":
            raise _bad_request()
        return ["peek", _target(pairs[0][1]), "--lines", "100", "--json"]
    if query:
        raise _bad_request()
    if path == "/v1/status":
        return ["status", "--host", "all", "--json"]
    if path == "/v1/decisions":
        return ["decisions", "ls", "--host", "all", "--json"]
    try:
        data = json.loads(body.decode("utf-8"), object_pairs_hook=_object,
                          parse_constant=_reject_constant)
    except (ValueError, UnicodeError, RecursionError):
        raise _bad_request() from None
    if not isinstance(data, dict):
        raise _bad_request()
    if path == "/v1/send" and set(data) == {"target", "text"}:
        return ["send", _target(data["target"]), "--queue", "--text=" + _text(data["text"]), "--json"]
    if (path == "/v1/answer" and set(data) == {"host", "id", "text"}
            and _host(data["host"]) and isinstance(data["id"], str)
            and DECISION_ID_RE.fullmatch(data["id"])):
        return ["answer", data["id"], "--host", data["host"], "--operator",
                "--text=" + _text(data["text"]), "--json"]
    raise _bad_request()


class _Server(socketserver.ThreadingMixIn, socketserver.TCPServer):
    allow_reuse_address = True
    request_queue_size = _WORKERS
    daemon_threads = False

    def __init__(self, port: int, origin: str, token: str, host: str,
                 runner: Callable[[list[str]], Envelope] = _run_cli):
        self._slots = threading.BoundedSemaphore(_WORKERS)
        self._token, self._host, self._runner = token, host, runner
        super().__init__(("127.0.0.1", port), _Handler)
        actual_port = self.server_address[1]
        self._hosts = {urlsplit(origin).netloc, f"127.0.0.1:{actual_port}", f"localhost:{actual_port}"}
        if urlsplit(origin).port is None:
            self._hosts.add(urlsplit(origin).netloc + ":443")

    def process_request(self, request, client_address):
        if not self._slots.acquire(blocking=False):
            self.shutdown_request(request)
            return
        try:
            super().process_request(request, client_address)
        except BaseException:
            self._slots.release()
            raise

    def process_request_thread(self, request, client_address):
        try:
            super().process_request_thread(request, client_address)
        finally:
            self._slots.release()

    def handle_error(self, request, client_address):
        # No HTTP access log or tracebacks: either can disclose request credentials/text.
        return None


class _Handler(socketserver.BaseRequestHandler):
    def handle(self):
        self._command = "mobile serve"
        try:
            status, result = self._request()
        except _RequestError as exc:
            status, result = exc.status, envelope.fail(self._command, self.server._host, exc.error)
        except (TimeoutError, UnicodeError, ValueError):
            status, result = 400, envelope.fail(self._command, self.server._host,
                                                errors.usage("invalid mobile request", "bad_args"))
        except errors.AirshipError as exc:
            status, result = 502, envelope.fail(self._command, self.server._host, exc)
        except Exception:
            status, result = 502, envelope.fail(self._command, self.server._host, _unknown())
        try:
            self._reply(status, result)
        except (OSError, ValueError):
            pass  # A disconnect after execution never causes a replay.

    def _receive(self, maximum: int) -> bytes:
        remaining = self._deadline - util.monotonic()
        if remaining <= 0:
            raise TimeoutError
        self.request.settimeout(remaining)
        part = self.request.recv(maximum)
        if not part:
            raise _bad_request()
        return part

    def _request(self) -> tuple[int, Envelope]:
        self._deadline = util.monotonic() + _REQUEST_SECONDS
        raw = bytearray()
        while b"\r\n\r\n" not in raw:
            if len(raw) >= _HEADER_LIMIT:
                raise _bad_request(431)
            raw.extend(self._receive(min(4096, _HEADER_LIMIT - len(raw))))
        head, _, pending = bytes(raw).partition(b"\r\n\r\n")
        lines = head.decode("ascii").split("\r\n")
        if len(lines) > 65:
            raise _bad_request(431)
        words = lines[0].split(" ")
        if (len(words) != 3 or words[2] not in ("HTTP/1.1", "HTTP/1.0")
                or not words[1].startswith("/") or words[1].startswith("//")
                or len(words[1]) > 2048 or "#" in words[1]):
            raise _bad_request()
        method, target, _ = words
        headers = {}
        for line in lines[1:]:
            name, sep, value = line.partition(":")
            if (not sep or not _HEADER_NAME.fullmatch(name)
                    or any(ord(c) < 32 and c != "\t" or ord(c) == 127 for c in value)):
                raise _bad_request()
            name = name.lower()
            if name in headers:
                raise _bad_request()
            headers[name] = value.strip(" \t")
        if "transfer-encoding" in headers or "content-encoding" in headers or "expect" in headers:
            raise _bad_request()
        if (headers.get("host", "").lower() not in self.server._hosts
                or "origin" in headers or any(name.startswith("sec-fetch-") for name in headers)):
            raise _refused_request()
        authorization = headers.get("authorization", "")
        expected = "Bearer " + self.server._token
        if not hmac.compare_digest(authorization.encode("ascii"), expected.encode("ascii")):
            raise _RequestError(401, errors.refused("bearer token required", "mobile_unauthorized"))
        path, separator, query = target.partition("?")
        if path not in _ROUTES:
            raise _bad_request(404)
        expected_method, self._command = _ROUTES[path]
        if method != expected_method:
            raise _bad_request(405)
        length = headers.get("content-length")
        if length is not None and not re.fullmatch(r"0|[1-9][0-9]{0,7}", length):
            raise _bad_request()
        size = int(length or "0")
        if size > _BODY_LIMIT:
            raise _bad_request(413)
        if method == "GET":
            if size or pending:
                raise _bad_request()
            body = b""
        else:
            if length is None:
                raise _bad_request(411)
            content_type = headers.get("content-type", "").lower()
            if not re.fullmatch(r"application/json(?:[ \t]*;[ \t]*charset=utf-8)?", content_type):
                raise _bad_request(415)
            body = bytearray(pending)
            while len(body) < size:
                body.extend(self._receive(size - len(body)))
            if len(body) != size:
                raise _bad_request()
            body = bytes(body)
        if separator and not query:
            raise _bad_request()
        args = _argv(path, query, body)
        result = self.server._runner(args)
        if not isinstance(result, Envelope) or result.schema != SCHEMA or result.command != self._command:
            raise _unknown()
        return 200, result

    def _reply(self, status: int, result: Envelope) -> None:
        body = envelope.dumps(result.to_json()).encode("utf-8") + b"\n"
        if len(body) > _OUTPUT_LIMIT:
            status = 502
            body = envelope.dumps(envelope.fail(self._command, self.server._host, _unknown()).to_json()).encode("utf-8")
        headers = (f"HTTP/1.1 {status} Response\r\nContent-Type: application/json; charset=utf-8\r\n"
                   f"Content-Length: {len(body)}\r\nCache-Control: no-store\r\n"
                   "X-Content-Type-Options: nosniff\r\nConnection: close\r\n")
        if status == 401:
            headers += "WWW-Authenticate: Bearer\r\n"
        self.request.settimeout(_REQUEST_SECONDS)
        self.request.sendall(headers.encode("ascii") + b"\r\n" + body)


def cmd_mobile_serve(ctx: Ctx, a: argparse.Namespace) -> dict:
    policy.require_operator(ctx, bool(a.operator))
    if ctx.forwarded:
        raise errors.refused("start the mobile bridge directly on the controller", "operator_only")
    origin = _origin(a.https_origin)
    if not 1 <= a.port <= 65535:
        raise errors.usage("--port must be between 1 and 65535", "invalid_value")
    plan = {"bind": "127.0.0.1", "port": a.port, "https_origin": origin,
            "token_file": str(paths.mobile_token_file()), "foreground": True}
    if ctx.dry_run:
        return plan
    credential = _token()
    try:
        server = _Server(a.port, origin, credential, ctx.host_id)
    except OSError:
        raise errors.unreachable("cannot bind the mobile bridge to its loopback port") from None
    previous = None
    if threading.current_thread() is threading.main_thread():
        def terminate(signum, frame):
            raise KeyboardInterrupt
        previous = signal.signal(signal.SIGTERM, terminate)
    try:
        with server:
            policy.audit(ctx, ctx.command, plan, "ok")
            ctx.emit({"type": "log", "msg": f"Mobile bridge listening on 127.0.0.1:{a.port}",
                      **plan})
            server.serve_forever(poll_interval=0.2)
    finally:
        if previous is not None:
            signal.signal(signal.SIGTERM, previous)
    return plan
