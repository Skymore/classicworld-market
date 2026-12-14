"""Incremental Cozy item evidence through the user's regular Chrome session."""
import argparse
from contextlib import closing
import hashlib
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import time

from mesowatch_bridge import BridgeReader, prepare_extension
from mesowatch_sync import read_json, write_json, worker_lock
from mesowatch_convert import normalized_name
from cozy_points import points
from mesowatch_bridge import BrowserBlocked, MissingExport

ROOT = Path(__file__).resolve().parent
HOME = ROOT / 'shared_data/cozy-sync'
ORIGIN = 'https://cozy.markets'
SIGHTINGS = ORIGIN + '/api/items/175/sightings?page=1&size=25&sort=at&dir=desc&within=21600&group=1'
LIST = ORIGIN + '/api/items?page={page}&size=100&sort=last_at&dir=desc'
DETAIL = ORIGIN + '/api/items/{cozy_id}?chart=1'
ROWS = ORIGIN + '/api/items/{cozy_id}/sightings?page={page}&size=100&sort=at&dir=desc&within=21600&group=0'


def allowed_url(url):
    from urllib.parse import urlsplit, parse_qsl
    parsed = urlsplit(url)
    return (parsed.scheme == 'https' and parsed.netloc == 'cozy.markets'
            and re.fullmatch(r'/api/items(?:/[0-9]+(?:/sightings)?)?', parsed.path) is not None
            and not parsed.fragment
            and all(key in {'page', 'size', 'sort', 'dir', 'within', 'group', 'show', 'shop', 'chart'}
                    for key, _ in parse_qsl(parsed.query, keep_blank_values=True)))


def item_export(url):
    return re.fullmatch(r'https://cozy\.markets/api/items/[0-9]+(?:/sightings)?\?.+', url) is not None


def catalogue(root):
    path = (root / 'item_database/items.sqlite').resolve()
    with closing(sqlite3.connect(path.as_uri()+'?mode=ro', uri=True)) as db:
        return {item: name for item, name in db.execute('SELECT item_id,name_en FROM items')}


def mapped_item(detail, local):
    info = detail.get('info') or {}
    icon = info.get('iconKey')
    if not isinstance(icon, str) or not icon.isdecimal():
        return None
    item = int(icon)
    if local.get(item) is None or normalized_name(local[item]) != normalized_name(detail['name']):
        return None
    return item


def inventory(reader):
    first = reader.get(LIST.format(page=1))
    if not isinstance(first.get('rows'), list) or not 1 <= first.get('pages', 0) <= 500:
        raise ValueError('Incomplete Cozy item list')
    rows = list(first['rows'])
    for page in range(2, first['pages']+1):
        part = reader.get(LIST.format(page=page))
        if part.get('page') != page or part.get('pages') != first['pages']:
            raise ValueError('Item list changed during pagination')
        rows.extend(part['rows'])
    if len(rows) != first['total']:
        raise ValueError('Incomplete Cozy item list')
    return rows


class IncompleteSightings(ValueError):
    """A partial item must never replace its previous evidence."""


def scan_item(reader, cozy_id, name, local):
    detail = reader.get(DETAIL.format(cozy_id=cozy_id))
    if detail.get('id') != cozy_id or detail.get('name') != name:
        # The frozen list can outlive a rename or a removed item. Preserve
        # its old receipt and let the remaining items finish before retry.
        raise IncompleteSightings('Item details changed during download')
    item = mapped_item(detail, local)
    if item is None:
        return None
    first = reader.get(ROWS.format(cozy_id=cozy_id, page=1))
    if not isinstance(first.get('rows'), list) or not 1 <= first.get('pages', 0) <= 200:
        raise IncompleteSightings('Incomplete Cozy sightings')
    rows = list(first['rows'])
    for page in range(2, first['pages']+1):
        part = reader.get(ROWS.format(cozy_id=cozy_id, page=page))
        if (part.get('page') != page or part.get('total') != first.get('total')
                or part.get('pages') != first['pages'] or not isinstance(part.get('rows'), list)):
            raise IncompleteSightings('Sightings changed during pagination')
        rows.extend(part['rows'])
    if len(rows) != first.get('total'):
        raise IncompleteSightings('Incomplete Cozy sightings')
    return {'source':'cozy','world':'Windia','cozy_id':cozy_id,'item_id':item,
            'name_en':name,'captured_at':time.time(),'rows':rows}


