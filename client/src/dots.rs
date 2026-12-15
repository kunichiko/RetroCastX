//! Horizontal RGB sampling. All positions refer to the original line, not packet offsets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Mode {
    Off = 0,
    Four = 1,
    Two = 2,
    Auto = 3,
}

pub const AUTO_CODE: u32 = 7;

impl Mode {
    pub fn stride(self) -> usize {
        match self {
            Self::Four => 4,
            Self::Two => 2,
            _ => 1,
        }
    }
    pub fn code(self, position: u32) -> u32 {
        match self {
            Self::Off => 0,
            Self::Auto => AUTO_CODE,
            Self::Four => position,
            Self::Two => 4 + position,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grid {
    pub step: usize,
    pub pos: usize, // one based
}

impl Grid {
    pub fn manual(code: u32) -> Option<Self> {
        match code {
            1..=4 => Some(Self {
                step: 4,
                pos: code as usize,
            }),
            5..=6 => Some(Self {
                step: 2,
                pos: code as usize - 4,
            }),
            _ => None,
        }
    }
    pub fn start(self) -> usize {
        (self.pos + self.step - self.step / 2) % self.step
    }
    pub fn offset(self) -> usize {
        self.step / 2 - 1
    }
    pub fn restore(self, out: &mut [u8], width: usize, tail: Option<crate::tail::Controls>) {
        let rgb = tail.map(|t| t.rgb(self));
        if width < self.step || width % self.step != 0 {
            return;
        }
        let start = self.start() * 4;
        let offset = self.offset() * 4;
        for row in out.chunks_exact_mut(width * 4) {
            // At ×2, the previous group's last sample is about to be overwritten.
            // Carry the original value, never the corrected output, across dots.
            let mut last = [0; 4];
            if start > 0 {
                last.copy_from_slice(&row[start - 4..start]);
            }
            for (index, group) in row[start..].chunks_exact_mut(self.step * 4).enumerate() {
                let mut px: [u8; 4] = group[offset..offset + 4].try_into().unwrap();
                if let Some(rgb) = rgb && (offset + start > 0 || index > 0) {
                    for c in 0..3 {
                        let left = if offset == 0 {
                            last[c]
                        } else {
                            group[offset - 4 + c]
                        };
                        px[c] = rgb[c].corrected(left, px[c], group[offset + 4 + c]);
                    }
                }
                last.copy_from_slice(&group[group.len() - 4..]);
                for dst in group.chunks_exact_mut(4) {
                    dst.copy_from_slice(&px);
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Scores {
    two: [u64; 2],
    four: [u64; 4],
    edges: [u64; 4],
    count: usize,
}

impl Scores {
    pub fn measure(rgba: &[u8], width: usize) -> Self {
        let mut s = Self::default();
        if width < 16 {
            return s;
        }
        // Sample rows, never columns: skipping columns would bias the phase.
        for row in rgba.chunks_exact(width * 4).step_by(2) {
            let mut prev = [0i32; 4];
            for (x, p) in row.chunks_exact(4).enumerate() {
                let y = (77 * p[0] as i32 + 150 * p[1] as i32 + 29 * p[2] as i32) >> 8;
                let i = x % 4;
                if x >= 4 && x + 4 < width {
                    let diff = y - prev[(x - 1) % 4];
                    if diff.abs() >= 16 {
                        s.edges[i] += diff.pow(2) as u64;
                        s.count += 1;
                    }
                    s.two[x % 2] += (y - prev[(x - 2) % 4]).pow(2) as u64;
                    s.four[i] += (y - prev[i]).pow(2) as u64;
                }
                prev[i] = y;
            }
        }
        s
    }

    pub fn detect(&self, width: usize) -> Option<usize> {
        if width % 2 != 0 || self.count < 128 {
            return None;
        }
        // A single cluster per four samples supports ×4. Two opposite
        // clusters cancel in this harmonic even if both edges are sharp.
        let [a, b, c, d] = self.edges.map(|v| v as f64);
        let total = a + b + c + d;
        let fundamental = (a - c).hypot(b - d) / total;
        let second = (a + c - b - d).abs() / total;
        // MSX captures (32 phases): ×4 around 0.60–0.70, ×2 around
        // 0.22–0.25. Err towards retaining finer horizontal detail.
        if width % 4 == 0 && fundamental > 0.52 {
            Some(4)
        } else if second > 0.10 || fundamental > 0.15 {
            Some(2)
        } else {
            None
        }
    }
    pub fn values(&self, step: usize) -> &[u64] {
        if step == 4 { &self.four } else { &self.two }
    }
    pub fn best(&self, step: usize) -> Grid {
        let pos = self
            .values(step)
            .iter()
            .enumerate()
            .max_by_key(|(_, v)| **v)
            .unwrap()
            .0
            + 1;
        Grid { step, pos }
    }
}

#[derive(Default)]
pub struct Tracker {
    current: Option<Grid>,
    pending: Option<Grid>,
    repeats: u8,
}
impl Tracker {
    pub fn current(&self) -> Option<Grid> {
        self.current
    }

    pub fn update(&mut self, s: Scores, width: usize) -> Option<Grid> {
        let next = s.detect(width).map(|step| s.best(step));
        if let (Some(old), Some(new)) = (self.current, next) {
            let v = s.values(new.step);
            if old.step == new.step && v[old.pos - 1] as f64 >= v[new.pos - 1] as f64 * 0.98 {
                self.repeats = 0;
                return Some(old);
            }
        }
        if next != self.pending {
            self.pending = next;
            self.repeats = 0;
        }
        self.repeats = self.repeats.saturating_add(1);
        // Release ×4 immediately when finer detail appears.
        if self.current.is_some_and(|g| g.step == 4) && next.is_none_or(|g| g.step != 4) {
            self.current = None;
        }
        if self.repeats >= 3 {
            self.current = next
        }
        self.current
    }
}

pub struct Scan {
    pub original: u8,
    pub board: [u8; 6],
    pub pll: u32,
    pub phase: u8,
    pub last: Option<u16>,
    pub step: usize,
    samples: Vec<Scores>,
    best: (u64, u8, usize),
}
impl Scan {
    pub fn new(original: u8, board: [u8; 6], pll: u32, step: usize) -> Self {
        Self {
            original,
            board,
            pll,
            phase: 0,
            last: None,
            step,
            samples: Vec::new(),
            best: (0, 0, 0),
        }
    }
    pub fn push(&mut self, s: Scores) -> Option<(u8, usize)> {
        self.samples.push(s);
        if self.samples.len() < 5 {
            return None;
        }
        for i in 0..self.step {
            let mut v = self
                .samples
                .iter()
                .map(|s| s.values(self.step)[i])
                .collect::<Vec<_>>();
            v.sort_unstable();
            if v[2] > self.best.0 {
                self.best = (v[2], self.phase, i + 1)
            }
        }
        self.samples.clear();
        self.phase += 1;
        (self.phase == 32).then_some((self.best.1, self.best.2))
    }
    pub fn waiting(&self) -> bool {
        self.samples.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn bars(step: usize) -> Scores {
        let img: Vec<u8> = (0..128 * 32)
            .flat_map(|x| {
                let v = if (x / step) % 2 == 0 { 0 } else { 240 };
                [v, v, v, 255]
            })
            .collect();
        Scores::measure(&img, 128)
    }
    #[test]
    fn fine_detail_releases_coarse_lock() {
        let mut t = Tracker::default();
        let a = bars(4);
        let b = bars(2);
        assert_eq!(a.detect(128), Some(4));
        assert_eq!(b.detect(128), Some(2));
        assert_eq!(bars(1).detect(128), None);
        assert_eq!(Scores::default().detect(128), None);
        assert_eq!(t.update(a, 128), None);
        t.update(a, 128);
        assert_eq!(t.update(a, 128).unwrap().step, 4);
        assert_eq!(t.update(b, 128), None);
        t.update(b, 128);
        assert_eq!(t.update(b, 128).unwrap().step, 2);
    }

    #[test]
    fn two_sample_positions_stay_in_row() {
        for (code, expected) in [(5, [0, 0, 2, 2, 4, 4]), (6, [0, 1, 1, 3, 3, 5])] {
            let mut image: Vec<u8> = (0..12).flat_map(|x| [x, x, x, 255]).collect();
            Grid::manual(code).unwrap().restore(&mut image, 6, None);
            for i in 0..12 {
                assert_eq!(image[4 * i], expected[i % 6] + (i / 6 * 6) as u8);
            }
        }
    }

    #[test]
    fn inverse_uses_original_neighbors_per_row_and_preserves_highlights() {
        let grid = Grid::manual(5).unwrap();
        let mut img: Vec<u8> = [
            249, 249, 233, 119, 38, 8, 2, 0, 42, 120, 120, 120, 120, 120, 120, 120,
        ]
        .into_iter()
        .flat_map(|v| [v, v, 255, 255])
        .collect();
        grid.restore(&mut img, 8, Some(Default::default()));
        let values: Vec<_> = img.chunks_exact(4).map(|p| p[0]).collect();
        assert_eq!(
            values,
            [
                249, 249, 244, 244, 8, 8, 1, 1, 42, 42, 120, 120, 120, 120, 120, 120
            ]
        );
        assert!(img.chunks_exact(4).all(|p| p[2..] == [255, 255]));
        assert_eq!(crate::tail::Coeff::standard(grid).corrected(0, 240, 240), 251);
        assert_eq!(crate::tail::Coeff::standard(grid).corrected(99, 101, 105), 101);
        assert_eq!(crate::tail::Coeff(0,0).corrected(200, 30, 10), 30);
        assert_eq!(crate::tail::Coeff::standard(Grid::manual(3).unwrap()).corrected(16, 3, 1), 1);
    }

    #[test]
    fn scan_compares_positions_and_ignores_one_frame_spikes() {
        for step in [2, 4] {
            let mut scan = Scan::new(28, [0; 6], 1368, step);
            for phase in 0..32 {
                for i in 0..5 {
                    let v = if phase == 10 {
                        100
                    } else if i == 1 {
                        200
                    } else {
                        80
                    };
                    let s = Scores {
                        two: [v, 2],
                        four: [5, 6, v, 1],
                        ..Default::default()
                    };
                    let result = scan.push(s);
                    assert_eq!(
                        result,
                        if phase == 31 && i == 4 {
                            Some((10, step - 1))
                        } else {
                            None
                        }
                    );
                }
            }
        }
    }
}
