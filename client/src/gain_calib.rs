//! アナログRGB入力の単発校正。表示フィルタの前の LINE だけを測る。
use crate::{profiles, protocol as p};
use std::{
    net::IpAddr,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Method {
    #[default]
    Ramp,
    Palette,
    Highlight,
    Coarse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Gains {
    pub coarse: [u8; 3],
    pub fine: [u8; 3],
}

impl Gains {
    pub fn read(regs: &[(u16, u32)]) -> Option<Self> {
        let get = |key| regs.iter().find(|(k, _)| *k == key).map(|(_, v)| *v as u8);
        let gb = get(p::CFG_KEY_COARSE_GAIN_GB)?;
        Some(Self {
            coarse: [get(p::CFG_KEY_COARSE_GAIN_R)? & 15, gb >> 4, gb & 15],
            fine: [
                get(p::CFG_KEY_GAIN_R)?,
                get(p::CFG_KEY_GAIN_G)?,
                get(p::CFG_KEY_GAIN_B)?,
            ],
        })
    }

    pub fn regs(self) -> [(u16, u32); 5] {
        let [r, g, b] = self.coarse;
        let [fr, fg, fb] = self.fine;
        let values = [r, g << 4 | b, fr, fg, fb];
        std::array::from_fn(|i| (profiles::GAIN_KEYS[i], u32::from(values[i])))
    }
}

#[derive(Clone, Copy)]
pub struct Options {
    pub method: Method,
    pub bits: u8,
    pub row: u8,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            method: Method::Ramp,
            bits: 4,
            row: 50,
        }
    }
}

pub struct Capture {
    pub ip: IpAddr,
    mode: (u8, u8),
    row: u16,
    options: Options,
    since: Instant,
    expected: [(u16, u32); 5],
    confirmed: [bool; 5],
    read_initial: bool,
    frame: Option<u16>,
    frames: u32,
    samples: u32,
    hist: [[u32; 256]; 3],
    neutral: u32,
    white_pixels: [[u32; 256]; 3],
    columns: Vec<[u64; 4]>,
    points: Option<crate::white_gain::Samples>,
    histogram: Option<crate::gain_hist::Measurement>,
    motion: Option<crate::gain_hist::motion::Stats>,
}

impl Capture {
    pub fn new(ip: IpAddr, mode: &p::Mode, options: Options, gains: Gains, since: Instant) -> Self {
        Self {
            ip,
            mode: (mode.mode_id, mode.pixfmt),
            row: ((u32::from(mode.vactive.saturating_sub(1)) * u32::from(options.row)) / 100)
                as u16,
            options,
            since,
            expected: gains.regs(),
            confirmed: [false; 5],
            read_initial: false,
            frame: None,
            frames: 0,
            samples: 0,
            hist: [[0; 256]; 3],
            neutral: 0,
            white_pixels: [[0; 256]; 3],
            points: None,
            histogram: None,
            motion: None,
            columns: if options.method == Method::Ramp {
                vec![[0; 4]; mode.htotal.max(mode.hactive) as usize]
            } else {
                vec![]
            },
        }
    }

    pub fn reply(&mut self, key: u16, value: u32, at: Instant) {
        if at < self.since || self.confirmed.iter().all(|ok| *ok) {
            return;
        }
        if let Some(i) = self.expected.iter().position(|&(k, _)| k == key) {
            if self.read_initial {
                self.expected[i].1 = value;
            }
            self.confirmed[i] = self.expected[i].1 == value;
            if self.confirmed.iter().all(|ok| *ok) {
                self.since = at + Duration::from_millis(350);
            }
        }
    }

    pub fn feed(&mut self, line: &p::Line<'_>, at: Instant) {
        if at < self.since
            || !self.confirmed.iter().all(|ok| *ok)
            || self.ready()
            || (line.mode_id, line.pixfmt) != self.mode
        {
            return;
        }
        if let Some(motion) = &mut self.motion {
            motion.feed(line, at);
            return;
        }
        if let Some(hist) = &mut self.histogram {
            hist.feed(line);
            if let Some(samples) = &mut self.points {
                if !samples.ready() {
                    samples.feed(line);
                }
            }
            return;
        }
        if let Some(samples) = &mut self.points {
            samples.feed(line);
            return;
        }
        let ramp = self.options.method == Method::Ramp;
        if ramp && self.row.abs_diff(line.line) > 3 {
            return;
        }
        if !ramp && line.line % 4 > 1 {
            return;
        } // 両フィールドから等間隔に採る
        if let Some(prev) = self.frame {
            if line.frame.wrapping_sub(prev) >= 0x8000 {
                return;
            }
        }
        if self.frame != Some(line.frame) {
            self.frames += 1;
            self.frame = Some(line.frame);
        }
        let stride = if ramp { 1 } else { 8 };
        let bytes = if line.pixfmt == p::PIXFMT_RGB888 {
            3
        } else {
            2
        };
        for (i, px) in line.pixels.chunks_exact(bytes).enumerate().step_by(stride) {
            let rgb = if bytes == 3 {
                [px[0], px[1], px[2]]
            } else {
                let word = u16::from_le_bytes([px[0], px[1]]);
                [10, 5, 0].map(|shift| {
                    let v = ((word >> shift) & 31u16) as u8;
                    v << 3 | v >> 2
                })
            };
            if ramp {
                if let Some(col) = self.columns.get_mut(line.offset_px as usize + i) {
                    for c in 0..3 {
                        col[c] += u64::from(rgb[c]);
                    }
                    col[3] += 1;
                }
            }
            let hi = *rgb.iter().max().unwrap();
            let lo = *rgb.iter().min().unwrap();
            if lo >= 20 && u16::from(lo) * 3 >= u16::from(hi) * 2 {
                self.neutral += 1;
                for (h, v) in self.white_pixels.iter_mut().zip(rgb) {
                    h[v as usize] += 1;
                }
            }
            self.samples += 1;
            for (h, v) in self.hist.iter_mut().zip(rgb) {
                h[v as usize] += 1;
            }
        }
    }

    pub fn ready(&self) -> bool {
        // 動く画面の観測は終わりを決めず、tick_motion が途中の分布を見て判断する
        if self.motion.is_some() {
            return false;
        }
        if let Some(hist) = &self.histogram {
            return hist.ready()
                && self
                    .points
                    .as_ref()
                    .is_none_or(|p| p.automatic() || p.ready());
        }
        if let Some(samples) = &self.points {
            return samples.ready();
        }
        self.frames
            >= if self.options.method == Method::Palette {
                60
            } else {
                9
            }
    }

    pub fn measure(&self) -> Result<[f64; 3], &'static str> {
        if self.samples < 128 {
            return Err("測定画素が不足しています");
        }
        if self.options.method == Method::Ramp {
            return self.ramp_white();
        }
        if self.options.method == Method::Palette {
            let mut top = [0.; 3];
            for (c, h) in self.hist.iter().enumerate() {
                top[c] = ladder_top(h, self.options.bits, self.mode.1 == p::PIXFMT_RGB555)?;
            }
            return Ok(top);
        }
        let peaks = self.hist.map(|h| percentile(&h, 0.999));
        if self.neutral < (self.samples / 1000).max(12) {
            return Err("白領域を確認できません。白を広く表示してください");
        }
        if self.options.method == Method::Coarse {
            for (h, peak) in self.hist.iter().zip(peaks) {
                if peak - percentile(h, 0.25) > 18. {
                    return Err("白を画面全体に表示してください");
                }
            }
        } else if self
            .white_pixels
            .iter()
            .zip(peaks)
            .any(|(h, peak)| percentile(h, 0.995) + 12. < peak)
        {
            return Err("最も明るい領域に白を確認できません");
        }
        Ok(peaks)
    }

    fn ramp_white(&self) -> Result<[f64; 3], &'static str> {
        // 階段の縁は飛ばし、水平に4サンプル以上続く平坦部を拾う。
        let mut steps: Vec<[f64; 3]> = Vec::new();
        let mut run = 0;
        let mut start = [0.; 3];
        for col in &self.columns {
            if col[3] < 3 {
                run = 0;
                continue;
            }
            let px = [0, 1, 2].map(|c| col[c] as f64 / col[3] as f64);
            if run == 0 || (0..3).any(|c| (px[c] - start[c]).abs() > 2.5) {
                start = px;
                run = 0;
            }
            run += 1;
            if run == 4
                && steps
                    .last()
                    .is_none_or(|last| (0..3).any(|c| (start[c] - last[c]).abs() > 3.))
            {
                steps.push(start);
            }
        }
        // 全幅伝送では白の外にも黒い余白が届く。端の余白を一つ外す。
        if steps.len() > 4
            && [steps[0], *steps.last().unwrap()]
                .iter()
                .all(|rgb| rgb.iter().all(|v| *v < 18.))
        {
            if steps[1].iter().sum::<f64>() > steps[steps.len() - 2].iter().sum() {
                steps.remove(0);
            } else {
                steps.pop();
            }
        }
        if steps
            .first()
            .zip(steps.last())
            .is_some_and(|(a, b)| a.iter().sum::<f64>() > b.iter().sum())
        {
            steps.reverse();
        }
        if steps.len() < 4
            || steps[0].iter().any(|v| *v > 40.)
            || steps
                .windows(2)
                .any(|w| (0..3).any(|c| w[1][c] < w[0][c] - 3.))
        {
            return Err("黒から白へ並ぶグレーの階段を検出できません。測定行を合わせてください");
        }
        let white = *steps.last().unwrap();
        for c in 0..3 {
            let span = white[c] - steps[0][c];
            if span < 25.
                || (white.iter().all(|v| *v < 251.)
                    && steps.iter().any(|s| {
                        let normalized = [0, 1, 2]
                            .map(|k| (s[k] - steps[0][k]) / (white[k] - steps[0][k]).max(1.));
                        normalized.iter().any(|n| (n - normalized[c]).abs() > 0.16)
                    }))
            {
                return Err("グレー階段の色または明暗差を確認してください");
            }
            if white[c] < 252. && white[c] - steps[steps.len() - 2][c] < 3. {
                return Err("白とその手前の階調を区別できません");
            }
        }
        // 黒を固定し、全段の目標値への二乗誤差が最小になる倍率を色別に求める。
        // 白が飽和していれば先に下げ、内部の段の配置が見えるところで再測定する。
        let mut fitted = white;
        for c in 0..3 {
            if white[c] >= 251. {
                continue;
            }
            let black = steps[0][c];
            let mut xx = 0.;
            let mut xy = 0.;
            for (i, sample) in steps.iter().enumerate().skip(1) {
                let x = sample[c] - black;
                let y = (247. - black) * i as f64 / (steps.len() - 1) as f64;
                xx += x * x;
                xy += x * y;
            }
            let scale = (xy / xx).min((249. - black) / (white[c] - black));
            fitted[c] = 247. / scale;
        }
        Ok(fitted)
    }
}

