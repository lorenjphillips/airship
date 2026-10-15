"""JSON hook execution: failures, environment isolation, state and deadlines."""
import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock
from airship import errors, paths, store
from airship.framework import exec as hooks
from airship.framework.model import Framework


class TestFrameworkExec(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.env = mock.patch.dict(os.environ, {'AIRSHIP_HOME': self.tmp.name, 'AIRSHIP_UNIT':'forged', 'TMUX_PANE':'%7', 'TMUX':'foreign'})
        self.env.start()
        self.root = Path(self.tmp.name) / 'framework'
        self.root.mkdir()
        (self.root / 'framework.json').write_text('{}')
        self.fw = Framework(name='custom', path=str(self.root.resolve()))

    def tearDown(self):
        self.env.stop()
        self.tmp.cleanup()

    def entry(self, text):
        p = self.root / 'hook.py'
        p.write_text(text)
        return str(p)

    def test_isolated_env_and_state_round_trip(self):
        path = self.entry("import json,sys,os\nr=json.load(sys.stdin)\nassert all(k not in os.environ for k in ['AIRSHIP_UNIT','TMUX','TMUX_PANE'])\njson.dump({'api':1,'ok':True,'result':{'id':r['id'],'cwd':os.getcwd()},'state':{'n':r['state'].get('n',0)+1}},sys.stdout)\n")
        result = hooks.call(self.fw, path, 'tick.check:idle', {}, timeout=2)
        self.assertEqual(result['id'], 'idle')
        self.assertEqual(result['cwd'], str(self.root.resolve()))
        hooks.call(self.fw, path, 'tick.check:idle', {}, timeout=2)
        state_path = hooks._state_file(self.fw, 'tick.check', 'idle')
        self.assertEqual(store.read_json(state_path), {'n':2})
        hooks.call(self.fw, path, 'tick.check:idle', {'$dry_run':True}, timeout=2)
        self.assertEqual(store.read_json(state_path), {'n':2})

    def test_failures_include_details_and_stderr(self):
        programs = ["import sys\nsys.stderr.write('failure detail\\n')\nraise SystemExit(1)",
                    "import sys\nsys.stdout.write('garbage')",
                    "import json,sys\njson.dump({'api':1,'ok':False,'error':{'message':'refused','hint':'fix it'}},sys.stdout)",
                    "import json,sys\njson.dump({'api':2,'ok':True},sys.stdout)",
                    "import json,sys\njson.dump({'api':1,'ok':True,'state':[]},sys.stdout)",
                    "import sys\nsys.stdout.write('x'*(2**20+1))"]
        for program in programs:
            with self.subTest(program=program), self.assertRaises(errors.AirshipError) as cm:
                hooks.call(self.fw, self.entry(program), 'status.collect', {}, timeout=2)
            self.assertEqual(cm.exception.code, 'framework_hook_failed')
            self.assertIn('stderr_tail', cm.exception.details)
        with self.assertRaises(errors.AirshipError) as cm:
            hooks.call(self.fw, self.entry('import time\ntime.sleep(10)'), 'status.collect', {}, timeout=.05)
        self.assertIn('timed out', cm.exception.details['reason'])

    def test_large_state_is_rejected_even_dry_run(self):
        path = self.entry("import json,sys\njson.dump({'api':1,'ok':True,'state':{'x':'a'*70000}},sys.stdout)")
        with self.assertRaises(errors.AirshipError):
            hooks.call(self.fw, path, 'status.collect', {'$dry_run':True}, timeout=2)

    def test_missing_entry_non_executable_and_unknown_hook(self):
        for entry, name in [(str(self.root/'missing.py'),'describe'), (self.entry(''), 'unknown')]:
            with self.assertRaises(errors.AirshipError):
                hooks.call(self.fw, entry, name, {}, timeout=2)
        file = self.root/'hook.sh';file.write_text('#!/bin/sh\n')
        with self.assertRaises(errors.AirshipError):
            hooks.call(self.fw, str(file), 'describe', {}, timeout=2)

    def test_invalid_result_does_not_persist_state(self):
        path=self.entry("import json,sys\njson.dump({'api':1,'ok':True,'result':[],'state':{'n':1}},sys.stdout)")
        with self.assertRaises(errors.AirshipError):
            hooks.call(self.fw,path,'tick.check',{},timeout=2)
        self.assertFalse(hooks._state_file(self.fw,'tick.check','').exists())
