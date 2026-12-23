//! 動く画面のまま、階調の間隔からゲインを合わせる。
//!
//! 絵が動いても、機種が出せる電圧の段は変わらない。そこで画素の位置を追わず、
//! ゲインを固定して色の分布を貯め、等間隔の目盛りを当てはめて白の位置を求める。
//! 白そのものが映らなくても、段の間隔から白の位置が決まる。
use super::ladder::WHITE;
use super::{Bins, Depth, Gains};
use crate::protocol as p;
use std::time::{Duration, Instant};

mod highlight;
use highlight::{Highlight, Joint};

/// 1つのゲインで観測を続ける上限
pub const LIMIT: Duration = Duration::from_secs(45);
/// 確定までに最低限観測する時間
const MINIMUM: Duration = Duration::from_secs(3);
/// 同じ推定がこの時間続いたら確定とみなす
const SETTLED: Duration = Duration::from_millis(1500);
/// 当てはめを計算し直す間隔
const INTERVAL: Duration = Duration::from_millis(500);
/// 段が足りない弱い信号を持ち上げるまでの時間
const WEAK: Duration = Duration::from_secs(8);
/// 飽和とみなす受信値
const CLIPPED: usize = 251;
const NAMES: [&str; 3] = ["R", "G", "B"];

/// ゲインを固定した状態で貯めた、平坦部の色の分布
pub struct Stats {
    tolerance: u8,
    pub bins: Bins,
    joint: Option<Joint>,
    first: Option<Instant>,
    latest: Option<Instant>,
    evaluated: Duration,
}

impl Stats {
    fn new(depth: Option<Depth>) -> Self {
        Self {
            // 隣り合う段を平坦とみなすと、平均が段の中間に落ちる
            tolerance: if depth == Some(Depth::Six) { 2 } else { 3 },
            bins: [[0; 256]; 3],
            joint: depth.is_none().then(Joint::default),
            first: None,
            latest: None,
            evaluated: Duration::ZERO,
        }
    }

    pub fn feed(&mut self, line: &p::Line<'_>, at: Instant) {
        if line.pixfmt != p::PIXFMT_RGB888 {
            return;
        }
        self.first.get_or_insert(at);
        self.latest = Some(at);
        if line.line % 4 > 1 {
            return; // 両フィールドから等間隔に採る
        }
        for px in line.pixels.windows(9).step_by(6) {
            // 左右の隣との比較は1行の中で済むので、絵の動きに影響されない
            let flat = (0..3).all(|c| {
                px[c + 3].abs_diff(px[c]) <= self.tolerance
                    && px[c + 3].abs_diff(px[c + 6]) <= self.tolerance
            });
            if !flat {
                continue;
            }
            let mean: [usize; 3] = std::array::from_fn(|c| {
                let sum = u16::from(px[c]) + u16::from(px[c + 3]) + u16::from(px[c + 6]);
                usize::from((sum + 1) / 3)
            });
            for (h, v) in self.bins.iter_mut().zip(mean) {
                h[v] = h[v].saturating_add(1);
            }
            if let Some(joint) = &mut self.joint {
                joint.add(mean);
            }
        }
    }

    fn elapsed(&self) -> Duration {
        self.first.zip(self.latest).map_or(Duration::ZERO, |(a, b)| b.duration_since(a))
    }

    /// 前回の計算から間が空いていれば、いまの分布を写して返す(受信側を待たせない)
    pub fn due(&mut self) -> Option<Snapshot> {
        let elapsed = self.elapsed();
        if elapsed < self.evaluated + INTERVAL {
            return None;
        }
        self.evaluated = elapsed;
        Some(Snapshot { bins: self.bins, joint: self.joint.clone(), elapsed })
    }
}

pub struct Snapshot {
    pub bins: Bins,
    joint: Option<Joint>,
    pub elapsed: Duration,
}

fn floor(h: &[u32; 256]) -> u64 {
    (h.iter().map(|&n| u64::from(n)).sum::<u64>() / 10_000).max(60)
}

