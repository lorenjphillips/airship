"""Synthetic transcripts, CLI routing, incremental follow and idle CPU regression checks."""
from __future__ import annotations

import tests

import argparse
import io
import json
import os
from pathlib import Path
import queue
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import patch

from airship import config, errors, paths, store, util
from airship.cli import main, catalog
from airship.context import Ctx
from airship.core import state, transcript
from airship.runtimes import get
from airship.runtimes.claude.session import project_key
from airship.runtimes.transcript import Reader, bounded

FIXTURES = Path(__file__).parent / 'fixtures/transcript'
SID = '11111111-1111-4111-8111-111111111111'


class TranscriptTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.env = patch.dict(os.environ, {'HOME':str(self.root), 'AIRSHIP_HOME':str(self.root/'airship'),
                                           'CLAUDE_CONFIG_DIR':str(self.root/'claude'),
                                           'CODEX_HOME':str(self.root/'codex')})
        self.env.start()
        self.addCleanup(self.env.stop)
        self.session('claude')

    def session(self, runtime, sid=SID, fixture=None):
        if runtime == 'claude':
            file = self.root/'claude/projects'/project_key(str(self.root))/(sid+'.jsonl')
        else:
            file = self.root/'codex/sessions'/('rollout-fixture-'+sid+'.jsonl'+('.zst' if fixture and fixture.endswith('.zst') else ''))
        file.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(FIXTURES/(fixture or runtime+'.jsonl'), file)
        state.update('example', runtime=runtime, session_id=sid, dir=str(self.root), host='local', role='agent')
        self.file = file
        return file

    def command(self, **kw):
        args = dict(target='example', tail=200, before=None, follow=False, full=None)
        args.update(kw)
        return transcript.cmd_transcript(Ctx(host_id='local'), argparse.Namespace(**args))

    def test_claude_mapping(self):
        events = self.command()['events']
        self.assertEqual({e['kind'] for e in events}, {'notice','user','assistant','thinking','tool'})
        tools = [e['tool'] for e in events if e['kind']=='tool']
        self.assertEqual({t['category'] for t in tools}, {'shell','edit','read','search','web','task','plan','other'})
        self.assertEqual(len(tools), 12)
        self.assertEqual(next(t for t in tools if t['call_id']=='fail-1')['status'], 'error')
        self.assertEqual(next(t for t in tools if t['call_id']=='fail-1')['result']['exit'], 2)
        self.assertEqual(next(t for t in tools if t['call_id']=='pending')['status'], 'running')
        edit = next(t for t in tools if t['name']=='Edit')
        self.assertIn('--- a/example.txt\n+++ b/example.txt\n', edit['result']['diff'])
        self.assertIn('-hello\n+Hello\n', edit['result']['diff'])
        self.assertFalse(any('Subagent' in e['text'] for e in events))
        self.assertTrue(any(e.get('model')=='fixture-model' for e in events))
        self.assertEqual(events[0]['ts'], 1767225601.25)
        self.assertTrue(any(e['text']=='Conversation compacted.' for e in events))

    def test_codex_mapping_and_mirror_deduplication(self):
        self.session('codex')
        events = self.command()['events']
        self.assertEqual({e['kind'] for e in events}, {'notice','user','assistant','thinking','tool'})
        self.assertEqual(sum(e['kind']=='user' for e in events), 1)
        self.assertEqual(sum(e['kind']=='thinking' for e in events), 1)
        tools = [e['tool'] for e in events if 'tool' in e]
        self.assertEqual({t['category'] for t in tools}, {'shell','edit','read','search','web','task','plan','other'})
        edit = next(t for t in tools if t['call_id']=='patch-1')
        self.assertEqual(edit['status'], 'ok')
        self.assertIn('@@ -1,1 +1,1 @@\n-hello\n+Hello\n', edit['result']['diff'])
        self.assertIn('--- /dev/null\n+++ b/new.txt', edit['result']['diff'])
        for call in ('fail-1','patch-fail'):
            self.assertEqual(next(t for t in tools if t['call_id']==call)['status'], 'error')
        self.assertTrue(any(e['text']=='Earlier work summarized.' for e in events))

    def test_lifecycle_notices_never_expose_internal_slugs(self):
        from airship.runtimes.claude.transcript import ClaudeParser
        from airship.runtimes.codex.transcript import CodexParser
        fixture = FIXTURES / 'notices.jsonl'
        for line in fixture.read_text().splitlines():
            case = json.loads(line)
            parser = ClaudeParser(SID) if case['runtime'] == 'claude' else CodexParser(SID)
            events = parser.feed(case['record'], 0)
            self.assertEqual([e['text'] for e in events], case['expected'])

    def test_stable_ids_pagination_and_full(self):
        all_events = self.command()['events']
        newest = self.command(tail=4)
        older = self.command(tail=4, before=newest['before'])
        self.assertEqual(older['events']+newest['events'], all_events[-8:])
        self.assertEqual(newest['cursor'], self.command()['cursor'])
        accumulated=[]
        page=newest
        while True:
            accumulated=page['events']+accumulated
            if not page['before']:
                break
            page=self.command(tail=4,before=page['before'])
        self.assertEqual(accumulated, all_events)
        long = next(e for e in all_events if e['truncated'])
        self.assertEqual(len(long['text'].encode()), 16384)
        full = self.command(full=long['id'])['events'][0]
        self.assertEqual(len(full['text']), 9000)
        self.assertFalse(full['truncated'])
        with self.file.open('a') as stream:
            stream.write(json.dumps({'type':'user','uuid':'appended','message':{'content':'Next question'}})+'\n')
        self.assertEqual(self.command()['events'][:-1], all_events)
        for kwargs in ({'before':'garbage'}, {'tail':0}, {'full':'missing'}, {'full':long['id'],'follow':True}):
            with self.assertRaises(errors.AirshipError): self.command(**kwargs)
        old_cursor=newest['before']
        self.session('claude',sid='new-session')
        with self.assertRaises(errors.AirshipError): self.command(before=old_cursor)

    def test_default_tail_is_200_and_paging_exhausts_history(self):
        with self.file.open('w') as stream:
            for index in range(405):
                stream.write(json.dumps({'type':'user','uuid':str(index),'message':{'content':str(index)}})+'\n')
        newest=self.command()
        self.assertEqual(len(newest['events']),200)
        self.assertEqual(newest['events'][0]['text'],'205')
        older=self.command(before=newest['before'])
        oldest=self.command(before=older['before'])
        self.assertEqual([e['text'] for e in oldest['events']],list(map(str,range(5))))
        self.assertIsNone(oldest['before'])

    def test_all_output_caps_and_full_diff(self):
        parser=get('claude').transcript_parser(SID)
        event=parser.call({},'large','Edit',{'items':['x'*100]*1000},'edit','line\nsecond', 'é'*40000)
        parser.result('large', 'é'*9000)
        short=bounded(event)
        self.assertTrue(short['truncated'])
        self.assertLessEqual(len(json.dumps(short['tool']['input'],ensure_ascii=False).encode()),16384)
        self.assertEqual(len(short['tool']['result']['diff'].encode()),65536)
        self.assertEqual(len(short['tool']['result']['text'].encode()),16384)
        self.assertEqual(short['tool']['title'],'line')
        self.assertEqual(len(bounded(event,full=True)['tool']['result']['diff']),40000)

    def test_full_tool_output_and_diff_through_command(self):
        with self.file.open('a') as stream:
            for record in [
                {'type':'assistant','uuid':'large-call','message':{'content':[
                    {'type':'tool_use','id':'large-edit','name':'Write',
                     'input':{'file_path':'large.txt','content':'new line\n'*10000}}]}},
                {'type':'user','uuid':'large-result','message':{'content':[
                    {'type':'tool_result','tool_use_id':'large-edit','content':'output\n'*4000}]}}
            ]:
                stream.write(json.dumps(record)+'\n')
        event=self.command(tail=1)['events'][0]
        self.assertTrue(event['truncated'])
        self.assertEqual(len(event['tool']['result']['diff'].encode()),65536)
        full=self.command(full=event['id'])['events'][0]
        self.assertGreater(len(full['tool']['result']['diff']),65536)
        self.assertEqual(full['tool']['result']['text'],'output\n'*4000)

    def test_reader_detects_truncate_and_regrow_between_reads(self):
        reader=Reader(str(self.file),get('claude').transcript_parser(SID))
        reader.read()
        # A replacement larger than the old size must not look like an append.
        self.file.write_text(json.dumps({'type':'user','uuid':'rewritten','message':{'content':'z'*60000}})+'\n')
        reset,changed=reader.read()
        self.assertTrue(reset)
        self.assertEqual(len(reader.parser.events),1)
        self.assertEqual(changed[0]['text'],'z'*60000)

    def test_in_place_transcripts_use_runtime_home_and_recorded_directory(self):
        for runtime in ('claude', 'codex'):
            with self.subTest(runtime=runtime):
                self.session(runtime)
                expected = self.command()['events']
                state.update('example', origin='adopted', in_place=True)
                data = self.command()
                self.assertEqual(data['session_id'], SID)
                self.assertEqual(data['events'], expected)
                self.assertNotIn('reason', data)

    def test_in_place_codex_uses_known_session_without_open_rollout(self):
        from tests.fakes import FakeProcs
        self.session('codex')
        fake = FakeProcs()
        fake.add(321, 1, ['codex'])
        state.update('example', origin='adopted', in_place=True, pane_pid=321)
        with fake.installed(), patch('airship.runtimes.codex.session.open_rollouts', return_value=[]):
            self.assertEqual(self.command()['session_id'], SID)
            self.assertTrue(self.command()['events'])

    def test_in_place_follow_reads_events(self):
        state.update('example', origin='adopted', in_place=True)
        self._follow()

    def test_observed_transcript_outside_callers_runtime_home(self):
        for runtime in ('claude', 'codex'):
            with self.subTest(runtime=runtime):
                file = self.session(runtime)
                observed = self.root / 'native-home' / runtime / file.name
                observed.parent.mkdir(parents=True, exist_ok=True)
                file.rename(observed)
                state.update('example', origin='adopted', in_place=True, transcript=str(observed))
                self.assertEqual(self.command()['session_id'], SID)
                self.assertTrue(self.command()['events'])

    def test_observed_path_from_previous_session_is_not_reused(self):
        for runtime in ('claude', 'codex'):
            with self.subTest(runtime=runtime):
                file = self.session(runtime)
                state.update('example', in_place=True, transcript=str(file),
                             session_id='22222222-2222-4222-8222-222222222222')
                data = self.command()
                self.assertEqual(data['reason'], 'transcript_missing')
                self.assertEqual(data['events'], [])
                self.assertEqual(util.schema_errors(
                    catalog.load_schema('transcript'), data), [])

    def test_no_session_and_missing_unit(self):
        for runtime in ('claude', 'codex'):
            state.update('example', runtime=runtime, session_id=None, origin='adopted', in_place=True)
            data = self.command(follow=True)
            self.assertEqual(data['events'], [])
            self.assertIsNone(data['session_id'])
            self.assertEqual(data['reason'], 'session_unknown')
            state.update('example', session_id='22222222-2222-4222-8222-222222222222')
            data = self.command()
            self.assertEqual(data['session_id'], '22222222-2222-4222-8222-222222222222')
            self.assertEqual(data['reason'], 'transcript_missing')
        state.update('example', runtime=None)
        self.assertEqual(self.command()['reason'], 'runtime_unsupported')
        with patch('airship.core.units.list_units', return_value=[]):
            with self.assertRaises(errors.AirshipError) as caught: self.command(target='missing')
        self.assertEqual(caught.exception.code, 'unit_not_found')

    @unittest.skipUnless(shutil.which('zstd'), 'optional native zstd decoder unavailable')
    def test_compressed_codex_history(self):
        self.session('codex')
        expected=self.command()['events']
        self.file.unlink()
        self.session('codex',fixture='codex.jsonl.zst')
        self.assertEqual(self.command()['events'],expected)

    def test_compressed_without_decoder_is_notice(self):
        self.session('codex',fixture='codex.jsonl.zst')
        with patch('airship.runtimes.transcript.util.run',side_effect=FileNotFoundError):
            self.assertIn('Compressed history unavailable',self.command()['events'][0]['text'])

    def test_partial_malformed_and_unknown_records(self):
        reader=Reader(str(self.file),get('claude').transcript_parser(SID))
        reader.read()
        count=len(reader.parser.events)
        with self.file.open('ab') as stream:
            stream.write(b'not json\n[]\n{"type":"assistant","message":7}\n{"type":"future"}\n')
            stream.write(b'{"type":"user","uuid":"partial","message":{"content":"finished')
        _, changed=reader.read()
        self.assertEqual(changed,[])
        with self.file.open('ab') as stream: stream.write(b'"}}\n')
        _, changed=reader.read()
        self.assertEqual(changed[0]['text'],'finished')
        self.assertEqual(len(reader.parser.events),count+1)
        self.assertEqual(reader.read(),(False,[]))

    def test_incremental_tool_update_has_same_id(self):
        reader=Reader(str(self.file),get('claude').transcript_parser(SID))
        reader.read()
        pending=next(e for e in reader.parser.events.values() if e.get('tool',{}).get('call_id')=='pending')
        ident=pending['id']
        with self.file.open('a') as stream:
            stream.write(json.dumps({'type':'user','message':{'content':[{'type':'tool_result','tool_use_id':'pending','content':'done'}]}})+'\n')
        reset, changed=reader.read()
        self.assertFalse(reset)
        self.assertEqual(len(changed),1)
        self.assertEqual(changed[0]['id'],ident)
        self.assertEqual(changed[0]['tool']['status'],'ok')

    def _follow(self):
        events=queue.Queue()
        read_fd,write_fd=os.pipe()
        stdin=os.fdopen(read_fd,'rb',buffering=0)
        args=argparse.Namespace(target='example',tail=1,before=None,follow=True,full=None)
        failures=[]
        # Give the context a real pipe whose EOF can wake the watcher.
        def run():
            ctx=Ctx(host_id='local',emit=events.put)
            ctx.stdin=stdin
            try: transcript.cmd_transcript(ctx,args)
            except BaseException as e: failures.append(e)
        thread=threading.Thread(target=run)
        thread.start()
        self.assertEqual(events.get(timeout=3)['type'],'transcript')
        def cleanup():
            os.close(write_fd)
            thread.join(timeout=3)
            stdin.close()
            self.assertFalse(thread.is_alive())
            self.assertEqual(failures,[])
        self.addCleanup(cleanup)
        return events,thread

    def test_follow_growth_rotation_truncation_and_session_switch(self):
        events, thread=self._follow()
        def append(message):
            with self.file.open('a') as stream:
                stream.write(json.dumps({'type':'user','uuid':message,'message':{'content':message}})+'\n')
        append('appended')
        self.assertEqual(events.get(timeout=3)['data']['text'],'appended')
        self.file.rename(self.file.with_suffix('.old'))
        self.file.write_text('')
        append('replacement')
        self.assertEqual(events.get(timeout=3)['type'],'transcript_reset')
        self.assertEqual(events.get(timeout=3)['data']['text'],'replacement')
        self.file.write_text('')
        # Ensure the zero-byte truncate is observed before appending a longer replacement.
        self.assertEqual(events.get(timeout=3)['type'],'transcript_reset')
        append('after truncate')
        self.assertEqual(events.get(timeout=3)['data']['text'],'after truncate')
        self.session('claude',sid='new-session')
        reset=events.get(timeout=3)
        self.assertEqual(reset['type'],'transcript_reset')
        self.assertEqual(reset['data']['session_id'],'new-session')
        thread.join(timeout=3)
        self.assertFalse(thread.is_alive())

    def test_native_session_switch_without_status_state_update(self):
        from tests.fakes import FakeProcs
        fake=FakeProcs()
        fake.add(321,1,['claude'])
        state.update('example',pane_pid=321)
        records=self.root/'claude/sessions/321.json'
        records.parent.mkdir(parents=True,exist_ok=True)
        store.write_json(records,{'pid':321,'sessionId':SID})
        with fake.installed():
            events,thread=self._follow()
            second=self.file.with_name('native-new.jsonl')
            shutil.copyfile(self.file,second)
            store.write_json(records,{'pid':321,'sessionId':'native-new'})
            reset=events.get(timeout=3)
            self.assertEqual(reset['type'],'transcript_reset')
            self.assertEqual(reset['data']['session_id'],'native-new')
            self.assertEqual(state.get('example')['session_id'],SID)
            thread.join(timeout=3)
            self.assertFalse(thread.is_alive())

    def test_codex_native_discovery_is_cached_until_directory_changes(self):
        from tests.fakes import FakeProcs
        fake=FakeProcs()
        fake.add(321,1,['codex'])
        first=self.session('codex')
        def meta(path,sid):
            rows=path.read_text().splitlines()
            value=json.loads(rows[0])
            value['payload'].update(id=sid,cwd=str(self.root))
            rows[0]=json.dumps(value)
            path.write_text('\n'.join(rows)+'\n')
        meta(first,SID)
        st=state.update('example',pane_pid=321,session_id=None)
        adapter=get('codex')
        cache={}
        with fake.installed(), patch('airship.runtimes.codex.session.open_rollouts',return_value=[str(first)]) as opened:
            self.assertEqual(adapter.transcript_source(st,cache),(SID,str(first)))
            self.assertEqual(adapter.transcript_source(st,cache),(SID,str(first)))
            self.assertEqual(opened.call_count,1)
            sid='22222222-2222-4222-8222-222222222222'
            second=first.with_name('rollout-fixture-'+sid+'.jsonl')
            shutil.copyfile(first,second)
            meta(second,sid)
            opened.return_value=[str(second)]
            self.assertEqual(adapter.transcript_source(st,cache),(sid,str(second)))
            self.assertEqual(opened.call_count,2)
            # An ambiguous live session never falls back to an older stored id.
            st['session_id']=SID
            opened.return_value=[str(first),str(second)]
            self.assertEqual(adapter.transcript_source(st,cache),(None,None))

    def test_cli_follow_idle_cpu_and_eof(self):
        # Measure the command itself, after imports; no runtime or tmux is started.
        script='''import argparse,json,time,sys
from airship.context import Ctx
from airship.core.transcript import cmd_transcript
ctx=Ctx(host_id='local',emit=lambda e: print(json.dumps(e),flush=True))
ctx.stdin=sys.stdin.buffer
start=time.process_time()
cmd_transcript(ctx,argparse.Namespace(target='example',tail=1,before=None,follow=True,full=None))
print(json.dumps({'cpu':time.process_time()-start}),flush=True)
'''
        p=subprocess.Popen([sys.executable,'-c',script],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
        self.addCleanup(lambda: p.kill() if p.poll() is None else None)
        self.assertEqual(json.loads(p.stdout.readline())['type'],'transcript')
        time.sleep(1.5)
        p.stdin.close()
        p.stdin=None
        out,err=p.communicate(timeout=5)
        self.assertEqual(p.returncode,0,err)
        self.assertEqual(err,'')
        self.assertLess(json.loads(out)['cpu'],.10)

    def test_cli_broken_pipe_has_no_traceback_or_log(self):
        p=subprocess.Popen([sys.executable,'-m','airship','transcript','example','--host','local','--follow','--json'],
                           stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE)
        self.addCleanup(lambda: p.kill() if p.poll() is None else None)
        p.stdout.close()
        p.wait(timeout=8)
        p.stdin.close()
        err=p.stderr.read()
        p.stderr.close()
        self.assertEqual(p.returncode,0,err)
        self.assertNotIn(b'Traceback',err)
        log=paths.logs_dir()/'airship.log'
        self.assertFalse(log.exists() and 'BrokenPipe' in log.read_text())

    def test_cli_envelope_catalog_and_remote_flags(self):
        spec=catalog.find('transcript')
        self.assertTrue(spec.agent_safe)
        self.assertEqual(spec.scope,'remote')
        env=main.dispatch(['transcript','example','--json','--host','local','--tail','2'])
        self.assertTrue(env.ok,env.error)
        from airship import util
        schema=catalog.load_schema('transcript')
        self.assertEqual(util.schema_errors(schema,env.data),[])
        self.assertEqual(len(env.data['events']),2)
        from airship.cli.envelope import ok
        cfg=config.Config(raw={'version':1,'self':'local','hosts':{'local':{},'box-a':{'ssh':'example-host'}}})
        ctx=Ctx(cfg=cfg,host_id='local')
        _,args=main.parse(['transcript','box-a:example','--tail','3','--before','opaque','--json'])
        main._target_host(ctx,spec,args)
        with patch('airship.cli.main.transport.call',return_value=ok('transcript','box-a',{})) as call:
            main._route(ctx,spec,args,main._forward_argv(spec,args))
        self.assertEqual(call.call_args.args[1],'box-a')
        argv=call.call_args.args[2]
        self.assertIn('--before',argv)
        self.assertIn('opaque',argv)
        self.assertIn('example',argv)

    def test_remote_follow_keeps_stdin_until_local_eof(self):
        from airship.cli.envelope import ok
        import queue as queues
        cfg=config.Config(raw={'version':1,'self':'local','hosts':{'local':{},'box-a':{'ssh':'example-host'}}})
        ctx=Ctx(cfg=cfg,host_id='local')
        r,w=os.pipe()
        ctx.stdin=os.fdopen(r,'rb',buffering=0)
        _,args=main.parse(['transcript','example','--host','box-a','--follow','--json'])
        def stream(*unused, input=None, **kw):
            self.assertIsInstance(input,queues.Queue)
            with self.assertRaises(queues.Empty): input.get(timeout=.15)
            os.close(w)
            self.assertIsNone(input.get(timeout=2))
            return ok('transcript','box-a',{})
        try:
            with patch('airship.cli.main.transport.stream',side_effect=stream):
                env=main._route(ctx,catalog.find('transcript'),args,main._forward_argv(catalog.find('transcript'),args))
            self.assertTrue(env.ok)
        finally: ctx.stdin.close()


if __name__ == '__main__': unittest.main()
