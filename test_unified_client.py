import argparse
import os
import subprocess
import sys
import tempfile
import threading
import unittest
import io
import contextlib
from pathlib import Path
from unittest.mock import patch
from unified_client import CollectorRuntime
from build_unified_client import modules

class UnifiedTests(unittest.TestCase):
    def test_session_statistics_use_saved_captures_not_uploads_or_room_progress(self):
        from market_passive import Collector
        from scanner_desktop import DesktopController
        from unittest.mock import Mock
        with tempfile.TemporaryDirectory() as folder:
            options=argparse.Namespace(home=Path(folder),config=None,folder=None,backend='windows',no_update=True)
            with patch('threading.Thread.start'):
                runtime=CollectorRuntime(options,[])
            capture=Collector(Path(folder)/'captures',on_event=runtime._notify)
            capture.event('shop_list',file='first.json',item_count=3)
            controller=DesktopController(runtime,modules={'LeaseStopEvent':threading.Event},windows=lambda:[])
            self.assertEqual(controller.snapshot()['run_items'],3,'early captures survive listener registration')
            controller._on_scan('full_scanning_room_8_channel_12')
            capture.event('shop_list',file='first.json',item_count=3)
            capture.event('observation_rejected',file='bad.json',item_count=99)
            runtime._notify({'type':'uploaded','count':150})
            runtime._notify({'type':'upload_error'})
            self.assertEqual(controller.snapshot()['run_shops'],1)
            self.assertEqual(controller.snapshot()['run_items'],3)
            controller._on_scan('full_scanning_room_9_channel_1')
            controller._change(phase='paused')
            capture.event('shop_list',file='second.json',item_count=2)
            controller._change(phase='stopped',mode='manual')
            capture.event('shop_list',file='empty.json',item_count=0)
            self.assertEqual(controller.snapshot()['run_shops'],3)
            self.assertEqual(controller.snapshot()['run_items'],5)
            self.assertEqual(controller.snapshot()['run_started_at'],runtime.statistics()['run_started_at'])
            with patch('threading.Thread.start'):
                next_runtime=CollectorRuntime(options,[])
            self.assertEqual(next_runtime.statistics()['run_shops'],0,'fresh launch does not count historical files')

    def test_sweep_engine_receives_each_new_capture_file_once(self):
        with tempfile.TemporaryDirectory() as folder:
            options=argparse.Namespace(home=Path(folder),config=None,folder=None,backend='windows',no_update=True)
            with patch('threading.Thread.start'):
                runtime=CollectorRuntime(options,[])
            seen=[]
            runtime.add_listener(seen.append)
            runtime._notify({'type':'captured','file':'shop_a.json','items':2})
            runtime._notify({'type':'captured','file':'shop_a.json','items':2})
            self.assertEqual([e['type'] for e in seen],['captured','run_stats'])
            self.assertEqual(seen[0]['file'],'shop_a.json')

    def test_capture_failure_keeps_traceback_in_runtime_log(self):
        with tempfile.TemporaryDirectory() as folder:
            options=argparse.Namespace(home=Path(folder),config=None,folder=None,
                backend='windows',no_update=True)
            with patch('threading.Thread.start'):
                runtime=CollectorRuntime(options,[])
            output=io.StringIO()
            with patch('shared_client.ensure_identity',return_value={}), \
                 patch('shared_client.main',side_effect=PermissionError('synthetic locked status')), \
                 contextlib.redirect_stdout(output), contextlib.redirect_stderr(output):
                runtime._run()
            self.assertEqual(runtime.error,'synthetic locked status')
            self.assertIn('collector_runtime_failed',output.getvalue())
            self.assertIn('Traceback',output.getvalue())
            self.assertIn('PermissionError',output.getvalue())

    @unittest.skipUnless(os.name == 'nt', 'Windows windowed launcher')
    def test_windowed_diagnostics_preserve_old_updater_pipes(self):
        code = ('import sys; sys.stdin = sys.stdout = sys.stderr = None; '
                'from unified_client import prepare_standard_streams; '
                'prepare_standard_streams(); '
                'print("diagnostic output", flush=True); '
                'print("diagnostic error", file=sys.stderr, flush=True)')
        result = subprocess.run([sys.executable, '-c', code], capture_output=True,
                                creationflags=subprocess.CREATE_NO_WINDOW, timeout=15)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), b'diagnostic output')
        self.assertEqual(result.stderr.strip(), b'diagnostic error')

    def test_existing_identity_paths_and_update_arguments_are_preserved(self):
        with tempfile.TemporaryDirectory() as folder:
            home=Path(folder)/'existing'
            options=argparse.Namespace(home=home,config=Path(folder)/'owner.json',
                folder=Path(folder)/'captures',backend='windows',no_update=True)
            launch=['--home',str(home),'--auto-start']
            with patch('threading.Thread.start'):
                runtime=CollectorRuntime(options,launch)
            with patch('shared_client.ensure_identity',return_value={'token':'existing'}) as identity, \
                 patch('shared_client.main') as capture:
                runtime._run()
            identity.assert_called_once_with(options.config)
            self.assertEqual(capture.call_args.kwargs['update_argv'],launch)
            gate=capture.call_args.kwargs['prepare_update']
            self.assertFalse(gate())
            runtime.update_gate=lambda:True
            self.assertTrue(gate())
            self.assertIs(capture.call_args.kwargs['stop_event'],runtime.stop_event)
            self.assertIn(str(options.folder),capture.call_args.args[0])
            self.assertIn('--no-update',capture.call_args.args[0])

    def test_collector_and_scanner_runtime_modules_do_not_collide(self):
        root=Path(__file__).resolve().parent
        self.assertTrue((root/'scanner/market_screen_scanner/scanner_gui.py').is_file())
        shared = modules(root,['shared_client']) & modules(root/'scanner',['market_screen_scanner.scanner_gui'])
        self.assertFalse(shared - {'character_snapshot'})
        self.assertEqual((root/'character_snapshot.py').read_text(encoding='utf-8-sig'),
                         (root/'scanner/character_snapshot.py').read_text(encoding='utf-8-sig'))

    def test_download_marks_are_removed_only_from_manifest_files(self):
        # Linux allows ':' in names, so 'x.dll:Zone.Identifier' stands in for
        # the Windows stream of the same name.
        from unified_client import clear_download_marks
        import json
        with tempfile.TemporaryDirectory() as folder:
            root=Path(folder)/'ClassicWorldCollector'
            (root/'_internal').mkdir(parents=True)
            names=['_internal/Python.Runtime.dll','ClassicWorldCollector.exe','../outside.dll','install-manifest.json']
            (root/'install-manifest.json').write_text(json.dumps(dict(files=names)),encoding='utf-8')
            marks=[root/'_internal/Python.Runtime.dll:Zone.Identifier',root/'ClassicWorldCollector.exe:Zone.Identifier']
            outside=Path(folder)/'outside.dll:Zone.Identifier'
            unlisted=root/'_internal/extra.dll:Zone.Identifier'
            for path in [*marks,outside,unlisted]:
                path.write_text('[ZoneTransfer]\nZoneId=3\n')
            self.assertEqual(clear_download_marks(root),0)
            self.assertFalse(any(path.exists() for path in marks))
            self.assertTrue(outside.exists() and unlisted.exists())
            # A mark that cannot be removed is reported; a missing manifest is not an error.
            marks[0].write_text('[ZoneTransfer]\nZoneId=3\n')
            real_remove=os.remove
            def deny(path):
                if path.endswith('Python.Runtime.dll:Zone.Identifier'):
                    raise PermissionError(path)
                real_remove(path)
            with patch('os.remove',side_effect=deny):
                self.assertEqual(clear_download_marks(root),1)
            self.assertEqual(clear_download_marks(Path(folder)/'missing'),0)