fn clipped(h: &[u32; 256], ceiling: usize) -> bool {
    h[ceiling..].iter().map(|&n| u64::from(n)).sum::<u64>() >= floor(h)
}

/// 分布の山の中心。面積の大小によらず1山を1つに数える。
fn peaks(h: &[u32; 256], depth: Depth) -> Vec<f64> {
    let at = |i: usize| f64::from(h[i.min(255)]);
    let smooth: Vec<f64> = (0..256usize)
        .map(|i| (at(i.saturating_sub(1)) + 2. * at(i) + at(i + 1)) / 4.)
        .collect();
    let last = depth.max_code();
    let radius = (60 / last).clamp(1, 4);
    let valley = (100 / last).clamp(2, 6);
    let least = floor(h);
    // 0付近は黒のクランプで片側が切れ、255付近は飽和で切れるので使わない
    (3..=253usize)
        .filter(|&i| {
            let (a, b) = (i.saturating_sub(radius), (i + radius).min(255));
            let low = |s: &[f64]| s.iter().copied().fold(f64::INFINITY, f64::min);
            h[a..=b].iter().map(|&n| u64::from(n)).sum::<u64>() >= least
                && (a..=b).all(|j| smooth[i] > smooth[j] || (smooth[i] == smooth[j] && i <= j))
                && smooth[i] > 1.25 * low(&smooth[i.saturating_sub(valley)..i])
                && smooth[i] > 1.25 * low(&smooth[i + 1..=(i + valley).min(255)])
        })
        .map(|i| {
            let n = at(i - 1) + at(i) + at(i + 1);
            (at(i - 1) * (i - 1) as f64 + at(i) * i as f64 + at(i + 1) * (i + 1) as f64) / n
        })
        .collect()
}

/// 黒と白の受信値
#[derive(Clone, Copy, Debug, PartialEq)]
struct Scale {
    black: f64,
    white: f64,
}

/// 等間隔の目盛りを当てはめる。`expected` は、ゲインを計算で変えた後の白の見込み。
fn fit(peaks: &[f64], depth: Depth, last: usize, expected: Option<f64>) -> Result<Scale, &'static str> {
    const FEW: &str = "階調が不足";
    let minimum = if last == 3 {
        3
    } else if expected.is_some() {
        (depth.minimum() / 2).max(3)
    } else {
        depth.minimum()
    };
    if peaks.len() < minimum {
        return Err(FEW);
    }
    if peaks.len() > last + 2 {
        return Err("階調が選んだ深度より多い");
    }
    let top = *peaks.last().unwrap();
    // 上の段が見えないまま外挿すると、段の数え違いで大きく外す
    let coverage = if expected.is_some() { 0.5 } else { 0.65 };
    let n = last as f64;
    let (lo, hi) = match expected {
        Some(w) => (w * 0.88, w * 1.12),
        None => (top - 4., top / coverage + 4.),
    };
    let mut fits = Vec::new();
    let mut white = lo.max(60.);
    while white <= hi {
        // 黒のずれは、段の数え違いと区別できる範囲だけを試す
        let limit = (white / n * 0.4).min(4.);
        let mut best = (f64::INFINITY, Scale { black: 0., white });
        for i in -8..=8 {
            let black = limit * f64::from(i) / 8.;
            let step = (white - black) / n;
            let loss = peaks
                .iter()
                .map(|v| {
                    let k = ((v - black) / step).round();
                    if k > n { 0.25 } else { ((v - black) / step - k).abs().min(0.25) }
                })
                .sum::<f64>()
                / peaks.len() as f64;
            if loss < best.0 {
                best = (loss, Scale { black, white });
            }
        }
        fits.push(best);
        white += 0.25;
    }
    let &(loss, found) = fits.iter().min_by(|a, b| a.0.total_cmp(&b.0)).ok_or(FEW)?;
    let step = (found.white - found.black) / n;
    if loss > 0.12
        || fits
            .iter()
            .any(|(l, s)| *l <= loss + 0.04 && (s.white - found.white).abs() > step * 0.6)
    {
        return Err("間隔を特定中");
    }
    let labels: Vec<_> = peaks
        .iter()
        .map(|v| (((v - found.black) / step).round(), *v))
        .filter(|(k, v)| (v - found.black - k * step).abs() < step * 0.25)
        .collect();
    let highest = labels.last().map_or(0., |l| l.0);
    if labels.len() < minimum {
        return Err(FEW);
    }
    if highest < n * coverage {
        return Err("明るい階調が不足");
    }
    if expected.is_none() && last > 3 {
        for d in [2., 3.] {
            let skipped = labels.iter().filter(|(k, _)| k % d == 0.).count();
            if skipped * 10 >= labels.len() * 9 {
                return Err("階調が一定数おき。深度の選択が大きすぎる可能性");
            }
        }
    }
    // 目盛りに乗った山だけで最小二乗
    let m = labels.len() as f64;
    let (kx, vx) = labels.iter().fold((0., 0.), |s, l| (s.0 + l.0 / m, s.1 + l.1 / m));
    let (xy, xx) = labels.iter().fold((0., 0.), |s, l| {
        (s.0 + (l.0 - kx) * (l.1 - vx), s.1 + (l.0 - kx).powi(2))
    });
    let step = xy / xx;
    let black = vx - kx * step;
    Ok(Scale { black, white: black + step * n })
}

