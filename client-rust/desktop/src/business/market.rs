//! Shared market interpretation for live sessions and local legacy history.
use super::{short, word};
use cw_transport::facts;
use market_core::pyjson::digest;
use serde_json::{json, Value};

mod history;
pub use history::migrate;
const MARKET: u32 = 80002000;

#[derive(Clone, Copy)]
pub(super) enum Entry {
    Channel(usize),
    Portal,
}

impl Entry {
    // Old map_observations files retain a prefix and the full packet length.
    // Never pad a short prefix with zeros or interpret a partial book list.
    fn channel_shift(d: &[u8], size: usize) -> Option<usize> {
        if size < 512 || d.len() < 251 || d[14..24] != [0, 0, 0, 0, 0, 1, 0, 0, 0, 0] || d[229] > 20
        {
            return None;
        }
        let n = d[229] as usize * 5;
        if d.len() < 242 + n {
            return None;
        }
        let mut books = 0u32;
        for p in (230..230 + n).step_by(5) {
            if d[p] > 19 || word(d, p + 1) > 65535 || books & (1 << d[p]) != 0 {
                return None;
            }
            books |= 1 << d[p];
        }
        Some(n)
    }
    pub(super) fn parse(d: &[u8], size: usize) -> Option<Self> {
        if d.len() < 2 || d.len() > size || !matches!(short(d, 0), 0x1a6 | 0x1a9) {
            return None;
        }
        if size == 103 && d.len() == 103 && d[14..19] == [0; 5] && d[32..36] == [0; 4] {
            return Some(Self::Portal);
        }
        Self::channel_shift(d, size).map(Self::Channel)
    }
    pub(super) fn context(self, d: &[u8]) -> Option<(u8, u32)> {
        let offset = match self {
            Self::Channel(n) => 242 + n,
            Self::Portal => 36,
        };
        d.get(offset + 3)?;
        let channel = word(d, 10);
        let map = word(d, offset);
        (channel < 255 && map < 1_000_000_000).then(|| (channel as u8 + 1, map))
    }
}

pub(crate) fn is_channel_entry(d: &[u8]) -> bool {
    matches!(Entry::parse(d, d.len()), Some(Entry::Channel(_)))
}

pub(super) fn book_shift(d: &[u8]) -> Option<usize> {
    Entry::channel_shift(d, d.len())
}

fn location(loc: Option<(u8, u32)>) -> Option<Value> {
    loc.filter(|(ch, map)| *ch > 0 && (MARKET..=MARKET + 22).contains(map))
        .map(|(channel, map)| json!({"channel":channel,"room":map-MARKET}))
}
fn attach_map(payload: &mut Value, loc: Option<(u8, u32)>) {
    if let Some((channel, map_id)) = loc.filter(|(ch, map)| *ch > 0 && *map < 1_000_000_000) {
        payload["map_context"] = json!({"channel":channel,"map_id":map_id});
    }
}

fn equipment(row: &[u8], id: u32) -> Value {
    if row.get(20..22) != Some(&[1, 1]) {
        return Value::Null;
    }
    let Some(piece) = row.get(21..).and_then(|v| crate::gear::Piece::parse(v, id)) else {
        return Value::Null;
    };
    let mut stats = vec![];
    let mut unknown = vec![];
    for (bit, key, value) in piece.stats() {
        if key.is_empty() {
            unknown.push(json!({"bit":bit,"value":value}))
        } else {
            stats.push(json!({"key":key,"value":value}))
        }
    }
    let (slots, plus, mask) = (piece.remaining_upgrades, piece.enhancements, piece.mask);
    json!({"status":"candidate","parser":"cw_equipment_v1","stats":stats,"unknown_fields":unknown,"remaining_upgrades":slots,"enhancements":plus,"mask":mask})
}
pub(super) fn shop(
    open: &[u8],
    d: &[u8],
    session: &str,
    t: f64,
    loc: Option<(u8, u32)>,
    market: &crate::evidence::Market,
) -> Result<Value, &'static str> {
    if open.len() < 20 || open[2] != 2 || d.len() < 8 || d[2..6] != [0; 4] {
        return Err("header");
    }
    if short(open, 0).checked_add(1) != Some(short(d, 0)) {
        return Err("pair");
    }
    if !open.ends_with(&d[6..]) {
        return Err("tail");
    }
    let id = word(open, 14);
    let title = std::str::from_utf8(
        open.get(20..20 + short(open, 18) as usize)
            .ok_or("title_length")?,
    )
    .map_err(|_| "title_encoding")?;
    if title.trim().is_empty()
        || !title
            .bytes()
            .all(|x| (32..=126).contains(&x) || matches!(x, 10 | 13))
    {
        return Err("title");
    }
    let rows = facts::candidates(d);
    if rows.len() != usize::from(short(d, 6)) || rows.first().is_some_and(|x| x.offset != 8) {
        return Err("rows");
    }
    let mut items = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        let end = rows.get(i + 1).map_or(d.len(), |x| x.offset);
        if end < r.offset + 26 {
            return Err("item_length");
        }
        items.push(json!({"slot":r.slot,"category":r.category,"item_id":r.item,"bundle":r.bundle,"stock":r.stock,"price":r.price,"equipment":equipment(&d[r.offset..end],r.item)}));
    }
    let owner=facts::shop_owner(open,Some(title),Some(id.into())).map(|(character_id,name)|json!({"parser":"cw_shop_owner_v1","character_id":character_id,"name":name}));
    let location = location(loc);
    let observation = digest(&json!([session, t, id]));
    let mut payload = json!({"version":1,"complete":true,"world":"ClassicWorld","observation_id":observation,"observed_at":t,"shop_id":id,
        "title":flat_title(title),"owner":owner,"items":items,"location":location});
    if let Some(stall) = payload["owner"]["character_id"]
        .as_u64()
        .and_then(|who| market.stall(who as u32, title))
    {
        payload["stall"] = stall;
    }
    attach_map(&mut payload, loc);
    Ok(payload)
}
// str.splitlines() in market_proxy.py removes a single terminal line break.
fn flat_title(title: &str) -> String {
    let line = title
        .strip_suffix("\r\n")
        .or_else(|| title.strip_suffix(['\r', '\n']))
        .unwrap_or(title);
    line.replace("\r\n", " ").replace(['\r', '\n'], " ")
}
