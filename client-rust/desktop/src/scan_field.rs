//! Last-resort shop_field_recovery.py fallback. Only ordinary scanning may
//! use it, and only after a saved visitor receipt. No pixels go to disk.
use super::{recovery::components, stall_match, Result, Rgba};

#[derive(Default)]
pub(super) struct Field {
    before: Vec<u8>,
    clear: u8,
    pub escape_sent: bool,
    pub retried_leave: bool,
}
impl Field {
    pub fn arm(&mut self, before: Vec<u8>) {
        *self = Self {
            before,
            ..Self::default()
        };
    }
    pub fn observe(&mut self, f: &Rgba, blocked: bool) -> Result<bool> {
        if blocked || self.before.len() != f.width * f.height * 4 {
            self.clear = 0;
            return Ok(false);
        }
        let old = Rgba::new(&self.before, f.width, f.height)?;
        self.clear = if same(&old, f) { self.clear + 1 } else { 0 };
        Ok(self.clear >= 2)
    }
}
fn textured(rgb: &[u8]) -> bool {
    let mut sum = 0_u64;
    let mut squares = 0_u64;
    for p in rgb.as_chunks::<4>().0 {
        for &channel in &p[..3] {
            let c = u64::from(channel);
            sum += c;
            squares += c * c;
        }
    }
    let n = 3 * (rgb.len() / 4) as u64;
    squares * n >= sum * sum + 625 * n * n
}
fn anchored(a: &Rgba, b: &Rgba) -> bool {
    let left = a.width / 2 - 386;
    let mut n = [0; 3];
    for y in a.height - 58..a.height - 48 {
        for x in left..left + 43 {
            let p = a.rgb(x, y);
            let q = b.rgb(x, y);
            let blue = |(r, g, b): (u8, u8, u8)| {
                r.abs_diff(51) < 8 && g.abs_diff(85) < 8 && b.abs_diff(119) < 8
            };
            n[0] += i32::from(blue(p));
            n[1] += i32::from(blue(q));
            n[2] += i32::from(
                p.0.abs_diff(q.0) > 40 || p.1.abs_diff(q.1) > 40 || p.2.abs_diff(q.2) > 40,
            );
        }
    }
    n[0] > 301 && n[1] > 301 && n[2] * 100 < 860
}
fn same(a: &Rgba, b: &Rgba) -> bool {
    let (w, h) = (a.width, a.height);
    if (w, h) != (b.width, b.height) || !matches!((w, h), (1920, 1080) | (1366, 768)) {
        return false;
    }
    let mask = anchored(a, b);
    let chat_x = (w / 2 - 398) * 960 / w..(w / 2 + 155) * 960 / w;
    let chat_y = (h - 134) * 540 / h..(h - 64) * 540 / h;
    let old = stall_match::field(a);
    let new = stall_match::field(b);
    if !textured(&old) || !textured(&new) {
        return false;
    }
    // INTER_AREA from 960x540 to 60x34. Rows may overlap two tiles;
    // integer weights in 1/34ths keep the 25% boundary exact.
    let mut tiles = vec![0usize; 60 * 34];
    let mut changed = 0;
    for (i, (p, q)) in old
        .as_chunks::<4>()
        .0
        .iter()
        .zip(new.as_chunks::<4>().0)
        .enumerate()
    {
        if !(0..3).any(|j| p[j].abs_diff(q[j]) > 40) {
            continue;
        }
        let (x, y) = (i % 960, i / 960);
        if mask && chat_x.contains(&x) && chat_y.contains(&y) {
            continue;
        }
        changed += 1;
        let tile = (y * 34 / 540) * 60 + x / 16;
        let portion = (540 - y * 34 % 540).min(34);
        tiles[tile] += portion;
        if portion < 34 {
            tiles[tile + 60] += 34 - portion;
        }
    }
    changed * 100 < 960 * 540 * 8
        && !components(
            tiles.into_iter().map(|v| 4 * v > 16 * 540).collect(),
            60,
            |_, _, w, h, area| {
                area > 16 && !(area <= 64 && w <= 10 && h <= 10 && area * 10 < w * h * 7)
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_two_clear_field_frames_can_resolve_the_fallback() -> Result<()> {
        let (w, h) = (1366, 768);
        let mut data = vec![0; w * h * 4];
        for (i, p) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            p.fill(if i % w < 600 { 40 } else { 200 });
        }
        let mut proof = Field::default();
        proof.arm(data.clone());
        let f = Rgba::new(&data, w, h)?;
        assert!(!proof.observe(&f, false)?);
        assert!(!proof.observe(&f, true)?);
        assert!(!proof.observe(&f, false)?);
        assert!(proof.observe(&f, false)?);
        // Opaque dialog under 8% of the screen still invalidates the field.
        for y in 200..360 {
            data[4 * (y * w + 730)..4 * (y * w + 920)].fill(0);
        }
        assert!(!proof.observe(&Rgba::new(&data, w, h)?, false)?);
        data.fill(0);
        proof.arm(data.clone());
        assert!(!proof.observe(&Rgba::new(&data, w, h)?, false)?);
        assert_eq!(proof.clear, 0);
        Ok(())
    }
}
