"""Contract tests (docs/spec/testing.md §2, 00-architecture.md §9).

- every catalog handler resolves to a callable `cmd_<x>(ctx, a)`;
- every frozen public signature matches tests/contract_signatures.json;
- the fakes satisfy the interfaces they stand in for;
- every module in the §7 package layout exists and no module is unlisted.

Regenerate the signature file after a deliberate change:
    python3 -m tests.test_contract --update
"""

from __future__ import annotations

import tests  # Bootstrap before airship imports.

import dataclasses
import importlib
import inspect
import json
import pkgutil
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

import airship  # noqa: E402
from airship import errors, util  # noqa: E402
from airship.cli import catalog  # noqa: E402
from airship.runtimes import base as rt_base  # noqa: E402
from tests.fakes import FakeClock, FakeProcs, FakeRuntime, FakeServer, FakeTransport  # noqa: E402

SIGNATURES_FILE = ROOT / "tests" / "contract_signatures.json"

# 00-architecture.md §7 (+ the subpackage __init__ files).
LAYOUT: frozenset[str] = frozenset({
    "airship.core.attachments", "airship.core.commands", "airship.core.queue", "airship.runtimes.commands",
    "airship.runtimes.claude.commands", "airship.runtimes.codex.commands",
    "airship", "airship.__main__", "airship.errors", "airship.paths", "airship.util",
    "airship.store", "airship.model", "airship.context", "airship.config", "airship.inventory",
    "airship.transport", "airship.host", "airship.host.tmux", "airship.host.server", "airship.host._context",
    "airship.host.procs", "airship.host.platform", "airship.host.scheduler", "airship.runtimes",
    "airship.runtimes.usage", "airship.runtimes.claude.usage", "airship.runtimes.claude.statusline", "airship.runtimes.codex.usage", "airship.core.usage",
    "airship.runtimes.setup", "airship.runtimes.base", "airship.runtimes.screen", "airship.runtimes.caps",
    "airship.runtimes.claude", "airship.runtimes.claude.adapter",
    "airship.runtimes.claude.dialogs", "airship.runtimes.claude.roster",
    "airship.runtimes.claude.session", "airship.runtimes.codex",
    "airship.runtimes.codex.adapter", "airship.runtimes.codex.dialogs",
    "airship.runtimes.codex.roster", "airship.runtimes.codex.session", "airship.runtimes.stub",
    "airship.runtimes.stub.adapter", "airship.runtimes.stub.tui", "airship.repo",
    "airship.repo.git", "airship.repo.identity", "airship.repo.checkout",
    "airship.repo.worktree", "airship.framework", "airship.framework.model",
    "airship.framework.loader", "airship.framework.exec", "airship.framework.render",
    "airship.framework.roles", "airship.framework.tiers", "airship.core", "airship.core.state",
    "airship.core.units", "airship.core.oneshot", "airship.core.adopt", "airship.core.others",
    "airship.core.history", "airship.core.activity", "airship.core.status",
    "airship.core.placement", "airship.core.policy", "airship.core.permissions",
    "airship.core.models", "airship.core.decisions", "airship.core.delivery",
    "airship.core.hooks", "airship.core.refresh", "airship.core.tick", "airship.core.notify",
    "airship.core.uploads", "airship.core.transcript", "airship.core.search", "airship.host.filewatch",
    "airship.runtimes.transcript", "airship.runtimes.claude.transcript",
    "airship.runtimes.codex.transcript",
    "airship.moves", "airship.moves.api", "airship.moves.records", "airship.moves.checks",
    "airship.moves.facts", "airship.moves.workspace", "airship.moves.carry",
    "airship.moves.deps", "airship.moves.freeze", "airship.moves.hostops",
    "airship.moves.driver", "airship.moves.stream", "airship.moves.prompt",
    "airship.moves.evacuate", "airship.moves.gc", "airship.install", "airship.install.init",
    "airship.install.host_setup", "airship.install.doctor", "airship.install.uninstall", "airship.install.hosts",
    "airship.install.terminfo", "airship.install.skill", "airship.install.tour", "airship.cli", "airship.cli.catalog",
    "airship.cli.main", "airship.cli.envelope", "airship.cli.text", "airship.cli.guide", "airship.cli.mobile",
    "airship.data", "airship.secrets", "airship.core.providers", "airship.runtimes.codex.providers",
})


def _modules() -> list[str]:
    names = ["airship"]
    for m in pkgutil.walk_packages(airship.__path__, "airship."):
        if m.name != "airship.__main__":
            names.append(m.name)
    return sorted(names)


