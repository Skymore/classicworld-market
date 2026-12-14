"""Upload candidates without rescanning the capture folder on every pass.

The capture folder only grows (2026-11-17: 288k files, 1.1 GB). Globbing it
four times, reading the whole sent ledger and reparsing map_observations.jsonl
every five seconds kept the collector reading ~13 MB/s even when idle. The
index is filled by one scan, then by file-system events; files that reached a
final ledger state leave it, and a periodic rescan catches missed events.
"""
import os
import sqlite3
from contextlib import closing
import threading
import time
from pathlib import Path

PREFIXES = ('shop_', 'presence_', 'roster_', 'grind_')
RESCAN_SECONDS = 600


def upload_candidate(name):
    return (name.endswith('.json') and name.startswith(PREFIXES)
            and name != 'grind_state.json' and not name.endswith('_zh.json'))


def scan(folder, *, strict=False):
    try:
        with os.scandir(folder) as entries:
            return {e.name for e in entries if upload_candidate(e.name) and e.is_file()}
    except OSError:
        if strict:
            raise
        return set()


class CaptureIndex:
    def __init__(self, folder, rescan=RESCAN_SECONDS, clock=time.monotonic, wake=None):
        self.folder = Path(folder)
        self.rescan = rescan
        self.clock = clock
        self.names = set()
        self.scanned = None
        self.wake = wake
        self.during_scan = None
        self.lock = threading.Lock()

    def note(self, name):
        """A file event; cheap enough to call from the watchdog thread."""
        if upload_candidate(name):
            with self.lock:
                self.names.add(name)
                if self.during_scan is not None:
                    self.during_scan.add(name)

    def _refresh(self, ledger, finished):
        # Never hold the index lock or a SQLite read transaction during
        # directory enumeration. Bound each read lock while the uploader
        # commits live captures on its own connection.
        try:
            found = scan(self.folder, strict=True)
            uri = Path(ledger).resolve().as_uri() + '?mode=ro'
            with closing(sqlite3.connect(uri, uri=True)) as db:
                last = 0
                while True:
                    batch = db.execute(
                        'SELECT rowid,path,status FROM sent WHERE rowid>? ORDER BY rowid LIMIT 4096',
                        (last,)).fetchall()
                    if not batch:
                        break
                    last = batch[-1][0]
                    found.difference_update(name for _, name, state in batch if state in finished)
            with self.lock:
                found.update(self.during_scan)
                self.names = found
                self.scanned = self.clock()
        except (OSError, sqlite3.Error):
            # Leave the live queue intact. The next pass can retry the scan.
            return
        finally:
            with self.lock:
                self.during_scan = None
        self.wake()

    def paths(self, ledger=None, finished=()):
        if self.wake is not None and ledger is not None:
            with self.lock:
                due = self.scanned is None or self.clock() - self.scanned >= self.rescan
                if due and self.during_scan is None:
                    self.during_scan = set()
                    threading.Thread(target=self._refresh, args=(ledger, finished),
                                     name='capture-rescan', daemon=True).start()
        elif self.scanned is None or self.clock() - self.scanned >= self.rescan:
            # A single-pass command must complete the scan before exiting.
            found = scan(self.folder)
            with self.lock:
                # Events seen during the scan are kept; deleted files go.
                self.names = found | {n for n in self.names if (self.folder/n).exists()}
                self.scanned = self.clock()
        with self.lock:
            return [self.folder/n for n in sorted(self.names)]

    def forget(self, names):
        with self.lock:
            self.names.difference_update(names)
            if self.during_scan is not None:
                self.during_scan.difference_update(names)
