"""Synthetic ownership, bounded indexing, snapshot paging and context anchors."""
from __future__ import annotations
import tests
import argparse
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from airship import config, errors, paths, store
from airship.context import Ctx
from airship.cli import main, catalog
from airship.core import search, state, transcript
from airship.runtimes.claude.session import project_key

SID = '11111111-1111-4111-8111-111111111111'
NEXT = '22222222-2222-4222-8222-222222222222'

class SearchTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(); self.addCleanup(temp.cleanup); self.root = Path(temp.name)
        env = patch.dict(os.environ, {'HOME': str(self.root), 'AIRSHIP_HOME': str(self.root/'airship'),
                                     'CLAUDE_CONFIG_DIR': str(self.root/'native'), 'CODEX_HOME':str(self.root/'other')})
        env.start(); self.addCleanup(env.stop)
        self.ctx = Ctx(host_id='local', cfg=config.load())
        self.file = self.session('example', SID, ['Decision alpha', 'run ALPHA now', 'Earlier explanation αlpha'])

    def session(self, unit, sid, texts):
        file = self.root/'native/projects'/project_key(str(self.root))/(sid+'.jsonl')
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(''.join(json.dumps({'type':'assistant', 'uuid':str(i), 'timestamp':100+i,
                          'message':{'content':text}})+'\n' for i, text in enumerate(texts)))
        state.update(unit, runtime='claude', session_id=sid, dir=str(self.root), host='local', role='agent')
        return file

    def run_search(self, query='alpha', target=None, limit=30, before=None, host=None):
        return search.cmd_search(self.ctx, argparse.Namespace(query=query,target=target,limit=limit,before=before,host=host))

    def test_literal_case_insensitive_newest_first_and_ranges(self):
        page = self.run_search()
        self.assertTrue(page['complete']); self.assertIsNone(page['before'])
        self.assertEqual([r['snippet'] for r in page['results']], ['run ALPHA now','Decision alpha'])
        for hit in page['results']:
            a,b = hit['ranges'][0]; self.assertEqual(hit['snippet'][a:b].casefold(), 'alpha')
        self.assertFalse(self.run_search('.*')['results'])

    def test_unicode_expansion_ranges_are_original_scalars(self):
        self.session('unicode', NEXT, ['Straße ☀ café'])
        hit = self.run_search('STRASSE')['results'][0]
        self.assertEqual(hit['snippet'][slice(*hit['ranges'][0])], 'Straße')
        self.assertTrue(self.run_search('CAFÉ')['results'])

    def test_paging_snapshot_survives_append(self):
        page = self.run_search(limit=1)
        with self.file.open('a') as stream:
            stream.write(json.dumps({'type':'assistant','uuid':'later','timestamp':500,'message':{'content':'alpha newer'}})+'\n')
        self.run_search()
        next_page = self.run_search(limit=1,before=page['before'])
        self.assertEqual(next_page['results'][0]['snippet'], 'Decision alpha')
        self.assertIsNone(next_page['before'])
        self.assertNotEqual(page['results'][0]['event_id'], next_page['results'][0]['event_id'])

    def test_earlier_sessions_survive_change_and_close(self):
        self.session('example', NEXT, ['alpha new session'])
        state.delete('example')
        page = self.run_search(target='example')
        self.assertEqual({r['session_id'] for r in page['results']}, {SID,NEXT})

    def test_preexisting_history_is_searchable(self):
        store.write_json(paths.history_file('h-abcdef123456'), {'id':'h-abcdef123456','host':'local','name':'closed','runtime':'claude','session_id':SID,'cwd':str(self.root)})
        self.assertEqual(len(self.run_search(target='closed')['results']),2)

    def test_unowned_session_in_same_directory_is_excluded(self):
        extra = self.file.with_name(NEXT+'.jsonl'); extra.write_text(self.file.read_text())
        self.assertEqual(len(self.run_search()['results']),2)

    def test_search_anchor_context_and_full_without_live_unit(self):
        hit = self.run_search()['results'][0]; state.delete('example')
        args = dict(target='example',session=SID,around=hit['event_id'],tail=4,follow=False,before=None,full=None)
        context = transcript.cmd_transcript(self.ctx,argparse.Namespace(**args))
        self.assertIn(hit['event_id'], [e['id'] for e in context['events']])
        args.update(around=None,full=hit['event_id'])
        self.assertEqual(len(transcript.cmd_transcript(self.ctx,argparse.Namespace(**args))['events']),1)

    def test_bounded_scan_continues_until_complete(self):
        with patch.object(search,'_BYTES',1):
            page = self.run_search(); turns=0
            while not page['complete']:
                self.assertFalse(page['results']); self.assertIsNotNone(page['before'])
                page = self.run_search(before=page['before']); turns+=1
                self.assertLess(turns,10)
        self.assertEqual(len(page['results']),2)
        self.assertGreater(turns,0)

    def test_bad_queries_limits_and_cursor_scope(self):
        token = self.run_search(limit=1)['before']
        for kwargs in ({'query':''},{'query':'x'*257},{'limit':0},{'limit':101},{'before':'bad'}, {'query':'decision','before':token}):
            with self.subTest(kwargs=kwargs), self.assertRaises(errors.AirshipError) as caught:
                self.run_search(**kwargs)
            self.assertEqual(caught.exception.code,'invalid_value')

    def test_all_hosts_and_explicit_host_target(self):
        page = self.run_search(host='all',limit=1)
        self.assertEqual(len(page['results']),1)
        self.assertEqual(len(self.run_search(host='all',limit=1,before=page['before'])['results']),1)
        self.assertEqual(len(self.run_search(target='local:example')['results']),2)

    def test_tool_result_pairing_across_index_chunks(self):
        records = [{'type':'assistant','uuid':'call','timestamp':100,'message':{'content':[{'type':'tool_use','id':'call-1','name':'Bash','input':{'command':'echo alpha'}}]}},
                   {'type':'user','uuid':'output','message':{'content':[{'type':'tool_result','tool_use_id':'call-1','content':'alpha output'}]}}]
        self.file.write_text(''.join(json.dumps(r)+'\n' for r in records))
        with patch.object(search,'_BYTES',1):
            page=self.run_search()
            while not page['complete']: page=self.run_search(before=page['before'])
        self.assertEqual(len(page['results']),1)
        self.assertIn('alpha output',page['results'][0]['snippet'])

    def test_codex_archived_rollout_is_found(self):
        from airship.runtimes.codex.session import rollout_path
        file=self.root/'other/archived_sessions'/('rollout-example-'+NEXT+'.jsonl')
        file.parent.mkdir(parents=True)
        file.write_text(json.dumps({'timestamp':100,'type':'response_item','payload':{'id':'example','type':'message','role':'assistant','content':[{'type':'output_text','text':'alpha archived'}]}})+'\n')
        state.update('archived', runtime='codex',session_id=NEXT,dir=str(self.root),host='local')
        self.assertEqual(rollout_path(NEXT),str(file))
        self.assertEqual(self.run_search(target='archived')['results'][0]['snippet'],'alpha archived')

    def test_replaced_source_hides_removed_events_but_preserves_snapshot(self):
        first = self.run_search(limit=1)
        self.file.write_text(json.dumps({'type':'assistant','uuid':'replacement','timestamp':200,'message':{'content':'alpha replaced'}})+'\n')
        self.assertEqual([r['snippet'] for r in self.run_search()['results']], ['alpha replaced'])
        old = self.run_search(limit=1,before=first['before'])
        self.assertEqual(old['results'][0]['snippet'],'Decision alpha')

    def test_cross_host_merge_pages_without_dropping_unconsumed_hits(self):
        from types import SimpleNamespace
        from airship.model import Envelope
        remote_id = search.hashlib.sha256(json.dumps(['alpha',None,'remote']).encode()).hexdigest()
        token = search._encode({'v':1,'q':remote_id,'snapshot':'a'*32})
        hit = {'host':'remote','unit':'other','session_id':NEXT,'event_id':'remote-event','runtime':'claude','ts':200,'snippet':'alpha remote','ranges':[[0,5]]}
        def call(cfg, host, args, **kw):
            return Envelope(ok=True,command='search',host='remote',data={'results':[] if '--before' in args else [hit],'complete':True,'before':None,'cursor':token,'warnings':[]})
        with patch.object(search.inventory,'hosts',return_value=[SimpleNamespace(id='local'),SimpleNamespace(id='remote')]), patch.object(search.inventory,'is_local',side_effect=lambda cfg,h:h=='local'), patch.object(search.transport,'call',side_effect=call):
            seen=[]; before=None
            for _ in range(4):
                page=self.run_search(host='all',limit=1,before=before)
                seen += page['results']; before=page['before']
                if before is None: break
        self.assertEqual([r['snippet'] for r in seen],['alpha remote','run ALPHA now','Decision alpha'])

    def test_partial_host_failure_preserves_successful_results(self):
        from types import SimpleNamespace
        from airship.model import Envelope
        with patch.object(search.inventory,'hosts',return_value=[SimpleNamespace(id='local'),SimpleNamespace(id='remote')]), patch.object(search.inventory,'is_local',side_effect=lambda cfg,h:h=='local'), patch.object(search.transport,'call',return_value=Envelope(ok=False,command='search',host='remote',error={'kind':'unreachable','code':'unreachable','message':'offline'})):
            with self.assertRaises(errors.AirshipError) as caught: self.run_search(host='all')
        self.assertEqual(caught.exception.exit_code,8)
        self.assertEqual(len(caught.exception.data['results']),2)

    def test_snippet_chunk_boundary_unicode_and_bounded_memory(self):
        import tracemalloc
        value = 'x' * 4094 + 'Straße'
        snippet, ranges = search._snippet(value, 'STRASSE')
        self.assertEqual(snippet[slice(*ranges[0])], 'Straße')
        large = 'x' * 2_000_000 + ' alpha'
        tracemalloc.start()
        try:
            snippet, ranges = search._snippet(large, 'alpha')
            peak = tracemalloc.get_traced_memory()[1]
        finally:
            tracemalloc.stop()
        self.assertEqual(snippet[slice(*ranges[0])], 'alpha')
        self.assertLess(peak, 8 * 1024 * 1024, 'snippet mapping must not scale with full tool output')

    def test_large_context_is_capped_and_full_read_keeps_anchor(self):
        value = 'x' * 100_000 + ' alpha'
        self.file.write_text(json.dumps({'type':'assistant','uuid':'large','timestamp':200,'message':{'content':value}})+'\n')
        hit = self.run_search()['results'][0]
        args = dict(target='example',session=SID,around=hit['event_id'],tail=4,follow=False,before=None,full=None)
        page=transcript.cmd_transcript(self.ctx,argparse.Namespace(**args))
        self.assertTrue(page['events'][0]['truncated'])
        self.assertLessEqual(len(page['events'][0]['text'].encode()),16384)
        args.update(around=None,full=hit['event_id'])
        full=transcript.cmd_transcript(self.ctx,argparse.Namespace(**args))
        self.assertEqual(full['events'][0]['text'],value)
        self.assertEqual(full['events'][0]['id'],hit['event_id'])

    def test_single_remote_failure_keeps_transport_exit(self):
        from airship.model import Envelope
        with patch.object(search.inventory,'is_local',return_value=False), patch.object(search.transport,'call',return_value=Envelope(ok=False,command='search',host='remote',error={'kind':'unreachable','code':'unreachable','message':'offline'})):
            with self.assertRaises(errors.AirshipError) as caught: self.run_search(host='remote')
        self.assertEqual(caught.exception.exit_code,7)

    def test_catalog_and_dispatch(self):
        self.assertEqual(catalog.find(('search',)).output_schema,'search')
        env=main.dispatch(['search','alpha','example','--json'])
        self.assertTrue(env.ok,env.error)
        self.assertEqual(len(env.data['results']),2)

    def test_missing_history_is_explicit(self):
        self.file.unlink()
        page=self.run_search()
        self.assertFalse(page['results']); self.assertTrue(page['warnings'])
