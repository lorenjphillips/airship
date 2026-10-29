"""Framework API 1 discovery, inheritance, validation and management."""
from __future__ import annotations

import base64
import copy
from contextlib import contextmanager
from contextvars import ContextVar
import io
import tarfile
import difflib
import hashlib
import json
import os
import re
import tempfile
from dataclasses import fields
from importlib import resources
from pathlib import Path
from typing import TYPE_CHECKING

from .. import VERSION, errors, paths, store, util
from ..model import Check, Report
from . import model as m
from .model import Framework

if TYPE_CHECKING:
    import argparse
    from ..context import Ctx

_PREVIEW_BUILTINS = ContextVar("preview_builtins", default=None)


@contextmanager
def _read_only_builtins():
    """Use packaged templates without installing/upgrading state (also in a zipapp)."""
    with resources.as_file(resources.files("airship.data").joinpath("frameworks")) as root:
        token = _PREVIEW_BUILTINS.set(root)
        try:
            yield
        finally:
            _PREVIEW_BUILTINS.reset(token)


_PATH_KEYS = {"run", "resolve", "prompt", "kickoff", "file", "exec", "dir", "request", "resume", "resume_note"}
_TOP = {"api", "name", "version", "summary", "requires_core", "extends", "requires", "settings", "ejected_from", *m.BLOCKS}


def _error(message, code="framework_invalid"):
    return errors.AirshipError("framework", message, code=code,
                               hint="airship framework validate; or airship framework use none")


def _raw(cfg):
    if hasattr(cfg, "raw"):
        from .. import config
        return config.resolved(cfg)
    return cfg or {}


def _read(path):
    try:
        value = json.loads(Path(path).read_text())
    except (OSError, ValueError, UnicodeError) as exc:
        raise _error(f"cannot read {path}: {exc}") from None
    if not isinstance(value, dict):
        raise _error(f"{path}: expected an object")
    return value


def _locate(name):
    value = str(name)
    if re.fullmatch(r"[a-z][a-z0-9-]{0,31}@\d+\.\d+\.\d+(?:\+[0-9a-f]+)?", value):
        name, _, digest = value.partition("+")
        base = name.split("@", 1)[0]
        synced = paths.synced_frameworks_dir() / (base + "@" + digest)
        if digest and synced.is_dir():
            leaves = sorted(synced.glob("*/framework.json"))
            if leaves:
                return leaves[-1].parent, "user"
        value = base
    if "/" in value and not Path(value).expanduser().is_dir():
        synced = store.read_json(paths.synced_frameworks_dir() / "index.json", {}).get(value)
        if synced and (Path(synced) / "framework.json").is_file():
            return Path(synced), "user"
    if "/" in value:
        p = Path(value).expanduser().absolute()
        return p, "path"
    if not re.fullmatch(m.NAME_RE, value):
        raise _error(f"invalid framework name: {value}")
    user = paths.frameworks_dir() / value
    if user.is_dir():
        if value in m.RESERVED_NAMES:
            raise _error(f"reserved user framework name: {value}")
        return user, "user"
    synced = store.read_json(paths.synced_frameworks_dir() / "index.json", {}).get(value)
    if synced and (Path(synced) / "framework.json").is_file():
        return Path(synced), "user"
    builtins = paths.builtin_frameworks_dir()
    marker = builtins / ".core-version"
    if not builtins.exists() or marker.is_file() and marker.read_text().strip() != VERSION:
        if _PREVIEW_BUILTINS.get() is not None:
            builtins = _PREVIEW_BUILTINS.get()
        else:
            extract_builtins()
    if _PREVIEW_BUILTINS.get() is not None and value in m.RESERVED_NAMES and not (builtins / value).is_dir():
        builtins = _PREVIEW_BUILTINS.get()
    p = builtins / value
    if p.is_dir():
        return p, "builtin"
    raise _error(f"framework {value!r} is missing", "framework_missing")


def _compatible(range_):
    version = tuple(int(x) for x in VERSION.split(".")[:3])
    for part in range_.split(","):
        match = re.fullmatch(r"\s*(>=|<=|>|<|==|=)?\s*(\d+(?:\.\d+){0,2})\s*", part)
        if not match:
            raise _error(f"invalid requires_core range: {range_}")
        op, number = match.groups()
        digits = [int(x) for x in number.split(".")]
        other = tuple(digits + [0] * (3 - len(digits)))
        if not {">=": version >= other, "<=": version <= other, ">": version > other,
                "<": version < other, "==": version == other, "=": version == other,
                None: version == other}[op]:
            return False
    return True


def _document(path):
    d = _read(path / "framework.json")
    for key in ("api", "name", "version", "summary", "requires_core"):
        if key not in d:
            raise _error(f"framework.json missing {key}")
    if not all(isinstance(d[k], str) for k in ("name", "version", "requires_core")):
        raise _error("framework name, version and requires_core must be strings")
    if type(d["api"]) is not int or d["api"] != 1 or not _compatible(d["requires_core"]):
        raise _error("framework requires a different core/API version", "framework_incompatible")
    if not re.fullmatch(m.NAME_RE, d["name"]) or not re.fullmatch(r"\d+\.\d+\.\d+(?:[-+][\w.-]+)?", d["version"]):
        raise _error("invalid framework name or version")
    if not isinstance(d["summary"], str) or len(d["summary"]) > 120:
        raise _error("summary must be at most 120 characters")
    for block in m.BLOCKS:
        if isinstance(d.get(block), str):
            target = (path / d[block]).resolve()
            if not target.is_relative_to(path.resolve()):
                raise _error(f"{block} path escapes framework")
            d[block] = _read(target)
        if block in d and not isinstance(d[block], dict):
            raise _error(f"{block} must be an object or JSON path")
    return d


