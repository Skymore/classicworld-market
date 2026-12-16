const LIMIT: usize = 1024 * 1024;
const MAX_SEGMENTS: usize = 512;
type Segment = (usize, Vec<u8>);

pub struct Stream {
    pub next: u32,
    pub gap_since: Option<f64>,
    pub(crate) segments: Vec<Segment>,
    pub(crate) queued: usize,
}
impl Stream {
    pub fn new(seq: u64) -> Self {
        Self {
            next: seq as u32,
            gap_since: None,
            segments: Vec::new(),
            queued: 0,
        }
    }

    pub fn feed(&mut self, seq: u32, mut data: &[u8], now: f64) -> Result<Vec<u8>, &'static str> {
        let delta = seq.wrapping_sub(self.next) as i32;
        if delta < 0 {
            data = &data[data.len().min(delta.unsigned_abs() as usize)..];
        }
        let at = delta.max(0) as usize;
        if self.segments.is_empty() && at == 0 && data.len() <= LIMIT {
            self.next = self.next.wrapping_add(data.len() as u32);
            self.gap_since = None;
            return Ok(data.to_vec());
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
        Ok(result)
    }
}

impl Stream {
    /// Inspect only the contiguous run after the first gap. Advance TCP
    /// state only once the consumer has verified a framing boundary.
    pub fn recover<T>(
        &mut self,
        now: f64,
        verify: impl FnOnce(usize, &[u8]) -> Option<T>,
    ) -> Option<(T, Vec<u8>)> {
        let missing = self.segments.first()?.0;
        if missing == 0 {
            return None;
        }
        let mut run = Vec::new();
        let mut count = 0;
        let mut bytes = 0;
        for (pos, chunk) in &self.segments {
            let end = missing + run.len();
            if *pos > end {
                break;
            }
            let skip = (end - *pos).min(chunk.len());
            run.extend_from_slice(&chunk[skip..]);
            bytes += chunk.len();
            count += 1;
        }
        let proof = verify(missing, &run)?;
        let end = missing + run.len();
        self.next = self.next.wrapping_add(end as u32);
        self.queued -= bytes;
        self.segments.drain(..count);
        for (offset, _) in &mut self.segments {
            *offset -= end;
        }
        self.gap_since = (!self.segments.is_empty()).then_some(now);
        Some((proof, run))
    }
    pub(crate) fn insert(&mut self, at: usize, data: &[u8]) -> Result<(), &'static str> {
        if at > LIMIT {
            return Err("TCP gap exceeds limit");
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
                return Err("Conflicting TCP overlap");
            }
        }
        if self.segments.len() >= MAX_SEGMENTS || self.queued + data.len() > LIMIT {
            return Err("TCP reassembly limit");
        }
        let idx = self.segments.partition_point(|(pos, _)| *pos <= at);
        self.segments.insert(idx, (at, data.to_vec()));
        self.queued += data.len();
        Ok(())
    }
}