fn nominal(g: Gains, c: usize) -> f64 {
    f64::from(super::product(g, c)) / 2560.
}

/// 総合ゲインを `target` 倍にする。粗ゲインは `limit` 以下の届く範囲で最大にし、残りを細で埋める。
/// `keep` のときは粗を動かさず、公称値と実際の倍率の差を細だけで詰める。
fn aim(g: &mut Gains, c: usize, target: f64, keep: bool, limit: u8) -> bool {
    let fine = |n: u8| ((target / (0.5 + f64::from(n) / 10.) - 1.) * 256.).round();
    let n = if keep && (0. ..=255.).contains(&fine(g.coarse[c])) {
        g.coarse[c]
    } else {
        match (0..=limit).rev().find(|&n| (0. ..=255.).contains(&fine(n))) {
            Some(n) => n,
            None => return false,
        }
    };
    let next = (n, fine(n) as u8);
    let changed = next != (g.coarse[c], g.fine[c]);
    (g.coarse[c], g.fine[c]) = next;
    changed
}

#[derive(Default, PartialEq, Clone, Copy)]
enum Phase {
    #[default]
    Observe,
    Verify,
    Preview,
}

pub enum Step {
    /// 同じゲインで観測を続ける
    Wait(String),
    /// ゲインを変えて分布を貯め直す
    Change(String),
    Done(String),
    Fail(String),
}

/// 何を手がかりに合わせるか
pub enum Search {
    /// 等間隔の階調の並び
    Ladder(Ladder),
    /// 最も明るい白
    Highlight(Box<Highlight>),
}

impl Search {
    pub fn ladder(depth: Depth) -> Self {
        Self::Ladder(Ladder::new(depth))
    }
    pub fn highlight() -> Self {
        Self::Highlight(Box::new(Highlight::new()))
    }
    pub fn stats(&self) -> Stats {
        Stats::new(match self {
            Self::Ladder(s) => Some(s.depth),
            Self::Highlight(_) => None,
        })
    }
    pub fn preview(&self) -> bool {
        match self {
            Self::Ladder(s) => s.preview(),
            Self::Highlight(s) => s.preview(),
        }
    }
    pub fn step(&mut self, g: &mut Gains, s: &Snapshot) -> Step {
        match self {
            Self::Ladder(l) => l.step(g, s),
            Self::Highlight(h) => h.step(g, s),
        }
    }
}

pub struct Ladder {
    depth: Depth,
    phase: Phase,
    last: [usize; 3],
    /// 推定値と、それが続き始めた時刻
    held: [Option<(Scale, Duration)>; 3],
    raised: [bool; 3],
    changes: u8,
    corrections: u8,
}