fn percentile(hist: &[u32; 256], q: f64) -> f64 {
    let total: u32 = hist.iter().sum();
    let mut count = 0;
    for (i, n) in hist.iter().enumerate() {
        count += n;
        if count >= (total as f64 * q).ceil() as u32 {
            return i as f64;
        }
    }
    255.
}

// 等間隔のコードに乗るピークを探す。段数が足りず複数の白レベルが
// 同程度に説明できる場合、暗い場面をフルスケールに引き伸ばさない。
fn ladder_top(hist: &[u32; 256], bits: u8, quantized: bool) -> Result<f64, &'static str> {
    let levels = 1usize << bits;
    let total: u32 = hist.iter().sum();
    let mut peaks = Vec::new();
    for i in 0usize..256 {
        let lo = i.saturating_sub(2usize);
        let hi = (i + 2).min(255);
        if hist[i] >= (total / 1000).max(4)
            && (lo..=hi).all(|j| j == i || hist[j] < hist[i] || (j > i && hist[j] == hist[i]))
        {
            peaks.push(i as f64);
        }
    }
    let fail = "指定した深度の階調を特定できません。色数の多い場面で再実行してください";
    if peaks.len() < (levels * 3 / 4).max(5) || peaks.len() > levels + 2 {
        return Err(fail);
    }
    // 5bit伝送で5bitの格子を当てはめると、ADCの量子化そのものが
    // 全ピークを説明できる。未観測の白を外挿せず、上端付近まで観測できた場合に限る。
    if quantized && bits == 5 {
        let last = *peaks.last().unwrap();
        return if peaks.len() >= 28 && last >= 230. && peaks[0] <= 16. {
            Ok(last)
        } else {
            Err("RGB555では5bit階調と伝送の量子化を区別できません。RGB888で再実行してください")
        };
    }
    let mut best = (f64::INFINITY, 0.);
    let mut fits = Vec::new();
    for top in 64..=255 {
        let step = top as f64 / (levels - 1) as f64;
        let mut codes = vec![false; levels];
        let mut error = 0.;
        for &peak in &peaks {
            let code = (peak / step).round().clamp(0., (levels - 1) as f64) as usize;
            let ideal = step * code as f64;
            let predicted = if quantized {
                let n = (ideal as u8) >> 3;
                (n << 3 | n >> 2) as f64
            } else {
                ideal
            };
            error += (peak - predicted).powi(2);
            codes[code] = true;
        }
        if codes.iter().filter(|x| **x).count() < levels * 3 / 4 {
            continue;
        }
        let rms = (error / peaks.len() as f64).sqrt();
        fits.push((rms, top));
        if rms < best.0 {
            best = (rms, top as f64);
        }
    }
    let tolerance = (best.1 / (levels - 1) as f64 * 0.22).clamp(1.5, 5.);
    if best.0 > tolerance
        || fits
            .iter()
            .any(|&(err, top)| err <= best.0 + 0.6 && (top as f64 - best.1).abs() > 10.)
    {
        return Err(fail);
    }
    // ノイズの凸凹だけが格子状でも採用しない。画素自体がピークに集中すること。
    let radius = if quantized {
        1.
    } else {
        (best.1 / (levels - 1) as f64 * 0.18).clamp(1., 4.)
    };
    let supported: u64 = hist
        .iter()
        .enumerate()
        .filter(|(i, _)| peaks.iter().any(|v| (*i as f64 - *v).abs() <= radius))
        .map(|(_, n)| u64::from(*n))
        .sum();
    if supported * 5 < u64::from(total) * 4 {
        return Err(fail);
    }
    Ok(best.1.max(*peaks.last().unwrap()))
}

pub fn next(
    current: Gains,
    white: [f64; 3],
    method: Method,
    quantized: bool,
) -> Result<Gains, &'static str> {
    let mut result = current;
    for (c, value) in white.into_iter().enumerate() {
        if value < 12. {
            return Err("信号が弱すぎて測定できません");
        }
        let coarse = current.coarse[c];
        let coarse_gain = |n: u8| 0.5 + f64::from(n) / 10.;
        let fine_gain = |n: u8| 1. + f64::from(n) / 256.;
        let coarse_only = method == Method::Coarse;
        let low = if coarse_only {
            248. * coarse_gain(coarse) / coarse_gain(coarse.saturating_add(1)) - 3.
        } else if quantized {
            238.
        } else {
            242.
        };
        if (low..=250.).contains(&value) {
            continue;
        }
        let factor = if value >= 251. { 0.86 } else { 247. / value };
        let target = coarse_gain(coarse) * fine_gain(current.fine[c]) * factor;
        let mut best = (f64::INFINITY, coarse, current.fine[c]);
        for n in 0..=15 {
            let fine = if coarse_only {
                current.fine[c]
            } else {
                ((target / coarse_gain(n) - 1.) * 256.)
                    .round()
                    .clamp(0., 255.) as u8
            };
            let actual = coarse_gain(n) * fine_gain(fine);
            if coarse_only && actual > target + 0.0001 && value < 251. {
                continue;
            }
            let score = (actual - target).abs() + if n == coarse { 0. } else { 0.005 };
            if score < best.0 {
                best = (score, n, fine);
            }
        }
        if !best.0.is_finite() {
            return Err("粗ゲインの下限でも白レベルが高すぎます");
        }
        result.coarse[c] = best.1;
        result.fine[c] = best.2;
        if (best.1, best.2) == (coarse, current.fine[c]) {
            if coarse_only && value < 251. && coarse < 15 {
                continue;
            }
            return Err("ゲインの調整範囲で目標に届きません");
        }
    }
    Ok(result)
}

#[derive(Clone, Copy)]
enum Action {
    Calibration,
    Sweep,
    Auto(Option<[usize; 2]>),
    Motion,
    White(Option<[usize; 2]>, bool),
    Estimate,
    Trial(Gains),
}
pub struct Run {
    manual: Option<Gains>,
    applied: bool,
    before: Option<crate::gain_hist::Measurement>,
    restoring: Option<String>,
    pub mac: [u8; 6],
    pub ip: IpAddr,
    pub port: profiles::Port,
    pub profile: String,
    pub mode: p::Mode,
    pub initial: Gains,
    pub trial: Gains,
    pub options: Options,
    pub attempts: u8,
    pub stable: bool,
    white: Option<crate::white_gain::Search>,
    auto: Option<crate::gain_hist::auto::Search>,
    motion: Option<crate::gain_hist::motion::Search>,
    motion_before: Option<(Gains, crate::gain_hist::Bins)>,
    reading_initial: bool,
    sweep: bool,
    pub deadline: Instant,
    pub retry_at: Instant,
}

impl Run {
    fn uses_histogram(&self) -> bool {
        self.manual.is_some()
            || self.motion.is_some()
            || self.auto.is_some()
            || self.white.is_some() || self.sweep
    }
    pub(crate) fn preview(&self) -> bool {
        if self.restoring.is_some() {
            return false;
        }
        if self.manual.is_some() || !self.uses_histogram() {
            return self.applied;
        }
        self.white.as_ref().is_some_and(|s| s.preview())
            || self.auto.as_ref().is_some_and(|s| s.preview())
            || self.motion.as_ref().is_some_and(|s| s.preview())
    }
}

pub const TIMEOUT: Duration = Duration::from_secs(16);
// 観測の打ち切りは motion::LIMIT が先に働く。ここは映像や設定応答が途絶えたとき用。
const MOTION_TIMEOUT: Duration = Duration::from_secs(60);

use crate::gain_hist::Destination;

#[derive(Clone, Copy)]
enum PreviewChoice {
    Save,
    Revert,
    Stay,
}

