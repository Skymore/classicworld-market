#![allow(clippy::useless_conversion)]
//! Validated server facts only. Do not assign a player, price, pickup or run here.
#[cfg(feature = "python")]
use pyo3::{
    prelude::*,
    types::{PyDict, PyList},
};

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

#[cfg(feature = "python")]
#[pyfunction]
fn shop_candidates(py: Python<'_>, data: &[u8]) -> PyResult<PyObject> {
    let rows = PyList::empty_bound(py);
    for ShopRow {
        offset: i,
        category,
        slot,
        stock,
        bundle,
        price,
        item,
        kind,
    } in candidates(data)
    {
        let row = PyDict::new_bound(py);
        row.set_item(pyo3::intern!(py, "offset"), i)?;
        row.set_item(pyo3::intern!(py, "category"), category)?;
        row.set_item(pyo3::intern!(py, "slot"), slot)?;
        row.set_item(pyo3::intern!(py, "available_quantity_candidate"), stock)?;
        row.set_item(pyo3::intern!(py, "bundle_quantity_candidate"), bundle)?;
        row.set_item(pyo3::intern!(py, "price_mesos_candidate"), price)?;
        row.set_item(pyo3::intern!(py, "item_id"), item)?;
        row.set_item(pyo3::intern!(py, "item_kind"), kind)?;
        rows.append(row)?;
    }
    Ok(rows.into())
}

#[cfg(feature = "python")]
#[pyfunction]
fn stat_values(
    py: Python<'_>,
    data: &[u8],
    sizes: &Bound<'_, PyDict>,
) -> PyResult<Option<PyObject>> {
    if data.len() < 11 || data[..2] != [126, 0] || data[2] > 1 || data[3] > 1 {
        return Ok(None);
    }
    let mut mask = word(data, 5);
    let mut at = 9;
    let out = PyDict::new_bound(py);
    while mask != 0 {
        let bit = mask.trailing_zeros();
        mask &= mask - 1;
        let value = match sizes.get_item(bit)? {
            Some(v) => Some(v),
            None => sizes.get_item(bit.to_string())?,
        };
        let Some(n @ (1 | 2 | 4 | 8)) = value.and_then(|x| x.extract::<usize>().ok()) else {
            return Ok(None);
        };
        let Some(field) = data.get(at..at + n) else {
            return Ok(None);
        };
        let mut buf = [0; 8];
        buf[..n].copy_from_slice(field);
        out.set_item(bit, u64::from_le_bytes(buf))?;
        at += n;
    }
    Ok(matches!(data[at..], [0, 0] | [1, _, 0]).then(|| out.into()))
}

#[cfg_attr(feature = "python", pyfunction)]
pub fn consume(data: &[u8], at: usize) -> Option<(u16, u32)> {
    if !matches!((at, data.len()), (6, 16) | (7, 17)) {
        return None;
    }
    let slot = u16::from_le_bytes([data[at], data[at + 1]]);
    let item = word(data, at + 2);
    ((1..=1000).contains(&slot)
        && (200..=202).contains(&(item / 10_000))
        && word(data, at + 6) == 1)
        .then_some((slot, item))
}

#[cfg(feature = "python")]
#[pyfunction]
fn ground_drop(py: Python<'_>, data: &[u8]) -> PyResult<Option<PyObject>> {
    if !matches!(data.len(), 115 | 118 | 123 | 126 | 134)
        || data[..2] != [0x71, 4]
        || data[2] != 0
        || data[8] > 1
    {
        return Ok(None);
    }
    let mesos = data[8] == 1;
    let value = word(data, 21);
    if mesos != matches!(data.len(), 115 | 118)
        || (!mesos && !(1_000_000..10_000_000).contains(&value))
    {
        return Ok(None);
    }
    let source = word(data, 42);
    let out = PyDict::new_bound(py);
    out.set_item(pyo3::intern!(py, "fresh"), data[3] == 1)?;
    out.set_item(pyo3::intern!(py, "object"), word(data, 4))?;
    out.set_item(pyo3::intern!(py, "mesos"), mesos)?;
    out.set_item(pyo3::intern!(py, "item"), (!mesos).then_some(value))?;
    out.set_item(pyo3::intern!(py, "amount"), if mesos { value } else { 1 })?;
    out.set_item(pyo3::intern!(py, "owner"), word(data, 25))?;
    out.set_item(pyo3::intern!(py, "source"), source)?;
    out.set_item(
        pyo3::intern!(py, "thrown"),
        source == 0 && data[29] == 0 && data[62] == 1,
    )?;
    Ok(Some(out.into()))
}

#[cfg_attr(feature = "python", pyfunction)]
pub fn ground_leave(data: &[u8]) -> Option<(u32, &'static str, Option<u32>)> {
    if !data.starts_with(&[0x72, 4]) {
        return None;
    }
    let kind = match (*data.get(6)?, data.len()) {
        (0, 7) => "expired",
        (1, 7) => "gone",
        (2, 11) => "picked",
        (5, 15) => "pet",
        _ => return None,
    };
    Some((
        word(data, 2),
        kind,
        (data.len() >= 11).then(|| word(data, 7)),
    ))
}