impl Ladder {
    fn new(depth: Depth) -> Self {
        Self {
            depth,
            phase: Phase::Observe,
            last: [depth.max_code(); 3],
            held: [None; 3],
            raised: [false; 3],
            changes: 0,
            corrections: 0,
        }
    }

    fn preview(&self) -> bool {
        self.phase == Phase::Preview
    }

    fn change(&mut self, message: &str) -> Step {
        self.held = [None; 3];
        Step::Change(message.into())
    }

    fn estimate(&mut self, g: Gains, found: &[Vec<f64>; 3]) -> [Result<Scale, &'static str>; 3] {
        let verify = self.phase == Phase::Verify;
        let expected = verify.then_some(f64::from(WHITE));
        let mut r: [_; 3] =
            std::array::from_fn(|c| fit(&found[c], self.depth, self.last[c], expected));
        // MSX2 の SCREEN 8 は青だけ4階調。3段しか見えないので、最も明るい山が
        // 他の2色の白と同じ振幅にあるときだけ採る。
        if !verify && self.depth == Depth::Three && r[2].is_err() && found[2].len() == 3 {
            if let (Ok(red), Ok(green)) = (r[0], r[1]) {
                let level = (red.white / nominal(g, 0) + green.white / nominal(g, 1)) / 2.;
                if let Ok(blue) = fit(&found[2], self.depth, 3, None)
                    && (blue.white / nominal(g, 2) / level - 1.).abs() < 0.15
                {
                    self.last[2] = 3;
                    r[2] = Ok(blue);
                }
            }
        }
        r
    }

