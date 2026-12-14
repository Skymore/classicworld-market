"""Idempotent, authenticated historical host enrichment from local shop evidence."""
import json
import sqlite3
import time
import urllib.error
import urllib.request
from urllib.parse import urlsplit
from contextlib import closing
from pathlib import Path
from market_shop_owner import owner_from_snapshot
from shared_protocol import from_snapshot


# Only the first pass over an old ledger visits historical rows. Limit
# each slice so an upgrade never holds the live uploader behind a full scan.
BACKFILL = 2048


def _prepare_queue(db):
    # Install the listeners before scanning, including for collectors that
    # still use the old sent-table UPSERT. A rollback retries initialization.
    if db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='owner_queue'").fetchone():
        return
    with db:
        db.execute('BEGIN IMMEDIATE')
        db.execute('CREATE TABLE IF NOT EXISTS owner_queue(path TEXT PRIMARY KEY, updated REAL)')
        db.execute('CREATE INDEX IF NOT EXISTS owner_recent ON owner_queue(updated DESC, path)')
        for event, name, remove in (
            # Older versions may use INSERT OR REPLACE. SQLite does not
            # always run DELETE triggers for the replaced row.
            ('INSERT', 'added', 'DELETE FROM owner_queue WHERE path=NEW.path;'),
            ('UPDATE', 'changed', 'DELETE FROM owner_queue WHERE path=OLD.path;'),
        ):
            db.execute(f"""CREATE TRIGGER IF NOT EXISTS owner_sent_{name} AFTER {event} ON sent
                BEGIN
                    {remove}
                    INSERT INTO owner_queue(path, updated)
                    SELECT NEW.path, NEW.updated
                    WHERE NEW.status IN ('sent','rejected_409')
                      AND NOT EXISTS (SELECT 1 FROM owner_repairs WHERE path=NEW.path)
                    ON CONFLICT(path) DO UPDATE SET updated=excluded.updated;
                END""")
        db.execute("""CREATE TRIGGER IF NOT EXISTS owner_sent_deleted AFTER DELETE ON sent
                      BEGIN DELETE FROM owner_queue WHERE path=OLD.path; END""")
        db.execute("""CREATE TRIGGER IF NOT EXISTS owner_finished AFTER INSERT ON owner_repairs
                      BEGIN DELETE FROM owner_queue WHERE path=NEW.path; END""")


def _pending_paths(db, limit):
    _prepare_queue(db)
    pending = 'SELECT path FROM owner_queue ORDER BY updated DESC, path LIMIT ?'
    # A fresh installation may have years of unsent historical repairs.
    # Drain the current slice before accumulating another queue on disk.
    paths = db.execute(pending, (limit,)).fetchall()
    if len(paths) >= limit:
        return paths
    cursor = db.execute("SELECT value FROM owner_repair_state WHERE key='scan_before'").fetchone()
    if not cursor or cursor[0] > 0:
        # Snapshot the high-water mark and enqueue the slice in one short
        # transaction. Inserts and status changes after this use the triggers.
        with db:
            db.execute('BEGIN IMMEDIATE')
            end = int(cursor[0]) if cursor else db.execute('SELECT COALESCE(MAX(rowid),0) FROM sent').fetchone()[0]
            rows = db.execute('SELECT rowid FROM sent WHERE rowid<=? ORDER BY rowid DESC LIMIT ?',
                              (end, BACKFILL)).fetchall()
            if rows:
                db.execute("""INSERT OR IGNORE INTO owner_queue(path,updated)
                    SELECT s.path,s.updated FROM sent s WHERE s.rowid BETWEEN ? AND ?
                      AND s.status IN ('sent','rejected_409')
                      AND NOT EXISTS (SELECT 1 FROM owner_repairs r WHERE r.path=s.path)""",
                           (rows[-1][0], end))
            before = rows[-1][0] - 1 if len(rows) == BACKFILL else 0
            db.execute("INSERT OR REPLACE INTO owner_repair_state VALUES ('scan_before',?)", (before,))
        return db.execute(pending, (limit,)).fetchall()
    return paths


def migrate_owners(folder, config, ledger, opener, endpoint=None, stop=None, limit=10):
    destination=(endpoint or config['endpoint']).rstrip('/')
    url=urlsplit(destination)
    local=(url.scheme=='http' and url.hostname=='127.0.0.1' and url.port is not None
           and not url.username and not url.password and not url.path and not url.query and not url.fragment)
    if destination!='https://mxd.ruit.me' and not local:
        raise ValueError('Unsupported owner migration endpoint')
    folder,ledger=Path(folder),Path(ledger)
    if not ledger.exists(): return 0
    repaired=0
    with closing(sqlite3.connect(ledger)) as db, db:
        db.execute('CREATE TABLE IF NOT EXISTS owner_repairs (path TEXT PRIMARY KEY,status TEXT,updated REAL)')
        db.execute('CREATE TABLE IF NOT EXISTS owner_repair_state (key TEXT PRIMARY KEY,value REAL)')
        if not db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='sent'").fetchone(): return 0
        db.commit()
        next_run=db.execute("SELECT value FROM owner_repair_state WHERE key='next_run'").fetchone()
        if next_run and next_run[0]>time.time(): return 0
        paths = _pending_paths(db, limit)
        for (filename,) in paths:
            if stop is not None and stop.is_set(): break
            if Path(filename).name!=filename:
                db.execute('INSERT OR IGNORE INTO owner_repairs VALUES (?,?,?)',(filename,'invalid_local_evidence',time.time()))
                db.commit()
                continue
            try:
                snapshot=json.loads((folder/filename).read_text(encoding='utf-8'))
                owner=owner_from_snapshot(snapshot,folder)
                if owner is None:
                    db.execute('INSERT OR IGNORE INTO owner_repairs VALUES (?,?,?)',(filename,'no_local_evidence',time.time()))
                    db.commit()
                    continue
                payload=from_snapshot(snapshot,now=snapshot['time'])
                payload['owner']=owner
            except (OSError,ValueError,KeyError,TypeError):
                db.execute('INSERT OR IGNORE INTO owner_repairs VALUES (?,?,?)',(filename,'invalid_local_evidence',time.time()))
                db.commit()
                continue
            request=urllib.request.Request(destination+'/api/v1/collector/repair-owner',
                data=json.dumps(payload,ensure_ascii=False).encode(),method='POST',
                headers={'Authorization':'Bearer '+config['token'],'Content-Type':'application/json'})
            try:
                with opener.open(request,timeout=15) as response: result=json.load(response)
                if not result.get('ok'): break
                repaired+=int(bool(result.get('repaired')))
                status='repaired'
            except urllib.error.HTTPError as error:
                if error.code in (400,409): status='conflict_'+str(error.code)
                elif error.code in (404,405,429):
                    delay=3600 if error.code in (404,405) else 60
                    db.execute("INSERT OR REPLACE INTO owner_repair_state VALUES ('next_run',?)",(time.time()+delay,))
                    break
                else: break
            except (OSError,ValueError): break
            db.execute('INSERT OR IGNORE INTO owner_repairs VALUES (?,?,?)',(filename,status,time.time()))
            db.commit()
        db.execute("INSERT INTO owner_repair_state VALUES ('next_run',?) ON CONFLICT(key) DO UPDATE SET value=MAX(value,excluded.value)",(time.time()+10,))
    return repaired