def _paths(value, base, parent=None, config=False):
    if isinstance(value, list):
        return [_paths(v, base, parent, config) for v in value]
    if not isinstance(value, dict):
        return value
    out = {}
    for k, v in value.items():
        if k in _PATH_KEYS and isinstance(v, str) and v and "{{" not in v:
            if config and k in ("run", "resolve", "exec") and not Path(v).is_absolute():
                raise _error(f"config {k} must be an absolute path")
            root = parent if v.startswith("$base/") else base
            suffix = v[6:] if v.startswith("$base/") else v
            if root is None:
                raise _error("$base used without a parent")
            target = Path(suffix) if Path(suffix).is_absolute() else Path(root) / suffix
            if not config and not target.resolve().is_relative_to(Path(root).resolve()):
                raise _error(f"path escapes framework: {v}")
            out[k] = str(target)
        else:
            out[k] = _paths(v, base, parent, config)
    return out


def _entries(base, children, key, prov):
    result = copy.deepcopy(base)
    for child in children:
        if not isinstance(child, dict) or key not in child:
            raise _error(f"entry needs {key}")
        ident = child[key]
        old = next((i for i, x in enumerate(result) if x[key] == ident), None)
        if child.get("remove"):
            if old is not None:
                result.pop(old)
            continue
        value = {k: v for k, v in child.items() if k not in ("after", "before", "remove")}
        if old is not None:
            value = {**result[old], **value}
            # A disabled inherited check retains its declaring executable.
            if len(child) > 2 or "enabled" not in child:
                value["$from"] = prov
            result[old] = value
        else:
            value["$from"] = prov
            anchor = child.get("before") or child.get("after")
            index = next((i for i, x in enumerate(result) if x[key] == anchor), len(result))
            if child.get("after") and index < len(result):
                index += 1
            result.insert(index, value)
    return result


def _merge(base, child, prov):
    out = copy.deepcopy(base)
    for block, value in child.items():
        if block not in m.BLOCKS and block != "settings":
            out[block] = copy.deepcopy(value)
            continue
        value = copy.deepcopy(value)
        old = {} if value.pop("$replace", False) else copy.deepcopy(out.get(block, {}))
        if block in ("roles", "skills", "settings"):
            for name, entry in value.items():
                if entry is None:
                    old.pop(name, None)
                    continue
                if not isinstance(entry, dict):
                    raise _error(f"{block}.{name} must be an object")
                if block == "settings":
                    if name in old and "type" in entry and entry["type"] != old[name].get("type"):
                        raise _error(f"setting {name} cannot change type")
                    entry = {**old.get(name, {}), **entry}
                elif entry.pop("$merge", False):
                    entry = {**old.get(name, {}), **entry}
                entry["$from"] = prov
                old[name] = entry
        elif block == "tiers":
            for name, entry in value.pop("levels", {}).items():
                levels = old.setdefault("levels", {})
                if entry is None:
                    levels.pop(name, None)
                else:
                    levels[name] = {**entry, "$from": prov}
            old.update(value)
        else:
            for key, entry in value.items():
                if (block, key) in (("brief", "sections"), ("ticks", "checks"), ("move", "blockers")):
                    old[key] = _entries(old.get(key, []), entry,
                                        "label" if key == "blockers" else "id", prov)
                elif block == "move" and key in ("carry", "skip"):
                    old[key] = old.get(key, []) + entry
                elif entry is None:
                    old.pop(key, None)
                else:
                    old[key] = entry
            old["$from"] = prov
        out[block] = old
    return out


def _chain(name, seen=()):
    p, source = _locate(name)
    real = p.resolve()
    if real in seen or len(seen) >= 4:
        raise _error("framework inheritance cycle or depth exceeds 4")
    doc = _document(p)
    preview_root = _PREVIEW_BUILTINS.get()
    if (doc["name"] in m.RESERVED_NAMES
            and not p.is_relative_to(paths.builtin_frameworks_dir())
            and not p.is_relative_to(paths.synced_frameworks_dir())
            and not (preview_root is not None and p.is_relative_to(preview_root))):
        raise _error(f"reserved framework name: {doc['name']}")
    parent = doc.get("extends")
    package = p.parent / "_chain.json"
    if p.is_relative_to(paths.synced_frameworks_dir()) and package.is_file():
        predecessor = _read(package).get(p.name)
        parent = str(p.parent / predecessor) if predecessor is not None else None
    chain = _chain(str((p / parent).resolve()) if parent and parent.startswith(".") else parent,
                    (*seen, real)) if parent else []
    return chain + [(p, source, doc)]


def _digest(chain, overrides=None, overlay=None):
    h = hashlib.sha256()
    for _, _, doc in chain:
        h.update((doc["name"] + "@" + doc["version"]).encode())
    for p, _, _ in chain:
        for f in sorted(p.rglob("*")):
            if f.is_file() and "__pycache__" not in f.parts and not f.name.endswith(".pyc"):
                h.update(json.dumps([str(f.relative_to(p)), bool(f.stat().st_mode & 0o111)]).encode())
                h.update(f.read_bytes())
    h.update(json.dumps([overrides or {}, overlay or {}], sort_keys=True).encode())
    return h.hexdigest()


def _prov(entry):
    return m.Provenance(**entry.get("$from", {}))


def _object(cls, entry, **extra):
    names = {f.name for f in fields(cls)}
    values = {k: copy.deepcopy(v) for k, v in entry.items() if k in names}
    if "provenance" in names:
        values["provenance"] = _prov(entry)
    return cls(**{**values, **extra})


def _setting_value(def_, value):
    type_ = def_.type
    valid = {"string": isinstance(value, str), "int": type(value) is int,
             "number": type(value) in (int, float), "bool": type(value) is bool,
             "list": isinstance(value, list), "enum": True}.get(type_, False)
    if value is None and def_.default is None:
        valid = True
    if not valid or (def_.enum is not None and value not in def_.enum):
        raise _error(f"invalid value for setting {def_.key}: {value!r}")
    if type(value) in (int, float) and ((def_.minimum is not None and value < def_.minimum)
                                      or (def_.maximum is not None and value > def_.maximum)):
        raise _error(f"setting {def_.key} out of range")
    return value


