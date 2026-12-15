//! Fit a black-referenced source grid without assuming the last peak is white.
use super::Measurement;

pub const WHITE: u8 = 251;

/// Linear signal levels. End bins include all samples up to the ADC limits.
/// A sample exactly on a midpoint belongs to the higher code.
pub struct SignalScale {
    pub count: usize,
    pub levels: usize,
}

impl SignalScale {
    pub fn rgb888(last: usize) -> Self {
        Self { count: last + 1, levels: 256 }
    }

    pub fn target(&self, k: usize) -> f64 {
        let white = if self.levels == 256 { WHITE } else { 31 };
        f64::from(white) * k as f64 / (self.count - 1) as f64
    }

    pub fn boundary(&self, k: usize) -> f64 {
        (self.target(k - 1) + self.target(k)) * 0.5
    }

    pub fn range(&self, k: usize) -> (usize, usize) {
        let lo = if k == 0 { 0 } else { self.boundary(k).ceil() as usize };
        let end = if k + 1 == self.count { self.levels } else { self.boundary(k + 1).ceil() as usize };
        (lo, end - 1)
    }

    pub fn interval(&self, v: usize) -> (usize, usize, usize) {
        let k = ((v as f64 / self.target(1)).round() as usize).min(self.count - 1);
        let (lo, hi) = self.range(k);
        (k, lo, hi)
    }
}

#[derive(Default, Clone, Copy, PartialEq, Debug)]
pub enum Depth {
    Three,
    Four,
    #[default]
    Five,
    Six,
}
impl Depth {
    pub fn bits(self) -> usize {
        match self {
            Self::Three => 3,
            Self::Four => 4,
            Self::Five => 5,
            Self::Six => 6,
        }
    }
    pub fn max_code(self) -> usize {
        (1 << self.bits()) - 1
    }
    pub fn minimum(self) -> usize {
        match self {
            Self::Three => 4,
            Self::Four => 6,
            Self::Five => 7,
            Self::Six => 14,
        }
    }
    pub fn bright(self) -> usize {
        self.max_code() * 5 / 6 + usize::from(self == Self::Five)
    }
    pub fn white_floor(self) -> u8 {
        SignalScale::rgb888(self.max_code()).range(self.max_code()).0.max(248) as u8
    }
}

#[derive(Debug)]
struct Fit {
    step: f64,
    highest: usize,
    peaks: usize,
    matched: usize,
    ambiguous: bool,
    sparse: bool,
}

fn fit(h: &[usize; 256], depth: Depth, blue: bool) -> Option<Fit> {
    // Give each resolved peak one vote, even when most of the picture is one color.
    let radius = if depth == Depth::Six { 1 } else { 3 };
    let peaks: Vec<_> = (radius + 1..256usize)
        .filter(|&i| {
            h[i] >= 6
                && (i - radius..=(i + radius).min(255))
                    .all(|j| h[i] > h[j] || (h[i] == h[j] && i <= j))
        })
        .map(|i| i as f64)
        .collect();
    // SCREEN 8 may expose only four blue levels. Accept only a complete
    // set including black and a distinctive spacing, never arbitrary gaps.
    if blue && depth == Depth::Three && peaks.len() == 3 && h[..=3].iter().sum::<usize>() >= 6 {
        for last in [7, 3] {
            let step = peaks[2] / last as f64;
            let keys = peaks
                .iter()
                .map(|v| (v / step).round() as usize)
                .collect::<Vec<_>>();
            if step >= 8.
                && matches!(
                    keys.as_slice(),
                    [2, 4, 7] | [2, 5, 7] | [3, 5, 7] | [1, 2, 3]
                )
                && peaks
                    .iter()
                    .zip(&keys)
                    .all(|(v, k)| (v - step * *k as f64).abs() <= 3.)
            {
                return Some(Fit {
                    step,
                    highest: last,
                    peaks: 3,
                    matched: 3,
                    ambiguous: false,
                    sparse: false,
                });
            }
        }
    }
    if peaks.len() < depth.minimum() {
        return None;
    }
    let top = *peaks.last()?;
    // Try each possible label for the highest peak. Allow quantization error
    // at the endpoint. A missing bin does not shift subsequent labels.
    let mut candidates = Vec::new();
    for n in depth.minimum().saturating_sub(1)..=depth.max_code() {
        let mut best = (f64::INFINITY, 0.);
        for delta in -20..=20 {
            let step = (top + f64::from(delta) / 10.) / n as f64;
            if step < (if depth == Depth::Six { 2.5 } else { 4. })
                || (top / step).round() != n as f64
            {
                continue;
            }
            let mut prev = 0.;
            let mut loss = 0.;
            for &v in &peaks {
                let k = (v / step).round();
                loss += if k <= prev { 0.5 } else { (v / step - k).abs() };
                prev = k;
            }
            let cost = loss / peaks.len() as f64;
            if cost < best.0 {
                best = (cost, step);
            }
        }
        if best.0.is_finite() {
            candidates.push((best.0, best.1, n));
        }
    }
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
    let &(loss, step, highest) = candidates.first()?;
    let labels: Vec<_> = peaks
        .iter()
        .filter_map(|v| {
            let k = (v / step).round();
            ((v / step - k).abs() <= 0.28 && k >= 1.).then_some(k as usize)
        })
        .collect();
    let sparse = labels.windows(2).filter(|w| w[1] == w[0] + 2).count() * 4 >= peaks.len() * 3;
    Some(Fit {
        step,
        highest,
        peaks: peaks.len(),
        matched: labels.len(),
        sparse,
        ambiguous: labels.last() != Some(&highest)
            || loss > 0.16
            || labels.len() * 4 < peaks.len() * 3
            || candidates.get(1).is_some_and(|b| b.0 - loss < 0.025),
    })
}

