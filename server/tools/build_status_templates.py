"""Writes market-core/assets/status.json: the status bar pictures the grind screen reader
matches (the "EXP." label, the EXP gauge number glyphs and the level digit boxes).

Input is a folder of PNGs exported from the Classic World client's UI.wz (any WZ viewer):
  canvas_gaugeLabel.png         UI/_Canvas/StatusBar.img/canvas:gaugeLabel
  gauge_<c>.png                 UI/StatusBar.img/gauge/number/<c> for 0-9 [ ] . % slash
                                ('%' is an _outlink to UI/_Canvas/StatusBar.img/gauge/number/%)
  level_<d>.png                 UI/_Canvas/Basic.img/LevelNo/<d> for 0-9
  count_<d>.png                 UI/_Canvas/Basic.img/ItemNo/<d> for 0-9 (item counts, as on the quickslot)
  icons/<item id>.png           Item/Consume/_Canvas/020[012].img and 0212.img (pet food)/<id>/info/icon (to tell
                                what a quickslot slot holds): base64 RGBA

Each picture is stored as luma over a plain dark background (what the status bar has behind it),
row-major 0-255. Usage: python server/tools/build_status_templates.py <png folder>
"""
import base64
import json
import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

OUT = Path(__file__).resolve().parents[1] / 'crates' / 'market-core' / 'assets' / 'status.json'
BACKGROUND = 48
# The "HP", "MP" and "EXP." words inside gaugeLabel (one picture; HP starts at column 0).
LABEL_COLUMNS = (221, 246)
HP_COLUMNS = (0, 18)
MP_COLUMNS = (109, 130)
GAUGE = {'0': '0', '1': '1', '2': '2', '3': '3', '4': '4', '5': '5', '6': '6', '7': '7', '8': '8',
         '9': '9', '[': 'lb', ']': 'rb', '.': 'dot', '%': 'pct', '/': 'slash'}


def plane(path, columns=None):
    image = Image.open(path).convert('RGBA')
    if columns:
        image = image.crop((columns[0], 0, columns[1], image.height))
    w, h = image.size
    gray = []
    for r, g, b, a in image.convert('RGBA').get_flattened_data() if hasattr(image, 'get_flattened_data') else image.getdata():
        luma = 0.299 * r + 0.587 * g + 0.114 * b
        gray.append(round(luma * a / 255 + BACKGROUND * (1 - a / 255)))
    return dict(w=w, h=h, g=gray)


def icon(path):
    image = Image.open(path).convert('RGBA')
    return dict(w=image.width, h=image.height, rgba=base64.b64encode(image.tobytes()).decode())


# The minimap's title (street and map name) is drawn much like Arial Bold 12 without smoothing; the
# reader reads it with these glyphs allowing a few wrong pixels. Each glyph: 12 rows from the cap
# top (descenders included), its inked columns only.
TITLE_FONT = 'C:/Windows/Fonts/arialbd.ttf'
TITLE_CHARS = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789',-<>:&.()*!"
TITLE_ROWS = 12


def title_glyphs():
    font = ImageFont.truetype(TITLE_FONT, 12)
    def draw(text):
        image = Image.new('L', (40, 30), 0)
        d = ImageDraw.Draw(image)
        d.fontmode = '1'
        d.text((4, 4), text, fill=255, font=font)
        return image
    cap = draw('H').getbbox()[1]
    out = {}
    for c in TITLE_CHARS:
        image = draw(c)
        box = image.getbbox()
        if not box:
            continue
        rows = []
        for y in range(cap, cap + TITLE_ROWS):
            rows.append(''.join('#' if image.getpixel((x, y)) > 128 else '.' for x in range(box[0], box[2])))
        out[c] = rows
    return out


def main(folder):
    folder = Path(folder)
    data = dict(
        version='status-3',
        label=plane(folder / 'canvas_gaugeLabel.png', LABEL_COLUMNS),
        hp_label=plane(folder / 'canvas_gaugeLabel.png', HP_COLUMNS),
        mp_label=plane(folder / 'canvas_gaugeLabel.png', MP_COLUMNS),
        gauge={c: plane(folder / f'gauge_{name}.png') for c, name in GAUGE.items()},
        level={str(d): plane(folder / f'level_{d}.png') for d in range(10)},
        count={str(d): plane(folder / f'count_{d}.png') for d in range(10)},
        icons={p.stem: icon(p) for p in sorted((folder / 'icons').glob('*.png'), key=lambda p: int(p.stem))},
        title=title_glyphs(),
    )
    OUT.write_text(json.dumps(data, separators=(',', ':')) + '\n', encoding='utf-8')
    print(OUT, OUT.stat().st_size)


if __name__ == '__main__':
    main(sys.argv[1])
