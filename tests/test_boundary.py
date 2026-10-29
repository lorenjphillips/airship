"""Boundary lint (00-architecture.md §7 layers and §10 rules 2, 5 and 8).

1. Layering: a module imports only from its own layer or lower ones; core reaches moves only
   through `airship.moves.api`, imported lazily (inside a function).
2. Core is policy-free: identifiers and string literals (not docstrings or comments) in
   `airship/core`, `airship/runtimes`, `airship/moves` and `airship/repo` never name the default
   framework's roles, tiers or setting keys, `gh`, `ASSUMED` or `BLOCKED`.
3. Core never branches on a runtime name: no `"claude"`/`"codex"` literals in `core`, `moves`
   or `repo` (adapters and their registry live in `runtimes/`).
4. Library code never prints or exits (only `cli/main.py` and the entry points do).
5. Stdlib only: every import in `airship/` is the standard library or `airship` itself.
"""

from __future__ import annotations

import tests  # Bootstrap before airship imports.

import ast
import re
import sys
import unittest
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PKG = ROOT / "airship"

LAYERS: tuple[tuple[int, tuple[str, ...]], ...] = (
    (0, ("airship", "airship.errors", "airship.paths", "airship.util", "airship.store",
         "airship.model", "airship.context", "airship.secrets", "airship.data")),
    (1, ("airship.config", "airship.inventory", "airship.transport", "airship.host")),
    (2, ("airship.runtimes",)),
    (3, ("airship.repo",)),
    (4, ("airship.framework",)),
    (5, ("airship.core", "airship.moves")),
    (6, ("airship.install",)),
    (7, ("airship.cli",)),
)
ENTRY_POINTS = {"airship.__main__"}

POLICY_FREE_DIRS = ("core", "runtimes", "moves", "repo")
RUNTIME_FREE_DIRS = ("core", "moves", "repo")
# The default framework's own role and tier names (core roles orchestrator/lane/agent are core
# vocabulary; the tier name `max` is also a runtime effort level, so adapters may use it).
FRAMEWORK_ROLES = {"build", "review", "resolve", "gate"}
FRAMEWORK_TIERS = {"fast", "balanced", "best"}
FRAMEWORK_SETTING_KEYS = (
    "merge.mode", "merge.method", "slice.max_lines", "slice.stacking",
    "review.skip_below_lines", "review.post_as", "gate.command", "gate.every_merges",
    "gate.every_hours", "gate.host_tags", "labels.owner_prefix", "labels.light", "tests.allow",
    "tick.idle_minutes", "tick.idle_minutes_with_lanes", "tick.stall_hours",
    "tick.nudge_gap_minutes",
)
FORBIDDEN_WORDS = {"gh": re.compile(r"(?<![\w-])gh(?![\w-])"),
                   "ASSUMED": re.compile(r"\bASSUMED\b"), "BLOCKED": re.compile(r"\bBLOCKED\b")}
RUNTIME_NAMES = {"claude", "codex"}
MAY_PRINT = {"airship/cli/main.py", "airship/runtimes/stub/tui.py", "airship/__main__.py"}


@dataclass
class Violation:
    path: str
    line: int
    rule: str
    detail: str

    def __str__(self) -> str:
        return f"{self.path}:{self.line}: {self.rule}: {self.detail}"


def module_name(path: Path) -> str:
    rel = path.relative_to(ROOT).with_suffix("")
    parts = list(rel.parts)
    if parts[-1] == "__init__":
        parts = parts[:-1]
    return ".".join(parts)


def layer_of(mod: str) -> int | None:
    best: tuple[int, int] | None = None
    for layer, prefixes in LAYERS:
        for p in prefixes:
            if mod == p or mod.startswith(p + "."):
                if best is None or len(p) > best[1]:
                    best = (layer, len(p))
    return best[0] if best else None


def _docstring_nodes(tree: ast.AST) -> set[int]:
    ids: set[int] = set()
    for node in ast.walk(tree):
        if isinstance(node, (ast.Module, ast.ClassDef, ast.FunctionDef, ast.AsyncFunctionDef)):
            body = getattr(node, "body", [])
            if body and isinstance(body[0], ast.Expr) and isinstance(body[0].value, ast.Constant) \
                    and isinstance(body[0].value.value, str):
                ids.add(id(body[0].value))
    return ids


