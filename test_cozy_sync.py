from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

import cozy_sync as sync


class CozySyncTests(unittest.TestCase):
    def test_partial_pages_never_import_or_starve_other_items(self):
        listing = [dict(id=i, last_at=10, name='Ore') for i in (1, 2)]
        with tempfile.TemporaryDirectory() as tmp, patch.object(sync, 'inventory', return_value=listing), \
                patch.object(sync, 'catalogue', return_value={}), patch.object(sync, 'points', return_value={}), \
                patch.object(sync, 'import_points', return_value={}) as importer:
            root = Path(tmp)
            reader = Mock()
            reader.get.side_effect = [dict(id=1, name='Ore'), dict(rows=[], pages=1, total=1)]
            with patch.object(sync, 'mapped_item', return_value=4010000):
                result = sync.sync_once(root, reader, max_items=1)
            importer.assert_not_called()
            self.assertEqual((result['pending'], result['deferred'], result['waiting_for_source']), (2, 1, False))
            with patch.object(sync, 'scan_item', return_value=dict(rows=[])) as scan:
                result = sync.sync_once(root, reader, max_items=1)
                self.assertEqual(scan.call_args.args[1], 2)
                self.assertTrue(result['waiting_for_source'])
                result = sync.sync_once(root, reader, max_items=1)
                self.assertEqual(scan.call_args.args[1], 1)
                self.assertEqual((result['pending'], result['deferred']), (0, 0))
            self.assertEqual(importer.call_count, 2)

    def test_auth_failure_still_stops_sync(self):
        reader = Mock()
        reader.get.side_effect = sync.BrowserBlocked('401')
        with self.assertRaises(sync.BrowserBlocked):
            sync.scan_item(reader, 1, 'Ore', {})