def _public(name: str) -> bool:
    return not name.startswith("_") or name.startswith("cmd__")


def _sig(obj) -> str:
    try:
        return str(inspect.signature(obj))
    except (TypeError, ValueError):
        return "<no signature>"


def public_signatures() -> dict[str, str]:
    """Every public function, class and method defined in the airship package."""
    out: dict[str, str] = {}
    for mod_name in _modules():
        mod = importlib.import_module(mod_name)
        for name, obj in sorted(vars(mod).items()):
            if not _public(name) or getattr(obj, "__module__", None) != mod_name:
                continue
            key = f"{mod_name}:{name}"
            if inspect.isfunction(obj):
                out[key] = _sig(obj)
            elif inspect.isclass(obj):
                is_protocol = getattr(obj, "_is_protocol", False)
                out[key] = "class Protocol" if is_protocol else f"class{_sig(obj)}"
                for mname, member in sorted(vars(obj).items()):
                    if mname.startswith("_") and mname != "__init__":
                        continue
                    if isinstance(member, property):
                        out[f"{key}.{mname}"] = "property"
                    elif isinstance(member, (classmethod, staticmethod)):
                        out[f"{key}.{mname}"] = _sig(getattr(obj, mname))
                    elif inspect.isfunction(member):
                        if mname == "__init__" and dataclasses.is_dataclass(obj):
                            continue
                        out[f"{key}.{mname}"] = _sig(member)
    return out


def _params(fn, drop_self: bool = False) -> list[tuple[str, object]]:
    ps = list(inspect.signature(fn).parameters.values())
    if drop_self and ps and ps[0].name == "self":
        ps = ps[1:]
    return [(p.name, p.kind) for p in ps]


class TestHandlers(unittest.TestCase):
    def test_every_handler_resolves(self):
        for spec in catalog.COMMANDS:
            mod_name, fn_name = spec.module_and_function()
            with self.subTest(command=spec.name):
                mod = importlib.import_module(mod_name)
                fn = getattr(mod, fn_name, None)
                self.assertTrue(callable(fn), f"{spec.handler} missing")
                self.assertEqual([p for p, _ in _params(fn)], ["ctx", "a"], spec.handler)
                self.assertTrue(fn_name.startswith("cmd_"), spec.handler)


class TestSignatures(unittest.TestCase):
    def test_frozen_signatures_match(self):
        frozen = json.loads(SIGNATURES_FILE.read_text())["signatures"]
        live = public_signatures()
        missing = sorted(k for k in frozen if k not in live)
        added = sorted(k for k in live if k not in frozen)
        changed = sorted(k for k in frozen if k in live and live[k] != frozen[k])
        msg = []
        if missing:
            msg.append("missing: " + ", ".join(missing[:20]))
        if added:
            msg.append("not frozen: " + ", ".join(added[:20]))
        for k in changed[:20]:
            msg.append(f"changed: {k}\n  frozen {frozen[k]}\n  live   {live[k]}")
        self.assertFalse(missing or added or changed, "\n".join(msg) +
                         "\n(deliberate? python3 -m tests.test_contract --update)")


ARCH_SPEC = ROOT / "docs" / "spec" / "00-architecture.md"


