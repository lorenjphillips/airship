import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

sys.path.insert(0, sys.argv[1])
import tests.bootstrap as bootstrap
from airship.cli.catalog import COMMANDS, SCHEMA_NAMES
from airship.cli.main import parse
from airship.errors import AirshipError

for value, seconds in [("1d", 86400), ("250ms", 0.25), ("1.5h", 5400)]:
    _, namespace = parse(["wait", "sample", "--until", "idle", "--timeout", value])
    if namespace.timeout != seconds:
        raise RuntimeError((value, namespace.timeout, seconds))
for value in ["1e3", "-1", ""]:
    try:
        parse(["wait", "sample", "--until", "idle", "--timeout", value])
    except AirshipError as error:
        if error.kind != "usage" or error.code != "bad_args":
            raise
    else:
        raise RuntimeError(("accepted invalid duration", value))

additions = json.loads((Path(sys.argv[1]) / "crates/airship/tests/fixtures/native-additions.json").read_text())

def remove_native_additions(native, reference):
    if native.get("command") == "schema" and (native.get("data") or {}).get("$id") == "airship/v1/whoami":
        for pointer, expected in additions["schema_fields"]["whoami"].items():
            parts = pointer.split("/")[1:]
            left, right = native["data"], reference["data"]
            for part in parts[:-1]:
                left, right = left[part], right[part]
            field = parts[-1]
            if isinstance(expected, str):
                if left[field].count(expected) != 1 or expected in right[field]:
                    raise RuntimeError(("required field differs", pointer))
                left[field].remove(expected)
            else:
                if left[field] != expected or field in right:
                    raise RuntimeError(("schema field differs", pointer))
                del left[field]
    for key in ["commands", "schemas"]:
        if not isinstance(native.get("data"), dict) or key not in native["data"]:
            continue
        def identity(value):
            return " ".join(value["path"]) if key == "commands" else value
        values = native["data"][key]
        expected = set(additions[key])
        found = {identity(value) for value in values if identity(value) in expected}
        if found != expected or any(identity(value) in expected for value in reference["data"][key]):
            raise RuntimeError(("native additions differ", key, found))
        native["data"][key] = [value for value in values if identity(value) not in expected]

cases = [["commands", "--all", "--json"], ["commands", "--json"], ["schema", "--json"], ["help", "--json"], ["version", "--json"]]
cases += [["schema", name, "--json"] for name in SCHEMA_NAMES]
cases += [["help", *spec.path, "--json"] for spec in COMMANDS]
cases = [(args, None, {}) for args in cases]
configured = {"version": 1, "self": "box-a", "framework": "none", "hosts": {"box-a": {}, "box-b": {"ssh": "fixture-peer"}}}
for framework in ["none", "default", "fixture-missing", "fixture-invalid", "fixture-custom", "fixture-child"]:
    for args in [["commands", "--json"], ["version", "--json"], ["help", "start", "--json"], ["schema", "--json"]]:
        cases.append((args, {**configured, "framework": framework}, {}))
cases += [(["version"], configured, {"AIRSHIP_JSON": "1"}),
          (["schema", "envelope", "--raw"], configured, {}),
          (["schema", "--raw", "--json"], configured, {}),
          (["schema", "missing", "--json"], configured, {}),
          (["--host", "box-a", "commands", "--host", "box-a", "--json"], configured, {}),
          (["version", "--dry-run", "--json"], configured, {}),
          (["version", "--missing", "--json"], configured, {}),
          (["version"], {**configured, "framework": "fixture-missing"}, {})]
for args in [["guide", "--for", "lane", "--format", "agents-md", "--json"],
             ["guide", "--for", "missing", "--json"],
             ["guide", "--format", "missing", "--json"],
             ["guide", "--missing", "--json"]]:
    cases.append((args, configured, {}))
for config in [{**configured, "version": 2}, {**configured, "self": "absent"}, {**configured, "framework": 4}, {**configured, "hosts": []}, {**configured, "unknown_fixture": True}]:
    cases.append((["version", "--json"], config, {}))
