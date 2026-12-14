"""Offline: python tools/grind_screen_parity.py PNG_DIRECTORY [CLIENT_JSONL ...].

Replay the same time interval with the browser reader and the client tracker.
Include the packet log from login so inventory and level have a baseline.
Requires Pillow and Node 24+. No uploads, no production history writes.
"""
import argparse
import collections
import json
from pathlib import Path
import struct
import subprocess
import sys

from PIL import Image

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from grind_replay import Prices, frame_size, replay_group
from grind_tracker import DEFAULTS


class Reference:
    def __init__(self, start, end):
        self.start, self.end = start, end
        self.offsets = {}
        self.sessions = {}

    def frame(self, tracker, stamp, session):
        if stamp < self.start or stamp > self.end + 65:
            return
        player = tracker.characters.get(session)
        if not player or not player.run:
            return
        run = player.run
        if run.started_at > self.end:
            return
        key = player.key or session
        row = self.sessions.setdefault(key, dict(exp=0, mesos=0, loot=collections.Counter(), used=collections.Counter()))
        if stamp <= self.end:
            row.update(level=player.level, map_id=player.map_id)
        i, j = self.offsets.get(run.id, (0, 0))
        for entry in run.ledger[i:]:
            if self.start <= entry['t'] <= self.end:
                kind = entry['kind']
                if kind == 'mesos':
                    row['mesos'] += entry['mesos']
                elif kind in ('loot', 'used'):
                    row[kind][entry['item_id']] += entry['quantity']
        row['exp'] += sum(x for t, x in run.exp_events[j:] if self.start <= t <= self.end)
        self.offsets[run.id] = len(run.ledger), len(run.exp_events)

    def results(self):
        return self.sessions.values()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--all', action='store_true', help='Also decode frames skipped by the live sampling interval')
    parser.add_argument('folder', type=Path)
    parser.add_argument('packets', type=Path, nargs='*')
    args = parser.parse_args()
    files = sorted(args.folder.glob('????????_*.png'))
    if not files:
        parser.error('No recorded PNGs')
    times = [int(f.stem.split('_')[1]) / 1e6 for f in files]
    if any(int(f.stem.split('_')[0]) != n for n, f in enumerate(files)) or times != sorted(times):
        parser.error('Missing or disordered frames')
    if not args.all and all(f.stem.endswith('_extra') for f in files):
        parser.error('No sampled frames')
    with subprocess.Popen(['node', Path(__file__).with_name('grind_screen_replay.mjs')],
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        with proc.stdin:
            for f, t in zip(files, times):
                if f.stem.endswith('_extra') and not args.all:
                    continue
                with Image.open(f) as im:
                    proc.stdin.write(struct.pack('<IId', *im.size, t))
                    proc.stdin.write(im.convert('RGBA').tobytes())
            proc.stdin.write(bytes(16))
        screen = json.load(proc.stdout)
    replayed = [t for f, t in zip(files, times) if args.all or not f.stem.endswith('_extra')]
    report = dict(start=replayed[0], end=replayed[-1], screen=screen)
    if args.packets:
        ref = Reference(replayed[0], replayed[-1])
        group = [(p, frame_size(p)) for p in args.packets]
        replay_group(dict(DEFAULTS, upload=False, record_frames=False), Prices(), group, [], times[-1], None, ref)
        report['clients'] = list(ref.results())
        if len(report['clients']) == 1:
            client = report['clients'][0]
            delta = {k: screen[k] - client[k] for k in ('exp', 'mesos')}
            delta['loot'] = sum(r['quantity'] for r in screen['loot']) - sum(client['loot'].values())
            delta['used'] = sum(r['used'] for r in screen['used']) - sum(client['used'].values())
            report['screen_minus_client'] = delta
    print(json.dumps(report, ensure_ascii=False, indent=2))


if __name__ == '__main__':
    main()
