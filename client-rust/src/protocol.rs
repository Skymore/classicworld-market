//! Frame codec. Constants and IV table come from the existing protocol profiles.
//! AES chunk boundaries follow classicworld_codec.py (msnet, MIT).
use aes::{
    cipher::{BlockEncrypt, KeyInit},
    Aes256,
};

pub fn header(data: &[u8], iv: &[u8; 4], client: bool) -> Option<usize> {
    let [a, b, c, d, ..] = *data else { return None };
    let first = u16::from_le_bytes([a, b]);
    let length = first ^ u16::from_le_bytes([c, d]);
    (length >= 2
        && first == (u16::from_le_bytes([iv[2], iv[3]]) ^ if client { 223 } else { 65534 }))
    .then_some(length as usize)
}

// IV update adapted from probe_session_crypto.py (MapleLib, GPL-3.0-or-later,
// Copyright 2009, 2010, 2015 Snow and haha01haha01). See COPYING.MapleLib.
pub fn advance(iv: &[u8; 4], shuffle: &[u8; 256]) -> [u8; 4] {
    let mut s = [0xf2u8, 0x53, 0x50, 0xc6];
    for &b in iv {
        let lookup = shuffle[b as usize];
        s[0] = s[0].wrapping_add(shuffle[s[1] as usize]).wrapping_sub(b);
        s[1] = s[1].wrapping_sub(s[2] ^ lookup);
        s[2] ^= shuffle[s[3] as usize].wrapping_add(b);
        s[3] = s[3].wrapping_sub(s[0]).wrapping_add(lookup);
        s = u32::from_le_bytes(s).rotate_left(3).to_le_bytes();
    }
    s
}

pub fn decode(out: &mut [u8], wire: &[u8], iv: &[u8; 4], key: Option<&[u8; 32]>) {
    let Some(key) = key else {
        for (dst, src) in out.iter_mut().zip(wire) {
            *dst = src.wrapping_sub(iv[0]);
        }
        return;
    };
    let cipher = Aes256::new(key.into());
    let mut at = 0;
    while at < wire.len() {
        let end = (at + if at == 0 { 1456 } else { 1460 }).min(wire.len());
        let mut block = aes::Block::default();
        for part in block.as_chunks_mut::<4>().0 {
            part.copy_from_slice(iv);
        }
        while at < end {
            cipher.encrypt_block(&mut block);
            for &k in &block {
                if at == end {
                    break;
                }
                out[at] = wire[at] ^ k;
                at += 1;
            }
        }
    }
}

pub fn align(
    data: &[u8],
    mut key: [u8; 4],
    table: &[u8; 256],
    client: bool,
    start: Option<usize>,
    attempts: usize,
) -> Option<(usize, usize, [u8; 4])> {
    let mut best = None;
    let mut stop = data.len().saturating_sub(9);
    for lost in 0..if start.is_some() { 1 } else { attempts } {
        let next = advance(&key, table);
        let from = start.unwrap_or(0);
        for at in from..if start.is_some() {
            from.saturating_add(1).min(stop)
        } else {
            stop
        } {
            if let Some(n) = header(&data[at..], &key, client) {
                if data
                    .get(at + 4 + n..)
                    .and_then(|tail| header(tail, &next, client))
                    .is_some()
                {
                    best = Some((at, lost, key));
                    stop = at;
                    break;
                }
            }
        }
        if stop == 0 {
            break;
        }
        key = next;
    }
    best
}

/// One verified ordinary addition. Returns slot, byte length and whether
/// the old pure-equipment batch format accepts the stat mask and flags.
pub fn equipment_prefix(body: &[u8], capacity: u16) -> Option<(u16, usize, bool)> {
    let h = body.get(..27)?;
    let slot = u16::from_le_bytes(h[2..4].try_into().ok()?);
    let item = u32::from_le_bytes(h[5..9].try_into().ok()?);
    let mask = u32::from_le_bytes(h[23..27].try_into().ok()?);
    if h[..2] != [0, 1]
        || slot == 0
        || slot > capacity.min(1000)
        || h[4] != 1
        || item / 1_000_000 != 1
        || h[9] != 0
        || h[18..22] != [255; 4]
        || h[22] > 1
        || mask > 0x1ffff
        || !(1..=4).contains(&mask.count_ones())
    {
        return None;
    }
    let tail = 27 + 2 * mask.count_ones() as usize;
    let t = body.get(tail..tail + 105)?;
    if !matches!(t[..4], [1 | 2, 0, 4, 0]) || t[4] > 15 || t[5] != 255 {
        return None;
    }
    Some((slot, tail + 105, mask.count_ones() <= 3 && t[0] == 1))
}

// Only complete batches of ordinary, positive-slot equipment additions.
// The empty stat mask, additional tail flags and cash layouts are unverified.
pub fn equipment(body: &[u8], count: usize, capacity: u16) -> Option<Vec<usize>> {
    if !(2..=1000).contains(&count) || count > capacity as usize {
        return None;
    }
    let mut slots = std::collections::HashSet::new();
    let mut ends = Vec::with_capacity(count);
    let mut at = 0;
    for _ in 0..count {
        let (slot, size, legacy) = equipment_prefix(&body[at..], capacity)?;
        if !legacy || !slots.insert(slot) {
            return None;
        }
        at += size;
        ends.push(at)
    }
    (at == body.len()).then_some(ends)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn separate_ofb_chunks() {
        let mut out = vec![0; 2932];
        decode(&mut out, &[0; 2932], &[1; 4], Some(&[2; 32]));
        assert_eq!(&out[..16], &out[1456..1472]);
        assert_eq!(&out[..16], &out[2916..]);
        assert_ne!(&out[..16], &out[16..32]);
    }
    #[test]
    fn requires_two_headers() {
        let iv = [0; 4];
        let table = [0; 256];
        let mut data = vec![254, 255, 252, 255, 0, 0];
        assert_eq!(align(&data, iv, &table, false, None, 64), None);
        let next = advance(&iv, &table);
        let n = u16::from_le_bytes([next[2], next[3]]) ^ 65534;
        data.extend(n.to_le_bytes());
        data.extend((n ^ 3).to_le_bytes());
        assert_eq!(align(&data, iv, &table, false, None, 64), Some((0, 0, iv)));
    }
}
