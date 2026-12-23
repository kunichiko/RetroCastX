//! Estimate the inverse from a single unfiltered RGB888 frame.
use crate::dots::Grid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Coeff(pub u8, pub u8); // hundredths, left and right

impl Coeff {
    pub fn standard(grid: Grid) -> Self {
        if grid.step == 2 {
            Self(44, 15)
        } else {
            Self(20, 0)
        }
    }

    fn delta(c: i32, v: u8) -> i32 {
        let d = c - i32::from(v);
        d.signum() * (d.abs() - 4).max(0)
    }

    fn output(self, left: u8, center: u8, right: u8) -> i32 {
        let c = i32::from(center);
        let correction =
            i32::from(self.0) * Self::delta(c, left) + i32::from(self.1) * Self::delta(c, right);
        c + (correction + 50 * correction.signum()) / 100
    }

    pub fn corrected(self, left: u8, center: u8, right: u8) -> u8 {
        self.output(left, center, right)
            .clamp(0, center.max(251) as i32) as u8
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Controls {
    pub two: [Coeff; 3],
    pub four: [Coeff; 3],
    // Independent banks for ×2 and ×4. Switching modes preserves both.
    pub common: [Coeff; 2],
    pub individual: [bool; 2],
}
impl Controls {
    pub fn legacy(percent: u32) -> Self {
        let scale = |k| ((percent * k + 50u32) / 100) as u8;
        Self {
            two: [Coeff(scale(55), scale(19)); 3],
            four: [Coeff(scale(25), 0); 3],
            common: [Coeff(scale(55), scale(19)), Coeff(scale(25), 0)],
            individual: [false; 2],
        }
    }
    pub fn rgb(&self, grid: Grid) -> [Coeff; 3] {
        let i = usize::from(grid.step == 4);
        if !self.individual[i] {
            [self.common[i]; 3]
        } else if i == 0 {
            self.two
        } else {
            self.four
        }
    }
    pub fn set_rgb(&mut self, grid: Grid, rgb: [Coeff; 3]) {
        let i = usize::from(grid.step == 4);
        if !self.individual[i] {
            self.common[i] = rgb[0];
        } else if i == 0 {
            self.two = rgb;
        } else {
            self.four = rgb;
        }
    }
    pub fn migrate_rgb(&mut self) {
        for (i, rgb) in [self.two, self.four].into_iter().enumerate() {
            let avg =
                |values: [u8; 3]| ((values.into_iter().map(u16::from).sum::<u16>() + 1) / 3) as u8;
            self.common[i] = Coeff(avg(rgb.map(|k| k.0)), avg(rgb.map(|k| k.1)));
        }
    }
}
impl Default for Controls {
    fn default() -> Self {
        Self::legacy(80)
    }
}

#[derive(Clone, Default)]
struct Channel {
    train: Vec<Edge>,
    test: Vec<Edge>,
}
#[derive(Clone)]
pub struct Samples {
    pub grid: Grid,
    channels: [Channel; 3],
}
// Analysis only. The display keeps grid=None for native input.
pub const NATIVE: Grid = Grid { step: 1, pos: 1 };

pub trait Kernel: Copy {
    fn apply(self, left: u8, center: u8, right: u8) -> i32;
}
impl Kernel for Coeff {
    fn apply(self, l: u8, c: u8, r: u8) -> i32 {
        self.output(l, c, r)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Native(pub u32, pub u32);
impl Native {
    // Return the last two unfiltered pixels for the next packet of this row.
    pub fn restore_fragment(self, row: &mut [u8], mut left: [u8; 3]) -> ([u8; 3], [u8; 3]) {
        let mut prev = left;
        for x in (0..row.len()).step_by(4) {
            prev = left;
            for c in 0..3 {
                let center = row[x + c];
                let right = row.get(x + c + 4).copied().unwrap_or(center);
                row[x + c] = self.apply(left[c], center, right).clamp(0, 255) as u8;
                left[c] = center;
            }
        }
        (prev, left)
    }

    /// 組み立て終わった絵の全部の行に掛ける。1行ぶんの `restore_fragment(row, [0; 3])` と
    /// 同じ結果になる。
    ///
    /// ★**受信の組み立てスレッドで毎フレーム走るので、速さが要る。** プログレッシブは
    ///   同じ行が2つ並ぶので、2つ目は写すだけにする。整数の割り算も1画素ごとに
    ///   すると Windows の実機で組み立てが追いつかず、取りこぼしになった
    pub fn restore_rows(self, img: &mut [u8], width: usize) {
        let w4 = width * 4;
        if w4 == 0 {
            return;
        }
        let (mut src, mut done) = (vec![0u8; w4], vec![0u8; w4]);
        for (i, row) in img.chunks_exact_mut(w4).enumerate() {
            if i == 0 || *row != src[..] {
                src.copy_from_slice(row);
                self.restore_row(&src, &mut done);
            }
            row.copy_from_slice(&done);
        }
    }

    fn restore_row(self, src: &[u8], out: &mut [u8]) {
        let n = src.len();
        let edge = |i: usize, l: u8, r: u8| self.apply(l, src[i], r).clamp(0, 255) as u8;
        if n < 8 {
            for i in 0..n {
                out[i] = edge(i, 0, src[i]);
            }
        } else {
            for i in 0..4 {
                out[i] = edge(i, 0, src[i + 4]);
                out[n - 4 + i] = edge(n - 4 + i, src[n - 8 + i], src[n - 4 + i]);
            }
            let (a, b) = (self.0.min(900) as f32, self.1.min(450) as f32);
            let mid = out[4..n - 4].iter_mut().zip(&src[..n - 8]).zip(&src[4..n - 4]).zip(&src[8..]);
            for (((o, &l), &c), &r) in mid {
                let (l, c, r) = (l as f32, c as f32, r as f32);
                let d = (c - r) * b;
                *o = (div(c * 1000.0 - a * l, 1000.0 - a) + div(d + 500f32.copysign(d), 1000.0))
                    .clamp(0, 255) as u8;
            }
        }
        // アルファはそのまま
        for (o, s) in out.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
            o[3] = s[3];
        }
    }
}

/// 整数どうしの割り算(0 の方へ切り捨て)を f32 でする。まとめて計算できて速い。
///
/// 分子は 2^24 未満で f32 に正確に入り、分母は 1000 以下。割り切れないときの商は次の
/// 整数から 1/1000 以上離れていて、f32 の丸め(商が 4096 未満なら 0.00025 以下)では
/// 届かないので、整数の割り算と同じ値になる
fn div(n: f32, d: f32) -> i32 {
    (n / d) as i32
}

/// 1行に `inverse` を掛ける(左端の画素は写すだけ)。アルファもそのまま
pub fn inverse_row(src: &[u8], out: &mut [u8], a: i32) {
    out.copy_from_slice(src);
    let a = a as f32;
    let left = src.iter();
    for ((o, &l), &c) in out.iter_mut().skip(4).zip(left).zip(src.iter().skip(4)) {
        *o = div(c as f32 * 1000.0 - a * l as f32, 1000.0 - a).clamp(0, 255) as u8;
    }
    for (o, s) in out.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
        o[3] = s[3];
    }
}
impl Kernel for Native {
    fn apply(self, l: u8, c: u8, r: u8) -> i32 {
        let delta = (i32::from(c) - i32::from(r)) * self.1.min(450) as i32;
        inverse(l.into(), c.into(), self.0.min(900) as i32) + (delta + 500 * delta.signum()) / 1000
    }
}

// Invert a first-order low-pass at one sample per dot. Leave unclipped for scoring.
pub fn inverse(left: i32, center: i32, a: i32) -> i32 {
    (center * 1000 - a * left) / (1000 - a)
}

pub struct Fit<K = Coeff> {
    pub rgb: [K; 3],
    pub counts: [usize; 3],
    pub before: f32,
    pub after: f32,
}
pub struct Wave {
    pub raw: [f32; 4],
    pub corrected: [f32; 4],
    pub count: usize,
    pub before: f32,
    pub after: f32,
}

#[derive(Clone)]
struct Edge {
    // Last dot before and first dot after a transition, with plateau targets.
    dots: [[u8; 4]; 4],
}

impl Edge {
    fn error(&self, k: impl Kernel) -> i32 {
        // Score before clamping so saturation cannot hide overshoot.
        self.dots[1..3]
            .iter()
            .map(|&[l, c, r, t]| (k.apply(l, c, r) - i32::from(t)).abs())
            .sum()
    }
}

impl Samples {
    pub fn read(grid: Grid, width: usize, bytes: &[u8], valid: &[bool]) -> Self {
        let s = grid.step;
        let mut channels: [Channel; 3] = Default::default();
        for (channel, data) in channels.iter_mut().enumerate() {
            let mut train = Vec::new();
            let mut test = Vec::new();
            let mut lines = 0;
            // Prefer long plateaus. Dense 80-column text often only has three
            // consecutive dots per level. At ×2 check the middle dot and its two
            // adjacent ADC samples, leaving both transition dots out of the target.
            let enough =
                |rows, training, validation| rows >= 9 && training >= 16 && validation >= 6;
            for short in [false, true] {
                if short && (s != 2 || enough(lines, train.len(), test.len())) {
                    break;
                }
                train.clear();
                test.clear();
                lines = 0;
                let radius = if short { 1 } else { s };
                let left = if short { 2 * s } else { 3 * s };
                // At 1x let the low-pass tail settle before measuring the new level.
                let right = if s == 1 {
                    4
                } else if short {
                    s
                } else {
                    2 * s
                };
                let first = if s == 1 {
                    0
                } else {
                    grid.start() + grid.offset()
                };
                for (y, row) in valid.chunks_exact(width).enumerate() {
                    let at = |x: usize| bytes[(y * width + x) * 3 + channel];
                    let flat = |x: usize| {
                        let (mut lo, mut hi, mut sum) = (255, 0, 0u32);
                        for j in x - radius..=x + radius {
                            let a = at(j);
                            lo = lo.min(a);
                            hi = hi.max(a);
                            sum += u32::from(a);
                        }
                        if short {
                            (hi - lo <= 16).then_some((sum - u32::from(lo) - u32::from(hi)) as u8)
                        } else {
                            (hi - lo <= 12).then_some((sum / (2 * radius + 1) as u32) as u8)
                        }
                    };
                    let mut seen = false;
                    for x in (first + left + s..width.saturating_sub(right + radius)).step_by(s) {
                        if at(x).abs_diff(at(x - s)) < 70
                            || !row[x - left - radius..=x + right + radius]
                                .iter()
                                .all(|&v| v)
                        {
                            continue;
                        }
                        let (Some(a), Some(b)) = (flat(x - left), flat(x + right)) else {
                            continue;
                        };
                        if a.abs_diff(b) < 110
                            || at(x - s).abs_diff(a) > if s == 1 { 42 } else { 65 }
                            || at(x).abs_diff(b) > if s == 1 { 110 } else { 65 }
                        {
                            continue;
                        }
                        // Reject transitions that cannot settle with the native auto range.
                        if s == 1 {
                            // Reject separate intermediate colors, reversals and thin strokes.
                            let range = i32::from(a) - i32::from(b);
                            let residual = |i| (i32::from(at(i)) - i32::from(b)) * range.signum();
                            let tail = residual(x);
                            if tail * 2 > range.abs()
                                || tail < -12
                                || residual(x - 1) > range.abs() + 12
                                || residual(x + 1).abs() > tail.max(0) / 2 + 12
                                || residual(x + 2).abs() > 18
                            {
                                continue;
                            }
                        }
                        if !seen {
                            lines += 1;
                            seen = true;
                        }
                        let dot = |i: usize, t| [at(i - 1), at(i), at(i + 1), t];
                        let edge = Edge {
                            dots: [dot(x - 2 * s, a), dot(x - s, a), dot(x, b), dot(x + s, b)],
                        };
                        if lines % 3 == 0 {
                            test.push(edge)
                        } else {
                            train.push(edge)
                        }
                    }
                }
            }
            if !enough(lines, train.len(), test.len()) {
                // Exclude constant channels from both fitting and validation.
                continue;
            }
            *data = Channel { train, test };
        }
        Self { grid, channels }
    }

    pub fn wave(&self, channel: usize, k: impl Kernel) -> Option<Wave> {
        let data = &self.channels[channel];
        let n = data.test.len();
        if n == 0 {
            return None;
        }
        let mut raw = [0.; 4];
        let mut corrected = [0.; 4];
        // Orient both polarities as a falling edge, normalized to each local step.
        for e in &data.test {
            let low = e.dots[2][3] as f32;
            let range = e.dots[1][3] as f32 - low;
            for (i, &[l, c, r, _]) in e.dots.iter().enumerate() {
                raw[i] += (c as f32 - low) / range;
                corrected[i] += (k.apply(l, c, r) as f32 - low) / range;
            }
        }
        let mean = |v: f32| v / n as f32;
        Some(Wave {
            raw: raw.map(mean),
            corrected: corrected.map(mean),
            count: n + data.train.len(),
            before: data.error(Coeff(0, 0)),
            after: data.error(k),
        })
    }

    pub fn common_wave(&self, k: impl Kernel) -> Option<Wave> {
        let mut waves = (0..3).filter_map(|i| self.wave(i, k));
        let mut mean = waves.next()?;
        let mut n = 1.;
        for w in waves {
            n += 1.;
            for j in 0..4 {
                mean.raw[j] += w.raw[j];
                mean.corrected[j] += w.corrected[j];
            }
            mean.count += w.count;
            mean.before += w.before;
            mean.after += w.after;
        }
        mean.raw = mean.raw.map(|v| v / n);
        mean.corrected = mean.corrected.map(|v| v / n);
        mean.before /= n;
        mean.after /= n;
        Some(mean)
    }

    fn search(&self, score: impl Fn(Coeff) -> f64) -> Coeff {
        let mut best = Coeff(0, 0);
        let mut loss = score(best);
        for step in [5, 1] {
            let radius = if step == 5 { 80 } else { 4 };
            let max_right = if self.grid.step == 2 { 45 } else { 0 };
            let Coeff(l, r) = best;
            for a in (l.saturating_sub(radius)..=(l + radius).min(80)).step_by(step) {
                for b in (r.saturating_sub(radius)..=(r + radius).min(max_right)).step_by(step) {
                    let k = Coeff(a, b);
                    let err = score(k);
                    if err < loss {
                        loss = err;
                        best = k;
                    }
                }
            }
        }
        best
    }

    pub fn estimate_common(&self, current: Coeff) -> Result<Fit, String> {
        self.fit_common(current, |score| self.search(score))
    }

    fn native_candidate(&self) -> Option<Native> {
        if self.channels.iter().all(|c| c.train.is_empty()) {
            return None;
        }
        // Equal color weight. Cap outliers and bound work for dense test charts.
        let score = |k| {
            self.channels
                .iter()
                .filter(|c| !c.train.is_empty())
                .map(|c| {
                    let stride = c.train.len().div_ceil(1024);
                    c.train
                        .iter()
                        .step_by(stride)
                        .map(|e| e.error(k).min(80))
                        .sum::<i32>() as f64
                        / c.train.len().div_ceil(stride) as f64
                })
                .sum::<f64>()
        };
        let mut best = Native(0, 0);
        let mut loss = score(best);
        for step in [50, 10, 5] {
            for axis in 0..2 {
                let center = if axis == 0 { best.0 } else { best.1 };
                let max = if axis == 0 { 500 } else { 300 };
                let radius = if step == 50 { 500 } else { step * 5 };
                for v in (center.saturating_sub(radius)..=(center + radius).min(max))
                    .step_by(step as usize)
                {
                    let k = if axis == 0 {
                        Native(v, best.1)
                    } else {
                        Native(best.0, v)
                    };
                    let err = score(k);
                    if err < loss {
                        best = k;
                        loss = err;
                    }
                }
            }
        }
        Some(best)
    }

    pub fn estimate_native(frames: &[Self], current: Native) -> Result<Fit<Native>, String> {
        let mut candidates: Vec<_> = frames.iter().filter_map(Self::native_candidate).collect();
        let n = candidates.len();
        if n < 3 {
            return Err(
                "測定できる輪郭が不足しています。白黒の太い縦線や文字を表示してください。".into(),
            );
        }
        candidates.sort_by_key(|k| k.0);
        let left = candidates[n / 2].0;
        candidates.sort_by_key(|k| k.1);
        let best = Native(left, candidates[n / 2].1);
        if candidates
            .iter()
            .filter(|k| k.0.abs_diff(best.0) <= 40 && k.1.abs_diff(best.1) <= 40)
            .count()
            * 2
            <= n
        {
            return Err("フレーム間で推定値が安定しません。静止画で再試行してください。".into());
        }
        let mut counts = [0; 3];
        let (mut before, mut after, mut votes) = (0., 0., 0);
        for f in frames {
            let mut sum = [0.; 2];
            let mut colors = 0;
            for (i, c) in f.channels.iter().enumerate() {
                if c.test.is_empty() {
                    continue;
                }
                counts[i] += c.train.len() + c.test.len();
                colors += 1;
                sum[0] += c.error(current);
                sum[1] += c.error(best);
            }
            if colors > 0 {
                before += sum[0] / colors as f32;
                after += sum[1] / colors as f32;
                if sum[1] < sum[0] {
                    votes += 1;
                }
            }
        }
        before /= n as f32;
        after /= n as f32;
        // A small residual or substantial improvement over the raw image is
        // acceptable. Reject candidates that sacrifice an individual color.
        for i in 0..3 {
            let errors = |k| {
                frames
                    .iter()
                    .map(|f| &f.channels[i])
                    .filter(|c| !c.test.is_empty())
                    .map(|c| c.error(k))
                    .sum::<f32>()
            };
            let m = frames
                .iter()
                .filter(|f| !f.channels[i].test.is_empty())
                .count() as f32;
            let err = errors(best);
            if err > errors(current) + 2. * m
                || err > 24. * m
                || (err > 16. * m && err > 0.8 * errors(Native(0, 0)))
            {
                return Err(format!(
                    "{}の改善を確認できません。設定を維持しました。白黒の太い縦線で再試行してください。",
                    ["R", "G", "B"][i]
                ));
            }
        }
        let accept = votes * 2 > n && before - after > 0.15;
        Ok(Fit {
            rgb: [if accept { best } else { current }; 3],
            counts,
            before,
            after: if accept { after } else { before },
        })
    }

    fn fit_common<K: Kernel>(
        &self,
        current: K,
        search: impl FnOnce(&dyn Fn(K) -> f64) -> K,
    ) -> Result<Fit<K>, String> {
        // Give each measurable color equal weight even when edge counts differ.
        let counts = self
            .channels
            .each_ref()
            .map(|c| c.train.len() + c.test.len());
        let measured = counts.iter().filter(|&&n| n > 0).count();
        if measured == 0 {
            return Err(
                "測定できません。位相を合わせ、白黒の文字や縦線を表示してください。".into(),
            );
        }
        let channels = || self.channels.iter().filter(|c| !c.test.is_empty());
        let score = |k| {
            channels()
                .map(|c| {
                    c.train.iter().map(|e| e.error(k)).sum::<i32>() as f64 / c.train.len() as f64
                })
                .sum()
        };
        let best = search(&score);
        let error = |k| channels().map(|c| c.error(k)).sum::<f32>() / measured as f32;
        let before = error(current);
        let after = error(best);
        if channels().any(|c| c.error(best) > 16.0) {
            return Err(
                "共通の補正量を検証できません。位相を確認し、白黒の縦線で再試行してください。"
                    .into(),
            );
        }
        Ok(Fit {
            rgb: [if after < before { best } else { current }; 3],
            counts,
            before,
            after: before.min(after),
        })
    }

    pub fn estimate(&self, current: [Coeff; 3]) -> Result<Fit, String> {
        let mut fit = Fit {
            rgb: current,
            counts: [0; 3],
            before: 0.,
            after: 0.,
        };
        for (channel, data) in self.channels.iter().enumerate() {
            if data.test.is_empty() {
                continue;
            }
            let score = |k: Coeff| data.train.iter().map(|e| e.error(k)).sum::<i32>();
            let best = self.search(|k| score(k) as f64);
            // Keep the current correction when held-out lines do not improve.
            let before = data.error(current[channel]);
            let after = data.error(best);
            if after > 16.0 {
                continue;
            }
            fit.counts[channel] = data.train.len() + data.test.len();
            fit.before += before;
            if after < before {
                fit.rgb[channel] = best;
            }
            fit.after += before.min(after);
        }
        let measured = fit.counts.iter().filter(|&&n| n != 0).count() as f32;
        if measured == 0. {
            return Err(
                "測定できません。位相を合わせ、白黒の文字や縦線を表示してください。".into(),
            );
        }
        fit.before /= measured;
        fit.after /= measured;
        Ok(fit)
    }
}
impl Channel {
    fn error(&self, k: impl Kernel) -> f32 {
        self.test.iter().map(|e| e.error(k)).sum::<i32>() as f32 / (2 * self.test.len()) as f32
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn estimate(grid: Grid, width: usize, bytes: &[u8], valid: &[bool]) -> Result<Fit, String> {
        Samples::read(grid, width, bytes, valid).estimate([Coeff(0, 0); 3])
    }

    /// まとめて計算する版が、1画素ずつの整数の式と全部の値で一致する
    #[test]
    fn row_filters_match_the_integer_formula() {
        let mut src: Vec<u8> = Vec::new();
        for l in 0..=255u8 {
            for c in 0..=255u8 {
                src.extend([l, c, l ^ c, 7, c, l, c.wrapping_mul(31), 200]);
            }
        }
        for a in [0u32, 1, 200, 340, 342, 500, 777, 900, 1000] {
            for b in [0u32, 1, 150, 333, 450, 600] {
                let k = Native(a, b);
                let mut want = src.clone();
                k.restore_fragment(&mut want, [0; 3]);
                let mut got = [src.clone(), src.clone(), vec![0; src.len()], src.clone()].concat();
                k.restore_rows(&mut got, src.len() / 4);
                let row = |i: usize| &got[i * src.len()..(i + 1) * src.len()];
                assert!(row(0) == want && row(1) == want && row(3) == want, "{a} {b}");
                assert!(row(2).iter().all(|v| *v == 0));
            }
            let a = a.min(900) as i32;
            let mut out = vec![0; src.len()];
            inverse_row(&src, &mut out, a);
            for i in 0..src.len() {
                let want = if i < 4 || i % 4 == 3 { src[i] } else {
                    inverse(src[i - 4].into(), src[i].into(), a).clamp(0, 255) as u8
                };
                assert_eq!(out[i], want, "{a} {i}");
            }
        }
        for px in 1..4 {
            let mut want = src[..px * 4].to_vec();
            let mut got = want.clone();
            Native(340, 150).restore_fragment(&mut want, [0; 3]);
            Native(340, 150).restore_rows(&mut got, px);
            assert_eq!(got, want);
        }
    }

    #[test]
    fn native_batch_uses_both_neighbors_and_tolerates_one_outlier() {
        let frame = |last, first| {
            let line: Vec<_> = (0..20)
                .flat_map(|x| match x {
                    0..=6 => [240; 3],
                    7 => [last; 3],
                    8 => [first; 3],
                    9 => [8; 3],
                    _ => [0; 3],
                })
                .collect();
            Samples::read(NATIVE, 20, &line.repeat(30), &[true; 600])
        };
        let frames = [
            frame(220, 45),
            frame(221, 46),
            frame(219, 44),
            frame(220, 45),
            frame(240, 0),
        ];
        let fit = Samples::estimate_native(&frames, Native(200, 0)).unwrap();
        let best = fit.rgb[0];
        assert!(best.0 > 0 && best.1 > 0);
        assert!(fit.after < fit.before);
        assert_eq!(
            Samples::estimate_native(&frames, best).unwrap().rgb,
            fit.rgb
        );
        assert!(Samples::estimate_native(&frames[..2], best).is_err());
        let mixed = [frame(240, 0), frame(220, 45), frame(200, 90)];
        assert!(Samples::estimate_native(&mixed, best).is_err());
    }

    #[test]
    fn native_uses_previous_dot_and_rejects_missing_data() {
        let line: Vec<_> = (0..20)
            .flat_map(|i| match i {
                0..=7 => [240; 3],
                8 => [48; 3],
                9 => [10; 3],
                10 => [2; 3],
                _ => [0; 3],
            })
            .collect();
        let bytes = line.repeat(30);
        let mut valid = vec![true; 600];
        let samples = Samples::read(NATIVE, 20, &bytes, &valid);
        let fit = Samples::estimate_native(
            &[samples.clone(), samples.clone(), samples.clone()],
            Native(0, 0),
        )
        .unwrap();
        assert_eq!(fit.rgb, [Native(200, 0); 3]);
        assert_eq!(fit.after, 0.);
        let wave = samples.common_wave(fit.rgb[0]).unwrap();
        assert_eq!(wave.after, fit.after);
        assert_eq!(wave.corrected[2], 0.);
        for row in valid.chunks_exact_mut(20) {
            row[8] = false;
        }
        assert!(
            Samples::read(NATIVE, 20, &bytes, &valid)
                .native_candidate()
                .is_none()
        );
    }

    #[test]
    fn fits_channels_and_rejects_incomplete_transitions() {
        let grid = Grid::manual(5).unwrap();
        let line: Vec<u8> = (0..20)
            .flat_map(|i| match i {
                0..=7 => [249; 3],
                8 => [233; 3],
                9 => [119; 3],
                10 => [38, 24, 15],
                11 => [8; 3],
                _ => [0; 3],
            })
            .collect();
        let bytes = line.repeat(30);
        let mut valid = vec![true; 600];
        let fit = estimate(grid, 20, &bytes, &valid).unwrap();
        assert_eq!(fit.counts, [30; 3]);
        assert!(fit.rgb[0].0 > fit.rgb[1].0 && fit.rgb[1].0 > fit.rgb[2].0);
        assert!(fit.after < fit.before);
        let samples = Samples::read(grid, 20, &bytes, &valid);
        let wave = samples.wave(0, fit.rgb[0]).unwrap();
        assert!(wave.after < wave.before && wave.corrected[2] < wave.raw[2]);
        assert_eq!(samples.estimate(fit.rgb).unwrap().rgb, fit.rgb);
        let mut partial = bytes.clone();
        for pixel in partial.chunks_exact_mut(3) {
            pixel[2] = 230;
        }
        let partial_fit = estimate(grid, 20, &partial, &valid).unwrap();
        assert_eq!(partial_fit.counts, [30, 30, 0]);
        assert_eq!(partial_fit.rgb[2], Coeff(0, 0));
        let samples = Samples::read(grid, 20, &partial, &valid);
        let common = samples.estimate_common(Coeff(0, 0)).unwrap();
        assert_eq!(common.counts, [30, 30, 0]);
        assert_eq!(common.rgb, [common.rgb[0]; 3]);
        assert!(common.after < common.before);
        let wave = samples.common_wave(common.rgb[0]).unwrap();
        assert_eq!(wave.count, 60);
        assert_eq!(wave.after, common.after);
        assert_eq!(
            samples.estimate_common(common.rgb[0]).unwrap().rgb,
            common.rgb
        );
        for row in valid.chunks_exact_mut(20) {
            row[9] = false;
        }
        assert!(estimate(grid, 20, &bytes, &valid).is_err());
    }

    #[test]
    fn dense_msx_text_uses_short_plateaus_without_inventing_blue_edges() {
        let grid = Grid::manual(5).unwrap();
        let row = [250, 250, 235, 135, 66, 43, 35, 33, 32, 128, 215, 244];
        let bytes: Vec<u8> = row
            .repeat(10 * 12)
            .into_iter()
            .flat_map(|v| [v, v, 239])
            .collect();
        let mut valid = vec![true; 120 * 12];
        let fit = estimate(grid, 120, &bytes, &valid).unwrap();
        assert!(fit.counts[0] > 100 && fit.counts[1] == fit.counts[0]);
        assert_eq!(fit.counts[2], 0);
        assert!(fit.after < fit.before);
        for period in valid.chunks_exact_mut(12) {
            period[0] = false;
        }
        assert!(estimate(grid, 120, &bytes, &valid).is_err());
    }

    #[test]
    fn four_times_is_causal_and_flat_picture_cannot_fit() {
        let grid = Grid::manual(3).unwrap();
        let mut bytes = vec![0; 32 * 30 * 3];
        let valid = vec![true; 32 * 30];
        assert!(estimate(grid, 32, &bytes, &valid).is_err());
        for row in bytes.chunks_exact_mut(32 * 3) {
            row[..15 * 3].fill(249);
            row[15 * 3..19 * 3].copy_from_slice(&[185, 75, 19, 5].map(|v| [v; 3]).concat());
        }
        let fit = estimate(grid, 32, &bytes, &valid).unwrap();
        assert!(fit.rgb.iter().all(|k| k.0 > 0 && k.1 == 0));
    }
}