def _build(doc, chain, cfg, digest):
    fw = _object(Framework, doc, path=str(chain[-1][0]), source=chain[-1][1], digest=digest,
                 extends=[d["name"] + "@" + d["version"] for _, _, d in chain[:-1]])
    fw.roles = {}
    for name, entry in doc.get("roles", {}).items():
        if name in m.LANE_VERBS or entry.get("kind", "lane") not in m.ROLE_KINDS:
            raise _error(f"invalid role {name}")
        if entry.get("may_ask") or entry.get("inbox") or entry.get("caps"):
            raise _error(f"role {name} cannot override core capabilities")
        if not re.fullmatch(m.NAME_RE, name):
            raise _error(f"invalid role name {name}")
        if entry.get("weight") not in (None, "light", "heavy") or entry.get("runtime") not in (None, "claude", "codex", "stub", "none"):
            raise _error(f"invalid weight or runtime for {name}")
        if entry.get("on_move") not in (None, *m.ON_MOVE):
            raise _error(f"invalid on_move for {name}")
        permission = entry.get("permissions", {})
        if permission.get("requires_unattended", "no") not in m.REQUIRES_UNATTENDED:
            raise _error(f"invalid requires_unattended for {name}")
        allow = permission.get("allow", {})
        if allow.get("access", "write") not in ("read", "write") or not isinstance(allow.get("bash", []), list):
            raise _error(f"invalid allowlist for {name}")
        if entry.get("kind") == "orchestrator" and entry.get("run"):
            raise _error(f"orchestrator {name} cannot have a runner")
        ref = _object(m.RoleRef, entry.get("ref", {}))
        if ref.type not in m.REF_TYPES:
            raise _error(f"invalid reference type for {name}")
        if ref.pattern:
            try:
                re.compile(ref.pattern)
            except re.error:
                raise _error(f"invalid reference pattern for {name}") from None
        flags = [_object(m.RoleFlag, flag) for flag in entry.get("flags", [])]
        if len({f.name for f in flags}) != len(flags) or any(not re.fullmatch(r"[a-z][a-z0-9-]*", f.name) for f in flags):
            raise _error(f"invalid or duplicate flag for {name}")
        if any(f.type not in m.FLAG_TYPES for f in flags):
            raise _error(f"invalid flag type for {name}")
        fw.roles[name] = _object(m.RoleDef, entry, name=name, name_template=entry.get("name"), ref=ref, flags=flags)
    fw.brief = [_object(m.BriefSection, x, for_=x.get("for", [])) for x in doc.get("brief", {}).get("sections", [])]
    tiers = doc.get("tiers", {})
    levels = {k: _object(m.TierLevel, v, name=k) for k, v in tiers.get("levels", {}).items()}
    fw.tiers = m.TierTable(tiers.get("default"), tiers.get("order", list(levels)), levels)
    if fw.tiers.default and fw.tiers.default not in levels:
        raise _error("default tier is missing")
    if any(k not in levels for k in fw.tiers.order):
        raise _error("tier order names a missing level")
    fw.refresh = _object(m.RefreshPolicy, doc.get("refresh", {}))
    if any(type(getattr(fw.refresh, key)) is not int or getattr(fw.refresh, key) < 0 for key in ("max_asks", "cooldown_s", "giveup_cooldown_s", "clear_timeout_s")):
        raise _error("refresh timing values must be nonnegative integers")
    ticks = doc.get("ticks", {})
    fw.ticks = m.TickPolicy(ticks.get("min_gap_minutes", 20),
                           [_object(m.TickCheck, x) for x in ticks.get("checks", [])])
    if any(type(t.every_minutes) is not int or t.every_minutes <= 0 for t in fw.ticks.checks):
        raise _error("tick intervals must be positive integers")
    fw.status = _object(m.StatusHook, doc.get("status", {}))
    fw.move = _object(m.MoveHooks, doc.get("move", {}))
    fw.skills = {k: _object(m.SkillDef, v, name=k, for_=v.get("for", [])) for k, v in doc.get("skills", {}).items()}
    fw.settings = {k: _object(m.SettingDef, v, key=k) for k, v in doc.get("settings", {}).items()}
    if any(v.type not in m.SETTING_TYPES for v in fw.settings.values()):
        raise _error("invalid setting type")
    values = _raw(cfg).get("framework_settings", {})
    fw.setting_values = {k: _setting_value(v, values.get(k, v.default)) for k, v in fw.settings.items()}
    return fw


def _overlay(repo):
    if not repo:
        return {}, [], None
    from ..repo import git, identity as repo_identity
    if git.git(repo, "rev-parse", "--is-inside-work-tree").rc:
        return {}, [], None
    branch = git.git(repo, "rev-parse", "--abbrev-ref", "@{upstream}")
    base = None
    if branch.rc == 0:
        merged = git.git(repo, "merge-base", "HEAD", branch.out.strip())
        base = merged.out.strip() if merged.rc == 0 else None
    warnings = []
    if not base:
        default = repo_identity.default_branch(repo)
        info = repo_identity.identity(repo)
        remote = info.get("upstream_remote") or next(iter(info.get("remotes", {})), None)
        default_ref = f"refs/remotes/{remote}/{default}" if remote and default else None
        merged = git.git(repo, "merge-base", "HEAD", default_ref) if default_ref else None
        base = merged.out.strip() if merged and merged.rc == 0 else "HEAD"
        if not default:
            warnings.append({"code": "repo_overlay_unpinned", "message": "repo overlay uses HEAD without a remote", "hint": None})
    result = git.git(repo, "show", f"{base}:.airship/framework.json")
    if result.rc:
        return {}, [], base
    try:
        overlay = json.loads(result.out)
        if not isinstance(overlay, dict) or set(overlay) - {"settings", "brief", "roles"}:
            raise ValueError("repo overlay may only set settings, brief sections and role vars")
        if any(not isinstance(v, dict) or set(v) != {"vars"} for v in overlay.get("roles", {}).values()):
            raise ValueError("repo roles may only set existing role vars")
        if set(overlay.get("brief", {})) - {"sections"}:
            raise ValueError("repo brief may only replace sections")
        for section in overlay.get("brief", {}).get("sections", []):
            if set(section) - {"id", "file", "for", "when", "before", "after", "remove"}:
                raise ValueError("repo sections cannot declare executables")
            file = section.get("file")
            if file and (Path(file).is_absolute() or ".." in Path(file).parts):
                raise ValueError("repo brief path escapes .airship")
        return overlay, warnings, base
    except (ValueError, TypeError, AttributeError) as exc:
        warnings.append({"code": "framework_invalid", "message": f"repo overlay ignored: {exc}", "hint": None})
        return {}, warnings, base


