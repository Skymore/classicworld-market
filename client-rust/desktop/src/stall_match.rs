//! RGB template matching for scanner/shop visual controls. Pixel coordinates
//! refer to the reference client area, never the desktop origin.
use super::{Patch, Rgba};

impl Patch {
    pub(super) fn crop(&self, x: usize, y: usize, width: usize, height: usize) -> Patch {
        assert!(x + width <= self.w && y + height <= self.h);
        let mut rgb = Vec::with_capacity(width * height);
        for line in self.rgb.chunks_exact(self.w).skip(y).take(height) {
            rgb.extend_from_slice(&line[x..x + width]);
        }
        Self::from_pixels(width, height, rgb)
    }
    pub(super) fn from_frame(
        f: &Rgba,
        x: i32,
        y: i32,
        width: usize,
        height: usize,
    ) -> Option<Self> {
        if x < 0 || y < 0 || x as usize + width > f.width || y as usize + height > f.height {
            return None;
        }
        let mut rgb = Vec::with_capacity(width * height);
        for j in y as usize..y as usize + height {
            let start = (j * f.width + x as usize) * 4;
            for c in f.data[start..start + 4 * width].as_chunks::<4>().0 {
                rgb.push([c[0], c[1], c[2]]);
            }
        }
        Some(Self::from_pixels(width, height, rgb))
    }
    pub(super) fn textured(&self) -> bool {
        let mut total = 0.;
        let mut sq = 0.;
        let mut dark = 0;
        for [r, g, b] in &self.rgb {
            let gray = (299. * *r as f64 + 587. * *g as f64 + 114. * *b as f64) / 1000.;
            dark += usize::from(gray < 75.);
            total += gray;
            sq += gray * gray;
        }
        let n = self.rgb.len() as f64;
        dark * 40 >= self.rgb.len() && sq / n - (total / n).powi(2) >= 24. * 24.
    }
}

pub(super) struct Energy {
    sum: [i64; 3],
    variance: i64,
}
impl Energy {
    pub(super) fn new(patch: &Patch) -> Self {
        let mut sum = [0i64; 3];
        let mut sq = 0;
        for pixel in &patch.rgb {
            for (s, c) in sum.iter_mut().zip(pixel) {
                let n = i64::from(*c);
                *s += n;
                sq += n * n;
            }
        }
        Self {
            sum,
            variance: patch.rgb.len() as i64 * sq - sum.iter().map(|a| a * a).sum::<i64>(),
        }
    }
    fn score(&self, patch: &Patch, f: &Rgba, x: usize, y: usize) -> f64 {
        self.correlation(patch, f, x, y)
            .map_or(-1., |(cross, norm)| cross / norm)
    }
    pub(super) fn correlation(
        &self,
        patch: &Patch,
        f: &Rgba,
        x: usize,
        y: usize,
    ) -> Option<(f64, f64)> {
        let mut sample = [0i64; 3];
        let (mut sq, mut dot) = (0i64, 0i64);
        for (j, line) in patch.rgb.chunks_exact(patch.w).enumerate() {
            let start = ((y + j) * f.width + x) * 4;
            for (q, p) in line
                .iter()
                .zip(f.data[start..start + 4 * patch.w].as_chunks::<4>().0)
            {
                for k in 0..3 {
                    let a = i64::from(p[k]);
                    sample[k] += a;
                    sq += a * a;
                    dot += a * i64::from(q[k]);
                }
            }
        }
        let n = patch.rgb.len() as i64;
        let variance = n * sq - sample.iter().map(|a| a * a).sum::<i64>();
        let cross = n * dot - (0..3).map(|k| sample[k] * self.sum[k]).sum::<i64>();
        if variance <= 0 || self.variance <= 0 {
            return None;
        }
        Some((
            cross as f64,
            (variance as f64 * self.variance as f64).sqrt(),
        ))
    }
}

pub(super) struct Pattern {
    pub patch: Patch,
    energy: Energy,
}
impl Pattern {
    pub fn new(patch: Patch) -> Self {
        let energy = Energy::new(&patch);
        Self { patch, energy }
    }
    pub fn score(&self, f: &Rgba, x: i32, y: i32) -> f64 {
        if x < 0
            || y < 0
            || x as usize + self.patch.w > f.width
            || y as usize + self.patch.h > f.height
        {
            return -1.;
        }
        self.energy.score(&self.patch, f, x as usize, y as usize)
    }

