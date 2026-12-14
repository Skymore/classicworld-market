"""Replay private historical video, lossless frames or message crops through the shipping WASM.

python tools/grind_history.py /path/to/suite.json --out /path/to/results [--case NAME]
Requires opencv-python and Node 24+. Paths are relative to the private suite.
No downloads, client state, production DB or uploads. See tools/grind_history.md.
"""
import argparse
import json
from pathlib import Path
import struct
import subprocess
import tempfile

import cv2


def image(path):
    im = cv2.imread(str(path))
    if im is None:
        raise ValueError(f'Unreadable frame: {path}')
    return im


def frames(case, root):
    path = root / case['source']
    mode = case['mode']
    if mode == 'video':
        cap = cv2.VideoCapture(str(path), cv2.CAP_FFMPEG, [cv2.CAP_PROP_N_THREADS, 3])
        if not cap.isOpened():
            raise ValueError(path)
        fps = cap.get(cv2.CAP_PROP_FPS)
        index = emitted = 0
        try:
            while cap.grab():
                if index * case['hz'] >= emitted * fps:
                    ok, im = cap.retrieve()
                    if not ok:
                        raise ValueError(f'Failed at frame {index}')
                    yield case['epoch'] + index / fps, im
                    emitted += 1
                index += 1
        finally:
            cap.release()
    elif mode == 'png':
        for i, f in enumerate(sorted(path.glob('????????_*.png'))):
            seq, micros, *_ = f.stem.split('_')
            if int(seq) != i:
                raise ValueError(f'Missing frame before {f}')
            if case.get('sampled') and f.stem.endswith('_extra'):
                continue
            yield int(micros) / 1e6, image(f)
    elif mode in ('crop', 'full'):
        if mode == 'crop':
            canvas = image(root / case['base'])
            x, y = case['origin']
        else:
            available = {int(p.stem.split('-')[0]) for p in (path / 'frames').glob('*-full.png')}
        with (path / 'frames.jsonl').open(encoding='utf8') as stream:
            for line in stream:
                f = json.loads(line)
                prefix = path / 'frames' / f"{f['n']:07d}"
                if mode == 'full':
                    if f['n'] in available:
                        yield f['t'], image(f'{prefix}-full.png')
                else:
                    patch = image(f'{prefix}-n.png')
                    h, w = patch.shape[:2]
                    if list(canvas.shape[1::-1]) != f['size'] or [w, h] != case['size']:
                        raise ValueError(f'Unexpected geometry at {prefix}')
                    canvas[y:y+h, x:x+w] = patch
                    yield f['t'], canvas
    else:
        raise ValueError(mode)


def decode(case, root, profile=False, simulate_live=False):
    script = Path(__file__).with_name('grind_screen_replay.mjs')
    cmd = ['node', script, '--trace']
    if profile:
        cmd.append('--profile')
    if simulate_live:
        cmd.append('--simulate-live')
    with tempfile.TemporaryFile() as result, subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=result) as proc:
        last = None
        with proc.stdin:
            for stamp, im in frames(case, root):
                if last is not None and stamp < last:
                    raise ValueError('Time went backwards')
                last = stamp
                proc.stdin.write(struct.pack('<IId', *im.shape[1::-1], stamp))
                proc.stdin.write(memoryview(cv2.cvtColor(im, cv2.COLOR_BGR2RGBA)).cast('B'))
            proc.stdin.write(bytes(16))
        if proc.wait():
            raise RuntimeError('WASM replay failed')
        result.seek(0)
        data = json.load(result)
    inputs = data['cadence']['inputFrames'] if simulate_live else data['count']
    if inputs != case['frames'] or not data['count']:
        raise ValueError(f"Expected {case['frames']} frames, received {inputs}, decoded {data['count']}")
    return data

def distance(a, b):
    row = list(range(len(b) + 1))
    for i, ch in enumerate(a, 1):
        nxt = [i]
        for j, other in enumerate(b):
            nxt.append(min(nxt[-1] + 1, row[j+1] + 1, row[j] + (ch != other)))
        row = nxt
    return row[-1]


