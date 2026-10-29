import unittest

from airship import errors
from airship.cli import catalog

# Every command path in cli.md §5 (the command tree), including internal ones.
SPEC_PATHS = """
guide|commands|unit-commands|help|schema|whoami|version|doctor|init|uninstall|tour|host setup-prompt|host propose|host approve|host add|host ls|host show|
host check|host deploy|host set|host permissions|host rm|config get|config set|config unset|
config push|config validate|repo ls|repo trust|repo untrust|skill install|server status|
server ensure|server rehost|mobile serve|runtimes ls|runtimes sign-in|runtimes sign-in-status|models ls|models defaults|models use|models ctx|providers add|providers ls|providers rm|providers key|providers test|providers models|_provider-exec|tiers ls|
role ls|framework ls|framework show|framework describe|framework use|framework new|
framework eject|framework diff|framework validate|framework settings|usage|status|ls|show|peek|transcript|search|wait|
history ls|decisions ls|decisions get|decisions resolve|dialog|start|adopt|release|send|interrupt|queue ls|queue cancel|queue edit|queue reorder|upload|attach|stop|restart|
refresh|close|rename|auto|set|history resume|history forget|reap|lane|lane run|lane ls|lane stop|
lane reap|ask|answer|move|move check|move ls|move show|move wait|move resume|move cancel|
move rollback|evacuate|exec|hook|tick|_clear|_finish|_rehydrate|_host apply|_upload|_move check-source|
_move check-dest|_move reserve|_move export|_move send|_move recv|_move prepare|_move fence|
_move commit|_move release|_move finalize|_move abort|_move rollback|_move cancel|_move show|
_move units|_move gc|_stub-tui|_sign-in
"""


def spec_paths():
    return [tuple(p.split()) for p in SPEC_PATHS.replace("\n", "").split("|") if p.strip()]