def spec_interfaces() -> list[tuple[str, str, list[str]]]:
    """(module, name, documented params) for every `name(args)` in the 00-architecture §7 tables."""
    import re
    text = ARCH_SPEC.read_text()
    sec = text[text.index("## 7. Package layout"):text.index("## 8. Cross-cutting")]
    out = []
    for modfile, iface in re.findall(r"^\| `([^`]+)` \| (.*) \|$", sec, re.M):
        if modfile.endswith("/"):
            continue
        mod = "airship." + modfile.removesuffix(".py").replace("/", ".").removesuffix(".__init__")
        for chunk in re.findall(r"`([^`]+)`", iface):
            for name, args in re.findall(r"([A-Za-z_][A-Za-z0-9_]*)\(([^()]*)\)", chunk):
                params = [p.strip().split("=")[0].strip() for p in args.split(",")]
                params = [p for p in params if re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", p)]
                out.append((mod, name, params))
    return out


class TestSpecInterfaces(unittest.TestCase):
    """Every function named in 00-architecture §7 exists with the documented parameter names."""

    def test_documented_functions_exist(self):
        rows = spec_interfaces()
        self.assertGreater(len(rows), 50)
        for mod_name, name, params in rows:
            with self.subTest(fn=f"{mod_name}.{name}"):
                mod = importlib.import_module(mod_name)
                obj = getattr(mod, name, None)
                if obj is None:
                    for cls in vars(mod).values():
                        if inspect.isclass(cls) and getattr(cls, "__module__", "") == mod_name \
                                and hasattr(cls, name):
                            obj = getattr(cls, name)
                            break
                self.assertIsNotNone(obj, "documented in 00-architecture §7 but missing")
                if not params or not callable(obj):
                    continue
                live = [p for p in inspect.signature(obj).parameters if p not in ("self", "cls")]
                self.assertEqual([p for p in live if p in params], params,
                                 f"documented ({', '.join(params)}), live ({', '.join(live)})")


class TestLayout(unittest.TestCase):
    def test_every_layout_module_exists(self):
        present = set(_modules()) | {"airship.__main__"}
        for name in LAYOUT:
            with self.subTest(module=name):
                self.assertIn(name, present)

    def test_no_unlisted_modules(self):
        for name in _modules():
            with self.subTest(module=name):
                self.assertIn(name, LAYOUT, "add new modules to the §7 layout first")


def _api(obj, names: list[str], drop_self: bool) -> dict[str, list]:
    out = {}
    for n in names:
        member = getattr(obj, n)
        out[n] = "property" if isinstance(inspect.getattr_static(obj, n), property) else \
            _params(member, drop_self=drop_self)
    return out


class TestFakes(unittest.TestCase):
    def test_fake_server_satisfies_server(self):
        from airship.host.tmux import Server
        names = [n for n, v in vars(Server).items() if not n.startswith("_")]
        self.assertGreaterEqual(len(names), 19)
        real = _api(Server, names, drop_self=True)
        fake = _api(FakeServer, names, drop_self=True)
        self.assertEqual(real, fake)
        self.assertEqual(_params(Server.__init__, True), _params(FakeServer.__init__, True))

    def test_fake_runtime_satisfies_runtime(self):
        rt = FakeRuntime()
        self.assertIsInstance(rt, rt_base.Runtime)
        for n in rt_base.PROTOCOL_METHODS:
            with self.subTest(method=n):
                self.assertEqual(_params(getattr(rt_base.Runtime, n), True),
                                 _params(getattr(FakeRuntime, n), True))
        for n in rt_base.PROTOCOL_ATTRS:
            self.assertTrue(hasattr(rt, n), n)

    def test_builtin_adapters_satisfy_runtime(self):
        from airship import runtimes
        for name in runtimes.names(include_stub=True):
            rt = runtimes.get(name)
            self.assertIsInstance(rt, rt_base.Runtime, name)
            for n in rt_base.PROTOCOL_METHODS:
                self.assertEqual(_params(getattr(rt_base.Runtime, n), True),
                                 _params(getattr(type(rt), n), True), f"{name}.{n}")

    def test_fake_transport_satisfies_transport(self):
        from airship import transport
        for n in ("call", "stream", "fanout", "pipe", "ssh_argv", "ping", "classify"):
            with self.subTest(fn=n):
                self.assertEqual(_params(getattr(transport, n)),
                                 _params(getattr(FakeTransport, n), True))

    def test_fake_procs_satisfies_procs(self):
        from airship.host import procs
        for n in ("proc_table", "proc_tree", "ancestors", "proc_cwds", "open_files",
                  "listening_ports", "kill_pids", "pid_alive", "arg_value"):
            with self.subTest(fn=n):
                self.assertEqual(_params(getattr(procs, n)), _params(getattr(FakeProcs, n), True))

    def test_fake_clock_satisfies_clock(self):
        for n in ("time", "monotonic", "sleep"):
            self.assertEqual(_params(getattr(util.Clock, n), True),
                             _params(getattr(FakeClock, n), True))


class TestErrorKinds(unittest.TestCase):
    def test_every_kind_has_an_exit(self):
        for kind in errors.CODES:
            self.assertIn(kind, errors.EXIT)
        self.assertEqual(set(errors.CODES), set(errors.EXIT) - {"ok"})

    def test_every_catalog_exit_is_a_known_code(self):
        known = set(errors.EXIT.values())
        for spec in catalog.COMMANDS:
            for code in spec.exits:
                self.assertIn(code, known, spec.name)


def _update() -> None:
    sigs = public_signatures()
    SIGNATURES_FILE.write_text(json.dumps({"version": 1, "signatures": sigs}, indent=1,
                                          sort_keys=True) + "\n")
    print(f"wrote {len(sigs)} signatures to {SIGNATURES_FILE}")


if __name__ == "__main__":
    if "--update" in sys.argv:
        _update()
    else:
        unittest.main()