def _resolve(name, cfg=None, repo=None):
    try:
        return _resolve_chain(name, cfg, repo)
    except (TypeError, ValueError, KeyError, AttributeError, OSError) as exc:
        raise _error(f"invalid framework: {exc}") from exc


def _resolve_chain(name, cfg=None, repo=None):
    chain = _chain(name)
    doc = {}
    for i, (p, source, layer) in enumerate(chain):
        prov = {"identity": layer["name"] + "@" + layer["version"], "source": source, "base_dir": str(p)}
        doc = _merge(doc, _paths(layer, p, chain[i-1][0] if i else None), prov)
    overrides = _raw(cfg).get("framework_overrides", {})
    if overrides:
        if set(overrides) - {*m.BLOCKS, "settings"}:
            raise _error("config overrides may only replace framework blocks and settings")
        doc = _merge(doc, _paths(overrides, chain[-1][0], config=True), {"source": "config"})
    overlay, warnings, overlay_base = _overlay(repo)
    digest_overlay = copy.deepcopy(overlay)
    if overlay:
        candidate = copy.deepcopy(doc)
        try:
            if set(overlay.get("roles", {})) - set(doc.get("roles", {})):
                raise _error("repo overlay cannot add roles")
            for role, v in overlay.get("roles", {}).items():
                candidate["roles"][role]["vars"] = {**candidate["roles"][role].get("vars", {}), **v["vars"]}
            layer = {k: copy.deepcopy(v) for k, v in overlay.items() if k != "roles"}
            from ..repo import git
            for section in layer.get("brief", {}).get("sections", []):
                file = section.get("file")
                if file:
                    blob = git.git(repo, "show", f"{overlay_base}:.airship/{file}")
                    if blob.rc:
                        raise _error(f"repo brief is missing at base: {file}")
                    target = paths.run_dir() / "repo-brief" / hashlib.sha256(blob.out.encode()).hexdigest() / Path(file).name
                    store.write_text(target, blob.out)
                    section["file"] = str(target)
            candidate = _merge(candidate, layer, {"source": "repo", "base_dir": str(Path(repo) / ".airship")})
            _build(candidate, chain, cfg, "")
            doc = candidate
        except (errors.AirshipError, ValueError, TypeError, KeyError) as exc:
            warnings.append({"code": "framework_invalid", "message": f"repo overlay ignored: {exc}", "hint": None})
    fw = _build(doc, chain, cfg, _digest(chain, [overrides, _raw(cfg).get("framework_settings", {})], digest_overlay))
    fw.warnings.extend(warnings)
    for _, _, layer in chain:
        unknown = _unknown_keys(layer)
        if unknown:
            fw.warnings.append({"code": "unknown_config_key", "message": "unknown framework keys: " + ", ".join(unknown), "hint": "airship framework validate --strict"})
    return fw, doc, chain


def load(cfg, repo: str | None = None) -> Framework:
    """Resolve the active framework; broken policy degrades to core-only with a warning."""
    try:
        return _resolve(_raw(cfg).get("framework", "default"), cfg, repo)[0]
    except errors.AirshipError as exc:
        if exc.kind != "framework":
            raise
        return Framework.none(broken=exc.code, warning={"code": exc.code, "message": exc.message, "hint": exc.hint})
    except (TypeError, ValueError, KeyError, AttributeError) as exc:
        return Framework.none(broken="framework_invalid", warning={"code": "framework_invalid", "message": str(exc), "hint": "airship framework validate"})


def identity(fw: Framework) -> str:
    return fw.identity


def extract_builtins() -> list[str]:
    written = []
    root = resources.files("airship.data").joinpath("frameworks")
    def extract(src, dst):
        for f in src.iterdir():
            if f.name == "__pycache__" or f.name.endswith(".pyc"):
                continue
            target = dst / f.name
            if f.is_dir():
                extract(f, target)
            else:
                store.write_text(target, f.read_text("utf-8"), mode=0o700 if f.name.endswith((".py", ".sh")) else 0o600)
    for name in m.RESERVED_NAMES:
        dest = paths.builtin_frameworks_dir() / name
        extract(root.joinpath(name), dest)
        written.append(str(dest))
    store.write_text(paths.builtin_frameworks_dir() / ".core-version", VERSION + "\n")
    return written