def sync_once(root, reader, *, max_items=30):
    home = root / 'shared_data/cozy-sync'
    state_path = home / 'state.json'
    state = read_json(state_path, {'items': {}})
    listing_path = home / 'active-inventory.json'
    listing = read_json(listing_path) if state.get('active') else None
    if listing is None:
        listing = inventory(reader)
        write_json(listing_path, listing)
        state['active'] = True
        write_json(state_path, state)
    local = catalogue(root)
    changed = [row for row in listing if row.get('last_at') and
               (not isinstance(state['items'].get(str(row['id'])), dict) or
                (state['items'][str(row['id'])].get('imported_last_at') != row['last_at'] and
                 state['items'][str(row['id'])].get('rejected_last_at') != row['last_at']))]
    deferred = state.setdefault('deferred', {})
    changed.sort(key=lambda row: deferred.get(str(row['id']), 0))
    done = 0
    rejected = 0
    for row in changed[:max_items]:
        cozy_id = row['id']
        key = str(cozy_id)
        cached = state['items'].get(key)
        if not isinstance(cached, dict):
            cached = {'downloaded_last_at': cached} if cached else {}
            state['items'][key] = cached
        snapshot = home / 'snapshot' / f'{cozy_id}.json'
        doc = read_json(snapshot) if cached.get('downloaded_last_at') == row['last_at'] else None
        if doc is not None and (doc.get('cozy_id') != cozy_id or doc.get('name_en') != row['name']):
            doc = None
        if doc is None:
            try:
                doc = scan_item(reader, cozy_id, row['name'], local)
            except (IncompleteSightings, MissingExport):
                deferred[key] = time.time()
                write_json(state_path, state)
                continue
        deferred.pop(key, None)
        if doc is None:
            rejected += 1
            cached['rejected_last_at'] = row['last_at']
            write_json(state_path, state)
            continue
        write_json(snapshot, doc)
        cached['downloaded_last_at'] = row['last_at']
        write_json(state_path, state)
        path = home / 'points-import.json'
        write_json(path, points(doc))
        result = import_points(root, path)
        if result.get('skipped_items') or result.get('skipped_points'):
            raise ValueError(f'Destination rejected Cozy evidence for {cozy_id}')
        cached['imported_last_at'] = row['last_at']
        write_json(state_path, state)
        done += 1
        write_json(home/'status.json', {'status':'running','items_imported':done,
                  'pending':len(changed)-done-rejected,'deferred':len(deferred),'time':time.time()})
    pending = len(changed)-done-rejected
    waiting = bool(pending) and all(str(row['id']) in deferred for row in changed[max_items:])
    if pending == 0 or waiting:
        # Refresh the list next cycle even if some pages never stabilize.
        active_ids = {str(r['id']) for r in changed}
        state['deferred'] = {k:v for k,v in deferred.items() if k in active_ids}
        state['active'] = False
        write_json(state_path, state)
    result = {'status':'partial' if pending else 'complete','items_imported':done,'pending':pending,
              'rejected':rejected,'deferred':len(state['deferred']),'waiting_for_source':waiting,'time':time.time()}
    write_json(home/'status.json',result)
    return result


def import_points(root, path):
    native = read_json(root / 'shared_data/native-runtime.json', {})
    settings = native.get('cozy', {})
    commit = read_json(root / 'shared_data/deploy/current.json', {}).get('commit', '')
    if not re.fullmatch(r'[0-9a-f]{40}', commit):
        raise RuntimeError('No active release for Cozy importer')
    binary = settings.get('importer') or root / 'shared_data/deploy/releases' / commit / 'bin/market-web.exe'
    env = dict(os.environ, DATABASE_URL=native['database_url'])
    result = subprocess.run([str(binary), '--import-mesowatch', str(path)], env=env,
                            capture_output=True, text=True, encoding='utf-8', timeout=300,
                            creationflags=subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0)
    if result.returncode:
        raise RuntimeError(f'Cozy importer failed (exit {result.returncode})')
    return json.loads(result.stdout)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--root', type=Path, default=ROOT)
    parser.add_argument('--prepare-extension', action='store_true')
    parser.add_argument('--browser-only', action='store_true')
    parser.add_argument('--once', action='store_true')
    parser.add_argument('--loop', action='store_true')
    parser.add_argument('--max-items', type=int, default=30)
    args = parser.parse_args()
    root = args.root.resolve()
    home = root / 'shared_data/cozy-sync'
    if args.prepare_extension:
        folder, extension_id = prepare_extension(home, ROOT / 'tools/cozy-extension', port=18768)
        print(json.dumps({'folder':str(folder),'extension_id':extension_id}))
        return
    if args.browser_only:
        with BridgeReader(home, allowed=allowed_url, item_export=item_export) as reader:
            details = reader.get(ORIGIN + '/api/items/175?chart=1')
            sightings = reader.get(SIGHTINGS)
        if not isinstance(sightings.get('rows'), list) or not sightings['rows']:
            raise ValueError('Missing individual sightings')
        if not any(row.get('price') == 63222 for row in sightings['rows']):
            print('Note: the 63,222 listing is no longer on this page')
        print(json.dumps({'item_fields':list(details),'rows':len(sightings['rows']),
                          'price_fields':sorted(set().union(*(row.keys() for row in sightings['rows']))),
                          'pages':sightings.get('pages')},ensure_ascii=False))
        return
    if args.once or args.loop:
        with worker_lock(home), BridgeReader(home, allowed=allowed_url, item_export=item_export) as reader:
            while True:
                native = read_json(root / 'shared_data/native-runtime.json', {})
                settings = native.get('cozy', {})
                if args.loop and not settings.get('enabled', False):
                    time.sleep(30)
                    continue
                reader.delay = max(1, float(settings.get('request_delay_seconds', 2)))
                previous = read_json(home/'status.json', {})
                if args.loop and previous.get('next_run_at', 0) > time.time():
                    time.sleep(min(30, previous['next_run_at']-time.time()))
                    continue
                try:
                    result = sync_once(root, reader,
                                       max_items=max(1,min(150,int(settings.get('max_items',args.max_items)))))
                    result['last_success_at'] = time.time()
                    result['next_run_at'] = time.time() + (60 if result['pending'] and not result['waiting_for_source'] else
                        max(1800,float(settings.get('interval_seconds',1800))))
                except Exception as error:
                    result = {'status':'needs_browser_verification' if isinstance(error,BrowserBlocked) else 'failed',
                              'error_type':type(error).__name__, 'message':str(error)[:250],
                              'next_run_at':time.time()+max(1800,float(settings.get('interval_seconds',1800)))}
                result['time'] = time.time()
                write_json(home/'status.json',result)
                print(json.dumps(result),flush=True)
                if not args.loop:
                    return 0 if result['status'] in ('complete','partial') else 1
        return
    parser.error('Choose --prepare-extension, --browser-only, or --once')


if __name__ == '__main__':
    main()
