//! RGB888 measurements at fixed wire positions across a gain sweep.
pub mod auto;
mod ladder;
pub mod motion;
use crate::{gain_calib::Gains, protocol as p};
use eframe::egui::{self, Color32, Rect, pos2, vec2};
pub use ladder::Depth;

#[derive(Clone, Copy, Default, PartialEq)]
pub enum Axis {
    #[default]
    Coarse,
    Fine,
    Matched,
}

// Nominal product in units of 1/2560, without floating-point rounding.
fn product(g: Gains, c: usize) -> u32 {
    (5 + u32::from(g.coarse[c])) * (256 + u32::from(g.fine[c]))
}

fn matched(initial: Gains, delta: i16, c: usize) -> Option<(u8, u8)> {
    let coarse = i16::from(initial.coarse[c]) + delta;
    if !(0..=15).contains(&coarse) {
        return None;
    }
    let divisor = 5 + coarse as u32;
    let rounded = (product(initial, c) + divisor / 2) / divisor;
    Some((coarse as u8, u8::try_from(rounded.checked_sub(256)?).ok()?))
}

impl Axis {
    fn settings(self, initial: Gains) -> Vec<Gains> {
        let mut settings = Vec::new();
        let span = if self == Self::Matched { 15 } else { 3 };
        for delta in -span..=span {
            let mut g = initial;
            match self {
                Self::Matched => {
                    // Align channels by coarse offset. Hold unavailable channels
                    // at baseline and omit those cells from the comparison.
                    for c in 0..3 {
                        if let Some((coarse, fine)) = matched(initial, delta, c) {
                            g.coarse[c] = coarse;
                            g.fine[c] = fine;
                        }
                    }
                    if delta != 0 && g == initial {
                        continue;
                    }
                }
                Self::Coarse => {
                    g.coarse = initial
                        .coarse
                        .map(|v| (i16::from(v) + delta).clamp(0, 15) as u8)
                }
                Self::Fine => {
                    g.fine = initial
                        .fine
                        .map(|v| (i16::from(v) + delta * 8).clamp(0, 255) as u8)
                }
            }
            if settings.last() != Some(&g) {
                settings.push(g);
            }
        }
        settings
    }
}

type Position = (usize, u16);
pub type Bins = [[u32; 256]; 3];

#[derive(Default)]
pub struct Measurement {
    pub frames: u32,
    pub calibration: bool,
    pub point: Option<[usize; 2]>,
    last: Option<u16>,
    pixels: std::collections::HashMap<Position, Pixel>,
}

#[derive(Default)]
struct Pixel {
    values: [[u8; 3]; 8],
    count: usize,
    flat: usize,
    last: Option<u16>,
}