def validate(path: str, deep: bool = False, strict: bool = False) -> Report:
    report = Report()
    try:
        fw, doc, chain = _resolve(path)
        report.checks.append(Check("framework.manifest", "pass", "Framework API and inheritance valid", area="framework"))
        unknown = [key for _, _, layer in chain for key in _unknown_keys(layer)]
        if unknown:
            report.checks.append(Check("framework.unknown", "fail" if strict else "warn", "Unknown keys: " + ", ".join(unknown)))
        if chain[-1][1] == "builtin" and _builtin_changed(chain[-1][0], fw.name):
            report.checks.append(Check("framework.builtin_changed", "warn", "Built-in framework differs from shipped files",
                                       remedy="airship framework new mine --extends default"))
        for entry in _file_entries(doc):
            if not Path(entry).is_file() and not Path(entry).is_dir():
                report.checks.append(Check("framework.files", "fail", f"Missing framework file: {entry}"))
        for entry in _executables(doc):
            p = Path(entry)
            if p.is_file() and p.suffix != ".py" and (not os.access(p, os.X_OK) or not p.read_bytes().startswith(b"#!")):
                report.checks.append(Check("framework.executable", "fail", f"Executable needs exec bit and shebang: {entry}"))
        from . import render, roles
        sample = roles._sample_context(fw)
        sample["vars"].update(title="Sample task", branch="feature", base="main")
        from ..model import UNIT_NAME_RE, RESERVED_UNIT_NAMES
        for role in fw.roles.values():
            name = render.render(role.name_template or "{{slug}}", {**sample, "vars": {**sample["vars"], **role.vars}})
            if not UNIT_NAME_RE.fullmatch(name) or name in RESERVED_UNIT_NAMES:
                raise _error(f"role {role.name} renders an invalid unit name: {name}")
            for directory in role.permissions.get("allow", {}).get("write_dirs", []):
                p = Path(render.render(directory, sample)).resolve()
                if not any(p.is_relative_to(Path(sample["unit"][k]).resolve()) for k in ("dir", "unit_dir")):
                    raise _error(f"role {role.name} write directory escapes workspace and unit directory")
        for level in fw.tiers.levels.values():
            for runtime, effort in level.effort.items():
                from .. import runtimes
                valid = runtimes.get(runtime).efforts(None) if runtime != "*" else []
                if valid and effort not in valid:
                    raise _error(f"invalid {runtime} effort for tier {level.name}: {effort}")
        for entry in _file_entries(doc):
            if Path(entry).is_file() and Path(entry).suffix == ".md":
                render.render(Path(entry).read_text(), sample)
        if deep and report.verdict != "fail":
            from . import exec as hook_exec
            with tempfile.TemporaryDirectory(prefix="airship-validate-") as temporary:
                for entry in sorted(set(_executables(doc))):
                    payload = {"$dry_run": True, "$home": temporary}
                    result = hook_exec.call(fw, entry, "describe", payload, timeout=10)
                    if not isinstance(result.get("hooks"), list):
                        raise _error(f"{entry}: describe needs hooks")
                    for hook in result["hooks"]:
                        if hook not in m.HOOKS:
                            raise _error(f"{entry}: unknown hook {hook}")
                        hook_exec.call(fw, entry, hook, payload, timeout=10)
            report.checks.append(Check("framework.hooks", "pass", "Executable describe contracts valid"))
    except (errors.AirshipError, TypeError, ValueError, KeyError, AttributeError) as exc:
        report.checks.append(Check("framework.invalid", "fail", str(exc), area="framework"))
    return report


def _file_entries(doc):
    entries = []
    def walk(value):
        if isinstance(value, dict):
            for k, v in value.items():
                if k in _PATH_KEYS and isinstance(v, str) and Path(v).is_absolute():
                    entries.append(v)
                elif k != "$from":
                    walk(v)
        elif isinstance(value, list):
            for v in value:
                walk(v)
    for block in m.BLOCKS:
        walk(doc.get(block, {}))
    return entries


def _executables(doc):
    entries = []
    def walk(value):
        if isinstance(value, dict):
            for k, v in value.items():
                if k in ("exec", "resolve", "run") and isinstance(v, str):
                    entries.append(v)
                elif k != "$from":
                    walk(v)
        elif isinstance(value, list):
            for v in value:
                walk(v)
    walk(doc)
    return entries


def describe(fw: Framework, cfg) -> dict:
    return {"identity": fw.identity, "source": fw.source, "extends": fw.extends,
            "roles": [{"name": r.name, "kind": r.kind, "summary": r.summary, "ref": r.ref.to_json(),
                       "flags": [f.to_json() for f in r.flags], "default_tier": r.tier, "weight": r.weight,
                       "runtime": r.runtime or _raw(cfg).get("defaults", {}).get(r.kind + "_runtime", "claude" if r.kind == "orchestrator" else "codex"),
                       "requires_unattended": r.requires_unattended} for r in fw.roles.values()],
            "tiers": _tier_rows(fw, cfg),
            "settings": [{**v.to_json(), "value": fw.setting_values[k]} for k, v in fw.settings.items()],
            "ticks": [{"id": t.id, "every_minutes": t.every_minutes, "enabled": t.enabled} for t in fw.ticks.checks],
            "warnings": fw.warnings}


def _name(name):
    if name in m.RESERVED_NAMES:
        raise errors.usage(f"reserved framework name: {name}", "reserved_name")
    if not re.fullmatch(m.NAME_RE, name):
        raise errors.usage(f"invalid framework name: {name}", "invalid_name")
    return name


def _flatten(doc, chain, dest):
    value = copy.deepcopy(doc)
    bin_roots = set()
    declared_bins = {Path(f).parent for f in _executables(doc)}
    namespace = len(declared_bins) > 1
    def relative(source, root):
        rel = source.relative_to(root)
        tag = root.name + "-" + hashlib.sha256(str(root).encode()).hexdigest()[:8]
        return Path("vendor") / tag / rel if namespace else rel
    def walk(node):
        if isinstance(node, dict):
            node.pop("$from", None)
            for key, v in list(node.items()):
                if key in _PATH_KEYS and isinstance(v, str) and Path(v).is_absolute():
                    source = Path(v)
                    root = next((p for p, _, _ in reversed(chain) if source.is_relative_to(p)), None)
                    if root:
                        if source.parent.name == "bin":
                            bin_roots.add(source.parent)
                        rel = relative(source, root)
                        target = dest / rel
                        if source.is_dir():
                            for file in source.rglob("*"):
                                if file.is_file() and "__pycache__" not in file.parts and file.suffix != ".pyc":
                                    store.write_bytes(target / file.relative_to(source), file.read_bytes(), mode=file.stat().st_mode & 0o777)
                        elif source.is_file():
                            store.write_bytes(target, source.read_bytes(), mode=source.stat().st_mode & 0o777)
                        node[key] = str(rel)
                else:
                    walk(v)
        elif isinstance(node, list):
            for v in node:
                walk(v)
    walk(value)
    # Standalone runner dependencies share the declaring bin directory.
    for bin_root in bin_roots:
        for file in bin_root.glob("*.py"):
            root = next(p for p, _, _ in chain if file.is_relative_to(p))
            target = dest / relative(file, root)
            if not target.exists():
                store.write_text(target, file.read_text(), mode=0o700)
        for file in (bin_root.parent / "prompts").glob("*.md"):
            root = next(p for p, _, _ in chain if file.is_relative_to(p))
            target = dest / relative(file, root)
            if not target.exists():
                store.write_text(target, file.read_text())
    value.pop("extends", None)
    return value


