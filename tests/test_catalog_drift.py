"""All generated CLI documents share the catalog and templates."""
import tests  # Bootstrap before airship imports.
import unittest
from pathlib import Path
from airship.cli import catalog, guide

ROOT=Path(__file__).resolve().parents[1]


class TestCatalogDrift(unittest.TestCase):
    def test_cli_reference_is_generated(self):
        self.assertEqual((ROOT/'docs/cli.md').read_text(),catalog._markdown())
        for command in catalog.public(True):
            self.assertIn(catalog.usage(command),catalog._markdown())

    def test_plugin_skill_is_generated_and_agent_safe(self):
        body=(ROOT/'integrations/claude-plugin/skills/airship/SKILL.md').read_text()
        self.assertEqual(body,guide._plugin_skill())
        self.assertLessEqual(len(body.splitlines()),300)
        self.assertIn('Never answer decisions',body)
        self.assertIn('airship send',body)

    def test_argparse_help_and_catalog_agree(self):
        for spec in catalog.public(True):
            with self.subTest(command=spec.name):
                parser=catalog.build_parser(spec)
                options={o for act in parser._actions for o in act.option_strings}
                for arg in spec.args:
                    if not arg.positional:
                        self.assertLessEqual(set(arg.flags),options)
                self.assertEqual(catalog.entry_json(spec)['usage'],catalog.usage(spec))