impl Measurement {
    pub fn feed(&mut self, line: &p::Line<'_>) {
        if self.last != Some(line.frame) {
            if self
                .last
                .is_some_and(|last| line.frame.wrapping_sub(last) >= 0x8000)
            {
                return;
            }
            self.last = Some(line.frame);
            self.frames += 1;
        }
        // Skip the partial frame after settling and stop on the next frame boundary.
        if !(2..=9).contains(&self.frames) {
            return;
        }
        let off = usize::from(line.offset_px);
        let step = if self.calibration { 2 } else { 4 };
        let end = off + line.pixels.len() / 3;
        let extra = self
            .point
            .filter(|&[x, y]| y == usize::from(line.line) && (off..end).contains(&x));
        let grid = (off.next_multiple_of(step)..end)
            .step_by(step)
            .take_while(|_| line.line % 4 <= 1);
        for absolute in grid.chain(extra.map(|[x, _]| x)) {
            let x = absolute - off;
            let px = self.pixels.entry((off + x, line.line)).or_default();
            if px.last == Some(line.frame) || px.count == 8 {
                continue;
            }
            px.last = Some(line.frame);
            let i = x * 3;
            let rgb = &line.pixels[i..i + 3];
            px.values[px.count].copy_from_slice(rgb);
            px.count += 1;
            // A packet boundary cannot establish a complete neighbourhood.
            let flat = if self.calibration {
                i >= 12
                    && i + 9 <= line.pixels.len()
                    && line.pixels[i - 12..i + 9]
                        .chunks_exact(3)
                        .all(|other| (0..3).all(|c| rgb[c].abs_diff(other[c]) <= 2))
            } else {
                i >= 3
                    && i + 6 <= line.pixels.len()
                    && (0..3).all(|c| {
                        rgb[c].abs_diff(line.pixels[i - 3 + c]) <= 4
                            && rgb[c].abs_diff(line.pixels[i + 3 + c]) <= 4
                    })
            };
            if flat {
                px.flat += 1;
            }
        }
    }
    pub fn ready(&self) -> bool {
        self.frames >= 10
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
pub enum Tab {
    #[default]
    Adjust,
    Manual,
    Analysis,
}

#[derive(Clone, Copy)]
pub enum Destination {
    Tab(Tab),
    Close,
}

use ladder::SignalScale;

pub struct Live {
    updated: Option<std::time::Instant>,
    data: Option<(usize, Bins)>,
    raw: bool,
    include_edges: bool,
    pub depth: Option<Depth>,
    grid: Option<crate::dots::Grid>,
}

impl Default for Live {
    fn default() -> Self {
        Self {
            updated: None,
            data: None,
            raw: false,
            include_edges: false,
            depth: Some(Depth::Three),
            grid: None,
        }
    }
}

impl Live {
    pub fn clear_frame(&mut self) {
        self.updated = None;
        self.data = None;
        self.grid = None;
    }

    pub fn show(&mut self, ui: &mut egui::Ui, shared: &crate::receiver::Shared, idle: bool) {
        use std::time::Duration;
        let interval = Duration::from_millis(100);
        ui.ctx().request_repaint_after(interval);
        let frame = shared.latest_frame();
        let raw = frame.as_ref().and_then(|f| f.raw_rgb.as_ref());
        let start = raw.and_then(|r| r.grid);
        let previous = self.raw;
        if start.is_none() { self.raw = false; }
        ui.horizontal_wrapped(|ui| {
            ui.strong("ライブヒストグラム");
            if let Some(s) = start {
                ui.selectable_value(&mut self.raw, false, "復元後");
                ui.selectable_value(&mut self.raw, true, "受信値");
                if !self.raw {
                    ui.label(format!("{}倍・採用位置 {}", s.step, s.pos));
                    if raw.is_some_and(|r| r.tail.is_some()) {
                        ui.label("にじみ軽減あり");
                    }
                }
            }
        });
        let previous_include_edges = self.include_edges;
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.include_edges, true, "全画素");
            ui.selectable_value(&mut self.include_edges, false, "平坦部のみ")
                .on_hover_text("左右の隣とRGBの差が各4以内（RGB555では1以内）の画素を集計。復元後は隣の復元ドットと比較します。");
        });
        if previous_include_edges != self.include_edges || previous != self.raw || self.grid != start
            || self.updated.is_none_or(|at| at.elapsed() >= interval) {
            self.grid = start;
            self.updated = Some(std::time::Instant::now());
            self.data = raw.map(|r| r.histogram(!self.raw, !self.include_edges));
        }
        let max_bits = self.data.as_ref().map_or(8, |(n, _)| n.ilog2() as usize);
        if idle && self.depth.is_some_and(|d| d.bits() > max_bits) {
            self.depth = None;
        }
        ui.add_enabled_ui(idle, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("階調ガイド・自動調整").on_hover_text("黒と白の間を等分し、隣り合う理想値の中点を境界にします。");
                ui.selectable_value(&mut self.depth, None, "なし");
                for d in [Depth::Three, Depth::Four, Depth::Five, Depth::Six] {
                    if d.bits() <= max_bits {
                        ui.selectable_value(&mut self.depth, Some(d), format!("{}bit", d.bits()));
                    }
                }
            });
        });
        let Some((levels, bins)) = &self.data else {
            ui.small("RGB888またはRGB555の受信映像を待っています。");
            return;
        };
        let levels = *levels;
        let guide = self.depth.map_or(0, Depth::bits);
        let count = 1usize << guide;
        let gold = Color32::from_rgb(255, 218, 108);
        let gutter = 22.;
        let scale = SignalScale { count, levels };
        if guide != 0 {
            ui.horizontal_wrapped(|ui| {
                ui.small("灰色の実線は境界");
                ui.colored_label(gold, egui::RichText::new("黄色の点線は理想値").small());
                ui.small(format!("黒 0 ～ 白 {:.0}", scale.target(count - 1)));
            });
            let width = ui.available_width();
            let dx = (width - gutter).max(1.) / levels as f32;
            let pitch = ((scale.target(1) - scale.target(0)) as f32 * dx).max(1.);
            let rows = ((18. / pitch).ceil() as usize).clamp(1, 2);
            let stride = if pitch * rows as f32 >= 18. { 1 } else {
                (18. / pitch).ceil() as usize
            };
            let (axis, painter) = ui.allocate_painter(
                vec2(width, 15. * rows as f32), egui::Sense::hover());
            for k in (0..count).step_by(stride) {
                let x = (axis.rect.left() + gutter + (scale.target(k) as f32 + 0.5) * dx)
                    .min(axis.rect.right() - 7.);
                let y = axis.rect.top() + (7.5 + 15. * (k % rows) as f32);
                painter.text(pos2(x, y), egui::Align2::CENTER_CENTER, k.to_string(),
                    egui::FontId::monospace(11.), gold);
            }
        }
        let total = bins[0].iter().sum::<u32>();
        let unit = if start.is_some() && !self.raw { "ドット" } else { "画素" };
        ui.small(format!("1フレームで{total}{unit}を集計　横軸 0～{}　縦軸 {unit}数（対数）", levels - 1));
        if total == 0 {
            ui.small("集計できる画素がありません。");
            return;
        }
        let peak = bins.iter().flatten().copied().max().unwrap_or(0).max(1);
        let colors = [
            Color32::from_rgb(255, 105, 95),
            Color32::from_rgb(77, 224, 155),
            Color32::from_rgb(98, 179, 255),
        ];
        for (c, color) in colors.into_iter().enumerate() {
            let (response, painter) =
                ui.allocate_painter(vec2(ui.available_width(), 54.), egui::Sense::hover());
            let r = response.rect;
            painter.text(
                r.left_center(),
                egui::Align2::LEFT_CENTER,
                ["R", "G", "B"][c],
                egui::FontId::monospace(14.),
                color,
            );
            let left = r.left() + gutter;
            let dx = (r.right() - left) / levels as f32;
            painter.rect_filled(
                Rect::from_min_max(pos2(left, r.top()), r.max),
                2.,
                Color32::from_gray(15),
            );
            if guide == 0 {
                for i in 1..4 {
                    painter.vline(
                        left + dx * (levels * i / 4) as f32,
                        r.y_range(),
                        egui::Stroke::new(1., Color32::from_gray(50)),
                    );
                }
            }
            for (v, &n) in bins[c][..levels].iter().enumerate() {
                if n == 0 {
                    continue;
                }
                let h = r.height() * (n as f32).ln_1p() / (peak as f32).ln_1p();
                painter.rect_filled(
                    Rect::from_min_size(
                        pos2(left + v as f32 * dx, r.bottom() - h),
                        vec2(dx.max(1.), h),
                    ),
                    0.,
                    color,
                );
            }
            if guide != 0 {
                for k in 1..count {
                    painter.vline(left + (scale.boundary(k) as f32 + 0.5) * dx, r.y_range(),
                        egui::Stroke::new(1., Color32::from_gray(120)));
                }
                for k in 0..count {
                    let x = left + (scale.target(k) as f32 + 0.5) * dx;
                    painter.extend(egui::Shape::dashed_line(
                        &[pos2(x, r.top()), pos2(x, r.bottom())],
                        egui::Stroke::new(1., gold), 2., 3.));
                }
            }
            if let Some(pos) = response.hover_pos().filter(|p| p.x >= left && dx > 0.) {
                let v = (((pos.x - left) / dx) as usize).min(levels - 1);
                painter.vline(pos.x, r.y_range(), egui::Stroke::new(1., Color32::WHITE));
                let n = bins[c][v];
                let detail = if guide == 0 {
                    String::new()
                } else {
                    let (k, lo, hi) = scale.interval(v);
                    format!("\n階調 {k}　範囲 {lo}～{hi}　理想値 {:.1}", scale.target(k))
                };
                response.on_hover_text(format!("{} {}　{n}{unit}（{:.2}%）{detail}",
                    ["R", "G", "B"][c], v, 100. * n as f32 / total as f32));
            }
        }
    }
}