def _block(doc, block):
    top, _, entry = block.partition(".")
    if top not in m.BLOCKS:
        raise errors.usage(f"unknown block: {block}", "invalid_value")
    value = doc.get(top, {})
    if not entry:
        return {top: value}
    if top in ("brief", "ticks"):
        key = "sections" if top == "brief" else "checks"
        selected = [x for x in value.get(key, []) if x["id"] == entry]
        if selected:
            return {top: {key: selected}}
    elif entry in value:
        return {top: {entry: value[entry]}}
    raise errors.usage(f"unknown block entry: {block}", "unknown_key")


def new(name: str, extends: str | None = "default", blocks: tuple[str, ...] | list[str] = ()) -> dict:
    dest = paths.frameworks_dir() / _name(name)
    if dest.exists():
        raise errors.refused(f"framework {name} already exists", "already_exists")
    doc = {"api": 1, "name": name, "version": "0.1.0", "summary": f"Custom framework {name}", "requires_core": ">=1.0,<2"}
    if extends:
        _, parent, chain = _resolve(extends)
        doc["extends"] = extends
        for block in blocks or []:
            _block(parent, block)
        for block in blocks or []:
            flat = _flatten(_block(parent, block), chain, dest)
            doc = _without_provenance(_merge(doc, flat, {}))
    store.write_json(dest / "framework.json", doc)
    store.write_text(dest / "README.md", f"# {name}\n\n{doc['summary']}\n")
    if validate(str(dest)).verdict == "fail":
        raise _error("scaffold validation failed", "framework_checks_failed")
    return {"name": name, "path": str(dest), "extends": extends, "blocks": list(blocks or []), "files": [str(p) for p in sorted(dest.rglob("*")) if p.is_file()]}


def eject(name: str | None = None, to: str | None = None) -> dict:
    from .. import config
    cfg = config.load()
    if name is None:
        name = _raw(cfg).get("framework", "default")
    fw, doc, chain = _resolve(name, cfg)
    dest = Path(to).expanduser().absolute() if to else paths.frameworks_dir() / (fw.name + "-custom")
    _name(dest.name)
    if dest.exists():
        raise errors.refused(f"destination exists: {dest}", "already_exists")
    flat = _flatten(doc, chain, dest)
    for key, value in fw.setting_values.items():
        flat["settings"][key]["default"] = value
    flat.update(name=dest.name, ejected_from=fw.identity)
    store.write_json(dest / "framework.json", flat)
    readme = chain[-1][0] / "README.md"
    store.write_text(dest / "README.md", readme.read_text() if readme.exists() else f"# {dest.name}\n")
    return {"validate": validate(str(dest)).to_json(), "name": dest.name, "path": str(dest), "ejected_from": fw.identity, "files": [str(p) for p in sorted(dest.rglob("*")) if p.is_file()]}


def sync(cfg, host: str) -> dict:
    from .. import inventory, transport
    fw, doc, chain = _resolve(_raw(cfg).get("framework", "default"), cfg)
    if inventory.is_local(cfg, host):
        return {"host": host, "identity": fw.identity, "digest": fw.digest, "synced": True}
    stream = io.BytesIO()
    with tarfile.open(fileobj=stream, mode="w") as archive:
        for i, (root, _, manifest) in enumerate(chain):
            for file in sorted(root.rglob("*")):
                if not file.is_file() or "__pycache__" in file.parts or file.suffix == ".pyc":
                    continue
                if file.is_symlink():
                    raise _error("framework sync refuses symlinks")
                blob = file.read_bytes()
                entry = tarfile.TarInfo(str(i) + "/" + str(file.relative_to(root)))
                entry.size, entry.mode = len(blob), file.stat().st_mode & 0o777
                archive.addfile(entry, io.BytesIO(blob))
        metadata = json.dumps({str(i): str(i - 1) if i else None for i in range(len(chain))}).encode()
        entry = tarfile.TarInfo("_chain.json")
        entry.size, entry.mode = len(metadata), 0o600
        archive.addfile(entry, io.BytesIO(metadata))
    request = {"framework_sync": {"name": fw.name, "digest": fw.digest, "identity": fw.identity,
                                 "source": _raw(cfg).get("framework", "default"),
                                 "overrides": _raw(cfg).get("framework_overrides", {}), "settings": _raw(cfg).get("framework_settings", {}),
                                 "leaf": len(chain)-1, "archive": base64.b64encode(stream.getvalue()).decode()}}
    result = transport.call(cfg, host, ["_host", "apply", "--json"], input=json.dumps(request), timeout=120)
    if not result.ok:
        raise errors.AirshipError.from_json(result.error, data=result.data)
    return {"host": host, "identity": fw.identity, "digest": fw.digest, "synced": True}


