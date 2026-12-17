//! Both directions share one authenticated-by-ownership TCP connection.
//! Keep transport state separate from the business ledger.
use crate::{
    business::{normalize, short, word},
    profile::{DES, KEY, SHUFFLE},
};
use cw_transport::{protocol, stream::Stream};
use des::{
    cipher::{BlockDecrypt, KeyInit},
    TdesEde2,
};
use std::collections::HashMap;

pub(crate) fn table(d: &[u8]) -> Option<HashMap<u16, u16>> {
    if d.len() < 14
        || d[..2] != [50, 0]
        || word(d, 2) as usize != d.len() - 6
        || !(d.len() - 6).is_multiple_of(8)
    {
        return None;
    }
    let cipher = TdesEde2::new((&DES).into());
    let mut buf = d[6..].to_vec();
    for block in buf.as_chunks_mut::<8>().0 {
        cipher.decrypt_block(block.into())
    }
    let text = std::str::from_utf8(buf.split(|x| *x == 0).next()?)
        .ok()?
        .trim_end_matches(' ');
    let mut fields = text.split('|');
    let count = fields.next()?.parse::<usize>().ok()?;
    let mut map = HashMap::new();
    for (index, value) in fields.enumerate() {
        if value.is_empty()
            || !value.bytes().all(|b| b.is_ascii_digit())
            || map
                .insert(value.parse().ok()?, index.try_into().ok()?)
                .is_some()
        {
            return None;
        }
    }
    (count == map.len()).then_some(map)
}
const GREETING: &[u8; 11] = &[19, 0, 1, 0, 1, 0, 0, 0, 1, 0, 48];
// Account for fragmented, successful local proxy replies. No forwarding,
// target selection, credential inspection, or generic search for magic bytes.
fn connect_end(data: &[u8]) -> Decode<Option<usize>> {
    // CONNECT may include informational responses before the final success.
    // Never scan past the cumulative header limit, even with fragmented input.
    let mut at = 0;
    let bounded = &data[..data.len().min(8192)];
    for _ in 0..5 {
        let header = &bounded[at..];
        let Some(i) = header.windows(4).position(|s| s == b"\r\n\r\n") else {
            return if data.len() >= 8192 {
                Err("proxy header limit")
            } else {
                Ok(None)
            };
        };
        if i < 12
            || !matches!(header.get(..9), Some(b"HTTP/1.1 " | b"HTTP/1.0 "))
            || !header[9..12].iter().all(u8::is_ascii_digit)
            || !matches!(header[12], b' ' | b'\r')
        {
            return Err("invalid proxy status");
        }
        at += i + 4;
        match header[9] {
            b'2' => return Ok(Some(at)),
            b'1' if &header[9..12] != b"101" => continue,
            _ => return Err("proxy refused"),
        }
    }
    Err("too many proxy responses")
}
pub fn initial(data: &[u8]) -> bool {
    !data.is_empty()
        && [&[19, 0, 1, 0][..], &[5, 0], &[5, 2], &[0, 90], b"HTTP/1."]
            .iter()
            .any(|p| data.starts_with(p) || p.starts_with(data))
}
fn greeting_at(data: &[u8]) -> Decode<Option<usize>> {
    let mut at = 0;
    for _ in 0..2 {
        let Some(n) = proxy_prefix(&data[at..])? else {
            return Ok(None);
        };
        if n == 0 {
            break;
        }
        at += n;
        if at > 8192 {
            return Err("proxy header limit");
        }
        if data.len() < at {
            return Ok(None);
        }
    }
    if data.len() < at + 21 {
        return Ok(None);
    }
    if data[at..at + 11] != *GREETING {
        return Err("unknown greeting");
    }
    Ok(Some(at))
}
fn proxy_prefix(data: &[u8]) -> Decode<Option<usize>> {
    let at = match data.first() {
        Some(0) => {
            if data.len() < 8 {
                return Ok(None);
            }
            if data[1] != 90 {
                return Err("SOCKS4 refused");
            }
            8
        }
        Some(5) => {
            if data.len() < 2 {
                return Ok(None);
            }
            // Only server status codes. Never inspect authentication fields.
            let head = match data[1] {
                0 => 2,
                2 if data.len() < 4 => return Ok(None),
                2 if data[2..4] == [1, 0] => 4,
                _ => return Err("unsupported SOCKS reply"),
            };
            let reply = &data[head..];
            if reply.len() < 4 {
                return Ok(None);
            }
            if reply[..3] != [5, 0, 0] {
                return Err("SOCKS refused");
            }
            head + match reply[3] {
                1 => 10,
                4 => 22,
                3 if reply.len() < 5 => return Ok(None),
                3 if reply[4] > 0 => 7 + reply[4] as usize,
                _ => return Err("invalid address type"),
            }
        }
        Some(b'H') => {
            let Some(head) = connect_end(data)? else {
                return Ok(None);
            };
            head
        }
        _ => 0,
    };
    Ok(Some(at))
}
#[derive(Default)]
struct Side {
    stream: Option<Stream>,
    syn: Option<u32>,
    buf: Vec<u8>,
    iv: Option<[u8; 4]>,
    failed: bool,
    // Some(0) awaits the first post-restart segment. Higher values are
    // minimum buffer sizes for bounded two-header verification retries.
    proof: Option<usize>,
}
// An update can only carry a decoder boundary, never game state. No
// plaintext, partial frame, pending action or inventory is serialized.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cursor {
    server: Boundary,
    client: Option<Boundary>,
    opcodes: Vec<u16>,
}
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Boundary {
    seq: u32,
    iv: [u8; 4],
}
impl Side {
    fn boundary(&self, client: bool) -> Option<Boundary> {
        if self.failed || self.proof.is_some() {
            return None;
        }
        let stream = self.stream.as_ref()?;
        if stream.gap_since.is_some() {
            return None;
        }
        let mut seq = stream.next;
        let mut iv = self.iv?;
        // If the length header was split retain just its start position,
        // requiring a verified pair as after a whole missed packet.
        if (1..4).contains(&self.buf.len()) {
            seq = seq.wrapping_sub(self.buf.len() as u32);
        } else if !self.buf.is_empty() {
            let remaining =
                (protocol::header(&self.buf, &iv, client)? + 4).checked_sub(self.buf.len())?;
            seq = seq.wrapping_add(remaining as u32);
            iv = protocol::advance(&iv, &SHUFFLE);
        }
        Some(Boundary { seq, iv })
    }
    fn resume(b: Boundary) -> Self {
        Self {
            stream: Some(Stream::new(b.seq.into())),
            iv: Some(b.iv),
            proof: Some(0),
            ..Default::default()
        }
    }
}
impl Connection {
    pub fn checkpoint(&self) -> Option<Cursor> {
        let server = self.sides[0].boundary(false)?;
        let client = self.sides[1].boundary(true);
        let mut opcodes = Vec::new();
        if client.is_some() && self.map.len() <= 4096 {
            opcodes.resize(self.map.len(), 0);
            for (&op, &i) in &self.map {
                *opcodes.get_mut(i as usize)? = op;
            }
        }
        Some(Cursor {
            server,
            client,
            opcodes,
        })
    }
    pub fn resume(cursor: Cursor) -> Option<Self> {
        if cursor.opcodes.len() > 4096 {
            return None;
        }
        let mut map = HashMap::new();
        for (i, op) in cursor.opcodes.into_iter().enumerate() {
            if map.insert(op, i as u16).is_some() {
                return None;
            }
        }
        Some(Self {
            sides: [
                Side::resume(cursor.server),
                cursor.client.map_or_else(
                    || Side {
                        failed: true,
                        ..Default::default()
                    },
                    Side::resume,
                ),
            ],
            map,
            resume_link: Some(true),
            ..Default::default()
        })
    }
}

