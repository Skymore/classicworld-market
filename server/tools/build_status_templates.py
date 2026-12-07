"""Writes market-core/assets/status.json: the status bar pictures the grind screen reader
matches (the "EXP." label, the EXP gauge number glyphs and the level digit boxes).

Input is a folder of PNGs exported from the Classic World client's UI.wz (any WZ viewer):
  canvas_gaugeLabel.png         UI/_Canvas/StatusBar.img/canvas:gaugeLabel
  gauge_<c>.png                 UI/StatusBar.img/gauge/number/<c> for 0-9 [ ] . %
                                ('%' is an _outlink to UI/_Canvas/StatusBar.img/gauge/number/%)
  level_<d>.png                 UI/_Canvas/Basic.img/LevelNo/<d> for 0-9

Each picture is stored as luma over a plain dark background (what the status bar has behind it),
row-major 0-255. Usage: python server/tools/build_status_templates.py <png folder>
"""
import json
import sys
from pathlib import Path

from PIL import Image

OUT = Path(__file__).resolve().parents[1] / 'crates' / 'market-core' / 'assets' / 'status.json'
BACKGROUND = 48
# The "EXP." word inside gaugeLabel (HP, MP and EXP labels in one picture).
LABEL_COLUMNS = (221, 246)
GAUGE = {'0': '0', '1': '1', '2': '2', '3': '3', '4': '4', '5': '5', '6': '6', '7': '7', '8': '8',
         '9': '9', '[': 'lb', ']': 'rb', '.': 'dot', '%': 'pct'}


def plane(path, columns=None):
    image = Image.open(path).convert('RGBA')
    if columns:
        image = image.crop((columns[0], 0, columns[1], image.height))
    w, h = image.size
    gray = []
    for r, g, b, a in image.getdata():
        luma = 0.299 * r + 0.587 * g + 0.114 * b
        gray.append(round(luma * a / 255 + BACKGROUND * (1 - a / 255)))
    return dict(w=w, h=h, g=gray)


def main(folder):
    folder = Path(folder)
    data = dict(
        version='status-1',
        label=plane(folder / 'canvas_gaugeLabel.png', LABEL_COLUMNS),
        gauge={c: plane(folder / f'gauge_{name}.png') for c, name in GAUGE.items()},
        level={str(d): plane(folder / f'level_{d}.png') for d in range(10)},
    )
    OUT.write_text(json.dumps(data, separators=(',', ':')) + '\n', encoding='utf-8')
    print(OUT, OUT.stat().st_size)


if __name__ == '__main__':
    main(sys.argv[1])