class TestCatalog(unittest.TestCase):
    def test_complete_and_unique(self):
        paths = [c.path for c in catalog.COMMANDS]
        self.assertEqual(len(paths), len(set(paths)), "duplicate command paths")
        self.assertEqual(sorted(paths), sorted(spec_paths()))

    def test_fields_are_valid(self):
        globals_ = {a.name for a in catalog.GLOBAL_FLAGS}
        codes = set(errors.EXIT.values())
        for c in catalog.COMMANDS:
            with self.subTest(command=c.name):
                self.assertIn(c.effects, catalog.EFFECTS)
                self.assertIn(c.scope, catalog.SCOPES)
                self.assertIn(c.host_flag, catalog.HOST_FLAG_MODES)
                self.assertIsInstance(c.agent_safe, bool)
                self.assertIn(0, c.exits)
                self.assertTrue(set(c.exits) <= codes)
                self.assertNotIn(1, c.exits)
                self.assertNotIn(2, c.exits)
                for a in c.args:
                    self.assertIn(a.type, catalog.ARG_TYPES)
                    self.assertNotIn(a.name, globals_, "arg shadows a global flag")
                    if a.dynamic_choices:
                        self.assertIn(a.dynamic_choices, catalog.DYNAMIC_CHOICES)
                if c.output_schema is not None:
                    self.assertIn(c.output_schema, catalog.SCHEMA_NAMES)
                if c.effects == "read" and not c.internal:
                    self.assertIsNotNone(c.output_schema)
                for g in c.required_groups:
                    self.assertTrue(any(a.group == g for a in c.args))

    def test_operator_only_commands_are_not_agent_safe(self):
        expected = {"answer": None, "dialog": "--choose", "host set": "--permissions",
                    "init": "--permissions!=ask", "host add": "--permissions!=ask",
                    "move rollback": "--dest-down", "evacuate": "--when=now",
                    "repo trust": None, "uninstall": None, "mobile serve": None}
        for path, cond in expected.items():
            c = catalog.find(path)
            with self.subTest(command=path):
                self.assertFalse(c.agent_safe)
                if cond is None:
                    self.assertTrue(c.operator_only)
                else:
                    self.assertIn(cond, c.operator_only_when)
        for c in catalog.COMMANDS:
            if c.operator_only or c.operator_only_when:
                self.assertFalse(c.agent_safe, c.name)

    def test_uninstall_needs_no_operator_flag(self):
        c = catalog.find("uninstall")
        self.assertTrue(c.operator_only)
        self.assertFalse(c.operator_flag)
        self.assertNotIn("operator", [a.name for a in c.args])
        for path in ("answer", "repo trust", "move rollback", "evacuate", "dialog"):
            self.assertIn("operator", [a.name for a in catalog.find(path).args], path)

    def test_streaming_and_envelope_flags(self):
        streaming = {c.name for c in catalog.COMMANDS if c.streaming}
        self.assertEqual(streaming, {"move", "evacuate", "status", "tour", "adopt", "wait",
                                     "move wait", "transcript", "mobile serve"})
        self.assertEqual(catalog.find("status").streaming, "--watch")
        no_env = {c.name for c in catalog.COMMANDS if not c.envelope}
        self.assertEqual(no_env, {"hook", "attach", "_move send", "_stub-tui", "_provider-exec"})

    def test_agent_safe_spot_checks(self):
        for path in ("start", "send", "adopt", "lane", "ask", "move", "status", "decisions get"):
            self.assertTrue(catalog.find(path).agent_safe, path)
        for path in ("attach", "config set", "host deploy", "exec", "framework use"):
            self.assertFalse(catalog.find(path).agent_safe, path)

    def test_match(self):
        spec, rest = catalog.match(["move", "check", "x", "--to", "b"])
        self.assertEqual((spec.name, rest), ("move check", ["x", "--to", "b"]))
        spec, rest = catalog.match(["move", "planner", "--to", "b"])
        self.assertEqual((spec.name, rest), ("move", ["planner", "--to", "b"]))
        spec, rest = catalog.match(["lane", "build", "42"])
        self.assertEqual((spec.name, rest), ("lane", ["build", "42"]))
        spec, _ = catalog.match(["lane", "run", "x"])
        self.assertEqual(spec.name, "lane run")
        self.assertEqual(catalog.match(["nope"])[0], None)

    def test_parsers_build(self):
        catalog.build_parser()
        for c in catalog.COMMANDS:
            with self.subTest(command=c.name):
                p = catalog.build_parser(c)
                self.assertIn("airship", p.format_help())
                self.assertTrue(catalog.usage(c).startswith("airship " + c.name))

    def test_usage_samples(self):
        self.assertEqual(catalog.usage(catalog.find("move check")),
                         "airship move check <target> --to HOST|auto|all [--when idle|now] "
                         "[--leave ID,…] [--fresh]")
        self.assertIn("(--text T | --file F | --stdin)", catalog.usage(catalog.find("send")))
        self.assertTrue(catalog.usage(catalog.find("lane run")).endswith("-- ARGV…"))

    def test_to_json_public_vs_all(self):
        pub = catalog.to_json(None)
        every = catalog.to_json(None, include_all=True)
        names = {" ".join(c["path"]) for c in pub["commands"]}
        self.assertNotIn("hook", names)
        self.assertNotIn("exec", names)
        self.assertEqual(len(every["commands"]), len(catalog.COMMANDS))
        answer = next(c for c in pub["commands"] if c["path"] == ["answer"])
        self.assertFalse(answer["agent_safe"])


