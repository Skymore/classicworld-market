// PyO3 0.22 wrappers convert PyErr into PyErr.
#![allow(clippy::useless_conversion)]
//! Receive-only primitives. No sockets, file access, thread creation or callbacks.
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict};

const LIMIT: usize = 1024 * 1024;
const MAX_SEGMENTS: usize = 512;
type Segment = (usize, Vec<u8>);

#[pyclass(module = "cw_transport")]
struct Stream {
    #[pyo3(get, set)]
    next: u32,
    #[pyo3(get, set)]
    gap_since: Option<f64>,
    segments: Vec<Segment>,
    queued: usize,
}

#[pymethods]
impl Stream {
    #[new]
    fn new(seq: u64) -> Self {
        Self {
            next: seq as u32,
            gap_since: None,
            segments: Vec::new(),
            queued: 0,
        }
    }

    // Snapshot, never an alias to the live queue.
    #[getter]
    fn pending<'py>(&self, py: Python<'py>) -> Vec<(usize, Bound<'py, PyBytes>)> {
        self.segments
            .iter()
            .map(|(at, bytes)| (*at, PyBytes::new_bound(py, bytes)))
            .collect()
    }

    #[setter]
    fn set_pending(&mut self, parts: Vec<(usize, Bound<'_, PyBytes>)>) -> PyResult<()> {
        // Validate a handoff before replacing any current state.
        let mut restored = Self::new(self.next.into());
        for (at, bytes) in parts {
            if at == 0 || bytes.as_bytes().is_empty() {
                return Err(PyValueError::new_err("Invalid pending segment"));
            }
            restored.insert(at, bytes.as_bytes())?;
        }
        self.segments = restored.segments;
        self.queued = restored.queued;
        Ok(())
    }

    fn feed<'py>(
        &mut self,
        py: Python<'py>,
        seq: u32,
        mut data: &[u8],
        now: f64,
    ) -> PyResult<Bound<'py, PyBytes>> {
        let delta = seq.wrapping_sub(self.next) as i32;
        if delta < 0 {
            data = &data[data.len().min(delta.unsigned_abs() as usize)..];
        }
        let at = delta.max(0) as usize;
        if self.segments.is_empty() && at == 0 && data.len() <= LIMIT {
            self.next = self.next.wrapping_add(data.len() as u32);
            self.gap_since = None;
            return Ok(PyBytes::new_bound(py, data));
        }
        if !data.is_empty() {
            self.insert(at, data)?;
        }
        let mut result = Vec::new();
        let mut used = 0;
        for (offset, bytes) in &self.segments {
            if *offset > result.len() {
                break;
            }
            let skip = result.len() - offset;
            if skip < bytes.len() {
                result.extend_from_slice(&bytes[skip..]);
            }
            self.queued -= bytes.len();
            used += 1;
        }
        if used > 0 {
            self.segments.drain(..used);
            self.next = self.next.wrapping_add(result.len() as u32);
            for (offset, _) in &mut self.segments {
                *offset -= result.len();
            }
        }
        if self.segments.is_empty() {
            self.gap_since = None;
        } else {
            self.gap_since.get_or_insert(now);
        }
        Ok(PyBytes::new_bound(py, &result))
    }
}

impl Stream {
    fn insert(&mut self, at: usize, data: &[u8]) -> PyResult<()> {
        if at > LIMIT {
            return Err(PyValueError::new_err("TCP gap exceeds limit"));
        }
        for (pos, old) in &self.segments {
            if *pos == at && old == data {
                return Ok(());
            }
            if *pos >= at + data.len() {
                break;
            }
            let lo = at.max(*pos);
            let hi = (at + data.len()).min(pos + old.len());
            if hi > lo && old[lo - pos..hi - pos] != data[lo - at..hi - at] {
                return Err(PyValueError::new_err("Conflicting TCP overlap"));
            }
        }
        if self.segments.len() >= MAX_SEGMENTS || self.queued + data.len() > LIMIT {
            return Err(PyValueError::new_err("TCP reassembly limit"));
        }
        let idx = self.segments.partition_point(|(pos, _)| *pos <= at);
        self.segments.insert(idx, (at, data.to_vec()));
        self.queued += data.len();
        Ok(())
    }
}

// IV update adapted from probe_session_crypto.py (MapleLib, GPL-3.0-or-later,
// Copyright 2009, 2010, 2015 Snow and haha01haha01). See COPYING.MapleLib.
#[pyfunction]
fn decode_server<'py>(
    py: Python<'py>,
    wire: &[u8],
    iv: &[u8],
    shuffle: &[u8],
) -> PyResult<(Bound<'py, PyBytes>, Bound<'py, PyBytes>)> {
    if iv.len() != 4 || shuffle.len() != 256 || wire.len() > 65535 {
        return Err(PyValueError::new_err("Invalid server frame"));
    }
    let plain = PyBytes::new_bound_with(py, wire.len(), |out| {
        for (dst, src) in out.iter_mut().zip(wire) {
            *dst = src.wrapping_sub(iv[0]);
        }
        Ok(())
    })?;
    let mut s = [0xf2u8, 0x53, 0x50, 0xc6];
    for &b in iv {
        let lookup = shuffle[b as usize];
        s[0] = s[0].wrapping_add(shuffle[s[1] as usize]).wrapping_sub(b);
        s[1] = s[1].wrapping_sub(s[2] ^ lookup);
        s[2] ^= shuffle[s[3] as usize].wrapping_add(b);
        s[3] = s[3].wrapping_sub(s[0]).wrapping_add(lookup);
        s = u32::from_le_bytes(s).rotate_left(3).to_le_bytes();
    }
    Ok((plain, PyBytes::new_bound(py, &s)))
}

// Fast path for FrameLog's schema only. Commands, old formats and malformed
// records go to the existing reader, including its recovery rules.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame<'a> {
    t: f64,
    s: &'a str,
    h: &'a str,
    n: Option<u32>,
    c: Option<u8>,
    i: Option<i64>,
}

#[pyfunction]
fn frame_record<'py>(py: Python<'py>, line: &[u8]) -> PyResult<Option<Bound<'py, PyDict>>> {
    let Ok(frame) = serde_json::from_slice::<Frame>(line) else {
        return Ok(None);
    };
    let row = PyDict::new_bound(py);
    row.set_item("t", frame.t)?;
    row.set_item("s", frame.s)?;
    row.set_item("h", frame.h)?;
    if let Some(n) = frame.n {
        row.set_item("n", n)?;
    }
    if let Some(c) = frame.c {
        row.set_item("c", c)?;
    }
    if let Some(i) = frame.i {
        row.set_item("i", i)?;
    }
    Ok(Some(row))
}

#[pymodule]
fn cw_transport(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<Stream>()?;
    module.add_function(wrap_pyfunction!(decode_server, module)?)?;
    module.add_function(wrap_pyfunction!(frame_record, module)?)?;
    Ok(())
}