def _imports(tree: ast.AST, mod: str, is_pkg: bool) -> list[tuple[str, int, bool, bool]]:
    """(imported module, line, inside a function, under TYPE_CHECKING)."""
    out: list[tuple[str, int, bool, bool]] = []

    def visit(node: ast.AST, in_func: bool, in_tc: bool) -> None:
        for child in ast.iter_child_nodes(node):
            f = in_func or isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda))
            tc = in_tc
            if isinstance(child, ast.If) and "TYPE_CHECKING" in ast.unparse(child.test):
                tc = True
            if isinstance(child, ast.Import):
                for a in child.names:
                    out.append((a.name, child.lineno, f, tc))
            elif isinstance(child, ast.ImportFrom):
                if child.level:
                    base = mod.split(".") if is_pkg else mod.split(".")[:-1]
                    base = base[: len(base) - (child.level - 1)]
                    target = ".".join(base + ([child.module] if child.module else []))
                else:
                    target = child.module or ""
                if child.module is None or child.level and not child.module:
                    for a in child.names:
                        out.append((f"{target}.{a.name}", child.lineno, f, tc))
                else:
                    out.append((target, child.lineno, f, tc))
                    for a in child.names:
                        out.append((f"{target}.{a.name}", child.lineno, f, tc))
            visit(child, f, tc)

    visit(tree, False, False)
    return out


def _resolve_module(name: str) -> str | None:
    """The longest prefix of `name` that is an airship module or package."""
    parts = name.split(".")
    while parts:
        cand = ".".join(parts)
        p = ROOT.joinpath(*parts)
        if p.with_suffix(".py").is_file() or (p / "__init__.py").is_file():
            return cand
        parts.pop()
    return None


def check_layers(path: Path, tree: ast.AST) -> list[Violation]:
    mod = module_name(path)
    if mod in ENTRY_POINTS:
        return []
    mine = layer_of(mod)
    rel = str(path.relative_to(ROOT))
    out: list[Violation] = []
    for name, line, in_func, _tc in _imports(tree, mod, path.name == "__init__.py"):
        if not name.startswith("airship"):
            continue
        target = _resolve_module(name)
        if target is None or target == mod:
            continue
        theirs = layer_of(target)
        if mine is None or theirs is None:
            continue
        if theirs > mine:
            out.append(Violation(rel, line, "layering", f"L{mine} {mod} imports L{theirs} {target}"))
        if mod.startswith("airship.core") and target.startswith("airship.moves"):
            if target != "airship.moves.api" and target != "airship.moves":
                out.append(Violation(rel, line, "moves-api", f"core imports {target}; use moves.api"))
            elif not in_func:
                out.append(Violation(rel, line, "moves-api", "core must import moves.api lazily"))
    return out


def _identifiers(tree: ast.AST) -> list[tuple[str, int]]:
    out: list[tuple[str, int]] = []
    for node in ast.walk(tree):
        if isinstance(node, ast.Name):
            out.append((node.id, node.lineno))
        elif isinstance(node, ast.Attribute):
            out.append((node.attr, node.lineno))
        elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            out.append((node.name, node.lineno))
        elif isinstance(node, ast.arg):
            out.append((node.arg, node.lineno))
        elif isinstance(node, ast.keyword) and node.arg:
            out.append((node.arg, getattr(node, "lineno", 0)))
        elif isinstance(node, ast.alias):
            out.append(((node.asname or node.name).split(".")[-1], getattr(node, "lineno", 0)))
    return out


def _literals(tree: ast.AST) -> list[tuple[str, int]]:
    docs = _docstring_nodes(tree)
    return [(n.value, n.lineno) for n in ast.walk(tree)
            if isinstance(n, ast.Constant) and isinstance(n.value, str) and id(n) not in docs]


def check_policy_free(rel: str, tree: ast.AST) -> list[Violation]:
    out: list[Violation] = []
    for ident, line in _identifiers(tree):
        parts = set(ident.split("_"))
        for word in FORBIDDEN_WORDS:
            if ident == word or word in parts:
                out.append(Violation(rel, line, "policy-free", f"identifier {ident!r} names {word}"))
    for text, line in _literals(tree):
        low = text.strip().lower()
        if low in FRAMEWORK_ROLES:
            out.append(Violation(rel, line, "policy-free", f"literal names framework role {low!r}"))
        if low in FRAMEWORK_TIERS:
            out.append(Violation(rel, line, "policy-free", f"literal names framework tier {low!r}"))
        for key in FRAMEWORK_SETTING_KEYS:
            if key in text:
                out.append(Violation(rel, line, "policy-free", f"literal names setting {key!r}"))
        for word, rx in FORBIDDEN_WORDS.items():
            if rx.search(text):
                out.append(Violation(rel, line, "policy-free", f"literal names {word}"))
    return out


def check_runtime_free(rel: str, tree: ast.AST) -> list[Violation]:
    return [Violation(rel, line, "runtime-name", f"literal {text!r}; use the adapter or RuntimeCaps")
            for text, line in _literals(tree) if text.strip().lower() in RUNTIME_NAMES]


