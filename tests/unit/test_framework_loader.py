"""Framework inheritance, provenance, degradation and management contracts."""
import copy
import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock
from airship import config, errors, paths, util
from airship.context import Ctx
from airship.framework import loader


class TestFrameworkLoader(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.env = mock.patch.dict(os.environ, {'AIRSHIP_HOME': self.tmp.name}, clear=False)
        self.env.start()
        self.cfg = config.Config()

    def tearDown(self):
        self.env.stop()
        self.tmp.cleanup()

    def child(self, name='mine', **entries):
        path = paths.frameworks_dir() / name
        path.mkdir(parents=True)
        doc = {'api': 1, 'name': name, 'version': '0.1.0', 'summary': 'Custom test policy',
               'requires_core': '>=1.0,<2', 'extends': 'default', **entries}
        (path / 'framework.json').write_text(json.dumps(doc))
        return path

    def test_default_and_none(self):
        fw = loader.load(self.cfg)
        self.assertIsNone(fw.broken, fw.warnings)
        self.assertEqual(set(fw.roles), {'orchestrator', 'build', 'review', 'resolve', 'gate'})
        self.assertEqual(fw.tiers.order, ['fast', 'balanced', 'best', 'max'])
        self.assertTrue(all(not tier.model for tier in fw.tiers.levels.values()))
        self.assertEqual(loader.validate('default', deep=True).verdict, 'ok')
        none = loader.load({'framework': 'none'})
        self.assertTrue(none.is_none)
        self.assertEqual((none.roles, none.tiers.levels, none.warnings), ({}, {}, []))

    def test_validation_checks_fields_inside_host_inventory_loop(self):
        from airship.model import HostConfig
        p = self.child(brief={'sections': [{'id': 'inventory', 'file': 'inventory.md'}]})
        template = p / 'inventory.md'
        fields = HostConfig(id='host-a').to_json()
        template.write_text('{{#each hosts}}' + ' '.join('{{this.' + key + '}}' for key in fields) + '{{/each}}')
        self.assertNotEqual(loader.validate(str(p)).verdict, 'fail')
        template.write_text('{{#each hosts}}{{this.unknown_host_field}}{{/each}}')
        report = loader.validate(str(p))
        self.assertEqual(report.verdict, 'fail')
        self.assertIn('unknown variable {{this.unknown_host_field}}', report.checks[-1].title)

    def test_missing_deleted_and_incompatible(self):
        fw = loader.load({'framework': 'missing'})
        self.assertEqual(fw.broken, 'framework_missing')
        shutil = __import__('shutil')
        shutil.rmtree(paths.builtin_frameworks_dir() / 'default')
        self.assertEqual(loader.load(self.cfg).broken, 'framework_missing')
        p = self.child(requires_core='>=99')
        self.assertEqual(loader.load({'framework': str(p)}).broken, 'framework_incompatible')

    def test_per_entry_replace_merge_remove_and_provenance(self):
        path = self.child(roles={'build': {'$merge': True, 'runtime': 'claude'}, 'review': None},
                          tiers={'levels': {'fast': None, 'balanced': {'effort': {'*': 'low'}}}, 'order': ['balanced', 'best', 'max']},
                          ticks={'checks': [{'id': 'stall', 'enabled': False}]},
                          brief={'sections': [{'id': 'pipeline', 'remove': True}, {'id': 'custom', 'file': 'custom.md', 'after': 'role', 'for': ['orchestrator']}]},
                          move={'carry': ['local-cache']}, skills={'handoff': None}, settings={'merge.mode': {'default': 'ask'}})
        (path / 'custom.md').write_text('Custom {{unit.name}} rules')
        fw = loader.load({'framework': 'mine'})
        self.assertIsNone(fw.broken, fw.warnings)
        self.assertEqual(fw.roles['build'].runtime, 'claude')
        self.assertEqual(Path(fw.roles['build'].run).parent.parent.name, 'default')
        self.assertNotIn('review', fw.roles)
        self.assertNotIn('fast', fw.tiers.levels)
        self.assertEqual([s.id for s in fw.brief][:2], ['role', 'custom'])
        self.assertFalse(next(c for c in fw.ticks.checks if c.id == 'stall').enabled)
        self.assertEqual(fw.setting_values['merge.mode'], 'ask')
        self.assertNotIn('handoff', fw.skills)

    def test_replace_blocks_and_scalar_null_restore_core(self):
        self.child(roles={'$replace': True}, tiers={'$replace': True},
                   ticks={'$replace': True}, refresh={'request': None}, status={'exec': None})
        fw = loader.load({'framework': 'mine'})
        self.assertEqual((fw.roles, fw.tiers.levels, fw.ticks.checks), ({}, {}, []))
        self.assertIsNone(fw.refresh.request)
        self.assertIsNone(fw.status.exec)

    def test_external_json_block_and_base_paths(self):
        p = self.child(roles='roles.json')
        (p / 'roles.json').write_text(json.dumps({'build': {'$merge': True, 'prompt': '$base/prompts/build.md'}}))
        fw = loader.load({'framework': 'mine'})
        self.assertIsNone(fw.broken, fw.warnings)
        self.assertEqual(Path(fw.roles['build'].prompt).parent.parent.name, 'default')

    def test_invalid_setting_type_paths_cycle_depth_and_role_caps(self):
        cases = [dict(settings={'merge.mode': {'type': 'bool'}}),
                 dict(roles={'build': {'kind': 'lane', 'caps': {'inbox': True}}}),
                 dict(roles={'build': {'kind': 'lane', 'run': '../escape.py'}}),
                 dict(roles={'run': {'kind': 'lane'}})]
        for i, case in enumerate(cases):
            name = 'bad' + str(i)
            self.child(name, **case)
            with self.subTest(case=case):
                self.assertEqual(loader.load({'framework': name}).broken, 'framework_invalid')
        self.child('cycle', extends='cycle')
        self.assertEqual(loader.load({'framework': 'cycle'}).broken, 'framework_invalid')
        for name, parent in [('one','default'),('two','one'),('three','two'),('four','three')]:
            self.child(name, extends=parent)
        self.assertEqual(loader.load({'framework': 'four'}).broken, 'framework_invalid')

    def test_config_overrides_settings_digest(self):
        cfg = {'framework_overrides': {'tiers': {'levels': {'balanced': {'effort': {'*': 'low'}}}}},
               'framework_settings': {'merge.mode': 'ask'}}
        fw = loader.load(cfg)
        self.assertEqual(fw.tiers.levels['balanced'].effort, {'*': 'low'})
        self.assertEqual(fw.setting_values['merge.mode'], 'ask')
        self.assertNotEqual(fw.digest, loader.load({}).digest)
        self.assertEqual(loader.load({'framework_overrides': {'roles': {'build': {'run': 'relative.py'}}}}).broken, 'framework_invalid')
        self.assertEqual(loader.load({'framework_settings': {'merge.mode': 'broken'}}).broken, 'framework_invalid')

    def test_scaffold_partial_and_eject(self):
        result = loader.new('mine', blocks=['roles.build', 'brief.pipeline'])
        self.assertTrue(Path(result['path'], 'bin/_lib.py').is_file())
        self.assertTrue(Path(result['path'], 'prompts/build.md').is_file())
        self.assertEqual(loader.validate(result['path'], deep=True).verdict, 'ok')
        ejected = loader.eject('mine')
        self.assertEqual(ejected['validate']['verdict'], 'ok')
        self.assertEqual(loader.validate(ejected['path'], deep=True).verdict, 'ok')
        fw = loader.load({'framework': ejected['path']})
        self.assertEqual(set(fw.roles), set(loader.load({'framework': 'mine'}).roles))
        self.assertTrue(Path(fw.roles['build'].run).is_relative_to(ejected['path']))
        with self.assertRaises(errors.AirshipError) as caught:
            loader.new('default')
        self.assertEqual(caught.exception.code, 'reserved_name')
        with self.assertRaises(errors.AirshipError):
            loader.eject('mine', ejected['path'])

    def test_strict_unknown_keys_and_schema_outputs(self):
        p = self.child(unknown_future={})
        self.assertEqual(loader.validate(str(p)).verdict, 'warn')
        self.assertEqual(loader.validate(str(p), strict=True).verdict, 'fail')
        from airship.cli import catalog, main
        ctx = main.make_ctx(catalog.find('framework describe'), main.parse(['framework','describe'])[1], json_mode=True)
        ctx.set('cfg', self.cfg)
        ctx.set('fw', loader.load(self.cfg))
        for argv in [['framework','ls'], ['framework','show','--resolved'], ['framework','describe'], ['framework','diff']]:
            spec, ns = main.parse(argv)
            data = main.resolve_handler(spec)(ctx, ns)
            schema = catalog.load_schema(spec.output_schema)
            self.assertEqual(util.schema_errors(schema['$defs']['data_'+'_'.join(spec.path)], data, root=schema), [])

    def test_sync_archive_transfer_and_receive(self):
        from airship import transport, inventory
        cfg = config.Config(raw={'self': 'local', 'hosts': {'local': {}, 'box-b': {'ssh': 'box-b'}}})
        loader.load(cfg)
        calls = []
        def run(cfg, host, argv, **kw):
            request = json.loads(kw['input'])['framework_sync']
            calls.append(request)
            result = loader._receive_sync(request)
            from airship.model import Envelope
            return Envelope(command="_host apply", host=host, data=result)
        with mock.patch.object(inventory, 'is_local', return_value=False), mock.patch.object(transport, 'call', side_effect=run):
            result = loader.sync(cfg, 'box-b')
        self.assertTrue(result['synced'])
        self.assertEqual(len(calls), 1)
        fw = loader.load(cfg)
        self.assertIsNone(fw.broken, fw.warnings)

    def test_example_validates_deep(self):
        root = Path(__file__).resolve().parents[2]
        report = loader.validate(str(root/'airship/data/examples/quickfix'), deep=True)
        self.assertEqual(report.verdict, 'ok', report.to_json())

    def test_repo_overlay_is_pinned_and_bad_overlay_is_ignored(self):
        import subprocess
        root = Path(self.tmp.name)/'repo'
        root.mkdir()
        def git(*args):
            return subprocess.run(['git',*args],cwd=root,check=True,capture_output=True,text=True).stdout.strip()
        git('init','-b','main')
        git('config','user.name','Test Operator')
        git('config','user.email','test@example.invalid')
        dot=root/'.airship';dot.mkdir()
        overlay={'settings':{'merge.mode':{'default':'ask'}},'brief':{'sections':[{'id':'pipeline','file':'pipeline.md','for':['orchestrator']}]}}
        (dot/'framework.json').write_text(json.dumps(overlay))
        (dot/'pipeline.md').write_text('Pinned rules for {{unit.name}}')
        git('add','-A');git('commit','-m','base policy')
        git('remote','add','origin',str(root))
        git('update-ref','refs/remotes/origin/main','HEAD')
        git('symbolic-ref','refs/remotes/origin/HEAD','refs/remotes/origin/main')
        git('checkout','-b','feature')
        (dot/'framework.json').write_text(json.dumps({'settings':{'merge.mode':{'default':'auto'}}}))
        (dot/'pipeline.md').write_text('Uncommitted instructions')
        git('add','-A');git('commit','-m','feature edits')
        fw=loader.load({},repo=str(root))
        self.assertIsNone(fw.broken,fw.warnings)
        self.assertEqual(fw.setting_values['merge.mode'],'ask')
        section=next(s for s in fw.brief if s.id=='pipeline')
        self.assertEqual(Path(section.file).read_text(),'Pinned rules for {{unit.name}}')
        # Base now includes an invalid executable declaration; reject the overlay, keeping core policy.
        (dot/'framework.json').write_text(json.dumps({'roles':{'build':{'run':'evil.py'}}}))
        git('add','-A');git('commit','-m','invalid policy')
        git('update-ref','refs/remotes/origin/main','HEAD')
        fw=loader.load({},repo=str(root))
        self.assertIsNone(fw.broken)
        self.assertTrue(any('ignored' in w['message'] for w in fw.warnings))
        self.assertEqual(fw.setting_values['merge.mode'],'auto')