#[derive(Default)]
pub struct Connection {
    sides: [Side; 2],
    map: HashMap<u16, u16>,
    // (event offset, client direction), only allocated when a gap occurs.
    discontinuity: Vec<(usize, bool)>,
    // Set only by resume(). A new handshake drops this association.
    resume_link: Option<bool>,
}
pub enum Event {
    Server(Vec<u8>),
    Client(Option<u16>, Vec<u8>),
}
type Decode<T> = Result<T, &'static str>;
impl Connection {
    /// Match the original health check. A loaded cursor is provisional until
    /// a fresh pair of server headers has verified it.
    pub fn decoding(&self) -> bool {
        let server = &self.sides[0];
        server.iv.is_some() && !server.failed && server.proof.is_none()
    }
    /// A half-captured server frame cannot carry a reliable XP/meso baseline.
    pub fn at_boundary(&self) -> bool {
        self.sides[0].buf.is_empty()
    }
    /// Called on the first decoded server event, never just on tuple reuse.
    /// Some(false) verifies this stream, but data was skipped during restart.
    pub fn take_resume_link(&mut self) -> Option<bool> {
        if self.sides[0].proof.is_some() {
            return None;
        }
        self.resume_link.take()
    }
    pub fn take_discontinuity(&mut self) -> Vec<(usize, bool)> {
        std::mem::take(&mut self.discontinuity)
    }
    fn disable_client(&mut self, at: usize) {
        self.sides[1] = Side {
            failed: true,
            syn: self.sides[1].syn,
            ..Default::default()
        };
        self.discontinuity.push((at, true));
    }
    pub fn gap_due(&self, client: bool, t: f64) -> bool {
        self.sides[usize::from(client)]
            .stream
            .as_ref()
            .and_then(|s| s.gap_since)
            .is_some_and(|since| t - since > 10.)
    }
    pub fn recover(&mut self, client: bool, t: f64) -> Decode<Vec<Event>> {
        let index = usize::from(client);
        let side = &mut self.sides[index];
        let aligned = side.stream.as_mut().and_then(|stream| {
            let mut iv = side.iv?;
            // A partial frame with a complete header fixes the next boundary
            // exactly if the missing bytes ended inside its body.
            let remaining = if side.buf.len() >= 4 {
                let owed =
                    (protocol::header(&side.buf, &iv, client)? + 4).checked_sub(side.buf.len())?;
                iv = protocol::advance(&iv, &SHUFFLE);
                owed
            } else {
                0
            };
            stream.recover(t, |missing, run| {
                let start = remaining.checked_sub(missing).filter(|n| *n > 0);
                protocol::align(run, iv, &SHUFFLE, client, start, 64)
            })
        });
        let Some(((skip, _, iv), run)) = aligned else {
            if client {
                self.disable_client(0);
                return Ok(vec![]);
            }
            return Err("TCP gap");
        };
        if !client && self.resume_link.is_some() {
            self.resume_link = Some(false);
        }
        side.iv = Some(iv);
        side.proof = None;
        side.buf.clear();
        self.discontinuity.push((0, client));
        self.decode(client, &run[skip..], t)
    }
    // The OS already reordered this direction. Use exactly the same frame
    // decoder as the passive path without duplicating TCP reconstruction.
    pub fn ordered(&mut self, client: bool, part: &[u8], t: f64) -> Decode<Vec<Event>> {
        let side = &mut self.sides[usize::from(client)];
        if client && (side.iv.is_none() || side.failed) {
            return Ok(vec![]);
        }
        self.decode(client, part, t)
    }
    // A four-tuple can be reused before the next process table refresh.
    // Let the owner retire the stale role, map and pending actions too.
    pub fn replaced(&self, client: bool, seq: u32, flags: u8) -> bool {
        if flags & 2 == 0 {
            return false;
        }
        let side = &self.sides[usize::from(client)];
        match side.syn {
            Some(old) => old != seq,
            None => self.sides.iter().any(|s| s.proof.is_some()) || (!client && side.iv.is_some()),
        }
    }
    pub fn feed(
        &mut self,
        client: bool,
        seq: u32,
        flags: u8,
        data: &[u8],
        t: f64,
    ) -> Decode<Vec<Event>> {
        if self.replaced(client, seq, flags)
            || (!client
                && data.starts_with(GREETING)
                && self.sides.iter().any(|s| s.proof.is_some()))
        {
            *self = Self::default();
        }
        let side = &mut self.sides[usize::from(client)];
        if flags & 2 != 0 && side.syn != Some(seq) {
            *side = Side {
                syn: Some(seq),
                stream: Some(Stream::new(seq.wrapping_add(1).into())),
                iv: side.iv,
                ..Default::default()
            };
        }
        if data.is_empty() || side.failed {
            return Ok(vec![]);
        }
        // A greeting can be the first owned packet of a fast loopback flow.
        if side.stream.is_none() && (!client && initial(data) || client && side.iv.is_some()) {
            // A delayed copy of the SYN-ACK from another source must not
            // reset a valid stream first seen at the greeting.
            if !client {
                side.syn = Some(seq.wrapping_sub(1));
            }
            side.stream = Some(Stream::new(seq.into()));
        }
        let Some(stream) = side.stream.as_mut() else {
            return Ok(vec![]);
        };
        if side.proof == Some(0) {
            let delta = seq.wrapping_sub(stream.next) as i32;
            if delta > 1024 * 1024 {
                if client {
                    self.disable_client(0);
                    return Ok(vec![]);
                }
                return Err("resume distance");
            }
            // Ignore retransmissions entirely before the saved frame boundary.
            if delta < 0 && delta.unsigned_abs() as usize >= data.len() {
                return Ok(vec![]);
            }
            if delta > 0 {
                if !client {
                    self.resume_link = Some(false);
                }
                *stream = Stream::new(seq.into());
            }
            side.proof = Some(10);
        }
        let part = match stream.feed(seq.wrapping_add(u32::from(flags & 2 != 0)), data, t) {
            Ok(bytes) => bytes,
            Err(_) if client => {
                self.disable_client(0);
                return Ok(vec![]);
            }
            Err(e) => return Err(e),
        };
        self.decode(client, &part, t)
    }
    fn decode(&mut self, client: bool, part: &[u8], t: f64) -> Decode<Vec<Event>> {
        let side = &mut self.sides[usize::from(client)];
        if side.buf.len() + part.len() > 1024 * 1024 {
            if client {
                self.disable_client(0);
                return Ok(vec![]);
            }
            return Err("frame limit");
        }
        side.buf.extend_from_slice(part);
        if !client && side.iv.is_none() {
            let Some(at) = greeting_at(&side.buf)? else {
                return Ok(vec![]);
            };
            side.buf.drain(..at);
            let civ = side.buf[11..15].try_into().unwrap();
            side.iv = Some(side.buf[15..19].try_into().unwrap());
            side.buf.drain(..21);
            if at > 0 {
                self.sides[1].buf.clear()
            }
            self.sides[1].iv = Some(civ);
        }
        let mut out = Vec::new();
        for (index, s) in self.sides.iter_mut().enumerate() {
            let Some(mut iv) = s.iv else { continue };
            if let Some(min) = s.proof {
                if min == 0 || s.buf.len() < min {
                    break;
                }
                let Some((skip, lost, key)) =
                    protocol::align(&s.buf, iv, &SHUFFLE, index == 1, None, 64)
                else {
                    const CAP: usize = 128 * 1024;
                    if s.buf.len() >= CAP {
                        if index == 1 {
                            self.disable_client(out.len());
                            return Ok(out);
                        }
                        return Err("unverified checkpoint");
                    }
                    s.proof = Some(if s.buf.len() < 2048 {
                        s.buf.len() + 1
                    } else {
                        (s.buf.len() * 2).min(CAP)
                    });
                    break;
                };
                if index == 0 && (skip != 0 || lost != 0) {
                    self.resume_link = Some(false);
                }
                s.buf.drain(..skip);
                iv = key;
                s.proof = None;
            }
            let mut offset = 0;
            while s.buf.len() - offset >= 4 {
                let tail = &s.buf[offset..];
                let Some(n) = protocol::header(tail, &iv, index == 1) else {
                    if let Some((skip, _, key)) =
                        protocol::align(tail, iv, &SHUFFLE, index == 1, None, 64)
                    {
                        self.discontinuity.push((out.len(), index == 1));
                        offset += skip;
                        iv = key;
                        continue;
                    }
                    if index == 1 {
                        self.disable_client(out.len());
                        return Ok(out);
                    }
                    return Err("frame mismatch");
                };
                if tail.len() < n + 4 {
                    break;
                }
                let mut d = vec![0; n];
                protocol::decode(&mut d, &tail[4..4 + n], &iv, (index == 1).then_some(&KEY));
                iv = protocol::advance(&iv, &SHUFFLE);
                offset += n + 4;
                let op = short(&d, 0);
                if index == 1 {
                    out.push(Event::Client(
                        self.map.get(&op).map(|v| normalize(*v, t, 0, true)),
                        d,
                    ));
                } else {
                    if op == 50 {
                        if let Some(map) = table(&d) {
                            self.map = map
                        }
                    }
                    d[..2].copy_from_slice(&normalize(op, t, 0, false).to_le_bytes());
                    out.push(Event::Server(d));
                }
            }
            s.iv = Some(iv);
            s.buf.drain(..offset);
        }
        Ok(out)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn frame(iv: [u8; 4], client: bool) -> Vec<u8> {
        let h = u16::from_le_bytes([iv[2], iv[3]]) ^ if client { 223 } else { 65534 };
        let mut bytes = h.to_le_bytes().to_vec();
        bytes.extend((h ^ 4).to_le_bytes());
        let mut data = [iv[0]; 4];
        if client {
            protocol::decode(&mut data, b"test", &iv, Some(&KEY));
        }
        bytes.extend(data);
        bytes
    }
    fn ready() -> Connection {
        let mut c = Connection::default();
        for side in &mut c.sides {
            side.iv = Some(*b"abcd");
            side.stream = Some(Stream::new(123));
        }
        c
    }
    #[test]
    fn resume_requires_fresh_paired_headers_and_rolls_past_partial_frames() {
        for partial in 0..8 {
            let mut old = ready();
            let a = *b"abcd";
            let b = protocol::advance(&a, &SHUFFLE);
            let d = protocol::advance(&b, &SHUFFLE);
            old.map.insert(u16::from_le_bytes(*b"te"), 0);
            if partial > 0 {
                old.feed(false, 123, 16, &frame(a, false)[..partial], 1.)
                    .unwrap();
            }
            let encoded = serde_json::to_vec(&old.checkpoint().unwrap()).unwrap();
            let mut c = Connection::resume(serde_json::from_slice(&encoded).unwrap()).unwrap();
            assert!(c.checkpoint().is_none());
            assert_eq!(c.take_resume_link(), None);
            assert!(!c.decoding());
            let mut up = frame(a, true);
            up.extend(frame(b, true));
            assert!(c.feed(true, 123, 16, &up, 1.5).unwrap().is_empty());
            assert!(c
                .feed(false, 131, 16, &frame(b, false), 2.)
                .unwrap()
                .is_empty());
            assert!(c
                .feed(false, 139, 16, &frame(d, false)[..3], 2.)
                .unwrap()
                .is_empty());
            let events = c.feed(false, 142, 16, &frame(d, false)[3..], 2.).unwrap();
            assert!(matches!(
                events.as_slice(),
                [
                    Event::Server(_),
                    Event::Server(_),
                    Event::Client(Some(_), _),
                    Event::Client(Some(_), _)
                ]
            ));
            assert!(c.checkpoint().is_some());
            assert!(c.decoding());
            assert_eq!(c.take_resume_link(), Some(partial >= 4));
            assert_eq!(c.take_resume_link(), None);
        }
    }
    #[test]
    fn reused_tuple_resets_both_directions_but_repeated_syn_is_harmless() {
        for client in [true, false] {
            let mut c = Connection::default();
            c.feed(true, 42, 2, &[], 0.).unwrap();
            let mut data = GREETING.to_vec();
            data.extend(b"abcdabcd00");
            c.feed(false, 0, 16, &data, 0.).unwrap();
            c.map.insert(9, 0);
            for (side, seq) in [(false, u32::MAX), (true, 42)] {
                assert!(!c.replaced(side, seq, 18));
                c.feed(side, seq, 18, &[], 0.).unwrap();
                assert_eq!(c.sides[0].iv, Some(*b"abcd"));
                assert_eq!(c.sides[1].iv, Some(*b"abcd"));
                assert_eq!(c.map.len(), 1);
            }
            assert!(!c.replaced(client, 99, 16));
            assert!(c.replaced(client, 99, 2));
            c.feed(client, 99, 2, &[], 0.).unwrap();
            assert!(c.map.is_empty());
            assert!(c.sides.iter().all(|s| s.iv.is_none()));
            assert!(c.checkpoint().is_none());
            data[11..19].copy_from_slice(b"wxyzwxyz");
            let next_seq = if client { 501 } else { 100 };
            c.feed(false, next_seq, 16, &data, 0.).unwrap();
            assert_eq!(c.sides[0].iv, Some(*b"wxyz"));
        }
    }
    #[test]
    fn checkpoint_does_not_override_fresh_syn() {
        let mut c = Connection::resume(ready().checkpoint().unwrap()).unwrap();
        c.feed(true, 22, 2, &[], 0.).unwrap();
        assert!(c.sides[0].iv.is_none());
        assert!(c.sides[1].iv.is_none());
    }
    #[test]
    fn same_chunk_realign_keeps_boundary_between_valid_events() {
        let mut c = ready();
        let a = *b"abcd";
        let b = protocol::advance(&a, &SHUFFLE);
        let d = protocol::advance(&b, &SHUFFLE);
        let mut chunk = frame(a, false);
        chunk.extend([0; 6]);
        chunk.extend(frame(b, false));
        chunk.extend(frame(d, false));
        assert_eq!(c.feed(false, 123, 16, &chunk, 1.).unwrap().len(), 3);
        assert_eq!(c.take_discontinuity(), [(1, false)]);
    }
    #[test]
    fn client_errors_keep_server_alive() {
        for malformed in [true, false] {
            let mut c = ready();
            if malformed {
                c.feed(true, 123, 16, &[0; 8], 1.).unwrap();
            } else {
                c.feed(true, 143, 16, &frame(*b"abcd", true), 1.).unwrap();
                assert!(!c.gap_due(true, 11.));
                assert!(c.gap_due(true, 11.1));
                assert!(c.recover(true, 11.1).unwrap().is_empty());
            }
            assert_eq!(c.take_discontinuity(), [(0, true)]);
            assert!(c.sides[1].failed);
            assert!(matches!(
                c.feed(false, 123, 16, &frame(*b"abcd", false), 12.)
                    .unwrap()
                    .as_slice(),
                [Event::Server(_)]
            ));
            assert!(c.feed(true, 123, 16, &[1; 5], 13.).unwrap().is_empty());
            assert!(c.take_discontinuity().is_empty());
        }
    }
    #[test]
    fn gap_requires_two_verified_headers_and_preserves_next_run() {
        for client in [true, false] {
            for partial in [true, false] {
                let mut c = ready();
                let a = *b"abcd";
                let b = protocol::advance(&a, &SHUFFLE);
                let d = protocol::advance(&b, &SHUFFLE);
                if partial {
                    c.feed(client, 123, 16, &frame(a, client)[..5], 0.).unwrap();
                }
                let mut tail = frame(a, client)[7..].to_vec();
                tail.extend(frame(b, client));
                c.feed(client, 130, 16, &tail, 1.).unwrap();
                let i = usize::from(client);
                if !client {
                    // A failed proof cannot consume the pending TCP data.
                    assert!(c.recover(client, 12.).is_err());
                    assert_eq!(
                        c.sides[i].stream.as_ref().unwrap().next,
                        if partial { 128 } else { 123 }
                    );
                }
                c.feed(client, 139, 16, &frame(d, client), 2.).unwrap();
                c.feed(client, 153, 16, &[1, 2], 2.).unwrap();
                assert!(c.gap_due(client, 12.));
                let out = c.recover(client, 12.).unwrap();
                assert_eq!(out.len(), 2);
                assert_eq!(c.take_discontinuity(), [(0, client)]);
                let stream = c.sides[i].stream.as_ref().unwrap();
                assert_eq!(stream.next, 147);
                assert_eq!(stream.gap_since, Some(12.));
                assert_eq!(c.sides[i].iv, Some(protocol::advance(&d, &SHUFFLE)));
            }
        }
    }
    #[test]
    fn bounded_informational_response() {
        for bad in [
            b"HTTP/1.1 101 Switching Protocols\r\n\r\n".as_slice(),
            b"HTTP/1.1 103 Early Hints\r\n\r\nHTTP/1.1 403 Denied\r\n\r\n",
            b"HTTP/1.1 20\r\n\r\n",
        ] {
            assert!(greeting_at(bad).is_err())
        }
        assert!(connect_end(&b"HTTP/1.1 100 Continue\r\n\r\n".repeat(5)).is_err());
        assert!(connect_end(&[b'H'; 8192]).is_err());
        assert!(!initial(b""));
        assert!(!initial(b"GET "));
    }
    #[test]
    fn local_proxy_preamble_then_game() {
        let mut head = vec![5, 0, 5, 0, 0, 4];
        head.extend([0; 18]);
        for mut response in [
            head,
            vec![0, 90, 0, 0, 0, 0, 0, 0],
            vec![5, 2, 1, 0, 5, 0, 0, 3, 1, b'a', 0, 0],
            b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\n\r\n".to_vec(),
            b"HTTP/1.0 204\r\n\r\n".to_vec(),
            b"HTTP/1.1 200 Connection established\r\n\r\n".to_vec(),
        ] {
            let mut c = Connection::default();
            for client in [true, false] {
                c.feed(client, 0, 2, &[], 0.).unwrap();
            }
            c.feed(true, 1, 16, &[5, 1, 0, 5, 1, 0], 0.).unwrap();
            response.extend(GREETING);
            response.extend(b"abcdabcd00");
            for (n, part) in response.chunks(2).enumerate() {
                c.feed(false, (1 + n * 2) as u32, 16, part, 0.).unwrap();
            }
            assert!(c.sides[1].buf.is_empty());
            assert_eq!(c.sides[1].iv, Some(*b"abcd"));
        }
        assert!(greeting_at(b"HTTP/1.1 403 Denied\r\n\r\n").is_err());
        assert!(greeting_at(&[5, 0, 5, 1, 0, 4]).is_err());
    }
    #[test]
    fn fast_loopback_connection_before_owner_refresh() {
        for header in [
            &[][..],
            &[0, 90, 0, 0, 0, 0, 0, 0],
            &[5, 0, 5, 0, 0, 1, 0, 0, 0, 0, 0, 0],
            b"HTTP/1.1 200 OK\r\n\r\n",
        ] {
            let mut data = header.to_vec();
            data.extend(GREETING);
            data.extend(b"abcdabcd00");
            for split in 1..data.len() {
                let mut c = Connection::default();
                let seq = u32::MAX - 5;
                c.feed(false, seq, 16, &data[..split], 0.).unwrap();
                assert!(c.sides[1].iv.is_none());
                c.feed(
                    false,
                    seq.wrapping_add(split as u32),
                    16,
                    &data[split..],
                    0.01,
                )
                .unwrap();
                assert_eq!(c.sides[1].iv, Some(*b"abcd"));
            }
        }
    }
    #[test]
    fn fragmented_greeting_both_directions_and_duplicate() {
        let mut c = Connection::default();
        let mut bytes = vec![19, 0, 1, 0, 1, 0, 0, 0, 1, 0, 48];
        bytes.extend(b"abcdabcd00");
        let mut all = Vec::new();
        for client in [false, true] {
            let seq = u32::MAX - 7;
            c.feed(client, seq, 2, &[], 0.).unwrap();
            let mut packet = if client { vec![] } else { bytes.clone() };
            let h = u16::from_le_bytes(*b"cd") ^ if client { 223 } else { 65534 };
            packet.extend(h.to_le_bytes());
            packet.extend((h ^ 4).to_le_bytes());
            let mut body = [0; 4];
            if client {
                protocol::decode(&mut body, b"test", b"abcd", Some(&KEY));
            } else {
                body = [97, 97, 98, 99]
            }
            packet.extend(body);
            for (i, part) in packet.chunks(3).enumerate() {
                let at = seq.wrapping_add((1 + i * 3) as u32);
                all.extend(c.feed(client, at, 16, part, 0.).unwrap());
                assert!(c.feed(client, at, 16, part, 0.).unwrap().is_empty())
            }
        }
        assert_eq!(all.len(), 2);
        assert!(matches!(&all[0],Event::Server(v) if v==&[0,0,1,2]));
        assert!(matches!(&all[1],Event::Client(None,v) if v==b"test"));
    }
}

// Local acceptance test only. No user packet data in the source tree or output.
#[cfg(test)]
#[test]
fn local_stream_reference() -> crate::Result<()> {
    use serde_json::Value;
    use sha2::{Digest, Sha256};
    let Some(path) = std::env::var_os("CW_OFFLINE_REFERENCE") else {
        return Ok(());
    };
    let index: Value = serde_json::from_slice(&std::fs::read(path)?)?;
    let mut total = [0usize; 2];
    for file in index.as_array().unwrap() {
        let data = std::fs::read(file["path"].as_str().unwrap())?;
        let json: Value =
            serde_json::from_slice(data.strip_prefix(&[239, 187, 191]).unwrap_or(&data))?;
        for check in file["cases"].as_array().unwrap() {
            let row = |i: usize| &json[check["indices"][i].as_u64().unwrap() as usize];
            let mut c = Connection::default();
            for (i, count) in total.iter_mut().enumerate() {
                let client = i == 1;
                if check["indices"][i].is_null() {
                    continue;
                }
                let mut seq = u32::MAX - 255;
                c.feed(client, seq, 2, &[], 0.)?;
                seq = seq.wrapping_add(1);
                let mut digest = Sha256::new();
                let mut send = |data: &[u8]| -> crate::Result<()> {
                    for chunk in data.chunks(137) {
                        for event in c.feed(client, seq, 16, chunk, 0.)? {
                            match event {
                                Event::Server(b) if !client => digest.update(b),
                                Event::Client(_, b) if client => digest.update(b),
                                _ => return Err("flow mismatch".into()),
                            }
                            *count += 1;
                        }
                        seq = seq.wrapping_add(chunk.len() as u32);
                    }
                    Ok(())
                };
                if !client {
                    send(&hex::decode(row(i)["greeting_hex"].as_str().unwrap())?)?;
                }
                for msg in row(i)["messages"].as_array().unwrap() {
                    for key in ["header", "body"] {
                        send(&hex::decode(msg[key].as_str().unwrap())?)?;
                    }
                }
                assert!(
                    check["digest"][i] == hex::encode(digest.finalize()),
                    "decoded stream mismatch"
                );
            }
        }
    }
    assert!(total.iter().all(|n| *n > 0));
    println!(
        "Matched {} server frames and {} client frames",
        total[0], total[1]
    );
    Ok(())
}