def _receive_sync(request):
    if not isinstance(request, dict):
        raise _error("framework sync request must be an object")
    name, digest = request.get("name"), request.get("digest")
    if not isinstance(name, str) or not re.fullmatch(m.NAME_RE, name) or not isinstance(digest, str) or not re.fullmatch(r"[0-9a-f]{64}", digest):
        raise _error("invalid framework sync identity")
    dest = paths.synced_frameworks_dir() / (name + "@" + digest)
    try:
        blob = base64.b64decode(request["archive"], validate=True)
        with tarfile.open(fileobj=io.BytesIO(blob), mode="r:") as archive:
            for member in archive.getmembers():
                rel = Path(member.name)
                if rel.is_absolute() or ".." in rel.parts or not member.isfile() or member.size > 16*1024*1024:
                    raise _error("unsafe framework archive member")
                store.write_bytes(dest / rel, archive.extractfile(member).read(), mode=member.mode & 0o777)
    except (KeyError, ValueError, tarfile.TarError, UnicodeError) as exc:
        raise _error(f"invalid framework archive: {exc}") from None
    leaf = dest / str(request.get("leaf", 0))
    fw = _resolve(str(leaf), {"framework_overrides": request.get("overrides", {}), "framework_settings": request.get("settings", {})})[0]
    # Overrides/settings contribute to the transmitted identity, so compare the chain using
    # the sender's included configuration rather than the receiver's old active policy.
    if fw.name != name or fw.digest != digest:
        raise _error("framework archive identity mismatch")
    store.update_json(paths.synced_frameworks_dir() / "index.json", lambda d: {**d, name: str(leaf), str(request.get("source") or name): str(leaf)}, default={})
    return {"identity": fw.identity, "digest": fw.digest, "path": str(leaf), "synced": True}


def cmd_framework_ls(ctx: Ctx, a: argparse.Namespace) -> dict:
    if not paths.builtin_frameworks_dir().exists():
        extract_builtins()
    rows = []
    for root in (paths.builtin_frameworks_dir(), paths.frameworks_dir()):
        for p in sorted(root.glob("*/framework.json")):
            try:
                fw = _resolve(str(p.parent), ctx.cfg)[0]
                rows.append({"name": fw.name, "version": fw.version, "source": "builtin" if root == paths.builtin_frameworks_dir() else "user", "active": fw.identity == ctx.fw.identity, "digest": fw.digest})
            except errors.AirshipError:
                continue
    return {"frameworks": rows, "active": ctx.fw.identity}


def cmd_framework_show(ctx: Ctx, a: argparse.Namespace) -> dict:
    fw, doc, chain = _resolve(a.name or _raw(ctx.cfg).get("framework", "default"), ctx.cfg)
    if a.block:
        selected = _block(doc, a.block)
        doc = selected if "." in a.block else selected[a.block]
    readme = Path(fw.path) / "README.md"
    return {"identity": fw.identity, "resolved": _show_document(doc), "readme": readme.read_text() if readme.exists() else ""}


def cmd_framework_describe(ctx: Ctx, a: argparse.Namespace) -> dict:
    return describe(ctx.fw, ctx.cfg)


def cmd_framework_use(ctx: Ctx, a: argparse.Namespace) -> dict:
    from .. import config, inventory
    fw = _resolve(a.name, ctx.cfg)[0]
    kept = getattr(ctx, "_unit_targets", lambda: [])()
    result = {"identity": fw.identity, "framework": a.name, "keep_launch_framework": kept, "synced": [], "stale": []}
    host = getattr(a, "host", None)
    targets = [inventory.get(ctx.cfg, host).id] if host and host != "all" else [h.id for h in inventory.hosts(ctx.cfg)]
    config._controller(ctx.cfg)
    if ctx.dry_run:
        result["would_sync"] = targets
        return result
    config.set_(ctx.cfg, "framework", a.name)
    config.save(ctx.cfg)
    try:
        import argparse as _argparse
        config.cmd_config_push(ctx, _argparse.Namespace(host=host))
    except errors.AirshipError as exc:
        if exc.kind != "partial":
            raise
        result["config_push_error"] = exc.to_json()
        result["stale"].extend((exc.data or {}).get("stale", []))
    for target in targets:
        try:
            sync(ctx.cfg, target)
            result["synced"].append(target)
        except errors.AirshipError:
            result["stale"].append(target)
    if result["stale"]:
        raise errors.AirshipError("partial", "framework changed; some hosts could not sync", code="stale_hosts", data=result)
    return result


def cmd_framework_new(ctx: Ctx, a: argparse.Namespace) -> dict:
    if ctx.dry_run:
        return {"name": _name(a.name), "extends": a.extends, "blocks": a.block, "dry_run": True}
    return new(a.name, a.extends, a.block)


def cmd_framework_eject(ctx: Ctx, a: argparse.Namespace) -> dict:
    if ctx.dry_run:
        return {"name": a.name, "to": a.to, "dry_run": True}
    result = eject(a.name or _raw(ctx.cfg).get("framework", "default"), a.to)
    if a.use:
        import argparse as _argparse
        result["used"] = cmd_framework_use(ctx, _argparse.Namespace(name=result["path"], host=None))
    return result


def cmd_framework_diff(ctx: Ctx, a: argparse.Namespace) -> dict:
    fw, doc, chain = _resolve(a.name or _raw(ctx.cfg).get("framework", "default"), ctx.cfg)
    parent = chain[-1][2].get("extends") or fw.ejected_from
    if parent:
        base = _resolve(parent.split("@")[0], ctx.cfg)[1]
    else:
        base = {}
    clean = lambda d: json.dumps(_without_provenance(d), indent=2, sort_keys=True).splitlines()
    return {"identity": fw.identity, "against": parent, "changes": _diff_changes(_without_provenance(base), _without_provenance(doc)), "diff": "\n".join(difflib.unified_diff(clean(base), clean(doc), fromfile="parent", tofile=fw.name))}


def _without_provenance(value):
    if isinstance(value, dict):
        return {k: _without_provenance(v) for k, v in value.items() if k != "$from"}
    if isinstance(value, list):
        return [_without_provenance(v) for v in value]
    return value