#[derive(Default)]
pub struct Sweep {
    pub live: Live,
    pub protect: bool,
    pub marker: bool,
    pub full_white: bool,
    pub tab: Tab,
    pub pending_exit: Option<Destination>,
    pub analysis_axis: Option<Axis>,
    pub axis: Axis,
    pub open: bool,
    pub restoring: bool,
    measured_axis: Axis,
    jitter: Vec<[f64; 3]>,
    initial: Gains,
    settings: Vec<Gains>,
    rows: Vec<(Gains, Measurement)>,
    plots: Vec<Bins>,
    matched: usize,
    selected: [usize; 3],
    comparison: bool,
    accumulated: bool,
    pub still: bool,
    pub result_tab: Option<Tab>,
}

impl Sweep {
    pub fn start(&mut self, initial: Gains) {
        self.measured_axis = if self.tab == Tab::Analysis {
            self.analysis_axis.unwrap_or(Axis::Matched)
        } else {
            self.axis
        };
        self.jitter.clear();
        self.initial = initial;
        self.settings = self.measured_axis.settings(initial);
        self.rows.clear();
        self.plots.clear();
        self.matched = 0;
        self.selected = [self.settings.iter().position(|g| *g == initial).unwrap(); 3];
        self.comparison = false;
        self.accumulated = false;
    }