pub(super) struct Quality {
    pub codes: [usize; 3],
    pub highest: [usize; 3],
    pub steps: [f64; 3],
    pub summary: String,
    pub issue: Option<String>,
}

impl Measurement {
    pub(super) fn quality(&self, initial: bool, depth: Depth) -> Quality {
        let mut bins = [[0; 256]; 3];
        let mut count = 0;
        for pos in self.flat() {
            count += 1;
            for (c, h) in bins.iter_mut().enumerate() {
                h[self.sample(pos, c).unwrap() as usize] += 1;
            }
        }
        let mut summary = format!("平坦部 {count}点 / 測定 {}点", self.pixels.len());
        let mut issues = vec![];
        let mut codes = [depth.max_code(); 3];
        let mut highest = codes;
        let mut steps = [0.; 3];
        if count < 128 {
            issues.push("安定した平坦部が不足".to_owned());
        }
        for (c, h) in bins.iter().enumerate() {
            let name = ["R", "G", "B"][c];
            let Some(f) = fit(h, depth, c == 2) else {
                summary += &format!("\n{name}　山の数または間隔が不足");
                issues.push(format!("{name}の階調不足"));
                continue;
            };
            let last = if c == 2 && depth == Depth::Three && f.peaks == 3 {
                f.highest
            } else {
                depth.max_code()
            };
            if last == 3 {
                summary += "\nBは4階調として評価";
            }
            codes[c] = last;
            highest[c] = last;
            steps[c] = f.step;
            let clipped = initial && h[255] >= 6;
            let status = if clipped {
                "白は再測定"
            } else if f.ambiguous {
                "推定困難"
            } else if f.highest != last || f.sparse {
                "最上位未確認"
            } else {
                "最上位候補あり"
            };
            summary += &format!(
                "\n{name}　山 {}/{}　間隔 {:.2}　{}{}",
                f.matched,
                f.peaks,
                f.step,
                status,
                if f.sparse {
                    "（一段おきの可能性）"
                } else {
                    ""
                }
            );
            if !clipped && !f.ambiguous && f.highest != last {
                summary += &format!(" 推定上限 {}/{last}", f.highest);
            }
            if !clipped
                && !f.ambiguous
                && depth == Depth::Five
                && (26..31).contains(&f.highest)
                && f.matched >= 10
            {
                highest[c] = f.highest;
            } else if !clipped && (f.ambiguous || f.highest != last || f.sparse) {
                issues.push(format!("{name}の最大階調を特定できません"));
            }
        }
        if depth == Depth::Five && highest.iter().filter(|&&k| k < 31).count() > 1 {
            issues.push("最大階調を確認できる色が2色必要です".into());
        }
        let issue = (!issues.is_empty()).then(|| {
            format!(
                "{}。白と多くの色を含む静止画で再測定してください",
                issues.join("、")
            )
        });
        Quality {
            codes,
            highest,
            steps,
            summary,
            issue,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_bins_keep_numbering() {
        let mut h = [0; 256];
        for k in [2, 3, 4, 9, 11, 13, 14, 15, 19, 24, 26, 28, 30, 31] {
            h[k * 7] = 10
        }
        h[21] = 20000;
        let f = fit(&h, Depth::Five, false).unwrap();
        assert_eq!(f.highest, 31);
        assert_eq!(f.step, 7.);
        assert!(!f.ambiguous);
    }
    #[test]
    fn indistinguishable_grids_are_ambiguous() {
        let mut h = [0; 256];
        for k in 1..=15 {
            h[k * 16] = 10
        }
        assert!(fit(&h, Depth::Five, false).unwrap().ambiguous);
    }
}