host = {"schema": "airship/host/v1", "self": "box-b", "controller": "box-a", "host": {"permission_mode": "ask"}, "inventory": {"box-a": {"ssh": "fixture-controller", "permission_mode": "ask"}}, "settings": {"framework": "none"}, "airship_version": "1.0.0"}
host["digest"] = "sha256:" + hashlib.sha256(json.dumps({key: host[key] for key in ["host", "inventory", "settings"]}, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
for args in [["version", "--json"], ["commands", "--json"]]:
    cases.append((args, {"_host_document": host}, {}))
subprocess.Popen = bootstrap._popen
results = []
for args, config, extra_env in cases:
    with tempfile.TemporaryDirectory(dir=bootstrap.ROOT, prefix="reference-") as temporary:
        env = dict(os.environ)
        for key, relative in {
            "HOME": "home", "AIRSHIP_HOME": "home/.airship", "TMUX_TMPDIR": "tmux",
            "XDG_CONFIG_HOME": "home/.config", "XDG_CACHE_HOME": "home/.cache",
            "XDG_DATA_HOME": "home/.local/share", "XDG_STATE_HOME": "home/.local/state",
            "XDG_RUNTIME_DIR": "run", "XDG_CONFIG_DIRS": "config", "XDG_DATA_DIRS": "data",
            "CLAUDE_CONFIG_DIR": "home/.claude", "CODEX_HOME": "home/.codex",
        }.items():
            path = Path(temporary) / relative
            path.mkdir(parents=True, exist_ok=True, mode=0o700)
            env[key] = str(path)
        env["AIRSHIP_TEST_NO_SERVICES"] = "1"
        env["AIRSHIP_TMUX_SOCKET"] = "airship-test-parity"
        env.update(extra_env)
        if config is not None:
            if "_host_document" in config:
                (Path(env["AIRSHIP_HOME"]) / "host.json").write_text(json.dumps(config["_host_document"]))
            else:
                (Path(env["AIRSHIP_HOME"]) / "config.json").write_text(json.dumps(config))
            if config.get("framework") == "fixture-invalid":
                manifest = Path(env["AIRSHIP_HOME"]) / "frameworks/fixture-invalid/framework.json"
                manifest.parent.mkdir(parents=True)
                manifest.write_text("{}")
            if config.get("framework") == "fixture-custom":
                manifest = Path(env["AIRSHIP_HOME"]) / "frameworks/fixture-custom/framework.json"
                manifest.parent.mkdir(parents=True)
                manifest.write_text((Path(sys.argv[1]) / "crates/airship/tests/fixtures/framework.json").read_text())
        if config and config.get("framework") == "fixture-child":
            parent = Path(env["AIRSHIP_HOME"]) / "frameworks/fixture-custom/framework.json"
            parent.parent.mkdir(parents=True)
            parent.write_text((Path(sys.argv[1]) / "crates/airship/tests/fixtures/framework.json").read_text())
            child = Path(env["AIRSHIP_HOME"]) / "frameworks/fixture-child/framework.json"
            child.parent.mkdir(parents=True)
            child.write_text(json.dumps({"api": 1, "name": "fixture-child", "version": "1.0.0", "summary": "Synthetic child", "requires_core": ">=1.0,<2", "extends": "fixture-custom", "roles": {"verify": None, "helper": {"kind": "lane"}}, "tiers": {"levels": {"slow": None, "local": {"effort": {"*": "low"}}}}}))
        if not Path("/usr/bin/sandbox-exec").is_file():
            raise RuntimeError("native containment unavailable")
        profile = '(version 1)(allow default)(deny file-write*)(allow file-write* (subpath ' + json.dumps(str(bootstrap.ROOT.resolve())) + '))(deny network*)(deny process-exec)(allow process-exec (literal ' + json.dumps(str(Path(sys.executable).resolve())) + ') (literal ' + json.dumps(str(Path(sys.argv[2]).resolve())) + ') (literal "/bin/sh") (subpath ' + json.dumps(str(bootstrap.ROOT.resolve())) + '))'
        prefix = ["/usr/bin/sandbox-exec", "-p", profile]
        env["TEST_NATIVE_SANDBOX_ACTIVE"] = "1"
        result = subprocess.run([*prefix, sys.executable, "-m", "airship", *args], cwd=sys.argv[1], env=env,
                                stdin=subprocess.DEVNULL, capture_output=True, text=True,
                                timeout=15, start_new_session=True)
        if args[0] == "guide" and result.returncode == 0:
            results.append({"args": args, "config": config, "exit": 0, "envelope": json.loads(result.stdout)})
            continue
        candidate = subprocess.run([*prefix, sys.argv[2], *args], cwd=sys.argv[1], env=env,
                                   stdin=subprocess.DEVNULL, capture_output=True, text=True,
                                   timeout=15, start_new_session=True)
        if candidate.returncode != result.returncode:
            raise RuntimeError((args, result.returncode, candidate.returncode, result.stderr, candidate.stderr))
        json_mode = "--json" in args or extra_env.get("AIRSHIP_JSON") == "1"
        raw = "--raw" in args and "envelope" in args
        if json_mode or raw:
            if not result.stdout.strip() or not candidate.stdout.strip():
                raise RuntimeError((args, result.returncode, result.stderr, candidate.stderr))
            reference = json.loads(result.stdout)
            native = json.loads(candidate.stdout)
            if raw:
                if reference != native:
                    raise RuntimeError((args, "raw schema differs"))
                continue
            if reference.get("command") == "version" and reference.get("ok"):
                native["data"]["python"] = reference["data"]["python"]
            if result.returncode:
                for doc in [native, reference]:
                    doc["error"]["message"] = "PARSER MESSAGE"
                    doc["error"]["hint"] = None
            remove_native_additions(native, reference)
            if native != reference:
                def changed(left, right, pointer=""):
                    if left == right:
                        return []
                    if isinstance(left, dict) and isinstance(right, dict):
                        return [item for key in sorted(set(left) | set(right)) for item in changed(left.get(key), right.get(key), pointer + "/" + key)][:12]
                    if isinstance(left, list) and isinstance(right, list) and len(left) == len(right):
                        return [item for i, pair in enumerate(zip(left, right)) for item in changed(*pair, pointer + "/" + str(i))][:12]
                    return [(pointer, left, right)]
                raise RuntimeError((args, "binary envelope differs", changed(native, reference)))
            results.append({"args": args, "config": config, "exit": result.returncode, "envelope": json.loads(result.stdout)})
        elif "fixture-missing" not in candidate.stderr or "fixture-missing" not in result.stderr:
            raise RuntimeError((args, "missing text framework warning", candidate.stderr, result.stderr))
print(json.dumps(results))