    /// 動く画面で貯めた分布を並べる。観測時間が違うので、10万点あたりに揃える。
    pub fn compare_distributions(&mut self, before: (Gains, Bins), after: (Gains, Bins)) {
        const TOTAL: u64 = 100_000;
        self.start(before.0);
        self.measured_axis = Axis::Fine;
        self.settings = vec![before.0, after.0];
        self.comparison = true;
        self.accumulated = true;
        self.selected = [1; 3];
        self.matched = TOTAL as usize;
        self.plots = [before.1, after.1]
            .map(|bins| {
                bins.map(|h| {
                    let sum = h.iter().map(|&n| u64::from(n)).sum::<u64>().max(1);
                    h.map(|n| (u64::from(n) * TOTAL).div_ceil(sum) as u32)
                })
            })
            .into();
    }

    pub fn show_current(&mut self, g: Gains, m: Measurement) {
        self.start(g);
        self.measured_axis = Axis::Fine;
        self.settings = vec![g];
        self.rows = vec![(g, m)];
        self.comparison = true;
        self.selected = [0; 3];
        let _ = self.finish();
    }

    pub fn compare_result(
        &mut self,
        before: (Gains, Measurement),
        after: (Gains, Measurement),
    ) -> Result<(), &'static str> {
        self.start(before.0);
        self.measured_axis = Axis::Fine;
        self.settings = vec![before.0, after.0];
        self.rows = vec![before, after];
        self.comparison = true;
        self.selected = [1; 3];
        self.finish()
    }

    pub fn transfer_to_manual(&mut self) {
        if self.tab == Tab::Analysis
            && self.result_tab == Some(Tab::Analysis)
            && self.selection().is_some()
        {
            self.tab = Tab::Manual;
            self.result_tab = Some(Tab::Manual);
        }
    }

    pub fn selection(&self) -> Option<Gains> {
        if self.comparison || self.plots.is_empty() {
            return None;
        }
        Some(Gains {
            coarse: std::array::from_fn(|c| self.settings[self.selected[c]].coarse[c]),
            fine: std::array::from_fn(|c| self.settings[self.selected[c]].fine[c]),
        })
    }

    pub fn record(&mut self, g: Gains, data: Measurement) -> Option<Gains> {
        self.rows.push((g, data));
        self.settings
            .iter()
            .copied()
            .find(|setting| !self.rows.iter().any(|(done, _)| done == setting))
    }

    pub fn progress(&self) -> String {
        format!(
            "測定中　{} / {} 条件完了",
            self.rows.len(),
            self.settings.len()
        )
    }

    pub fn finish(&mut self) -> Result<(), &'static str> {
        if self.rows.is_empty() {
            return Err("測定を中止し、開始時のゲインに戻したことを確認しました。");
        }
        let mut positions: Vec<_> = self.rows[0]
            .1
            .pixels
            .iter()
            .filter(|(_, p)| p.flat >= 3 && 3 * p.flat >= 2 * p.count)
            .map(|(&pos, _)| pos)
            .collect();
        for (_, sample) in &self.rows {
            positions.retain(|pos| sample.pixels.get(pos).is_some_and(|p| p.count >= 3));
        }
        self.matched = positions.len();
        if self.matched < 32 {
            self.rows.clear();
            return Err("共通の平坦部が不足しています。静止画で再測定してください。");
        }
        self.rows
            .sort_by_key(|(g, _)| self.settings.iter().position(|x| x == g).unwrap());
        for (_, data) in self.rows.drain(..) {
            let mut variance = [0.; 3];
            let mut bins = [[0; 256]; 3];
            for pos in &positions {
                let p = &data.pixels[pos];
                for (c, h) in bins.iter_mut().enumerate() {
                    let mut values = p.values.map(|v| v[c]);
                    if self.measured_axis == Axis::Matched {
                        let samples = &values[..p.count];
                        let mean =
                            samples.iter().map(|&v| f64::from(v)).sum::<f64>() / p.count as f64;
                        variance[c] += samples
                            .iter()
                            .map(|&v| (f64::from(v) - mean).powi(2))
                            .sum::<f64>()
                            / (p.count - 1) as f64;
                    }
                    let mid = p.count / 2;
                    let value = *values[..p.count].select_nth_unstable(mid).1;
                    h[usize::from(value)] += 1;
                }
            }
            self.jitter
                .push(variance.map(|v| (v / self.matched as f64).sqrt()));
            self.plots.push(bins);
        }
        Ok(())
    }

    pub fn has_chart(&self) -> bool { !self.plots.is_empty() }

    pub fn clear_chart(&mut self) {
        self.plots.clear();
        self.jitter.clear();
    }
    pub fn clear_partial(&mut self) {
        self.rows.clear();
        self.restoring = false;
    }

    pub fn chart(&mut self, ui: &mut egui::Ui, editable: bool) {
        if self.plots.is_empty() {
            return;
        }
        if self.accumulated {
            ui.label("動く画面で貯めた平坦部の分布 ・ 10万点あたりに換算 ・ 横軸は受信値（8bit）");
        } else {
            ui.label(format!(
                "共通の平坦部 {}点 ・ 各位置の中央値 ・ 横軸は受信値（8bit）",
                self.matched
            ));
        }
        let single = self.plots.len() == 1;
        if single {
            ui.small("開始時の分布（ゲイン変更なし）");
        } else if self.comparison {
            ui.small("灰色は開始時、各色は候補。明るいほど画素数が多い対数表示です。");
        } else {
            ui.strong(match self.measured_axis {
                Axis::Coarse => "測定結果　粗ゲイン別の分布",
                Axis::Fine => "測定結果　細ゲイン別の分布",
                Axis::Matched => "測定結果　総合ゲインを揃えたときの分布",
            });
            ui.small("灰色は開始時、各色は選択行。明るいほど画素数が多い対数表示です。");
            if editable {
                ui.small("R・G・Bそれぞれの行をクリックして選択できます。行を選んでも実機のゲインは変わりません。");
            }
        }
        let compare = self.measured_axis == Axis::Matched;
        if compare {
            ui.small("総合ゲイン比較　倍率は計算値、差は開始時比。揺れは同じ画素のフレーム間の標準偏差（各点の二乗平均平方根、8bit単位）。");
            ui.small("同じ行は開始時からの粗ゲインの増減が同じです。— は範囲外。動きや白飛びも揺れに影響します。");
            if self.settings.len() == 1 {
                ui.label("開始時と同等の倍率になる別の組み合わせがありません。");
            }
        }
        let width = ui.available_width().max(if compare { 472. } else { 320. });
        let colors = [
            Color32::from_rgb(255, 105, 95),
            Color32::from_rgb(77, 224, 155),
            Color32::from_rgb(98, 179, 255),
        ];
        let base = self
            .settings
            .iter()
            .position(|g| *g == self.initial)
            .unwrap();
        for (c, color) in colors.into_iter().enumerate() {
            let h = 18. * self.plots.len() as f32;
            let (r, response) = ui.allocate_exact_size(vec2(width, h + 94.), egui::Sense::click());
            let painter = ui.painter_at(r);
            let left = r.left() + if compare { 275. } else { 116. };
            let missing = |i: usize| {
                compare && i != base && self.settings[i].coarse[c] == self.initial.coarse[c]
            };
            let dx = (r.right() - left - 14.) / 256.;
            let top = r.top() + 22.;
            let text = |x, y, t: String, col| {
                painter.text(
                    pos2(x, y),
                    egui::Align2::LEFT_CENTER,
                    t,
                    egui::FontId::monospace(12.),
                    col,
                );
            };
            text(
                r.left(),
                r.top() + 10.,
                format!("{}  粗 / 細", ["R", "G", "B"][c]),
                color,
            );
            if compare {
                text(
                    r.left() + 105.,
                    r.top() + 10.,
                    "倍率      差      揺れ".into(),
                    color,
                );
            }
            for v in [0, 32, 64, 96, 128, 160, 192, 224, 255] {
                if dx < 1.5 && v % 64 != 0 && v != 255 {
                    continue;
                }
                let x = left + dx * v as f32;
                text(x - 7., r.top() + 10., v.to_string(), Color32::LIGHT_GRAY);
            }
            let scale = (self.matched as f32).ln_1p();
            let height = |n: u32| (n as f32).ln_1p() / scale;
            let hovered = response.hover_pos();
            for (i, (g, bins)) in self.settings.iter().zip(&self.plots).enumerate() {
                let y = top + i as f32 * 18.;
                let row = Rect::from_min_size(pos2(r.left(), y), vec2(width, 17.));
                if editable
                    && !self.comparison
                    && !missing(i)
                    && response.clicked()
                    && hovered.is_some_and(|p| row.contains(p))
                {
                    self.selected[c] = i;
                }
                painter.rect_filled(
                    row,
                    2.,
                    if i == self.selected[c] {
                        Color32::from_gray(52)
                    } else {
                        Color32::from_gray(15)
                    },
                );
                if missing(i) {
                    text(r.left() + 8., y + 8., "—".into(), Color32::GRAY);
                    continue;
                }
                if compare {
                    let gain = f64::from(product(*g, c));
                    let diff = 100. * (gain / f64::from(product(self.initial, c)) - 1.);
                    text(
                        r.left() + 101.,
                        y + 8.,
                        format!(
                            "{:.4} {:+.3}% {:5.2}",
                            gain / 2560.,
                            diff,
                            self.jitter[i][c]
                        ),
                        Color32::LIGHT_GRAY,
                    );
                }
                text(
                    r.left() + 3.,
                    y + 8.,
                    format!(
                        "{:2} / {:3} {}",
                        g.coarse[c],
                        g.fine[c],
                        if i == base {
                            "開始"
                        } else if self.comparison {
                            "候補"
                        } else {
                            ""
                        }
                    ),
                    if i == self.selected[c] {
                        color
                    } else {
                        Color32::LIGHT_GRAY
                    },
                );
                for (v, &n) in bins[c].iter().enumerate().filter(|(_, n)| **n > 0) {
                    let x = left + v as f32 * dx;
                    painter.rect_filled(
                        Rect::from_min_size(pos2(x, y), vec2(dx.max(1.), 17.)),
                        0.,
                        color.gamma_multiply(0.15 + height(n)),
                    );
                }
            }
            let bottom = top + h + 50.;
            for (index, col) in [(base, Color32::GRAY), (self.selected[c], color)] {
                if missing(index) || (single && col == Color32::GRAY) {
                    continue;
                }
                let points = self.plots[index][c]
                    .iter()
                    .enumerate()
                    .map(|(v, &n)| pos2(left + (v as f32 + 0.5) * dx, bottom - height(n) * 48.))
                    .collect();
                painter.add(egui::Shape::line(points, egui::Stroke::new(1.3, col)));
            }
            if !single {
                text(r.left(), bottom - 32., "開始時".into(), Color32::GRAY);
            }
            text(
                r.left(),
                bottom - 12.,
                if single {
                    "開始時"
                } else if missing(self.selected[c]) {
                    "範囲外"
                } else {
                    if self.comparison {
                        "候補"
                    } else {
                        "選択行"
                    }
                }
                .into(),
                color,
            );
            if let Some(pos) = hovered.filter(|p| p.x >= left && p.x < left + 256. * dx) {
                let v = ((pos.x - left) / dx) as usize;
                let i = if pos.y >= top && pos.y < top + h {
                    ((pos.y - top) / 18.) as usize
                } else {
                    self.selected[c]
                };
                if missing(i) {
                    continue;
                }
                painter.vline(pos.x, top..=bottom, egui::Stroke::new(1., Color32::WHITE));
                let g = self.settings[i];
                let n = self.plots[i][c][v];
                let peak = (v.saturating_sub(4)..=(v + 4).min(255))
                    .max_by_key(|&k| self.plots[i][c][k])
                    .unwrap();
                response.on_hover_text(format!(
                    "{}　粗 {} / 細 {}\n受信値 {}　{} 点（{:.2}%）\n±4内の最多値 {}（{} 点）",
                    ["R", "G", "B"][c],
                    g.coarse[c],
                    g.fine[c],
                    v,
                    n,
                    100. * n as f32 / self.matched as f32,
                    peak,
                    self.plots[i][c][peak]
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn live_starts_with_three_bit_guide_and_flat_pixels() {
        let live = Live::default();
        assert_eq!(live.depth, Some(Depth::Three));
        assert!(!live.include_edges);
    }

    #[test]
    fn guide_matches_signal_endpoints_and_midpoints() {
        let g = SignalScale::rgb888(7);
        assert_eq!((g.target(0), g.target(7)), (0., 251.));
        assert_eq!(g.interval(17), (0, 0, 17));
        assert_eq!(g.interval(18), (1, 18, 53));
        assert_eq!(g.interval(255), (7, 234, 255));
        for levels in [32, 256] {
            for count in [8, 16, 32, 64].into_iter().filter(|&n| n <= levels) {
                let g = SignalScale { count, levels };
                for k in 0..count {
                    assert_eq!(g.interval(g.target(k).round() as usize).0, k);
                }
            }
        }
    }

    use super::*;

    fn sample(v: u8) -> Measurement {
        let mut m = Measurement::default();
        for x in 0..40 {
            m.pixels.insert(
                (x, 0),
                Pixel {
                    values: [[v; 3]; 8],
                    count: 8,
                    flat: 8,
                    last: None,
                },
            );
        }
        m
    }

    #[test]
    fn automatic_plots_keep_measurement_order_even_at_identical_gain() {
        let mut sweep = Sweep::default();
        let g = Gains::default();
        sweep.show_current(g, sample(250));
        assert_eq!(sweep.plots.len(), 1);
        assert!(sweep.selection().is_none());
        sweep
            .compare_result((g, sample(250)), (g, sample(251)))
            .unwrap();
        assert_eq!(sweep.plots[0][0][250], 40);
        assert_eq!(sweep.plots[1][0][251], 40);
        assert_eq!(sweep.selected, [1; 3]);
        assert!(sweep.selection().is_none());
    }

    #[test]
    fn manual_trial_combines_both_registers_per_channel() {
        let mut sweep = Sweep::default();
        sweep.tab = Tab::Analysis;
        sweep.result_tab = Some(Tab::Analysis);
        sweep.axis = Axis::Fine;
        let g = Gains {
            coarse: [9, 8, 8],
            fine: [22, 37, 36],
        };
        sweep.start(g);
        for row in sweep.settings.clone() {
            sweep.record(row, sample(100));
        }
        sweep.finish().unwrap();
        assert_eq!(sweep.selection(), Some(g));
        let base = sweep.selected[0];
        sweep.selected = [base - 2, base - 1, base];
        sweep.transfer_to_manual();
        assert!(sweep.tab == Tab::Manual && sweep.result_tab == Some(Tab::Manual));
        assert!(sweep.measured_axis == Axis::Matched && sweep.axis == Axis::Fine);
        let trial = sweep.selection().unwrap();
        assert_eq!(trial.coarse, [7, 7, 8]);
        assert_eq!(trial.fine, [68, 61, 36]);
    }

    #[test]
    fn matched_x68k_pairs() {
        let initial = Gains {
            coarse: [9, 8, 8],
            fine: [22, 37, 36],
        };
        let rows = Axis::Matched.settings(initial);
        let red: Vec<_> = rows.iter().map(|g| (g.coarse[0], g.fine[0])).collect();
        assert_eq!(
            red,
            [
                (3, 231),
                (4, 176),
                (5, 133),
                (6, 98),
                (7, 68),
                (8, 43),
                (9, 22),
                (10, 3)
            ]
        );
        assert_eq!(rows[6], initial);
        assert_eq!(rows[0].coarse, [3, 8, 8]);
        for g in rows {
            for c in 0..3 {
                assert!(
                    2 * product(g, c).abs_diff(product(initial, c)) <= 5 + u32::from(g.coarse[c])
                );
            }
        }
    }

    #[test]
    fn matched_extremes_preserve_baseline() {
        for g in [
            Gains::default(),
            Gains {
                coarse: [15; 3],
                fine: [255; 3],
            },
        ] {
            assert_eq!(Axis::Matched.settings(g), [g]);
        }
    }

    #[test]
    fn sweep_clamps_each_channel_and_preserves_the_other_gain() {
        let g = Gains {
            coarse: [0, 7, 15],
            fine: [2, 64, 254],
        };
        let steps = Axis::Fine.settings(g);
        assert_eq!(steps.len(), 7);
        assert_eq!(steps[0].fine, [0, 40, 230]);
        assert_eq!(steps[6].fine, [26, 88, 255]);
        assert!(steps.iter().all(|v| v.coarse == g.coarse));
        assert_eq!(Axis::Coarse.settings(Gains::default()).len(), 4);
    }

    #[test]
    fn compares_matching_positions_in_gain_order() {
        let mut sweep = Sweep::default();
        let mut g = Gains {
            coarse: [7; 3],
            fine: [44; 3],
        };
        sweep.start(g);
        loop {
            let mut data = Measurement::default();
            for frame in 0..10 {
                let mut px = [10 * g.coarse[0], 40, 255].repeat(192);
                if frame == 5 {
                    px.fill(1);
                }
                let line = p::Line {
                    frame,
                    seq: 0,
                    line: 4,
                    offset_px: 0,
                    count_px: 192,
                    pixfmt: p::PIXFMT_RGB888,
                    mode_id: 1,
                    flags: 0,
                    timestamp: 0,
                    pixels: &px,
                };
                data.feed(&line);
                data.feed(&line);
            }
            assert!(data.ready());
            if g.coarse[0] == 6 {
                data.pixels.remove(&(12, 4));
            }
            let Some(next) = sweep.record(g, data) else {
                break;
            };
            g = next;
        }
        sweep.finish().unwrap();
        assert_eq!(sweep.matched, 46);
        for (i, bins) in sweep.plots.iter().enumerate() {
            assert_eq!(bins[0][40 + i * 10], 46);
            assert_eq!(bins[1][40], 46);
            assert_eq!(bins[2][255], 46);
        }
    }
}