    fn step(&mut self, g: &mut Gains, s: &Snapshot) -> Step {
        // 飽和した段は数えられない。観測中は白が収まるまで先に下げる。
        if self.phase == Phase::Observe {
            let over: Vec<_> = (0..3).filter(|&c| clipped(&s.bins[c], CLIPPED)).collect();
            if !over.is_empty() {
                if self.changes >= 10 {
                    return Step::Fail("明るさの変化が大きく、観測するゲインを決められません".into());
                }
                self.changes += 1;
                let factor = if self.depth == Depth::Six { 0.87 } else { 0.78 };
                for c in over {
                    let target = (nominal(*g, c) * factor).max(0.5);
                    if !aim(g, c, target, false, 15) {
                        return Step::Fail(format!("{}が最小のゲインでも飽和しています", NAMES[c]));
                    }
                }
                return self.change("明るい部分が飽和しないゲインに下げて観測します");
            }
        }
        let found = [0, 1, 2].map(|c| peaks(&s.bins[c], self.depth));
        let estimate = self.estimate(*g, &found);
        let mut ready = s.elapsed >= MINIMUM;
        let mut lines = String::new();
        for c in 0..3 {
            let status = match estimate[c] {
                Ok(now) => {
                    let since = match self.held[c] {
                        Some((old, since)) if (old.white - now.white).abs() <= 1. => since,
                        _ => {
                            self.held[c] = Some((now, s.elapsed));
                            s.elapsed
                        }
                    };
                    if s.elapsed - since >= SETTLED {
                        "確定"
                    } else {
                        ready = false;
                        "確認中"
                    }
                }
                Err(reason) => {
                    self.held[c] = None;
                    ready = false;
                    reason
                }
            };
            lines += &format!("\n{}　階調の山 {}　{status}", NAMES[c], found[c].len());
        }
        let label = if self.phase == Phase::Verify { "調整後の分布を確認中" } else { "分布を観測中" };
        let summary = format!("{label}　{:.0}秒{lines}", s.elapsed.as_secs_f64());
        if !ready {
            if s.elapsed >= LIMIT {
                return Step::Fail(format!(
                    "{}秒観測しても階調を特定できませんでした。明るい色を含む色数の多い場面を流すか、階調深度の選択を確認してください{lines}",
                    LIMIT.as_secs()
                ));
            }
            if self.phase == Phase::Observe && s.elapsed >= WEAK {
                let mut changed = false;
                for c in 0..3 {
                    let top = found[c].last().copied().unwrap_or(0.);
                    if estimate[c].is_err() && !self.raised[c] && (12. ..150.).contains(&top) {
                        self.raised[c] = true;
                        let target = (nominal(*g, c) * 200. / top).min(2.5);
                        changed |= aim(g, c, target, false, 15);
                    }
                }
                if changed {
                    return self.change("信号が弱いため、ゲインを上げて観測します");
                }
            }
            return Step::Wait(summary);
        }
        let scales = estimate.map(Result::unwrap);
        let white = f64::from(WHITE);
        let done = scales.iter().all(|s| (s.white - white).abs() <= 1.5);
        if self.phase == Phase::Verify && (done || self.corrections >= 4) {
            let limits = f64::from(self.depth.white_floor())..255.;
            if let Some(c) = scales.iter().position(|s| !limits.contains(&s.white)) {
                return Step::Fail(format!(
                    "{}の白が目標に収まりません（推定 {:.0}、目標 {WHITE}）",
                    NAMES[c], scales[c].white
                ));
            }
            self.phase = Phase::Preview;
            let detail: String = (0..3)
                .map(|c| {
                    let seen = found[c].last().is_some_and(|top| {
                        (top - scales[c].white).abs() < (scales[c].white - scales[c].black) / self.last[c] as f64 / 2.
                    });
                    format!(
                        "\n{}　推定白 {:.1}　黒 {:+.1}　階調の山 {}/{}{}",
                        NAMES[c], scales[c].white, scales[c].black, found[c].len(), self.last[c],
                        if seen { "" } else { "（白は映っていないため間隔からの推定）" }
                    )
                })
                .collect();
            return Step::Done(format!("試し表示中（未保存）　動く画面の分布から推定{detail}"));
        }
        let verify = self.phase == Phase::Verify;
        let before = *g;
        for c in 0..3 {
            let s = scales[c];
            if verify && (s.white - white).abs() <= 1.5 {
                continue;
            }
            let target = nominal(*g, c) * (white - s.black) / (s.white - s.black);
            if !aim(g, c, target, verify, 15) && !(0.5..=4.).contains(&target) {
                return Step::Fail(format!("{}がゲインの調整範囲で目標に届きません", NAMES[c]));
            }
        }
        if verify {
            self.corrections += 1;
        }
        self.phase = Phase::Verify;
        if *g == before {
            // 細ゲインの刻みより細かい差は詰められない。次の計算で受け入れる
            self.corrections = 4;
            return Step::Wait(summary);
        }
        self.change("推定したゲインに変更し、分布を確認します")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 毎フレーム位置が動き、30フレームごとに配色も変わる映像
    pub struct Game {
        seed: u64,
        levels: usize,
        pub limit: usize,
        /// 粗ゲイン0・細ゲイン0から見た、白の入力振幅(総合1倍での受信値)
        pub amplitude: [f64; 3],
        black: f64,
        pub noise: f64,
        pub colors: usize,
        mixed: f64,
        /// この数の場面ごとに白を出す
        pub white_every: Option<usize>,
        /// このフレームから後は白を出さない
        pub white_until: Option<u16>,
        /// 白の代わりに赤・緑・青を別々に最大にする
        pub primaries: bool,
        pub gamma: f64,
        /// 粗ゲインを掛けた後の上限(これを超えた明部は詰まる)
        pub cap: f64,
        frame: u16,
        palette: Vec<[f64; 3]>,
    }

    impl Game {
        pub fn new(levels: usize, seed: u64) -> Self {
            Self {
                seed: seed * 7919 + 1,
                levels,
                limit: levels - 1,
                amplitude: [176., 184., 190.],
                black: 0.,
                noise: 1.,
                colors: 24,
                mixed: 0.,
                white_every: None,
                white_until: None,
                primaries: false,
                gamma: 1.,
                cap: f64::INFINITY,
                frame: 0,
                palette: vec![],
            }
        }
        fn random(&mut self) -> f64 {
            self.seed ^= self.seed << 13;
            self.seed ^= self.seed >> 7;
            self.seed ^= self.seed << 17;
            (self.seed >> 11) as f64 / (1u64 << 53) as f64
        }
        fn frame(&mut self, g: Gains) -> Vec<Vec<u8>> {
            let last = (self.levels - 1) as f64;
            if self.frame % 30 == 0 {
                let limit = (self.limit + 1) as f64;
                self.palette = (0..self.colors)
                    .map(|_| [0; 3].map(|_| ((self.random() * limit).floor() / last).powf(self.gamma)))
                    .collect();
                self.palette[0] = [0.; 3];
                if self.white_every.is_some_and(|n| usize::from(self.frame / 30) % n == n - 1)
                    && self.white_until.is_none_or(|end| self.frame < end)
                {
                    if self.primaries {
                        for c in 0..3 {
                            self.palette[c + 1] = [0.; 3];
                            self.palette[c + 1][c] = 1.;
                        }
                    } else {
                        self.palette[1] = [1.; 3];
                    }
                }
            }
            self.frame += 1;
            // 粗ゲインの実際の倍率は公称より少し大きいことにする
            let gain: [f64; 3] = [0, 1, 2]
                .map(|c| nominal(g, c) * (1. + 0.01 * f64::from(g.coarse[c]) / 5.) * self.amplitude[c]);
            (0..8)
                .map(|_| {
                    let mut line = Vec::new();
                    while line.len() < 256 * 3 {
                        let run = 2 + (self.random() * 14.) as usize;
                        let pick = self.random();
                        // 背景など、少数の色が面積の大半を占める
                        let i = (pick * pick * self.colors as f64) as usize;
                        let mut color = self.palette[i];
                        if self.random() < self.mixed {
                            color = [0; 3].map(|_| self.random());
                        }
                        for _ in 0..run {
                            for c in 0..3 {
                                let noise: f64 = (0..6).map(|_| self.random() - 0.5).sum::<f64>()
                                    * std::f64::consts::SQRT_2 * self.noise;
                                let fine = 1. + f64::from(g.fine[c]) / 256.;
                                let signal = (color[c] * gain[c] / fine).min(self.cap) * fine;
                                let v = signal + self.black + noise;
                                line.push(v.round().clamp(0., 255.) as u8);
                            }
                        }
                    }
                    line.truncate(256 * 3);
                    line
                })
                .collect()
        }
        fn feed(&mut self, stats: &mut Stats, g: Gains, at: Instant) {
            let frame = self.frame;
            for (n, pixels) in self.frame(g).iter().enumerate() {
                stats.feed(
                    &p::Line {
                        frame, seq: 0, flags: 1, line: n as u16, offset_px: 0, count_px: 256,
                        pixfmt: p::PIXFMT_RGB888, mode_id: 1, timestamp: 0, pixels,
                    },
                    at,
                );
            }
        }
        /// 合わせた後の、実際の白の受信値
        pub fn white(&self, g: Gains) -> [f64; 3] {
            [0, 1, 2].map(|c| {
                nominal(g, c) * (1. + 0.01 * f64::from(g.coarse[c]) / 5.) * self.amplitude[c] + self.black
            })
        }
        fn run(&mut self, depth: Depth) -> Result<Gains, String> {
            self.play(Search::ladder(depth))
        }
        pub fn play(&mut self, search: Search) -> Result<Gains, String> {
            self.play_message(search).map(|r| r.0)
        }
        pub fn play_message(&mut self, mut search: Search) -> Result<(Gains, String), String> {
            let mut g = Gains { coarse: [7; 3], fine: [64, 61, 57] };
            let mut now = Instant::now();
            loop {
                let mut stats = search.stats();
                loop {
                    self.feed(&mut stats, g, now);
                    now += Duration::from_micros(16_667);
                    let Some(s) = stats.due() else { continue };
                    match search.step(&mut g, &s) {
                        Step::Wait(_) => {}
                        Step::Change(_) => break,
                        Step::Done(message) => return Ok((g, message)),
                        Step::Fail(reason) => return Err(reason),
                    }
                }
            }
        }
        fn assert_white(&mut self, depth: Depth) {
            let g = self.run(depth).unwrap();
            for v in self.white(g) {
                assert!((v - 251.).abs() <= 3., "{:?} {g:?}", self.white(g));
            }
        }
    }

    #[test]
    fn moving_three_and_four_bit_pictures_reach_white() {
        for seed in 1..=3 {
            Game::new(8, seed).assert_white(Depth::Three);
            Game::new(16, seed).assert_white(Depth::Four);
        }
    }

    #[test]
    fn moving_five_bit_pictures_reach_white() {
        for seed in 1..=4 {
            Game::new(32, seed).assert_white(Depth::Five);
        }
    }

    #[test]
    fn shifted_black_does_not_shift_the_white() {
        for black in [-2., 2.] {
            let mut game = Game::new(32, 5);
            game.black = black;
            game.assert_white(Depth::Five);
        }
    }

    #[test]
    fn white_is_inferred_when_it_never_appears() {
        let mut game = Game::new(32, 6);
        game.limit = 26;
        game.assert_white(Depth::Five);
        let mut game = Game::new(16, 7);
        game.limit = 12;
        game.assert_white(Depth::Four);
    }

    #[test]
    fn blended_colors_are_ignored() {
        let mut game = Game::new(32, 8);
        game.mixed = 0.2;
        game.assert_white(Depth::Five);
    }

    #[test]
    fn strong_and_weak_inputs_converge() {
        for amplitude in [90., 330.] {
            let mut game = Game::new(16, 9);
            game.amplitude = [amplitude; 3];
            game.assert_white(Depth::Four);
        }
    }

    #[test]
    fn insufficient_or_mismatched_levels_never_change_the_result_silently() {
        // 色が少ない画面
        let mut game = Game::new(32, 10);
        game.palette = vec![[0.; 3]; 2];
        game.colors = 2;
        game.limit = 1;
        assert!(game.run(Depth::Five).is_err());
        // 選んだ深度が実際より深い・浅い
        assert!(Game::new(16, 11).run(Depth::Five).is_err());
        assert!(Game::new(32, 12).run(Depth::Three).is_err());
        // 暗い場面だけ
        let mut game = Game::new(32, 13);
        game.limit = 12;
        assert!(game.run(Depth::Five).is_err());
        // 階調が無い(連続的な)映像
        let mut game = Game::new(32, 14);
        game.mixed = 1.;
        assert!(game.run(Depth::Five).is_err());
    }

    #[test]
    fn four_level_blue_needs_support_from_the_other_colors() {
        let stats = |blue: [usize; 3]| {
            let mut bins = [[0; 256]; 3];
            for h in &mut bins[..2] {
                for k in 1..=7 {
                    h[k * 30] = 1000;
                }
            }
            for v in blue {
                bins[2][v] = 1000;
            }
            bins
        };
        let g = Gains { coarse: [5; 3], fine: [0; 3] };
        for (blue, ok) in [([70, 140, 210], true), ([40, 80, 120], false)] {
            let bins = stats(blue);
            let found = [0, 1, 2].map(|c| peaks(&bins[c], Depth::Three));
            let r = Ladder::new(Depth::Three).estimate(g, &found);
            assert!(r[0].is_ok() && r[1].is_ok());
            assert_eq!(r[2].is_ok(), ok, "{blue:?} {:?}", r[2]);
        }
    }

    #[test]
    fn aim_uses_the_largest_coarse_gain() {
        let mut g = Gains::default();
        assert!(aim(&mut g, 0, 1.36, false, 15));
        assert_eq!((g.coarse[0], g.fine[0]), (8, 12));
        assert!(aim(&mut g, 0, 1.29, true, 15));
        assert_eq!((g.coarse[0], g.fine[0]), (7, 19));
        assert!(!aim(&mut g, 0, 0.4, false, 15));
    }
}