#[cfg_attr(feature = "python", pyfunction)]
pub fn buff(data: &[u8]) -> Option<(i32, u32)> {
    let flags = data
        .get(2..126)?
        .iter()
        .map(|x| x.count_ones())
        .sum::<u32>();
    let (source, ms) = match (flags, data.len()) {
        (2, 219 | 220) if data[126..134] == [0; 8] => {
            let pair = |at| {
                (word(data, at) == 1
                    && word(data, at + 16) <= 1
                    && data[at + 24..at + 36] == [0; 12])
                    .then(|| (word(data, at + 4) as i32, word(data, at + 20)))
            };
            let left = pair(134)?;
            if pair(170)? != left
                || data[206..210] != [0; 4]
                || data[210] > 1
                || data[211..213] != [1, 1]
                || data[213] > 1
            {
                return None;
            }
            left
        }
        (1, 157..=160) => {
            let at = if data[17] == 4 { 130 } else { 128 };
            let tail = &data[at + 8..];
            if !matches!(tail.len(), 21 | 22)
                || tail[..12] != [0; 12]
                || tail[12] > 1
                || tail[13..15] != [1, 1]
                || tail[15] > 1
            {
                return None;
            }
            (word(data, at) as i32, word(data, at + 4))
        }
        _ => return None,
    };
    (((1000..=99_999_999).contains(&source) || (-2_999_999..=-2_000_000).contains(&source))
        && (1000..=7_200_000).contains(&ms))
    .then_some((source, ms))
}

#[cfg_attr(feature = "python", pyfunction)]
#[cfg_attr(feature="python",pyo3(signature=(data,title=None,shop_id=None)))]
pub fn shop_owner(data: &[u8], title: Option<&str>, shop_id: Option<i64>) -> Option<(u32, String)> {
    if data.len() < 20
        || !matches!(data[..2], [0x77 | 0x7a, 5])
        || word(data, 2) != 2
        || shop_id.is_some_and(|id| id != i64::from(word(data, 14)))
    {
        return None;
    }
    let end = 20 + usize::from(u16::from_le_bytes([data[18], data[19]]));
    let name_start = end + 14;
    if name_start > data.len() {
        return None;
    }
    let actual = std::str::from_utf8(&data[20..end]).ok()?;
    if title.is_some_and(|expected| expected != actual) || !(1..=8).contains(&word(data, end)) {
        return None;
    }
    let id = word(data, end + 4);
    let len = usize::from(u16::from_le_bytes([data[end + 12], data[end + 13]]));
    if id == 0 || !(1..=24).contains(&len) {
        return None;
    }
    let name_end = name_start + len;
    let name = data.get(name_start..name_end)?;
    if !name.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_') {
        return None;
    }
    let identity = &data[end + 4..name_end];
    if !data[name_end..data.len().min(name_end + 96)]
        .windows(identity.len())
        .any(|x| x == identity)
    {
        return None;
    }
    Some((id, std::str::from_utf8(name).ok()?.to_owned()))
}

#[cfg_attr(feature = "python", pyfunction)]
pub fn gain(data: &[u8], offset: usize) -> Option<u32> {
    (offset <= data.len().saturating_sub(4) && data.len() >= 4).then(|| word(data, offset))
}

#[cfg_attr(feature = "python", pyfunction)]
pub fn pickup(data: &[u8]) -> Option<(u32, Option<u16>)> {
    if !data.starts_with(&[0x8b, 0, 0]) {
        return None;
    }
    match *data.get(4)? {
        0 if data.len() >= 11 => {
            let item = word(data, 5);
            let count = u16::from_le_bytes([data[9], data[10]]);
            ((1_000_000..6_000_000).contains(&item) && count > 0).then_some((item, Some(count)))
        }
        1 if data.len() >= 10 => Some((word(data, 6), None)),
        _ => None,
    }
}

#[cfg(feature = "python")]
pub fn install(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_function(wrap_pyfunction!(shop_candidates, module)?)?;
    module.add_function(wrap_pyfunction!(shop_owner, module)?)?;
    module.add_function(wrap_pyfunction!(pickup, module)?)?;
    module.add_function(wrap_pyfunction!(gain, module)?)?;
    module.add_function(wrap_pyfunction!(stat_values, module)?)?;
    module.add_function(wrap_pyfunction!(ground_drop, module)?)?;
    module.add_function(wrap_pyfunction!(ground_leave, module)?)?;
    module.add_function(wrap_pyfunction!(consume, module)?)?;
    module.add_function(wrap_pyfunction!(buff, module)?)?;
    Ok(())
}

#[derive(Debug)]
pub struct ShopRow {
    pub offset: usize,
    pub category: u16,
    pub slot: u16,
    pub stock: u32,
    pub bundle: u32,
    pub price: u64,
    pub item: u32,
    pub kind: u8,
}
pub fn candidates(data: &[u8]) -> Vec<ShopRow> {
    let mut rows = Vec::new();
    for (i, r) in data.windows(26).enumerate().skip(8) {
        let category = u16::from_le_bytes([r[0], r[1]]);
        if !(1..=6).contains(&category) || r[20] != 1 || !(1..=3).contains(&r[21]) {
            continue;
        }
        let slot = u16::from_le_bytes([r[2], r[3]]);
        let stock = word(r, 4);
        let bundle = word(r, 8);
        let price = u64::from_le_bytes(r[12..20].try_into().unwrap());
        let item = word(r, 22);
        let group = item / 1_000_000;
        if !(1..=if category == 6 { 999 } else { 200 }).contains(&slot)
            || stock > 1_000_000
            || !(1..=1_000_000).contains(&bundle)
            || price > 1_000_000_000_000
            || !(1..=5).contains(&group)
            || (category != 6 && group != u32::from(category))
            || (r[21] == 1) != (group == 1)
        {
            continue;
        }
        rows.push(ShopRow {
            offset: i,
            category,
            slot,
            stock,
            bundle,
            price,
            item,
            kind: r[21],
        });
    }
    rows
}