impl crate::Session {
    fn request_gain_exit(&mut self, destination: Destination) {
        if self.gain_run.as_ref().is_some_and(Run::preview) {
            self.gain_sweep.pending_exit = Some(destination);
            return;
        }
        match destination {
            Destination::Tab(tab) if self.gain_run.is_none() => self.gain_sweep.tab = tab,
            Destination::Tab(_) => {}
            Destination::Close => {
                self.gain_sweep.open = false;
                self.gain_sweep.live.clear_frame();
                self.stop_chart();
            }
        }
    }

    fn resolve_gain_exit(&mut self, choice: PreviewChoice) {
        let Some(destination) = self.gain_sweep.pending_exit.take() else { return };
        if !self.gain_run.as_ref().is_some_and(Run::preview) {
            return;
        }
        match choice {
            PreviewChoice::Save => self.accept_gain(),
            PreviewChoice::Revert => self.cancel_gain(),
            PreviewChoice::Stay => return,
        }
        self.request_gain_exit(destination);
    }

    pub(crate) fn histogram_window(&mut self, ctx: &eframe::egui::Context) {
        use eframe::egui;
        if !self.gain_sweep.open {
            return;
        }
        let mut open = true;
        egui::Window::new("ゲイン調整とRGBヒストグラム")
            .open(&mut open)
            .default_width(720.)
            .default_height(780.)
            .show(ctx, |ui| self.chart_controls(ui));
        if !open {
            self.request_gain_exit(Destination::Close);
        }
        if self.gain_sweep.pending_exit.is_some() {
            let modal = egui::Modal::new(egui::Id::new("gain_preview_exit")).show(ctx, |ui| {
                ui.set_width(320.);
                ui.heading("調整結果を保存しますか？");
                ui.label("現在のゲインは試し表示中です。");
                ui.add_space(8.);
                ui.horizontal_wrapped(|ui| {
                    if ui.button("採用して保存").clicked() {
                        Some(PreviewChoice::Save)
                    } else if ui.button("元に戻す").clicked() {
                        Some(PreviewChoice::Revert)
                    } else if ui.button("キャンセル").clicked() {
                        Some(PreviewChoice::Stay)
                    } else {
                        None
                    }
                }).inner
            });
            if let Some(choice) = modal.inner {
                self.resolve_gain_exit(choice);
            } else if modal.should_close() {
                self.resolve_gain_exit(PreviewChoice::Stay);
            }
        }
    }

    fn auto_controls(&mut self, ui: &mut eframe::egui::Ui) {
        use crate::gain_hist::Depth;
        let profile = self.base_profile().map(|p| p.key);
        let sweep = &mut self.gain_sweep;
        ui.horizontal_wrapped(|ui| {
            ui.strong("調整方式");
            ui.radio_value(&mut sweep.protect, false, "階調に合わせる");
            ui.radio_value(&mut sweep.protect, true, "白飛びを防ぐ");
        });
        if !sweep.protect {
            ui.horizontal_wrapped(|ui| {
                ui.label("測り方");
                ui.radio_value(&mut sweep.still, false, "動く画面");
                ui.radio_value(&mut sweep.still, true, "静止画で精密に");
            });
            if let Some(depth) = sweep.live.depth {
                if sweep.still {
                    ui.label(format!("白と多くの色を含む静止画で、各色{}階調の山を黄色の点線に近づけます。", depth.max_code() + 1));
                } else {
                    ui.label(format!("ゲームのデモなど、色数の多い画面を流したまま観測し、各色{}階調の間隔から白の位置を求めます。静止画でも使えます。", depth.max_code() + 1));
                }
                if depth == Depth::Three {
                    ui.small("青だけ4階調の場合は、山の並びから判別できるときに対応します。");
                }
                if depth == Depth::Six {
                    ui.small(
                        "6bitでは山の間隔が約4しかないため、ノイズで判別できない場合があります。",
                    );
                }
            } else {
                ui.label("ヒストグラムの上で階調深度を選んでください。不明な場合は「白飛びを防ぐ」を使えます。");
            }
        } else {
            ui.label("フルカラーなど、階調数を問わず使えます。白い面を含む静止画で明部の色の差を確認します。");
        }
        if profile == Some("msx") && !sweep.protect {
            ui.small("MSX1など、等間隔の階調を持たない映像では「白飛びを防ぐ」を選んでください。");
        }
        let motion = !sweep.protect && !sweep.still;
        // 動く画面では同じ位置に白が留まらないので、ルーペのAは使わない
        let marker = self.loupe.white_point().ok().filter(|_| !motion);
        if marker.is_none() {
            sweep.marker = false;
        }
        if !motion { ui.horizontal_wrapped(|ui| {
            ui.add_enabled(
                marker.is_some(),
                eframe::egui::Checkbox::new(&mut sweep.marker, "ルーペのAを基準の白にする"),
            );
            if !sweep.marker {
                ui.small("白は画面全体から自動検出します。");
            }
        }); }
        let point = marker.filter(|_| sweep.marker);
        if !sweep.protect || point.is_none() {
            sweep.full_white = false;
        }
        let full = if sweep.protect && point.is_some() {
            ui.checkbox(
                &mut sweep.full_white,
                "Aの白を255に近づける（明部に余裕を残さない）",
            );
            sweep.full_white
        } else {
            false
        };
        if sweep.protect && !full {
            ui.small("白の目標は250～253です。明部の差を残すため、さらに抑えることがあります。");
        }
        let ready = sweep.protect || sweep.live.depth.is_some();
        let action = if sweep.protect {
            Action::White(point, !full)
        } else if motion {
            Action::Motion
        } else {
            Action::Auto(point)
        };
        if ui
            .add_enabled(ready, eframe::egui::Button::new("自動調整を開始"))
            .clicked()
        {
            self.chart_start(action);
        }
        ui.small("調整後はスライダーで微調整し、「採用して保存」で確定できます。");
        ui.collapsing(
            "その他の調整方法（テストパターン・動画など）",
            |ui| self.calibration_ui(ui),
        );
    }