    /// Contrast and RGB probes only discard candidates. Acceptance always
    /// requires full, mean-subtracted RGB correlation over the entire patch.
    pub fn hits(
        &self,
        f: &Rgba,
        [left, top, right, bottom]: [usize; 4],
        threshold: f64,
    ) -> Vec<(i32, i32)> {
        let p = &self.patch;
        let (right, bottom) = (right.min(f.width), bottom.min(f.height));
        if left + p.w > right || top + p.h > bottom || self.energy.variance == 0 {
            return vec![];
        }
        let shift = |i: usize| 4 * (i / p.w * f.width + i % p.w);
        let samples: [(usize, [u8; 3]); 12] = std::array::from_fn(|k| {
            let i = if k < 2 {
                p.anchors[k]
            } else {
                (2 * k - 3) * p.rgb.len() / 20
            };
            (shift(i), p.rgb[i])
        });
        let (lo, hi) = (samples[0], samples[1]);
        let channel = (0..3)
            .max_by_key(|&k| hi.1[k].saturating_sub(lo.1[k]))
            .unwrap();
        let (dark, light) = (lo.0 + channel, hi.0 + channel);
        let diff = (hi.1[channel].saturating_sub(lo.1[channel]) / 2).max(12);
        let mut found: Vec<(f64, usize, usize)> = Vec::new();
        for y in top..=bottom - p.h {
            'pixel: for x in left..=right - p.w {
                let start = (y * f.width + x) * 4;
                if f.data[start + light].saturating_sub(f.data[start + dark]) < diff {
                    continue;
                }
                let mut error = 0;
                for &(offset, color) in &samples {
                    let i = start + offset;
                    error += u32::from(f.data[i].abs_diff(color[0]))
                        + u32::from(f.data[i + 1].abs_diff(color[1]))
                        + u32::from(f.data[i + 2].abs_diff(color[2]));
                    if error > 12 * 3 * 42 {
                        continue 'pixel;
                    }
                }
                let score = self.energy.score(p, f, x, y);
                if score < threshold {
                    continue;
                }
                let overlap = found
                    .iter_mut()
                    .find(|(_, xx, yy)| x.abs_diff(*xx) <= p.w && y.abs_diff(*yy) <= p.h);
                if let Some(near) = overlap {
                    if near.0 < score {
                        *near = (score, x, y);
                    }
                } else if found.len() < 80 {
                    found.push((score, x, y));
                }
            }
        }
        found.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
        found
            .into_iter()
            .map(|(_, x, y)| (x as i32, y as i32))
            .collect()
    }
}

// Two-pass cubic interpolation, using pixel-centre coordinates like the
// original scanner's Image.Resampling.BICUBIC. When reducing an image,
// widen the interpolation support proportionally for anti-aliasing.
fn axis<const N: usize>(from: usize, to: usize, offset: f64) -> Vec<[(usize, i32); N]> {
    let scale = (from as f64 / to as f64).max(1.);
    debug_assert!(N as f64 >= 4. * scale);
    (0..to)
        .map(|i| {
            let x = (i as f64 + 0.5) * from as f64 / to as f64 - 0.5 + offset;
            let mut weights = [(0usize, 0.); N];
            for (j, slot) in weights.iter_mut().enumerate() {
                let p = x.floor() as i32 - (N as i32 / 2 - 1) + j as i32;
                if p < 0 || p >= from as i32 {
                    continue;
                }
                let d = (x - p as f64).abs() / scale;
                if d >= 2. {
                    continue;
                }
                let w = if d <= 1. {
                    ((1.5 * d - 2.5) * d) * d + 1.
                } else {
                    ((-0.5 * d + 2.5) * d - 4.) * d + 2.
                };
                *slot = (p as usize, w);
            }
            let sum = weights.iter().map(|v| v.1).sum::<f64>();
            weights.map(|(i, v)| (i, (v * 65536. / sum).round() as i32))
        })
        .collect()
}
pub(super) fn reference(f: &Rgba, dy: f64) -> Vec<u8> {
    if f.width <= 1920 && f.height <= 1080 {
        resize::<4, 1920>(f, 1080, dy)
    } else if f.width <= 3840 && f.height <= 2160 {
        resize::<8, 1920>(f, 1080, dy)
    } else {
        resize::<18, 1920>(f, 1080, dy)
    }
}
pub(super) fn field(f: &Rgba) -> Vec<u8> {
    resize::<8, 960>(f, 540, 0.)
}
fn resize<const N: usize, const W: usize>(f: &Rgba, height: usize, dy: f64) -> Vec<u8> {
    let x = axis::<N>(f.width, W, 0.);
    let y = axis::<N>(f.height, height, dy);
    let clamp = |v: i32| ((v + 32768) >> 16).clamp(0, 255) as u8;
    let mut rows = vec![[0u8; 3]; W * f.height];
    for (j, line) in rows.as_chunks_mut::<W>().0.iter_mut().enumerate() {
        let pixels = &f.data[j * f.width * 4..(j + 1) * f.width * 4];
        for (out, weights) in line.iter_mut().zip(&x) {
            for (k, channel) in out.iter_mut().enumerate() {
                *channel = clamp(
                    weights
                        .iter()
                        .map(|&(i, w)| i32::from(pixels[4 * i + k]) * w)
                        .sum(),
                );
            }
        }
    }
    let mut data = vec![255; W * height * 4];
    for (line, weights) in data
        .as_chunks_mut::<4>()
        .0
        .as_chunks_mut::<W>()
        .0
        .iter_mut()
        .zip(&y)
    {
        for (i, out) in line.iter_mut().enumerate() {
            for (k, channel) in out[..3].iter_mut().enumerate() {
                *channel = clamp(
                    weights
                        .iter()
                        .map(|&(j, w)| i32::from(rows[W * j + i][k]) * w)
                        .sum(),
                );
            }
        }
    }
    data
}