def cmd_framework_validate(ctx: Ctx, a: argparse.Namespace) -> dict:
    from .. import inventory, transport
    name = a.name or _raw(ctx.cfg).get("framework", "default")
    if getattr(a, "host", None) == "all" and not ctx.forwarded:
        targets = [h.id for h in inventory.hosts(ctx.cfg)]
        argv = ["framework", "validate", name, "--host", ctx.host_id] + (["--deep"] if a.deep else []) + (["--strict"] if a.strict else [])
        responses = transport.fanout(ctx.cfg, targets, argv)
        hosts, checks = {}, []
        unavailable = {}
        for host, env in responses.items():
            hosts[host] = env.data or {"error": env.error}
            for check in (env.data or {}).get("checks", []):
                checks.append({**check, "id": host + "." + check["id"], "title": host + ": " + check["title"]})
            error = env.error or {}
            if not env.ok and not (error.get("code") == "framework_checks_failed"
                                   and isinstance(env.data, dict) and isinstance(env.data.get("checks"), list)):
                unavailable[host] = error
                checks.append(Check(host + ".error", "fail", host + ": " + error.get("message", "validation could not run"),
                                    remedy=error.get("hint")).to_json())
        result = {"hosts": hosts, **Report([Check.from_json(c) for c in checks]).to_json()}
        if unavailable:
            raise errors.AirshipError("partial", "some hosts could not be validated", data=result,
                                      details={"hosts": unavailable})
        if result["verdict"] == "fail":
            raise errors.AirshipError("framework", "framework validation failed", code="framework_checks_failed",
                                      details={"checks": result["checks"]}, data=result)
        return result
    report = validate(name, a.deep, a.strict)
    fw = load({"framework": name})
    if getattr(a, "host", None) or ctx.forwarded:
        for command, requirement in fw.requires.get("commands", {}).items():
            check = requirement.get("check") or [command, "--version"]
            try:
                proc = util.run(check, timeout=20)
                level, detail = ("pass", "") if proc.rc == 0 else ("fail", proc.err or proc.out)
            except OSError as exc:
                level, detail = "fail", str(exc)
            report.checks.append(Check("framework.command." + command, level, command + " available" if level == "pass" else command + " unavailable",
                                       area="framework", detail=detail, remedy=requirement.get("remedy")))
    result = {"identity": fw.identity, **report.to_json()}
    if result["verdict"] == "fail":
        raise errors.AirshipError("framework", "framework validation failed", code="framework_checks_failed",
                                   details={"checks": result["checks"]}, data=result)
    return result


def cmd_framework_settings(ctx: Ctx, a: argparse.Namespace) -> dict:
    import argparse as _argparse
    from .. import config
    key = "framework_settings" + ("." + a.key if a.key else "")
    if a.key is not None and a.key not in ctx.fw.settings:
        raise errors.usage(f"unknown setting: {a.key}", "unknown_key")
    if a.value is not None:
        try:
            value = json.loads(a.value)
        except ValueError:
            value = a.value
        _setting_value(ctx.fw.settings[a.key], value)
        return config.cmd_config_set(ctx, _argparse.Namespace(key=key, value=a.value, host=getattr(a, "host", None)))
    if ctx.dry_run:
        raise errors.usage("reading framework settings does not take --dry-run", "bad_args")
    return {"key": key, "value": ctx.fw.setting_values[a.key] if a.key else ctx.fw.setting_values,
            "source": "config" if a.key in ctx.cfg.raw.get("framework_settings", {}) else "default"}


def _diff_changes(base, child, prefix=""):
    result = []
    for key in sorted(set(base) | set(child)):
        path = prefix + key
        if key not in base:
            result.append({"path": path, "kind": "added"})
        elif key not in child:
            result.append({"path": path, "kind": "removed"})
        elif isinstance(base[key], dict) and isinstance(child[key], dict):
            result.extend(_diff_changes(base[key], child[key], path + "."))
        elif base[key] != child[key]:
            result.append({"path": path, "kind": "changed"})
    return result


def _unknown_keys(doc):
    unknown = sorted(set(doc) - _TOP)
    role_keys = {f.name for f in fields(m.RoleDef)} - {"provenance", "name_template"} | {"name", "login_shell", "$merge"}
    for role, entry in doc.get("roles", {}).items() if isinstance(doc.get("roles", {}), dict) else []:
        if isinstance(entry, dict):
            unknown.extend("roles." + role + "." + k for k in sorted(set(entry) - role_keys))
    for block, cls, extras in (("refresh", m.RefreshPolicy, set()), ("status", m.StatusHook, set()),
                               ("move", m.MoveHooks, set()), ("brief", None, {"sections"}),
                               ("ticks", m.TickPolicy, set()), ("tiers", m.TierTable, set())):
        value = doc.get(block)
        if isinstance(value, dict):
            allowed = ({f.name for f in fields(cls)} if cls else set()) | extras | {"$replace"}
            unknown.extend(block + "." + k for k in sorted(set(value) - allowed))
    return unknown


def _builtin_changed(root, name):
    src = resources.files("airship.data").joinpath("frameworks", name)
    def collect(node, prefix=""):
        out = {}
        for f in node.iterdir():
            if f.name == "__pycache__" or f.name.endswith(".pyc"):
                continue
            key = prefix + f.name
            if f.is_dir():
                out.update(collect(f, key + "/"))
            else:
                out[key] = f.read_bytes()
        return out
    expected = collect(src)
    actual = {str(f.relative_to(root)): f.read_bytes() for f in root.rglob("*") if f.is_file()
              and "__pycache__" not in f.parts and f.suffix != ".pyc"}
    return actual != expected


def _tier_rows(fw, cfg):
    raw = _raw(cfg)
    overlays = raw.get("tiers", {})
    result = []
    for name in fw.tiers.order:
        level = fw.tiers.levels[name]
        override = overlays.get(name, {})
        runtimes = {"claude", "codex"} | set(level.effort) | set(level.model) | set(override)
        model, effort = {}, {}
        for runtime in sorted(runtimes - {"*"}):
            values = override.get(runtime) or {}
            defaults = raw.get("models", {}).get(runtime, {}).get("default", {})
            model[runtime] = values.get("model") or level.model.get(runtime, level.model.get("*")) or defaults.get("model")
            effort[runtime] = values.get("effort") or level.effort.get(runtime, level.effort.get("*")) or defaults.get("effort")
        result.append({"name": name, "use": level.use, "effort": effort, "model": model})
    return result


def _show_document(value):
    if isinstance(value, dict):
        return {k: (v.get("identity") or v.get("source")) if k == "$from" else _show_document(v)
                for k, v in value.items()}
    if isinstance(value, list):
        return [_show_document(v) for v in value]
    return value