class TestCatalogMatchesSpecTree(unittest.TestCase):
    """Mechanical diff of cli.md §5 (command tree) and §6 option tables against the catalog."""

    GLOBAL = {"--json", "--host", "--dry-run", "-q", "--quiet", "-v", "--verbose"}
    # Option groups the tree refers to by name, and the §6 entry that spells them out.
    GROUPS = {"start options": "start", "host options": "host add", "lane options": "lane",
              "placement options": "lane run", "move options": "move",
              "evacuate options": "evacuate", "exec options": "exec"}

    @classmethod
    def setUpClass(cls):
        import re
        from pathlib import Path
        text = (Path(__file__).resolve().parents[2] / "docs" / "spec" / "cli.md").read_text()
        tree = text[text.index("## 5. Command tree"):text.index("## 6. Command reference")]
        block = tree[tree.index("```") + 3:tree.rindex("```")]
        names = sorted((c.name for c in catalog.COMMANDS), key=len, reverse=True)
        cls.tree: dict[str, set[str]] = {}
        cls.groups: dict[str, set[str]] = {}
        cur = None
        for line in block.splitlines():
            body = line.strip()
            if not body or not line.startswith("  "):
                cur = None
                continue
            if not line.startswith("     "):   # a new entry, not a continuation line
                if body.startswith(("_clear ", "_move ")):
                    cur = None
                    head = body.split("  ")[0]
                    if body.startswith("_move "):
                        for op in head.split()[1].split("|"):
                            cls.tree[f"_move {op}"] = set()
                    else:
                        for part in head.split(" · "):
                            words = part.split()
                            path = " ".join(words[:2]) if words[:2] == ["_host", "apply"] \
                                else words[0]
                            cls.tree[path] = set()
                    continue
                cur = next((n for n in names if body == n or body.startswith(n + " ")), None)
                if cur is None:
                    raise AssertionError(f"cli.md §5 line matches no catalog command: {body}")
            body = re.sub(r"\(=[^)]*\)", "", body)       # "(= ls --role lane)" alias notes
            if cur:
                cls.tree.setdefault(cur, set()).update(re.findall(r"(?<![\w-])(--[a-z][a-z-]*)", body))
                for g in cls.GROUPS:
                    if f"[{g}]" in body:
                        cls.groups.setdefault(cur, set()).add(g)
        ref = text[text.index("## 6. Command reference"):text.index("## 7. Discovery")]
        cls.tables: dict[str, set[str]] = {}
        for cmd, table in re.findall(r"\*\*`(start|move) (?:<|\[)[^`]*`\*\*.*?\n\n(\|.*?)\n\n", ref, re.S):
            first_cols = re.findall(r"^\| (.*?) \|", table, re.M)
            cls.tables[cmd] = set(re.findall(r"(--[a-z][a-z-]*)", " ".join(first_cols)))
        host_opts = re.search(r"Host options \(also on `host set`\): (.*?)\. Meaning", ref).group(1)
        cls.tables["host add"] = set(re.findall(r"`(--[a-z-]+)", host_opts))
        lane = re.search(r"\*\*`lane <role> <ref>`\*\* — .*?Options: (.*?), plus the role", ref)
        cls.tables["lane"] = set(re.findall(r"`(--[a-z-]+)", lane.group(1)))
        place = re.search(r"Placement options: (.*?)\. Never", ref)
        cls.tables["lane run"] = set(re.findall(r"`(--[a-z-]+)", place.group(1)))
        evac = re.search(r"\*\*`evacuate <host>`\*\*.*?\n- (.*?)\n", ref, re.S)
        cls.tables["evacuate"] = set(re.findall(r"`(--[a-z-]+)", evac.group(1)))
        ex = re.search(r"```\nairship exec (.*?)```", ref, re.S)
        cls.tables["exec"] = set(re.findall(r"(--[a-z-]+)", ex.group(1)))

    def test_every_tree_command_is_in_the_catalog(self):
        self.assertEqual(sorted(self.tree), sorted(c.name for c in catalog.COMMANDS))

    def test_tree_and_option_table_flags_match_the_catalog(self):
        for c in catalog.COMMANDS:
            want = set(self.tree.get(c.name, set()))
            for g in self.groups.get(c.name, ()):
                want |= self.tables[self.GROUPS[g]]
            if c.name in self.tables:
                want |= self.tables[c.name]
            have = {f for a in c.args for f in a.flags}
            with self.subTest(command=c.name):
                self.assertEqual(sorted(want - self.GLOBAL), sorted(have))