def check_no_print_exit(rel: str, tree: ast.AST) -> list[Violation]:
    if rel in MAY_PRINT:
        return []
    out: list[Violation] = []
    for node in ast.walk(tree):
        if not isinstance(node, ast.Call):
            continue
        f = node.func
        if isinstance(f, ast.Name) and f.id in ("print", "exit", "quit"):
            out.append(Violation(rel, node.lineno, "no-print-exit", f"{f.id}() in library code"))
        if isinstance(f, ast.Attribute) and f.attr in ("exit", "_exit") and \
                isinstance(f.value, ast.Name) and f.value.id in ("sys", "os"):
            out.append(Violation(rel, node.lineno, "no-print-exit",
                                 f"{f.value.id}.{f.attr}() in library code"))
    return out


def check_stdlib_only(path: Path, tree: ast.AST) -> list[Violation]:
    rel = str(path.relative_to(ROOT))
    out: list[Violation] = []
    allowed = set(sys.stdlib_module_names) | {"airship", "__future__"}
    for node in ast.walk(tree):
        names: list[str] = []
        if isinstance(node, ast.Import):
            names = [a.name for a in node.names]
        elif isinstance(node, ast.ImportFrom) and not node.level and node.module:
            names = [node.module]
        for n in names:
            if n.split(".")[0] not in allowed:
                out.append(Violation(rel, node.lineno, "stdlib-only", f"imports {n}"))
    return out


def lint(root: Path = PKG) -> list[Violation]:
    out: list[Violation] = []
    for path in sorted(root.rglob("*.py")):
        rel = str(path.relative_to(ROOT))
        tree = ast.parse(path.read_text(encoding="utf-8"), filename=rel)
        out += check_layers(path, tree)
        out += check_stdlib_only(path, tree)
        out += check_no_print_exit(rel, tree)
        sub = path.relative_to(root).parts[0] if len(path.relative_to(root).parts) > 1 else ""
        if sub in POLICY_FREE_DIRS:
            out += check_policy_free(rel, tree)
        if sub in RUNTIME_FREE_DIRS:
            out += check_runtime_free(rel, tree)
    return out


class TestBoundary(unittest.TestCase):
    def test_package_is_clean(self):
        violations = lint()
        self.assertEqual([str(v) for v in violations], [])


class TestLinter(unittest.TestCase):
    """The lint catches what it claims to (planted violations)."""

    def _policy(self, src: str) -> list[str]:
        return [v.detail for v in check_policy_free("airship/core/x.py", ast.parse(src))]

    def test_role_tier_and_settings_literals(self):
        self.assertTrue(self._policy("x = 'build'"))
        self.assertTrue(self._policy("if t == 'balanced': pass"))
        self.assertTrue(self._policy("k = 'merge.mode'"))
        self.assertFalse(self._policy("x = 'build the thing'"))
        self.assertFalse(self._policy("def resolve(ctx): pass"))  # spec-defined identifier

    def test_words(self):
        self.assertTrue(self._policy("argv = ['gh', 'pr', 'view']"))
        self.assertTrue(self._policy("s = 'gh pr merge'"))
        self.assertTrue(self._policy("ASSUMED = 1"))
        self.assertTrue(self._policy("tag = 'BLOCKED: need access'"))
        self.assertFalse(self._policy("s = 'high'"))
        self.assertFalse(self._policy("s = 'gh-pages-like'"))

    def test_docstrings_are_prose(self):
        self.assertFalse(self._policy('"""Mentions gh and BLOCKED: in prose."""\n'))
        self.assertFalse(self._policy('def f():\n    """build review gate"""\n'))

    def test_runtime_names(self):
        tree = ast.parse("if rt == 'claude': pass")
        self.assertTrue(check_runtime_free("airship/core/x.py", tree))
        self.assertFalse(check_runtime_free("airship/core/x.py", ast.parse("n = 'claude code'")))

    def test_print_and_exit(self):
        self.assertTrue(check_no_print_exit("airship/core/x.py", ast.parse("print('x')")))
        self.assertTrue(check_no_print_exit("airship/core/x.py", ast.parse("import sys\nsys.exit(1)")))
        self.assertFalse(check_no_print_exit("airship/cli/main.py", ast.parse("print('x')")))

    def test_layering(self):
        fake = PKG / "framework" / "x.py"
        bad = ast.parse("from ..core import units\n")
        self.assertTrue(check_layers(fake, bad))
        ok = ast.parse("from ..model import UnitSpec\n")
        self.assertFalse(check_layers(fake, ok))
        core = PKG / "core" / "x.py"
        self.assertTrue(check_layers(core, ast.parse("from ..moves import driver\n")))
        self.assertTrue(check_layers(core, ast.parse("from ..moves import api\n")))
        self.assertFalse(check_layers(core, ast.parse("def f():\n    from ..moves import api\n")))

    def test_stdlib_only(self):
        self.assertTrue(check_stdlib_only(PKG / "x.py", ast.parse("import requests\n")))
        self.assertFalse(check_stdlib_only(PKG / "x.py", ast.parse("import json, os.path\n")))


if __name__ == "__main__":
    unittest.main()
