"""The template language (frameworks.md §8): `{{a.b}}`, `#if`/`#unless`/`#each`; strict.

- `{{a.b}}` substitutes, with no escaping. `None` renders as an empty string, a list as its
  items joined with ", ", a bool as `true`/`false`.
- `{{#if a.b}}…{{else}}…{{/if}}`, `{{#unless a.b}}…{{/unless}}`, `{{#each list}}…{{/each}}`.
  Inside `#each`, `this` is the current item; other names fall back to the enclosing scopes.
- A dotted path may also name a flat dotted key (`settings.merge.mode` finds
  `settings["merge.mode"]`).
- Strict: an unknown variable or a malformed block raises `framework_invalid`.
"""

from __future__ import annotations

import re
from typing import Any

from .. import errors


_TAG = re.compile(r"\{\{\s*([#/]?)\s*([A-Za-z_@][A-Za-z0-9_.@-]*)?\s*([A-Za-z0-9_.@-]*)\s*\}\}")
_MISSING = object()


def _fail(msg: str) -> errors.AirshipError:
    return errors.AirshipError("framework", f"template: {msg}", code="framework_invalid")


def _lookup_in(node: Any, parts: list[str]) -> Any:
    if not parts:
        return node
    if isinstance(node, dict):
        for j in range(len(parts), 0, -1):
            key = ".".join(parts[:j])
            if key in node:
                found = _lookup_in(node[key], parts[j:])
                if found is not _MISSING:
                    return found
        return _MISSING
    if isinstance(node, list) and parts[0].isdigit():
        i = int(parts[0])
        return _lookup_in(node[i], parts[1:]) if i < len(node) else _MISSING
    return _MISSING


def _lookup(scopes: list[Any], path: str) -> Any:
    parts = path.split(".")
    for scope in reversed(scopes):
        value = _lookup_in(scope, parts)
        if value is not _MISSING:
            return value
    raise _fail(f"unknown variable {{{{{path}}}}}")


def _text(value: Any) -> str:
    if value is None:
        return ""
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, (list, tuple)):
        return ", ".join(_text(v) for v in value)
    return str(value)


def _parse(template: str) -> list:
    """Template → nested node list: str | ("var", path) | (block, path, body, else_body)."""
    root: list = []
    stack: list[tuple[str, str, list, list | None]] = []
    cur = root
    pos = 0
    for m in _TAG.finditer(template):
        literal = template[pos:m.start()]
        if "{{" in literal or "}}" in literal:
            raise _fail("malformed template tag")
        cur.append(literal)
        pos = m.end()
        sigil, word, arg = m.group(1), m.group(2) or "", m.group(3)
        if sigil == "#":
            if word not in ("if", "unless", "each") or not arg:
                raise _fail(f"bad block tag {m.group(0)!r}")
            body: list = []
            stack.append((word, arg, body, None))
            cur = body
        elif sigil == "/":
            if not stack or stack[-1][0] != word:
                raise _fail(f"unexpected {m.group(0)!r}")
            kind, path, body, else_body = stack.pop()
            cur = stack[-1][3] if stack and stack[-1][3] is not None else (stack[-1][2] if stack else root)
            cur.append((kind, path, body, else_body))
        elif word == "else" and not arg:
            if not stack or stack[-1][0] == "each" or stack[-1][3] is not None:
                raise _fail("{{else}} outside #if/#unless")
            kind, path, body, _ = stack.pop()
            else_body = []
            stack.append((kind, path, body, else_body))
            cur = else_body
        elif word and not arg:
            cur.append(("var", word))
        else:
            raise _fail(f"bad tag {m.group(0)!r}")
    if stack:
        raise _fail(f"unclosed {{{{#{stack[-1][0]} {stack[-1][1]}}}}}")
    tail = template[pos:]
    if "{{" in tail or "}}" in tail:
        raise _fail("malformed template tag")
    cur.append(tail)
    return root


def _truthy(value: Any) -> bool:
    return bool(value) and value != "false"


def _emit(nodes: list, scopes: list[Any], out: list[str]) -> None:
    for node in nodes:
        if isinstance(node, str):
            out.append(node)
            continue
        kind = node[0]
        if kind == "var":
            out.append(_text(_lookup(scopes, node[1])))
            continue
        _, path, body, else_body = node
        value = _lookup(scopes, path)
        if kind == "each":
            if value is None:
                continue
            if isinstance(value, dict):
                value = list(value.values())
            if not isinstance(value, (list, tuple)):
                raise _fail(f"#each {path}: not a list")
            for item in value:
                _emit(body, scopes + [{"this": item}], out)
            continue
        hit = _truthy(value) if kind == "if" else not _truthy(value)
        if hit:
            _emit(body, scopes, out)
        elif else_body is not None:
            _emit(else_body, scopes, out)


def render(template: str, ctx: dict) -> str:
    """Render; an unknown variable raises framework_invalid."""
    out: list[str] = []
    _emit(_parse(template), [ctx], out)
    return "".join(out)