def resolve(name, catalogue, tab=None):
    # Same unique-nearest rule as grind_runs.rs. Never derive candidates from truth.
    name = name.lower()
    if name in catalogue.values() or '?' in name:
        return name
    if name.endswith('...'):
        prefix = name[:-3]
        if sum(c.isalnum() for c in prefix) < 4:
            return name
        category = {'Equip': 1, 'Use': 2, 'Setup': 3, 'Etc': 4, 'Cash': 5}.get(tab)
        matches = [c for item, c in catalogue.items() if len(c) > len(prefix)
                   and c.startswith(prefix) and (not category or item // 1_000_000 == category)]
        return matches[0] if len(matches) == 1 else name
    scores = sorted((distance(name, c), c) for c in catalogue.values()
                    if c[:2] == name[:2] and abs(len(c) - len(name)) <= 2)
    if scores and scores[0][0] <= 2 and (len(scores) == 1 or scores[0][0] < scores[1][0]):
        return scores[0][1]
    return name


def score(case, data, catalogue):
    from collections import Counter, defaultdict, deque
    queues = defaultdict(deque)
    counts = defaultdict(Counter)
    misses, extra, resolved = [], [], []
    masked = set(case.get('masked', []))
    for t, events, _ in data['trace']:
        if t < case.get('since', 0):
            continue
        for e in events:
            kind = e['kind']
            if kind == 'item':
                name = resolve(e['name'], catalogue, e.get('tab'))
                if name != e['name'].lower():
                    resolved.append([t, e['name'], name])
                key = ('loot', name, e['quantity'])
            elif kind == 'exp' and case['mode'] in ('full', 'video'):
                continue  # Party bonuses may be separate lines but one packet gain.
            else:
                key = (kind, e['amount'], 1)
            queues[key].append(t)
            counts[key[0]]['seen'] += 1

    # Chronological matching maximizes cardinality for a fixed tolerance.
    # Each candidate is popped once, including simultaneous equal amounts.
    for t, kind, value, qty in sorted(case['truth']):
        key = (kind, value.lower() if isinstance(value, str) else value, qty)
        q = queues[key]
        c = counts[kind]
        c['expected'] += 1
        while q and q[0] < t - 1.6:
            extra.append([q.popleft(), *key])
        if q and q[0] <= t + 1.6:
            q.popleft()
            c['matched'] += 1
        else:
            misses.append([t, *key, t in masked])
            c['masked_misses' if t in masked else 'visible_misses'] += 1
    for key, q in queues.items():
        extra.extend([t, *key] for t in q)
    blocked = sum(1 for _, _, flag in data['trace'] if flag)
    return dict(counts=dict(counts), misses=misses, extra=extra, resolved=resolved,
                blocked_frames=blocked, summary={k:v for k,v in data.items() if k not in ('trace', 'profile')})


def passed(case, report, strict=False):
    summary = report['summary']
    if case.get('level') and summary['level'] != case['level']:
        return False
    if not case['truth'] and report['blocked_frames']:
        return False
    if case.get('masked') and not report['blocked_frames']:
        return False
    if strict:
        return all(c.get('matched', 0) >= 0.999 * max(c.get('expected', 0), c.get('seen', 0))
                   for c in report['counts'].values())
    return not report['extra'] and all(row[-1] for row in report['misses'])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('suite', type=Path)
    parser.add_argument('--case', action='append')
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--simulate-live', action='store_true',
                        help='Apply the current browser cadence to a complete PNG recording')
    parser.add_argument('--profile', action='store_true', help='Report per-frame WASM time, memory and output digest')
    parser.add_argument('--strict', action='store_true', help='Require 99.9%% including occluded events')
    args = parser.parse_args()
    cv2.setNumThreads(1)
    root = args.suite.parent
    cases = json.loads(args.suite.read_text(encoding='utf8'))
    catalogue = {int(k): s.lower() for k, s in json.loads((root / 'items.json').read_text(encoding='utf8')).items() if s}
    if not cases or (args.case and set(args.case) - {c['name'] for c in cases}):
        parser.error('Empty suite or unknown case')
    if args.simulate_live and any(c['mode'] != 'png' or c.get('sampled') for c in cases
                                  if not args.case or c['name'] in args.case):
        parser.error('--simulate-live requires a full PNG recording, e.g. --case dec14')
    args.out.mkdir(parents=True, exist_ok=True)
    ok = True
    for case in cases:
        if args.case and case['name'] not in args.case:
            continue
        decoded = decode(case, root, args.profile, args.simulate_live)
        result = score(case, decoded, catalogue)
        if args.profile:
            result['profile'] = decoded['profile']
            print(case['name'], result['profile'], flush=True)
        success = passed(case, result, args.strict)
        ok &= success
        print(case['name'], 'PASS' if success else 'FAIL', result['counts'], flush=True)
        (args.out / (case['name'] + '.report.json')).write_text(json.dumps(result, indent=2), encoding='utf8')
    raise SystemExit(0 if ok else 1)


if __name__ == '__main__':
    main()
