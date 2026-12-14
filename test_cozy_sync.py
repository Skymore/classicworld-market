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

    def test_changed_or_removed_item_does_not_block_other_items_or_replace_history(self):
        for detail in [dict(id=1, name='New name'), dict(id=3, name='Ore'),
                       sync.MissingExport('Item export not found')]:
            with self.subTest(detail=detail), tempfile.TemporaryDirectory() as tmp, \
                    patch.object(sync, 'catalogue', return_value={}), \
                    patch.object(sync, 'mapped_item', return_value=4010000), \
                    patch.object(sync, 'points', return_value={}), \
                    patch.object(sync, 'import_points', return_value={}) as importer:
                root = Path(tmp)
                home = root/'shared_data/cozy-sync'
                listing = [dict(id=i, last_at=10, name='Ore') for i in (1, 2)]
                previous = dict(cozy_id=1, name_en='Old name', rows=[{'price': 42}])
                sync.write_json(home/'snapshot/1.json', previous)
                sync.write_json(home/'active-inventory.json', listing)
                receipt = dict(downloaded_last_at=10, imported_last_at=8)
                sync.write_json(home/'state.json', dict(active=True, items={'1':receipt}))
                reader = Mock()
                reader.get.side_effect = [detail, dict(id=2, name='Ore'), dict(rows=[], pages=1, total=0)]
                result = sync.sync_once(root, reader)
                self.assertEqual((result['items_imported'], result['pending'], result['deferred']), (1, 1, 1))
                self.assertTrue(result['waiting_for_source'])
                importer.assert_called_once()
                state = sync.read_json(home/'state.json')
                self.assertFalse(state['active'])
                self.assertEqual(state['items']['1'], receipt)
                self.assertEqual(sync.read_json(home/'snapshot/1.json'), previous)
                self.assertEqual(state['items']['2']['imported_last_at'], 10)

    def test_auth_failure_still_stops_sync(self):
        reader = Mock()
        reader.get.side_effect = sync.BrowserBlocked('401')
        with self.assertRaises(sync.BrowserBlocked):
            sync.scan_item(reader, 1, 'Ore', {})