    fn sweep_controls(&mut self, ui: &mut eframe::egui::Ui, analysis: bool) {
        use crate::gain_hist::Axis;
        let axis = if analysis {
            self.gain_sweep.analysis_axis.get_or_insert(Axis::Matched)
        } else {
            &mut self.gain_sweep.axis
        };
        ui.horizontal_wrapped(|ui| {
            ui.label("変える項目");
            ui.radio_value(axis, Axis::Coarse, "粗ゲイン");
            ui.radio_value(axis, Axis::Fine, "細ゲイン");
            if analysis {
                ui.radio_value(axis, Axis::Matched, "粗・細の組み合わせ");
            }
        });
        ui.label(match *axis {
            Axis::Coarse => "細ゲインを固定し、現在の粗ゲインから上下3段まで、1刻みで最大7通り測ります。",
            Axis::Fine => "粗ゲインを固定し、現在の細ゲインから上下24まで、8刻みで最大7通り測ります。",
            Axis::Matched => "総合ゲインの計算値を現在の値に近づけて、粗・細の配分だけを変えます。明部の山の重なりと、同じ画素の時間的な揺れを見比べられます。",
        });
        if analysis && *axis != Axis::Matched {
            ui.small("右端の255に複数の山が集まると、明るい色の差が失われている可能性があります。");
        }
        if ui
            .button(if analysis {
                "ヒストグラムを測定"
            } else {
                "ゲイン候補を測定"
            })
            .clicked()
        {
            self.chart_start(Action::Sweep)
        }
    }
    fn chart_controls(&mut self, ui: &mut eframe::egui::Ui) {
        use crate::gain_hist::Tab;
        let idle = self.gain_run.is_none();
        let analog = matches!(
            self.input_port,
            profiles::Port::Rgb15 | profiles::Port::Rgb21
        );
        if !analog {
            self.manual_gain_ui(ui);
            return;
        }
        let preview = self.gain_run.as_ref().is_some_and(Run::preview);
        ui.add_enabled_ui(idle || preview, |ui| {
            ui.horizontal_wrapped(|ui| {
                for (tab, label) in [
                    (Tab::Adjust, "ゲイン調整"),
                    (Tab::Manual, "チャート調整"),
                    (Tab::Analysis, "測定・分析"),
                ] {
                    let selected = self.gain_sweep.tab == tab;
                    if ui.selectable_label(selected, label).clicked() && !selected {
                        self.request_gain_exit(Destination::Tab(tab));
                    }
                }
            });
        });
        ui.separator();
        let tab = self.gain_sweep.tab;
        let pinned = tab == Tab::Adjust && ui.available_height() >= 480.;
        if pinned {
            self.gain_sweep.live.show(ui, &self.shared, idle);
            ui.separator();
        }
        eframe::egui::ScrollArea::vertical()
            .id_salt(("gain_controls", tab as u8))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if tab == Tab::Adjust && !pinned {
                    self.gain_sweep.live.show(ui, &self.shared, idle);
                    ui.separator();
                }
                self.gain_controls_body(ui);
            });
    }

    fn gain_controls_body(&mut self, ui: &mut eframe::egui::Ui) {
        use crate::gain_hist::Tab;
        let tab = self.gain_sweep.tab;
        let idle = self.gain_run.is_none();
        if tab == Tab::Adjust {
            if idle {
                ui.strong("自動調整");
                ui.small("先にドットクロックと位相を合わせ、伝送形式をRGB888にしてください。");
                self.auto_controls(ui);
            }
            let preview = self.gain_run.as_ref().is_some_and(Run::preview);
            if self.gain_sweep.result_tab == Some(tab) {
                self.gain_result_controls(ui, !preview);
            }
            ui.separator();
            ui.strong("直接調整");
            if self.gain_run.is_none() {
                ui.small("スライダー、数値入力、±ボタンの変更はすぐに反映・保存されます。");
            }
            self.manual_gain_ui(ui);
            if preview && self.gain_run.is_some() {
                ui.label(&self.gain_message);
            }
            if self.gain_sweep.result_tab == Some(tab) && self.gain_sweep.has_chart() {
                ui.collapsing("測定時のヒストグラムを確認", |ui| self.gain_sweep.chart(ui, false));
            }
            return;
        }
        if idle {
            ui.small("先に「同期の調整」でドットクロックと位相を合わせ、RGB888で静止画を表示してください。");
            match tab {
                Tab::Adjust => unreachable!(),
                Tab::Manual => {
                    ui.strong("RGBごとに、階調を残せるゲインを選ぶ");
                    ui.label("現在の設定と、ゲインを上下させた設定の分布を並べます。測定後に各色の行を選び、実際の映像で確認できます。");
                    if self.gain_sweep.result_tab == Some(tab)
                        && self.gain_sweep.selection().is_some()
                    {
                        ui.collapsing("条件を変えて測り直す", |ui| {
                            self.sweep_controls(ui, false)
                        });
                    } else {
                        self.sweep_controls(ui, false);
                    }
                }
                Tab::Analysis => {
                    ui.strong("ゲインを変えると、階調の山はどう動くか");
                    ui.label("測定後は元のゲインに戻ります。行を選ぶと、開始時の分布に重ねて確認できます。");
                    self.sweep_controls(ui, true);
                    ui.collapsing("実験用の測定", |ui| {
                        ui.label("5bit映像で1色だけ最大階調が欠けている場合に白を推定します。白飛びは確認できないため、結果は保存せず元に戻します。");
                        if ui.button("5bitの最大階調を推定して測定").clicked() {
                            self.chart_start(Action::Estimate)
                        }
                    });
                }
            }
        }
        if self.gain_sweep.result_tab != Some(tab) {
            return;
        }
        self.gain_result_controls(ui, true);
        if idle && let Some(g) = self.gain_sweep.selection() {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("選択中（RGB）　粗 {:?}　細 {:?}", g.coarse, g.fine));
                if tab == Tab::Analysis {
                    if ui.button("選択をチャート調整に引き継ぐ").clicked() {
                        self.gain_sweep.transfer_to_manual();
                    }
                } else if ui.button("選択したゲインで試し表示").clicked() {
                    self.chart_start(Action::Trial(g))
                }
            });
        }
        self.gain_sweep.chart(ui, self.gain_run.is_none());
    }
    fn gain_result_controls(&mut self, ui: &mut eframe::egui::Ui, show_message: bool) {
        ui.separator();
        if let Some(run) = &self.gain_run {
            if run.preview() {
                use eframe::egui;
                let gold = egui::Color32::from_rgb(255, 211, 96);
                egui::Frame::group(ui.style()).stroke(egui::Stroke::new(1., gold)).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    if self.gain_sweep.tab == crate::gain_hist::Tab::Adjust {
                        ui.colored_label(gold, "自動調整が完了しました（未保存）");
                        ui.label("映像を確認し、必要に応じて下のスライダーで微調整してください。");
                    } else {
                        ui.colored_label(gold, "選択したゲインを試し表示中です（未保存）");
                    }
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("採用して保存").clicked() {
                            self.accept_gain();
                        } else if ui.button("元に戻す").clicked() {
                            self.cancel_gain();
                        }
                    });
                });
            } else if run.restoring.is_none()
                && !self.gain_sweep.restoring
                && ui.button("中止して元に戻す").clicked()
            {
                self.stop_chart();
            }
        }
        if show_message && !self.gain_message.is_empty() {
            ui.label(&self.gain_message);
        }
    }

    pub(crate) fn adjust_preview(&mut self, gains: Gains) {
        let Some(run) = self.gain_run.as_mut().filter(|r| r.preview()) else { return };
        run.trial = gains;
        *self.shared.gain_write.lock().unwrap() = Some((run.mac, gains));
        self.shared.gain_pending.store(true, std::sync::atomic::Ordering::Release);
        self.gain_sweep.clear_chart();
        self.gain_message = format!("微調整中（未保存）　粗 {:?}　細 {:?}", gains.coarse, gains.fine);
    }

    fn accept_gain(&mut self) {
        if !self.gain_run.as_ref().is_some_and(Run::preview) {
            return;
        }
        let run = self.gain_run.take().unwrap();
        let regs = run.trial.regs();
        for (key, value) in regs {
            self.set_tune_mirror(key, value);
        }
        self.remember_user_regs(&regs);
        self.mark_settings_dirty();
        self.gain_message = format!(
            "保存しました　粗 {:?}　細 {:?}",
            run.trial.coarse, run.trial.fine
        );
    }
    fn chart_start(&mut self, action: Action) {
        if self.gain_run.is_some() {
            return;
        }
        if !matches!(action, Action::Trial(_)) {
            self.gain_sweep.clear_chart();
        }
        self.gain_sweep.result_tab = Some(self.gain_sweep.tab);
        if let Err(reason) = self.begin_gain(action) {
            self.gain_message = reason.into();
        }
    }
    fn stop_chart(&mut self) {
        let Some(run) = self.gain_run.as_ref() else {
            return;
        };
        if run.sweep && !self.gain_sweep.restoring {
            self.abort_sweep()
        } else if !run.sweep && run.restoring.is_none() {
            self.cancel_gain()
        }
    }

    fn abort_sweep(&mut self) {
        let Some(mut run) = self.gain_run.take() else {
            return;
        };
        if run.reading_initial {
            self.stop_sampling();
            self.gain_message = "測定を中止しました。".into();
            return;
        }
        self.gain_sweep.clear_partial();
        self.gain_sweep.restoring = true;
        run.trial = run.initial;
        run.deadline = Instant::now() + TIMEOUT;
        run.retry_at = Instant::now() + Duration::from_secs(1);
        self.gain_window(&run);
        self.gain_run = Some(run);
        self.gain_message = "測定を中止し、開始時のゲインに戻しています…".into();
    }

    pub(crate) fn gain_summary_ui(&mut self, ui: &mut eframe::egui::Ui) {
        use eframe::egui;
        let mut g = Gains {
            coarse: [self.tune_coarse_r, self.tune_coarse_g, self.tune_coarse_b].map(|v| v as u8),
            fine: [self.tune_gain_r, self.tune_gain_g, self.tune_gain_b].map(|v| v as u8),
        };
        if let Some(run) = &self.gain_run {
            if run.preview() {
                ui.label("試し表示中（未保存）");
                g = run.trial;
            } else {
                ui.label("測定中（設定値を表示）");
            }
        }
        egui::Grid::new("gain_summary")
            .min_col_width(34.)
            .spacing([12., 3.])
            .show(ui, |ui| {
                ui.label("");
                for c in ["R", "G", "B"] {
                    ui.monospace(format!("{c:>3}"));
                }
                ui.end_row();
                for (label, values) in [("粗ゲイン", g.coarse), ("細ゲイン", g.fine)] {
                    ui.label(label);
                    for v in values {
                        ui.monospace(format!("{v:>3}"));
                    }
                    ui.end_row();
                }
            });
        if ui.button("ゲイン調整を開く…").clicked() {
            self.gain_sweep.open = true;
        }
        if !self.gain_sweep.open
            && self.gain_sweep.result_tab.is_some()
            && !self.gain_message.is_empty()
        {
            ui.label(&self.gain_message);
        }
    }

    pub(crate) fn calibration_ui(&mut self, ui: &mut eframe::egui::Ui) {
        use eframe::egui;
        ui.small("ここでは調整結果を数値で表示します。ルーペのAは使いません。");
        ui.label(format!(
            "入力{} · {}",
            self.input_port.number(),
            self.profile_label(&self.source_profile)
        ));
        ui.add_enabled_ui(self.gain_run.is_none(), |ui| {
            let options = &mut self.gain_options;
            ui.horizontal_wrapped(|ui| {
                for (method, label) in [(Method::Ramp,"グレー階段"), (Method::Palette,"動画から推定"),
                    (Method::Highlight,"白のピークを約247に調整"), (Method::Coarse,"白画面・粗ゲイン")] {
                    ui.selectable_value(&mut options.method, method, label);
                }
            });
            match options.method {
                Method::Ramp => {
                    ui.label("横に黒から白まで等間隔で並ぶグレー階段を表示し、その帯を通る測定行を指定してください。");
                    ui.add(egui::Slider::new(&mut options.row, 0..=100).text("受信ライン位置 (%)"));
                }
                Method::Palette => {
                    ui.label("各色の階調が多く出る場面を流してください。約60フレームずつ観測します。5bit推定はRGB888を推奨。");
                    ui.horizontal(|ui| {
                        for bits in [3,4,5] { ui.selectable_value(&mut options.bits, bits, format!("{bits} bit/色")); }
                    });
                }
                Method::Highlight => { ui.label("白のある画面を維持してください。各色の白に余裕を残します。RGB888伝送を推奨。"); }
                Method::Coarse => { ui.label("白一色を表示してください。プロファイル既定の粗ゲインから開始し、細ゲインは現在値を使います。"); }
            }
            if ui.button("選択した方法で調整").clicked() {
                if let Err(reason) = self.start_gain() { self.gain_message = reason.into(); }
            }
        });
    }

    fn gain_window(&self, run: &Run) {
        use std::sync::atomic::Ordering;
        let mut capture = Capture::new(run.ip, &run.mode, run.options, run.trial, Instant::now());
        capture.read_initial = run.reading_initial;
        capture.motion = run
            .motion
            .as_ref()
            .filter(|_| run.restoring.is_none())
            .map(|s| crate::gain_hist::motion::Stats::new(s.depth));
        capture.histogram = (run.uses_histogram() && capture.motion.is_none()).then(|| {
            let mut m = crate::gain_hist::Measurement::default();
            m.calibration = run.auto.is_some() || run.white.is_some();
            m.point = run
                .auto
                .as_ref()
                .and_then(|a| a.point)
                .or_else(|| run.white.as_ref().and_then(|w| w.point));
            m
        });
        capture.points = run
            .white
            .as_ref()
            .map(|s| crate::white_gain::Samples::new(s.point));
        *self.shared.gain_capture.lock().unwrap() = Some(capture);
        self.shared.gain_sampling.store(true, Ordering::Relaxed);
        if !run.reading_initial {
            *self.shared.gain_write.lock().unwrap() = Some((run.mac, run.trial));
            self.shared.gain_pending.store(true, Ordering::Release);
        }
        self.shared
            .config_get_queue
            .lock()
            .unwrap()
            .extend(profiles::GAIN_KEYS);
    }

    fn start_gain(&mut self) -> Result<(), &'static str> {
        self.gain_sweep.result_tab = Some(self.gain_sweep.tab);
        self.begin_gain(Action::Calibration)
    }

    fn begin_gain(&mut self, action: Action) -> Result<(), &'static str> {
        if self.dot_scanning() { return Err("復元スキャンの終了を待ってください。"); }
        let points = match action {
            Action::Auto(p) => p,
            Action::White(p, _) => p,
            _ => None,
        };
        let auto = match action {
            Action::Auto(_) => {
                let depth = self.gain_sweep.live.depth.ok_or("階調ガイドで階調深度を選択してください")?;
                Some(crate::gain_hist::auto::Search::at_depth(points, depth))
            }
            Action::Estimate => Some(crate::gain_hist::auto::Search::experiment()),
            _ => None,
        };
        let motion = match action {
            Action::Motion => {
                let depth = self.gain_sweep.live.depth.ok_or("階調ガイドで階調深度を選択してください")?;
                Some(crate::gain_hist::motion::Search::new(depth))
            }
            _ => None,
        };
        let sweep = matches!(action, Action::Sweep);
        let manual = if let Action::Trial(g) = action {
            Some(g)
        } else {
            None
        };
        let mac = self.claimed().ok_or("接続中の基板がありません")?;
        if *self.shared.link.lock().unwrap() != crate::link::State::Live
            || self.mode_switch.blanking()
        {
            return Err("映像が安定してから開始してください");
        }
        let ip = self
            .shared
            .boards
            .lock()
            .unwrap()
            .get(&mac)
            .and_then(|b| b.addr.parse().ok())
            .ok_or("映像の送信元を確認できません")?;
        let mode = self
            .shared
            .mode
            .lock()
            .unwrap()
            .clone()
            .ok_or("映像モードが不明です")?;
        if !matches!(action, Action::Calibration) && mode.pixfmt != p::PIXFMT_RGB888 {
            return Err("通信の伝送形式をRGB888にしてください");
        }
        if !matches!(mode.pixfmt, p::PIXFMT_RGB555 | p::PIXFMT_RGB888) {
            return Err("RGB555 または RGB888 の伝送が必要です");
        }
        let profile = self.regs_profile().ok_or("入力設定が不明です")?;
        let original = Gains::read(&self.input_regs_with_overrides(profile))
            .ok_or("現在のゲインが不明です")?;
        let mut trial = original;
        if matches!(action, Action::Calibration) && self.gain_options.method == Method::Coarse {
            trial.coarse = Gains::read(&self.input_regs_for_board(profile))
                .ok_or("既定ゲインが不明です")?
                .coarse;
        }
        if manual.is_none() {
            self.gain_sweep.clear_partial();
            self.gain_sweep.clear_chart();
        }
        let run = Run {
            manual,
            applied: false,
            before: None,
            restoring: None,
            mac,
            ip,
            port: self.input_port,
            profile: self.source_profile.clone(),
            mode,
            initial: original,
            trial,
            options: self.gain_options,
            attempts: 0,
            stable: false,
            reading_initial: !matches!(action, Action::Calibration),
            sweep,
            white: if let Action::White(point, protect) = action {
                let mut search = crate::white_gain::Search::new(point);
                search.protect = protect;
                Some(search)
            } else {
                None
            },
            auto,
            deadline: Instant::now() + if motion.is_some() { MOTION_TIMEOUT } else { TIMEOUT },
            motion,
            motion_before: None,
            retry_at: Instant::now() + Duration::from_secs(1),
        };
        self.gain_window(&run);
        self.gain_run = Some(run);
        self.gain_message = "測定中…".into();
        Ok(())
    }

    fn stop_sampling(&self) {
        self.shared
            .gain_sampling
            .store(false, std::sync::atomic::Ordering::Relaxed);
        *self.shared.gain_capture.lock().unwrap() = None;
    }

    pub(crate) fn cancel_gain(&mut self) {
        self.gain_sweep.pending_exit = None;
        let Some(run) = self.gain_run.take() else {
            return;
        };
        self.stop_sampling();
        if run.sweep {
            self.gain_sweep.clear_partial();
        }
        if run.reading_initial {
            self.gain_message = "測定を中止しました。".into();
            return;
        }
        *self.shared.gain_write.lock().unwrap() = if self.claimed() == Some(run.mac)
            && self.input_port == run.port
            && self.source_profile == run.profile
        {
            Some((run.mac, run.initial))
        } else {
            None
        };
        self.shared
            .gain_pending
            .store(true, std::sync::atomic::Ordering::Release);
        self.gain_message = "校正を中止しました。保存値を維持します。".into();
    }

    /// 貯まった分布を見て、観測を続けるか、ゲインを変えるか、終えるかを決める。
    fn tick_motion(&mut self) {
        use crate::gain_hist::motion::Step;
        let (snapshot, applied) = {
            let mut slot = self.shared.gain_capture.lock().unwrap();
            let Some(capture) = slot.as_mut() else { return };
            let Some(snapshot) = capture.motion.as_mut().and_then(|m| m.due()) else { return };
            (snapshot, Gains::read(&capture.expected).expect("five gain registers"))
        };
        let Some(mut run) = self.gain_run.take() else { return };
        if run.reading_initial {
            run.initial = applied;
            run.trial = applied;
            run.motion_before = Some((applied, snapshot.bins));
        }
        match run.motion.as_mut().unwrap().step(&mut run.trial, &snapshot) {
            Step::Wait(message) => {
                self.gain_message = message;
                self.gain_run = Some(run);
                return;
            }
            Step::Change(message) => {
                run.reading_initial = false;
                run.deadline = Instant::now() + MOTION_TIMEOUT;
                self.gain_message = message;
            }
            Step::Done(message) => {
                self.stop_sampling();
                if let Some(before) = run.motion_before.take() {
                    self.gain_sweep.compare_distributions(before, (run.trial, snapshot.bins));
                }
                self.gain_message =
                    format!("{message}\n粗 {:?}　細 {:?}", run.trial.coarse, run.trial.fine);
                self.gain_run = Some(run);
                return;
            }
            Step::Fail(reason) if run.reading_initial => {
                self.stop_sampling();
                self.gain_message = format!("調整中止：{reason}\nゲインは変更していません。");
                return;
            }
            Step::Fail(reason) => {
                run.restoring = Some(format!("調整中止：{reason}"));
                run.trial = run.initial;
                run.deadline = Instant::now() + TIMEOUT;
                self.gain_message = "開始時のゲインに戻しています…".into();
            }
        }
        run.retry_at = Instant::now() + Duration::from_secs(1);
        self.gain_window(&run);
        self.gain_run = Some(run);
    }

    pub(crate) fn tick_gain(&mut self, ctx: &eframe::egui::Context) {
        let Some(run) = &self.gain_run else { return };
        ctx.request_repaint_after(Duration::from_millis(100));
        let same_mode = self.shared.mode.lock().unwrap().as_ref().is_some_and(|m| {
            (m.mode_id, m.pixfmt, m.hactive, m.vactive, m.htotal)
                == (
                    run.mode.mode_id,
                    run.mode.pixfmt,
                    run.mode.hactive,
                    run.mode.vactive,
                    run.mode.htotal,
                )
        });
        if self.claimed() != Some(run.mac)
            || self.source_profile != run.profile
            || self.input_port != run.port
            || !same_mode
            || *self.shared.link.lock().unwrap() != crate::link::State::Live
            || (!run.preview() && Instant::now() >= run.deadline)
        {
            self.cancel_gain();
            self.gain_message = "映像・設定応答の途絶または入力変更で中止しました。".into();
            return;
        }
        if run.preview() {
            return;
        }
        let run_motion = run.motion.is_some() && run.restoring.is_none();
        if Instant::now() >= run.retry_at {
            let missing: Vec<u16> = self
                .shared
                .gain_capture
                .lock()
                .unwrap()
                .as_ref()
                .map(|c| {
                    c.expected
                        .iter()
                        .zip(c.confirmed)
                        .filter_map(|(&(k, _), ok)| (!ok).then_some(k))
                        .collect()
                })
                .unwrap_or_default();
            if !missing.is_empty() {
                if !run.reading_initial {
                    *self.shared.gain_write.lock().unwrap() = Some((run.mac, run.trial));
                    self.shared
                        .gain_pending
                        .store(true, std::sync::atomic::Ordering::Release);
                }
                self.shared.config_get_queue.lock().unwrap().extend(missing);
            }
            self.gain_run.as_mut().unwrap().retry_at = Instant::now() + Duration::from_secs(1);
        }
        if run_motion {
            self.tick_motion();
            return;
        }
        let capture = {
            let mut slot = self.shared.gain_capture.lock().unwrap();
            if !slot.as_ref().is_some_and(Capture::ready) {
                return;
            }
            slot.take().unwrap()
        };
        let mut capture = capture;
        let mut hist_data = capture.histogram.take();
        if let Some(run) = self.gain_run.as_mut() {
            if let Some(result) = run.restoring.take() {
                self.gain_run = None;
                self.stop_sampling();
                self.gain_message = format!("{result}\n開始時のゲインに戻したことを確認しました。");
                return;
            }
            if let Some(target) = run.manual {
                if run.reading_initial {
                    let mut run = self.gain_run.take().unwrap();
                    run.initial = Gains::read(&capture.expected).unwrap();
                    run.reading_initial = false;
                    run.trial = target;
                    run.deadline = Instant::now() + TIMEOUT;
                    run.retry_at = Instant::now() + Duration::from_secs(1);
                    self.gain_window(&run);
                    self.gain_run = Some(run);
                } else {
                    run.applied = true;
                    self.stop_sampling();
                    self.gain_message = format!(
                        "手動で試し表示中（未保存）　粗 {:?}　細 {:?}",
                        target.coarse, target.fine
                    );
                }
                return;
            }
        }
        if capture.points.is_none()
            && let Some(hist) = hist_data.take()
        {
            let mut run = self.gain_run.take().unwrap();
            if let Some(search) = run.auto.as_mut() {
                if run.reading_initial {
                    run.initial = Gains::read(&capture.expected).expect("five gain registers");
                }
                let experiment = search.is_experiment();
                let result = search.step(&mut run.trial, &hist);
                let finished = search.preview();
                if run.reading_initial {
                    if result.is_ok() {
                        run.before = Some(hist);
                    } else {
                        self.gain_sweep.show_current(run.initial, hist);
                    }
                } else if finished {
                    if let Some(before) = run.before.take() {
                        if let Err(reason) = self
                            .gain_sweep
                            .compare_result((run.initial, before), (run.trial, hist))
                        {
                            self.gain_run = Some(run);
                            self.cancel_gain();
                            self.gain_message = reason.into();
                            return;
                        }
                    }
                }
                match result {
                    Err(reason) if run.reading_initial => {
                        self.stop_sampling();
                        self.gain_message =
                            format!("調整中止：{reason}\nゲインは変更していません。");
                        return;
                    }
                    Err(reason) => run.restoring = Some(format!("測定中止：{reason}")),
                    Ok(message) if experiment && finished => run.restoring = Some(message),
                    Ok(message) => self.gain_message = message,
                }
                run.reading_initial = false;
                if run.restoring.is_some() {
                    run.trial = run.initial;
                    self.gain_message = "開始時のゲインに戻しています…".into();
                }
                if run.preview() {
                    self.stop_sampling()
                } else {
                    run.deadline = Instant::now() + TIMEOUT;
                    run.retry_at = Instant::now() + Duration::from_secs(1);
                    self.gain_window(&run);
                }
                self.gain_run = Some(run);
                return;
            }
            if self.gain_sweep.restoring {
                self.stop_sampling();
                self.gain_sweep.restoring = false;
                self.gain_message = match self.gain_sweep.finish() {
                    Ok(()) => "測定完了。開始時のゲインに戻したことを確認しました。".into(),
                    Err(reason) => reason.into(),
                };
                return;
            }
            if run.reading_initial {
                run.initial = Gains::read(&capture.expected).expect("five gain registers");
                run.trial = run.initial;
                run.reading_initial = false;
                self.gain_sweep.start(run.initial);
            }
            if let Some(next) = self.gain_sweep.record(run.trial, hist) {
                run.trial = next;
                self.gain_message = format!(
                    "{}　次の粗 {:?}　細 {:?}",
                    self.gain_sweep.progress(),
                    next.coarse,
                    next.fine
                );
            } else {
                self.gain_sweep.restoring = true;
                run.trial = run.initial;
                self.gain_message = "開始時のゲインに戻しています…".into();
            }
            run.deadline = Instant::now() + TIMEOUT;
            run.retry_at = Instant::now() + Duration::from_secs(1);
            self.gain_window(&run);
            self.gain_run = Some(run);
            return;
        }
        if let Some(samples) = capture.points.as_ref() {
            let mut run = self.gain_run.take().unwrap();
            let hist = hist_data.as_ref().unwrap();
            let search = run.white.as_mut().unwrap();
            let label = if search.point.is_some() {
                "A"
            } else {
                "検出した白"
            };
            let measured = if search.point.is_none() {
                crate::gain_hist::auto::Search::white_sample(hist, &mut search.positions)
            } else {
                let check = if run.reading_initial {
                    crate::gain_hist::auto::Search::check_marker(hist, search.point)
                } else {
                    Ok(())
                };
                check.and_then(|_| samples.white().map_err(str::to_owned))
            };
            if run.reading_initial {
                run.initial = Gains::read(&capture.expected).unwrap();
                if let Err(reason) = &measured {
                    self.stop_sampling();
                    self.gain_sweep
                        .show_current(run.initial, hist_data.take().unwrap());
                    self.gain_message = format!("{reason}。ゲインは変更していません。");
                    return;
                }
                run.before = hist_data.take();
                run.trial = run.initial;
                run.reading_initial = false;
            }
            match measured
                .as_ref()
                .copied()
                .map_err(Clone::clone)
                .and_then(|a| search.step(run.trial, a, &samples.flat).map(|g| (g, a)))
            {
                Ok((gains, a)) => {
                    run.trial = gains;
                    if search.preview() {
                        self.stop_sampling();
                        if let (Some(before), Some(after)) = (run.before.take(), hist_data.take()) {
                            if let Err(reason) = self
                                .gain_sweep
                                .compare_result((run.initial, before), (run.trial, after))
                            {
                                self.gain_run = Some(run);
                                self.cancel_gain();
                                self.gain_message = reason.into();
                                return;
                            }
                        }
                        let detail = if run.trial == run.initial
                            && search.protect
                            && a.iter().all(|v| (250..=253).contains(v))
                        {
                            "現在の設定で白は目標範囲内です。明部の階調の重なりは検出されなかったため、ゲインを維持しました。"
                        } else if search.highlight_limited() {
                            "明部の階調を残すためゲインを抑えました。"
                        } else {
                            "比較した明部で階調の重なりは検出されませんでした。"
                        };
                        self.gain_message = format!(
                            "試し表示中　{label} {a:?}　全画面の平坦部 {}点を比較。{detail} 粗 {:?}　細 {:?}",
                            search.compared, gains.coarse, gains.fine
                        );
                    } else {
                        run.deadline = Instant::now() + TIMEOUT;
                        run.retry_at = Instant::now() + Duration::from_secs(1);
                        let stage = "白基準を調整中";
                        self.gain_window(&run);
                        self.gain_message = format!(
                            "{stage}　{label} {a:?}　次の粗 {:?}　細 {:?}",
                            gains.coarse, gains.fine
                        );
                    }
                    self.gain_run = Some(run);
                }
                Err(reason) => {
                    let levels = measured
                        .map(|a| format!("　試行時の白 {a:?}"))
                        .unwrap_or_default();
                    run.restoring = Some(format!("調整中止：{reason}。{levels}"));
                    run.trial = run.initial;
                    run.deadline = Instant::now() + TIMEOUT;
                    run.retry_at = Instant::now() + Duration::from_secs(1);
                    self.gain_window(&run);
                    self.gain_run = Some(run);
                    self.gain_message = "調整を中止し、開始時のゲインに戻しています…".into();
                }
            }
            return;
        }

        let run = self.gain_run.as_ref().unwrap();
        let result = capture.measure().and_then(|white| {
            next(
                run.trial,
                white,
                run.options.method,
                run.mode.pixfmt == p::PIXFMT_RGB555,
            )
            .map(|candidate| (white, candidate))
        });
        let (white, candidate) = match result {
            Ok(pair) => pair,
            Err(reason) => {
                self.cancel_gain();
                self.gain_message = format!("校正中止：{reason}。保存値を維持します。");
                return;
            }
        };
        if candidate == run.trial && run.stable {
            self.stop_sampling();
            self.gain_run.as_mut().unwrap().applied = true;
            self.gain_message = format!(
                "試し表示中（未保存）　調整基準 R/G/B {:.0}/{:.0}/{:.0}　粗 {:?}　細 {:?}",
                white[0], white[1], white[2], candidate.coarse, candidate.fine
            );
            return;
        }
        if run.attempts >= 12 {
            self.cancel_gain();
            self.gain_message = "測定値が収束しません。保存値を維持します。".into();
            return;
        }
        let mut run = self.gain_run.take().unwrap();
        run.stable = candidate == run.trial;
        run.trial = candidate;
        run.attempts += 1;
        run.deadline = Instant::now() + TIMEOUT;
        run.retry_at = Instant::now() + Duration::from_secs(1);
        self.gain_message = format!(
            "再測定 {}　調整基準 R/G/B {:.0}/{:.0}/{:.0}",
            run.attempts, white[0], white[1], white[2]
        );
        self.gain_window(&run);
        self.gain_run = Some(run);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(method: Method, bits: u8, format: u8, pixels: &[[u8; 3]]) -> Capture {
        let now = Instant::now();
        let mode = p::Mode {
            mode_id: 1,
            pixfmt: format,
            hactive: pixels.len() as u16,
            htotal: pixels.len() as u16,
            vactive: 8,
            vtotal: 10,
            mflags: 0,
            dotclk_hz: 0,
            hfreq_mhz_x1000: 0,
            vfreq_mhz_x1000: 0,
            frame_clocks: 0,
            frame_lines: 0,
            frame_vsyncs: 0,
            sys_clk_hz: 0,
            seq: 0,
        };
        let gains = Gains {
            coarse: [7; 3],
            fine: [40; 3],
        };
        let mut capture = Capture::new(
            "127.0.0.1".parse().unwrap(),
            &mode,
            Options {
                method,
                bits,
                row: 50,
            },
            gains,
            now,
        );
        let mut bytes = Vec::new();
        for &[r, g, b] in pixels {
            if format == p::PIXFMT_RGB555 {
                bytes.extend_from_slice(
                    &((u16::from(r >> 3) << 10) | (u16::from(g >> 3) << 5) | u16::from(b >> 3))
                        .to_le_bytes(),
                );
            } else {
                bytes.extend_from_slice(&[r, g, b]);
            }
        }
        let mut line = p::Line {
            frame: 0,
            seq: 0,
            flags: 1,
            line: 4,
            offset_px: 0,
            count_px: pixels.len() as u16,
            pixfmt: format,
            mode_id: 1,
            timestamp: 0,
            pixels: &bytes,
        };
        capture.feed(&line, now);
        assert_eq!(capture.samples, 0);
        for (key, val) in gains.regs() {
            capture.reply(key, val, now);
        }
        capture.feed(&line, now);
        assert_eq!(capture.samples, 0);
        for f in 0..61 {
            line.frame = f;
            capture.feed(&line, now + Duration::from_secs(1));
        }
        assert!(capture.ready());
        capture
    }

    #[test]
    fn all_palette_depths_fit_and_sparse_scenes_fail() {
        for bits in [3, 4, 5] {
            for fmt in [p::PIXFMT_RGB888, p::PIXFMT_RGB555] {
                let n = 1usize << bits;
                let pixels: Vec<_> = (0..n * 16)
                    .map(|x| [((x / 16) * 240 / (n - 1)) as u8; 3])
                    .collect();
                let top = sample(Method::Palette, bits, fmt, &pixels)
                    .measure()
                    .unwrap();
                assert!((top[0] - 240.).abs() < 12., "{bits} {fmt} {top:?}");
            }
        }
        assert!(
            sample(Method::Palette, 5, p::PIXFMT_RGB888, &[[245; 3]; 256])
                .measure()
                .is_err()
        );
    }

    #[test]
    fn ramp_uses_inner_steps_and_handles_black_margins() {
        for reverse in [false, true] {
            let mut pixels = Vec::new();
            for v in [0, 32, 64, 96, 128, 160, 192, 224, 0] {
                pixels.extend([[v; 3]; 16]);
            }
            if reverse {
                pixels.reverse();
            }
            let measured = sample(Method::Ramp, 4, p::PIXFMT_RGB888, &pixels)
                .measure()
                .unwrap();
            assert!((224. - measured[0]).abs() < 1.);
        }
        assert!(
            sample(Method::Ramp, 4, p::PIXFMT_RGB555, &[[255; 3]; 256])
                .measure()
                .is_err()
        );
    }

    #[test]
    fn white_modes_require_reference_and_coarse_keeps_fine() {
        let mut scene = vec![[32, 0, 80]; 240];
        scene.extend([[248; 3]; 16]);
        let h = sample(Method::Highlight, 0, p::PIXFMT_RGB888, &scene);
        assert_eq!(h.measure().unwrap(), [248.; 3]);
        assert!(
            sample(Method::Coarse, 0, p::PIXFMT_RGB888, &scene)
                .measure()
                .is_err()
        );
        assert!(
            sample(Method::Highlight, 0, p::PIXFMT_RGB888, &[[250, 0, 0]; 256])
                .measure()
                .is_err()
        );
        let white = sample(Method::Coarse, 0, p::PIXFMT_RGB888, &[[255; 3]; 256])
            .measure()
            .unwrap();
        let gains = Gains {
            coarse: [7; 3],
            fine: [60, 50, 40],
        };
        let candidate = next(gains, white, Method::Coarse, false).unwrap();
        assert_eq!(candidate.fine, gains.fine);
        assert!(candidate.coarse.iter().all(|v| *v < 7));
        assert_eq!(Gains::read(&candidate.regs()), Some(candidate));
        assert!(next(Gains::default(), [255.; 3], Method::Highlight, false).is_err());
    }

    fn live_session() -> (crate::Session, eframe::egui::Context) {
        let cfg = crate::settings::Settings::default();
        let audio = crate::audio_opts(&cfg, &Default::default());
        let ctx = eframe::egui::Context::default();
        let mut session = crate::Session::new(
            0,
            &ctx,
            None,
            0,
            None,
            None,
            "invalid".into(),
            false,
            1.,
            1.,
            audio,
            cfg,
            None,
        );
        let mac = [0, 1, 2, 3, 4, 5];
        let port = profiles::Port::Rgb21;
        session.select_input(port, profiles::ARCADE.into());
        session.mode_switch = Default::default();
        *session.shared.claimed.lock().unwrap() = Some(mac);
        *session.shared.link.lock().unwrap() = crate::link::State::Live;
        session.shared.boards.lock().unwrap().insert(
            mac,
            crate::receiver::BoardInfo {
                mac,
                addr: "127.0.0.1".into(),
                name: "test".into(),
                fw_version: 1,
                caps: 0,
                last_seen: Instant::now(),
            },
        );
        *session.shared.mode.lock().unwrap() = Some(p::Mode {
            mode_id: 1,
            pixfmt: p::PIXFMT_RGB888,
            hactive: 256,
            htotal: 256,
            vactive: 8,
            vtotal: 10,
            mflags: 0,
            dotclk_hz: 0,
            hfreq_mhz_x1000: 0,
            vfreq_mhz_x1000: 0,
            frame_clocks: 0,
            frame_lines: 0,
            frame_vsyncs: 0,
            sys_clk_hz: 0,
            seq: 0,
        });
        (session, ctx)
    }

    #[test]
    fn dot_scan_blocks_gain_changes_and_restores_phase_on_abort() {
        let (mut session, _) = live_session();
        session.tune_phase = 28;
        for timeout in [false, true] {
            session.start_dot_scan(4);
            assert!(session.dot_scanning());
            assert!(session.begin_gain(Action::White(None, true)).is_err());
            if timeout {
                session.auto.as_mut().unwrap().wait_until = Instant::now() - Duration::from_secs(4);
                session.auto_step();
            } else {
                session.cancel_scan();
            }
            assert!(session.auto.is_none());
            assert_eq!(session.tune_phase, 28);
            let queue = session.shared.config_queue.lock().unwrap();
            assert!(queue.ends_with(&[(p::CFG_KEY_PHASE, 0), (p::CFG_KEY_PHASE, 28)]));
        }
        session.start_dot_scan(2);
        *session.shared.claimed.lock().unwrap() = None;
        session.auto_step();
        assert!(session.auto.is_none());
        assert_eq!(session.shared.config_queue.lock().unwrap().last(), Some(&(p::CFG_KEY_PHASE, 0)));
    }

    #[test]
    fn full_color_search_with_and_without_marker() {
        for marker in [None, Some([244, 0])] {
            let (mut session, ctx) = live_session();
            session.chart_start(Action::White(marker, true));
            let mut white = 0;
            for _ in 0..40 {
                let g = session
                    .gain_run
                    .as_ref()
                    .expect(&session.gain_message)
                    .trial;
                let scale =
                    (0.5 + f64::from(g.coarse[0]) / 10.) * (1. + f64::from(g.fine[0]) / 256.);
                let mut bytes = Vec::new();
                for x in 0..256 {
                    let level = if x >= 192 {
                        180.
                    } else if x >= 128 {
                        158.
                    } else {
                        x as f64 * 0.9
                    };
                    white = (level * scale).round() as u8;
                    bytes.extend_from_slice(&[white; 3]);
                }
                {
                    let mut lock = session.shared.gain_capture.lock().unwrap();
                    let capture = lock.as_mut().unwrap();
                    let now = Instant::now();
                    for (k, v) in g.regs() {
                        capture.reply(k, v, now);
                    }
                    for frame in 0..11 {
                        for line in 0..8 {
                            capture.feed(
                                &p::Line {
                                    frame,
                                    seq: 0,
                                    flags: 1,
                                    line,
                                    offset_px: 0,
                                    count_px: 256,
                                    pixfmt: p::PIXFMT_RGB888,
                                    mode_id: 1,
                                    timestamp: 0,
                                    pixels: &bytes,
                                },
                                now + Duration::from_secs(1),
                            );
                        }
                    }
                    assert!(capture.ready());
                }
                session.tick_gain(&ctx);
                if session
                    .gain_run
                    .as_ref()
                    .expect(&session.gain_message)
                    .preview()
                {
                    break;
                }
            }
            assert!(session.gain_run.as_ref().unwrap().preview());
            assert!((250..=253).contains(&white));
            assert!(session.reg_overrides.is_empty());
            session.cancel_gain();
        }
    }

    #[test]
    fn preview_exit_waits_for_a_choice_before_switching_or_closing() {
        use crate::gain_hist::Tab;
        for destination in [Destination::Tab(Tab::Manual), Destination::Close] {
            for choice in [PreviewChoice::Save, PreviewChoice::Revert] {
                let (mut session, _) = live_session();
                session.gain_sweep.open = true;
                let trial = Gains { coarse: [9; 3], fine: [19; 3] };
                session.begin_gain(Action::Trial(trial)).unwrap();
                session.request_gain_exit(Destination::Tab(Tab::Analysis));
                assert!(session.gain_sweep.pending_exit.is_none());
                assert!(session.gain_sweep.tab == Tab::Adjust);
                let run = session.gain_run.as_mut().unwrap();
                run.reading_initial = false;
                run.trial = run.manual.unwrap();
                run.applied = true;
                let initial = run.initial;
                let mac = run.mac;
                session.request_gain_exit(destination);
                assert!(session.gain_sweep.pending_exit.is_some());
                session.resolve_gain_exit(PreviewChoice::Stay);
                assert!(session.gain_sweep.open && session.gain_sweep.tab == Tab::Adjust);
                assert!(session.gain_run.as_ref().unwrap().preview());
                assert!(session.reg_overrides.is_empty());

                session.request_gain_exit(destination);
                session.resolve_gain_exit(choice);
                assert!(session.gain_sweep.pending_exit.is_none() && session.gain_run.is_none());
                match destination {
                    Destination::Close => assert!(!session.gain_sweep.open),
                    Destination::Tab(tab) => assert!(session.gain_sweep.open && session.gain_sweep.tab == tab),
                }
                if matches!(choice, PreviewChoice::Save) {
                    let regs = session.input_regs_with_overrides(session.regs_profile().unwrap());
                    assert_eq!(Gains::read(&regs), Some(trial));
                } else {
                    assert!(session.reg_overrides.is_empty());
                    assert_eq!(*session.shared.gain_write.lock().unwrap(), Some((mac, initial)));
                }
            }
        }
    }

    #[test]
    fn gain_tab_previews_edits_without_overwriting_the_original() {
        let (mut session, _) = live_session();
        let mac = session.claimed().unwrap();
        session.gain_sweep.live.depth = None;
        assert!(session.begin_gain(Action::Auto(None)).is_err());
        assert!(session.gain_run.is_none());
        let candidate = Gains { coarse: [9; 3], fine: [19; 3] };
        let edited = Gains { coarse: [9, 8, 9], fine: [18, 19, 20] };
        for save in [false, true] {
            session.begin_gain(Action::Trial(candidate)).unwrap();
            let run = session.gain_run.as_mut().unwrap();
            let original = run.initial;
            run.reading_initial = false;
            run.applied = true;
            session.adjust_preview(edited);
            assert_eq!(*session.shared.gain_write.lock().unwrap(), Some((mac, edited)));
            assert!(session.reg_overrides.is_empty());
            if save {
                session.accept_gain();
                let regs = session.input_regs_with_overrides(session.regs_profile().unwrap());
                assert_eq!(Gains::read(&regs), Some(edited));
            } else {
                session.cancel_gain();
                assert_eq!(*session.shared.gain_write.lock().unwrap(), Some((mac, original)));
                assert!(session.reg_overrides.is_empty());
            }
        }
    }

    #[test]
    fn trials_commit_only_after_verification_and_cancel_restores() {
        let (mut session, ctx) = live_session();
        let mac = session.claimed().unwrap();
        let port = session.input_port;
        session.gain_options.method = Method::Highlight;
        session.start_gain().unwrap();
        let initial = session.gain_run.as_ref().unwrap().initial;
        let present = |session: &mut crate::Session, v| {
            *session.shared.gain_capture.lock().unwrap() = Some(sample(
                Method::Highlight,
                0,
                p::PIXFMT_RGB888,
                &[[v; 3]; 256],
            ));
            session.tick_gain(&ctx);
        };
        present(&mut session, 220);
        assert_ne!(session.gain_run.as_ref().unwrap().trial, initial);
        assert!(session.reg_overrides.is_empty());
        session.cancel_gain();
        assert_eq!(
            *session.shared.gain_write.lock().unwrap(),
            Some((mac, initial))
        );
        session.start_gain().unwrap();
        present(&mut session, 220);
        present(&mut session, 247);
        assert!(session.reg_overrides.is_empty());
        let candidate = session.gain_run.as_ref().unwrap().trial;
        present(&mut session, 247);
        assert!(session.gain_run.as_ref().unwrap().preview());
        assert!(session.reg_overrides.is_empty());
        session.accept_gain();
        assert!(session.gain_run.is_none());
        let regs = session.input_regs_with_overrides(session.regs_profile().unwrap());
        assert_eq!(Gains::read(&regs), Some(candidate));
        session.start_gain().unwrap();
        session.select_input(profiles::Port::Rgb15, profiles::ARCADE.into());
        assert!(session.gain_run.is_none());
        assert!(
            session
                .reg_overrides
                .keys()
                .all(|(key, _)| *key == profiles::arcade_gain_owner(port, profiles::ARCADE))
        );
    }

    #[test]
    fn bright_and_dim_inputs_converge_in_both_transports() {
        for method in [
            Method::Ramp,
            Method::Palette,
            Method::Highlight,
            Method::Coarse,
        ] {
            for quantized in [false, true] {
                for source in [140., 270.] {
                    let mut gains = Gains {
                        coarse: [7; 3],
                        fine: [60; 3],
                    };
                    let mut settled = false;
                    for _ in 0..12 {
                        let val = (source
                            * (0.5 + f64::from(gains.coarse[0]) / 10.)
                            * (1. + f64::from(gains.fine[0]) / 256.))
                            .min(255.) as u8;
                        let val = if quantized {
                            let n = val >> 3;
                            n << 3 | n >> 2
                        } else {
                            val
                        };
                        let trial = next(gains, [f64::from(val); 3], method, quantized).unwrap();
                        if trial == gains {
                            assert!(val < 251);
                            settled = true;
                            break;
                        }
                        gains = trial;
                    }
                    assert!(settled, "{method:?} {source} {quantized}");
                }
            }
        }
    }

    #[test]
    fn motion_run_previews_without_saving_and_restores_on_failure() {
        // 16階調の色が毎フレーム動く。colors を減らすと階調を特定できない
        let play = |colors: usize| {
            let (mut session, ctx) = live_session();
            session.gain_sweep.live.depth = Some(crate::gain_hist::Depth::Four);
            session.begin_gain(Action::Motion).unwrap();
            let mut now = Instant::now();
            for frame in 0..60 * 200u32 {
                let Some(run) = session.gain_run.as_ref() else { break };
                if run.preview() {
                    break;
                }
                let g = run.trial;
                let reading = run.reading_initial;
                let mut bytes = Vec::new();
                for x in 0..256u32 {
                    let k = ((x + frame) / 8) as usize % colors + 16 - colors;
                    for c in 0..3 {
                        let gain = (0.5 + f64::from(g.coarse[c]) / 10.) * (1. + f64::from(g.fine[c]) / 256.);
                        bytes.push((k as f64 * 12. * gain).round().min(255.) as u8);
                    }
                }
                {
                    let mut slot = session.shared.gain_capture.lock().unwrap();
                    let capture = slot.as_mut().unwrap();
                    if reading { assert!(session.shared.gain_write.lock().unwrap().is_none()); }
                    for (k, v) in g.regs() {
                        capture.reply(k, v, now.max(capture.since));
                    }
                    now += Duration::from_millis(16);
                    capture.feed(&p::Line {
                        frame: frame as u16, seq: 0, flags: 1, line: 0, offset_px: 0, count_px: 256,
                        pixfmt: p::PIXFMT_RGB888, mode_id: 1, timestamp: 0, pixels: &bytes,
                    }, now);
                }
                session.tick_gain(&ctx);
            }
            session
        };
        let mut session = play(16);
        let run = session.gain_run.as_ref().expect(&session.gain_message);
        assert!(run.preview(), "{}", session.gain_message);
        assert!(session.gain_sweep.has_chart());
        assert!(session.reg_overrides.is_empty());
        let g = run.trial;
        for c in 0..3 {
            let white = 180. * (0.5 + f64::from(g.coarse[c]) / 10.) * (1. + f64::from(g.fine[c]) / 256.);
            assert!((white - 251.).abs() < 3., "{white} {g:?}");
        }
        session.accept_gain();
        assert!(!session.reg_overrides.is_empty());

        let session = play(3);
        assert!(session.gain_run.is_none(), "{}", session.gain_message);
        assert!(session.gain_message.contains("調整中止"), "{}", session.gain_message);
        assert!(session.reg_overrides.is_empty());
    }
}
