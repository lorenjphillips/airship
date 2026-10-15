import json
import unittest
from importlib import resources

from airship.framework import model as fm


class TestFrameworkModel(unittest.TestCase):
    def test_none(self):
        fw = fm.Framework.none()
        self.assertTrue(fw.is_none)
        self.assertEqual(fw.roles, {})
        self.assertEqual(fw.identity, "none@1.0.0")
        broken = fm.Framework.none(broken="framework_missing",
                                   warning={"code": "framework_missing", "message": "m"})
        self.assertTrue(broken.is_none)
        self.assertEqual(broken.warnings[0]["code"], "framework_missing")

    def test_defaults_match_spec(self):
        r = fm.RefreshPolicy()
        self.assertEqual((r.max_asks, r.cooldown_s, r.giveup_cooldown_s, r.clear_timeout_s),
                         (2, 600, 1800, 900))
        self.assertEqual(r.handoff_path, "{{unit.unit_dir}}/handoff.md")
        self.assertEqual(fm.MoveHooks().rehydrate["mode"], "extend")

    def test_round_trip(self):
        fw = fm.Framework(name="mine", digest="abc",
                          roles={"fix": fm.RoleDef(name="fix", ref=fm.RoleRef(type="text"),
                                                   permissions={"requires_unattended": "required"})},
                          tiers=fm.TierTable(default="t1", order=["t1"],
                                             levels={"t1": fm.TierLevel(name="t1", effort={"*": "low"})}))
        again = fm.Framework.from_json(json.loads(json.dumps(fw.to_json())))
        self.assertEqual(again, fw)
        self.assertEqual(again.roles["fix"].requires_unattended, "required")
        self.assertEqual(again.identity, "mine@1.0.0+abc")

    def test_builtin_framework_files(self):
        for name in ("none", "default"):
            text = resources.files("airship.data").joinpath("frameworks", name, "framework.json").read_text()
            doc = json.loads(text)
            self.assertEqual((doc["api"], doc["name"]), (fm.API, name))
