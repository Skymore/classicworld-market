//! Read-only purchase evidence. Unknown glyphs invalidate the entire field.
//! Coordinates are the same as sweep_screen.Canvas(native=True).
use super::Patch;
use crate::Result;
use market_core::reader::{templates, Rgba};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
#[derive(Deserialize)]
struct Font {
    glyphs: Vec<(String, Vec<String>)>,
}
impl Font {
    fn decode(&self, mask: &[Vec<bool>], spaces: bool, caret: bool) -> Option<String> {
        let width = mask.first()?.len();
        let ink = |x| mask.iter().any(|r| r[x]);
        let mut x = 0;
        let mut text = String::new();
        let mut previous = 0;
        while x < width {
            if !ink(x) {
                x += 1;
                continue;
            }
            let start = x;
            while x < width && ink(x) {
                x += 1
            }
            if caret
                && x == start + 1
                && mask.iter().filter(|r| r[start]).count() >= 10
                && (x..width).all(|i| !ink(i))
            {
                break;
            }
            if spaces
                && !text.is_empty()
                && start - previous >= if text.ends_with('1') { 6 } else { 3 }
            {
                text.push(' ')
            }
            let mut path = vec![None; x - start + 1];
            path[0] = Some(String::new());
            for j in start..x {
                let Some(prefix) = path[j - start].clone() else {
                    continue;
                };
                for (ch, rows) in &self.glyphs {
                    let n = rows[0].len();
                    if n == 0 || j + n > x || rows.len() != mask.len() {
                        continue;
                    }
                    if rows.iter().zip(mask).all(|(glyph, line)| {
                        glyph
                            .bytes()
                            .zip(&line[j..j + n])
                            .all(|(b, &v)| (b == b'#') == v)
                    }) {
                        let next = prefix.clone() + ch;
                        if path[j + n - start]
                            .as_ref()
                            .is_some_and(|old| canonical(old) != canonical(&next))
                        {
                            return None;
                        }
                        path[j + n - start] = Some(next)
                    }
                }
            }
            text += path.last()?.as_ref()?;
            previous = x;
        }
        (!text.is_empty()).then_some(text)
    }
}
fn canonical(s: &str) -> String {
    s.replace('I', "l")
}
fn money(s: &str) -> Option<u64> {
    let mut chunks = s.split(',');
    let first = chunks.next()?;
    if first.is_empty()
        || s.len() > 1 && first.starts_with('0')
        || s.contains(',') && first.len() > 3
        || !first.bytes().all(|b| b.is_ascii_digit())
        || chunks.any(|c| c.len() != 3 || !c.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    s.replace(',', "").parse().ok()
}
// The editable quantity field has no thousands separator; it is not a
// currency label. Match sweep_screen.Reader.dialog's 1–4 ASCII digits.
fn quantity(s: &str) -> Option<u64> {
    if !(1..=4).contains(&s.len()) || s.starts_with('0') || !s.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}
#[derive(Debug, PartialEq)]
pub(super) enum Dialog {
    Quantity(Option<u64>),
    Confirm(Option<u64>),
    Equipment,
    Cash,
    Blocked,
}
pub(super) struct Reader {
    shop: Font,
    input: Font,
    dialog: Font,
    names: HashMap<u32, String>,
    patch: HashMap<&'static str, Patch>,
}
impl Reader {
    pub(super) fn new() -> Result<Self> {
        let templates = templates::get();
        let mut names: HashMap<_, _> = templates
            .catalog
            .iter()
            .map(|r| (r.item_id, r.name.clone()))
            .collect();
        let extra: HashMap<u32, String> =
            serde_json::from_str(include_str!("../../../assets/sweep/item-names.json"))?;
        names.extend(extra);
        let mut shop: Font =
            serde_json::from_str(include_str!("../../../assets/sweep/shop-font-extra.json"))?;
        shop.glyphs.extend(templates.font.glyphs.clone());
        let input = serde_json::from_str(include_str!("../../../assets/sweep/input-font.json"))?;
        let dialog = serde_json::from_str(include_str!("../../../assets/sweep/dialog-font.json"))?;
        macro_rules! templates{($($s:literal),+)=>{HashMap::from([$(( $s, Patch::new(include_bytes!(concat!("../../../assets/sweep/",$s,".png"))) ? )),+])}}
        let patch = templates!(
            "buy",
            "leave",
            "quantity-prompt",
            "quantity-cancel",
            "cancel",
            "ok",
            "item-confirm",
            "cash-confirm",
            "room-missing",
            "confirm-prompt"
        );
        Ok(Self {
            shop,
            input,
            dialog,
            names,
            patch,
        })
    }
    pub(super) fn name(&self, id: u32) -> Option<&str> {
        self.names.get(&id).map(String::as_str)
    }
    fn matches(&self, f: &Rgba, key: &str, x: usize, y: usize) -> bool {
        let p = &self.patch[key];
        if x + p.w > f.width || y + p.h > f.height {
            return false;
        }
        p.rgb.iter().enumerate().all(|(i, &[a, b, c])| {
            let (r, g, z) = f.rgb(x + i % p.w, y + i / p.w);
            a.abs_diff(r) <= 2 && b.abs_diff(g) <= 2 && c.abs_diff(z) <= 2
        })
    }
    pub(super) fn prompt(&self, f: &Rgba) -> Option<Dialog> {
        if (f.width, f.height) != (1366, 768) {
            return Some(Dialog::Blocked);
        }
        let yes = |s, x, y| self.matches(f, s, x, y);
        if yes("room-missing", 557, 345) {
            return Some(Dialog::Blocked);
        }
        if yes("quantity-prompt", 566, 347) && yes("quantity-cancel", 763, 416) {
            let mask = mask(f, [571, 373, 790, 385], 0);
            let n = self
                .input
                .decode(&mask, false, true)
                .and_then(|s| quantity(&s));
            return Some(Dialog::Quantity(n));
        }
        if yes("confirm-prompt", 611, 369) && yes("cancel", 763, 414) {
            let digits = self
                .dialog
                .decode(&mask(f, [568, 353, 800, 367], 1), false, false);
            let total = digits
                .as_deref()
                .and_then(|s| s.strip_prefix("Thetotalpriceis")?.strip_suffix("mesos."))
                .and_then(money);
            return Some(Dialog::Confirm(total));
        }
        if yes("item-confirm", 600, 362) && yes("ok", 714, 404) && yes("cancel", 763, 404) {
            return Some(Dialog::Equipment);
        }
        if yes("cash-confirm", 600, 348) && yes("ok", 714, 424) && yes("cancel", 763, 424) {
            return Some(Dialog::Cash);
        }
        let blue = (335..410)
            .flat_map(|y| (558..808).map(move |x| f.rgb(x, y)))
            .filter(|&(r, g, b)| b.saturating_sub(r) > 65 && g > 105 && r < 110)
            .count();
        if blue * 100 >= 45 * 250 * 75 || !yes("leave", 565, 264) || !yes("buy", 565, 244) {
            Some(Dialog::Blocked)
        } else {
            None
        }
    }
    fn line(&self, f: &Rgba, x: usize, end: usize, base: usize, mode: u8) -> Option<String> {
        self.shop
            .decode(&mask(f, [x, base - 9, end, base + 4], mode), true, false)
    }
    pub(super) fn read(&self, f: &Rgba, packet: &Value) -> Option<Page> {
        if self.prompt(f).is_some() {
            return None;
        }
        let balance = money(&self.line(f, 553, 642, 297, 0)?)?;
        let title = self.line(f, 441, 930, 170, 0)?;
        let owner = self.line(f, 435, 521, 297, 1)?;
        if canonical(&title) != canonical(packet["title"].as_str()?)
            || canonical(&owner) != canonical(packet["owner"]["name"].as_str()?)
        {
            return None;
        }
        let entries = packet["items"].as_array()?;
        let mut rows = vec![];
        for i in 0..6 {
            let base = 321 + i * 40;
            let mut pair = None;
            for m in [0, 2] {
                let Some(label) = self.line(f, 466, 625, base, m) else {
                    continue;
                };
                let Some(text) = self.line(f, 466, 625, base + 17, m) else {
                    continue;
                };
                let Some((a, b)) = text
                    .strip_suffix(" mesos")
                    .and_then(|t| t.split_once(" for "))
                else {
                    continue;
                };
                let (r, g, z) = f.rgb(623, base - 6);
                pair = Some((
                    canonical(&label),
                    money(a)?,
                    money(b)?,
                    m == 0,
                    r > 210 && g > 100 && g < 190 && z < 80,
                ));
                break;
            }
            match pair {
                Some(p) if rows.len() == i => rows.push(p),
                Some(_) => return None,
                None => {}
            }
        }
        if rows.is_empty() {
            return None;
        }
        let mut possible = (0..entries.len()).filter(|&offset| {
            rows.len() == 6.min(entries.len() - offset)
                && rows
                    .iter()
                    .zip(&entries[offset..])
                    .all(|((name, b, p, _, _), entry)| {
                        let Some(item) = entry["item_id"]
                            .as_u64()
                            .and_then(|n| u32::try_from(n).ok())
                        else {
                            return false;
                        };
                        let Some(wanted) = self.name(item) else {
                            return false;
                        };
                        let mut wanted = canonical(wanted);
                        if item / 1000000 == 1 {
                            wanted = wanted
                                .trim_end_matches(" (F)")
                                .trim_end_matches(" (M)")
                                .into()
                        }
                        let same = *name == wanted
                            || name.strip_suffix("...").is_some_and(|prefix| {
                                !prefix.is_empty()
                                    && wanted.starts_with(prefix)
                                    && (item / 1000000 == 1
                                        || self
                                            .names
                                            .values()
                                            .filter(|n| canonical(n).starts_with(prefix))
                                            .take(2)
                                            .count()
                                            == 1)
                            });
                        same && entry["price"] == *p && entry["bundle"] == *b
                    })
        });
        let offset = possible.next()?;
        if possible.next().is_some() {
            return None;
        }
        Some(Page {
            balance,
            offset,
            rows: rows
                .into_iter()
                .map(|(_, _, _, enabled, selected)| (enabled, selected))
                .collect(),
        })
    }
}
pub(super) struct Page {
    pub balance: u64,
    pub offset: usize,
    pub rows: Vec<(bool, bool)>,
}
fn mask(f: &Rgba, [l, t, r, b]: [usize; 4], mode: u8) -> Vec<Vec<bool>> {
    (t..b)
        .map(|y| {
            (l..r)
                .map(|x| {
                    let (a, b, c) = f.rgb(x, y);
                    match mode {
                        1 => a.min(b).min(c) > 240,
                        2 => a.max(b).max(c) < 200,
                        _ => a.max(b).max(c) < 80,
                    }
                })
                .collect()
        })
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    use market_core::reader::RgbaBuf;
    fn paint(f: &mut RgbaBuf, font: &Font, mut x: usize, y: usize, text: &str, ink: u8) {
        for c in text.chars() {
            if c == ' ' {
                x += 6;
                continue;
            }
            let label = c.to_string();
            let g = &font
                .glyphs
                .iter()
                .find(|(ch, _)| ch == &label)
                .unwrap_or_else(|| panic!("missing {c}"))
                .1;
            for (j, line) in g.iter().enumerate() {
                for (i, b) in line.bytes().enumerate() {
                    if b == b'#' {
                        f.set(x + i, y + j, [ink; 3])
                    }
                }
            }
            x += g[0].len() + 1
        }
    }
    fn paste(f: &mut RgbaBuf, r: &Reader, name: &str, x: usize, y: usize) {
        let p = &r.patch[name];
        for (i, &rgb) in p.rgb.iter().enumerate() {
            f.set(x + i % p.w, y + i / p.w, rgb)
        }
    }
    #[test]
    fn synthetic_shop_and_dialog_require_exact_evidence() -> Result<()> {
        let r = Reader::new()?;
        let mut f = RgbaBuf::filled(1366, 768, [210; 3]);
        paste(&mut f, &r, "buy", 565, 244);
        paste(&mut f, &r, "leave", 565, 264);
        paint(&mut f, &r.shop, 444, 161, "Shop", 0);
        paint(&mut f, &r.shop, 437, 288, "Blue", 255);
        paint(&mut f, &r.shop, 554, 288, "1,000", 0);
        paint(&mut f, &r.shop, 468, 312, r.name(2000000).unwrap(), 0);
        paint(&mut f, &r.shop, 468, 329, "2 for 100 mesos", 0);
        let mut p = serde_json::json!({"owner":{"name":"Blue"},"title":"Shop","items":[{"item_id":2000000,"bundle":2,"price":100}]});
        let page = r.read(&f.view(), &p).ok_or("shop not matched")?;
        assert_eq!(page.balance, 1000);
        assert_eq!(page.rows, vec![(true, false)]);
        p["items"][0]["price"] = 101.into();
        assert!(r.read(&f.view(), &p).is_none());
        paste(&mut f, &r, "quantity-prompt", 566, 347);
        paste(&mut f, &r, "quantity-cancel", 763, 416);
        paint(&mut f, &r.input, 575, 373, "12", 0);
        assert_eq!(r.prompt(&f.view()), Some(Dialog::Quantity(Some(12))));
        let mut f = RgbaBuf::filled(1366, 768, [100; 3]);
        paste(&mut f, &r, "confirm-prompt", 611, 369);
        paste(&mut f, &r, "cancel", 763, 414);
        paint(&mut f, &r.dialog, 571, 353, "Thetotalpriceis600mesos.", 255);
        assert_eq!(r.prompt(&f.view()), Some(Dialog::Confirm(Some(600))));
        f.set(797, 353, [255; 3]);
        assert_eq!(r.prompt(&f.view()), Some(Dialog::Confirm(None)));
        Ok(())
    }
    #[test]
    fn embedded_assets_and_numbers() -> Result<()> {
        let reader = Reader::new()?;
        assert!(reader.name(2000000).is_some());
        assert_eq!(money("1,010,101"), Some(1010101));
        assert_eq!(quantity("1"), Some(1));
        assert_eq!(quantity("9999"), Some(9999));
        for s in ["0", "01", "0100", "1,000", "10000", " 10", "+2", ""] {
            assert!(quantity(s).is_none());
        }
        for s in ["1,2", " 100", "12,,000", "0,000", "+20", "-1", "", ",123"] {
            assert!(money(s).is_none())
        }
        for c in "0123456789".chars() {
            let ch = c.to_string();
            let glyph = reader.input.glyphs.iter().find(|g| g.0 == ch).unwrap();
            let mask = glyph
                .1
                .iter()
                .map(|r| r.bytes().map(|v| v == b'#').collect())
                .collect::<Vec<Vec<_>>>();
            assert_eq!(reader.input.decode(&mask, false, true), Some(ch))
        }
        Ok(())
    }
}
