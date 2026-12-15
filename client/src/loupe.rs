//! 受信したRGBを表示補正の前に読む。未送信の黒や欠損画素を実測値にしない。
use crate::{assembler::CompletedFrame, protocol as p, render};
use eframe::egui::{self, Color32, Pos2, Rect, Vec2};
use std::sync::Arc;

#[derive(Clone, Default)]
pub struct RawFrame {
    size: [usize; 2],
    pub format: u8,
    bytes: Vec<u8>,
    valid: Vec<bool>,
    rows: Vec<bool>,
    pub progressive: bool,
    pub(crate) grid: Option<crate::dots::Grid>,
    pub(crate) tail: Option<crate::tail::Controls>,
}

impl RawFrame {
    pub fn begin(&mut self, width: usize, height: usize, format: u8) {
        self.size = [width, height];
        self.format = format;
        self.grid = None;
        self.tail = None;
        self.bytes.resize(width * height * self.bpp(), 0);
        self.valid.resize(width * height, false);
        self.valid.fill(false);
        self.rows.resize(height, false);
        self.rows.fill(false);
    }

    pub(crate) fn tail_samples(&self) -> Result<crate::tail::Samples, String> {
        if self.format != p::PIXFMT_RGB888 {
            return Err("通信をRGB888に切り替えてください。".into());
        }
        let grid = self.grid.unwrap_or(crate::tail::NATIVE);
        Ok(crate::tail::Samples::read(grid, self.size[0], &self.bytes, &self.valid))
    }

    pub(crate) fn histogram(&self, restored: bool, flat: bool) -> (usize, [[u32; 256]; 3]) {
        let mut bins = [[0; 256]; 3];
        let rgb888 = self.format == p::PIXFMT_RGB888;
        // Count each adopted sample once. Keep the original row coordinates
        // even for cropped lines, missing packets and progressive duplication.
        let start = self.grid.filter(|_| restored);
        let bpp = self.bpp();
        let width = self.size[0];
        let step = start.map_or(1, |g| g.step);
        let first = start.map_or(0, |g| g.start() + g.offset());
        let end = start.map_or(width, |g| width.saturating_sub(g.step - g.offset() - 1));
        let sample = |i: usize| {
            let px = &self.bytes[i * bpp..];
            if rgb888 {
                [px[0], px[1], px[2]]
            } else {
                let word = u16::from_le_bytes([px[0], px[1]]);
                [10, 5, 0].map(|n| ((word >> n) & 31) as u8)
            }
        };
        let coeffs = start.zip(self.tail).map(|(g,t)| (g,t.rgb(g)));
        let read = |i: usize| {
            let center = sample(i);
            let Some((grid,rgb)) = coeffs else { return center };
            // Never invent neighboring measurements across line or packet gaps.
            if i % width == 0 || i % width + 1 == width || !self.valid[i-1]
                || (grid.step == 2 && !self.valid[i+1]) { return center; }
            let left = sample(i-1);
            let right = sample(i+1);
            let expand = |v: u8| if rgb888 { v } else { (v << 3) | (v >> 2) };
            std::array::from_fn(|c| {
                let v = rgb[c].corrected(expand(left[c]), expand(center[c]), expand(right[c]));
                if rgb888 { v } else { v >> 3 }
            })
        };
        for y in 0..self.size[1] {
            if !self.rows[y] { continue; }
            for x in (first..end).step_by(step) {
                let i = y * width + x;
                if !self.valid[i] { continue; }
                let rgb = read(i);
                if flat {
                    if x < first + step || x + step >= end { continue; }
                    let tolerance = if rgb888 { 4 } else { 1 };
                    if [i - step, i + step].into_iter().any(|j| {
                        if !self.valid[j] { return true; }
                        let other = read(j);
                        (0..3).any(|c| rgb[c].abs_diff(other[c]) > tolerance)
                    }) { continue; }
                }
                for c in 0..3 {
                    bins[c][rgb[c] as usize] += 1;
                }
            }
        }
        (if rgb888 { 256 } else { 32 }, bins)
    }

    fn bpp(&self) -> usize {
        if self.format == p::PIXFMT_RGB888 {
            3
        } else {
            2
        }
    }

    pub fn line(&mut self, x: usize, y: usize, count: usize, bytes: &[u8]) {
        let pos = y * self.size[0] + x;
        self.rows[y] = true;
        self.valid[pos..pos + count].fill(true);
        let bpp = self.bpp();
        self.bytes[pos * bpp..(pos + count) * bpp].copy_from_slice(&bytes[..count * bpp]);
    }

    fn wire_point(&self, [x, mut y]: [usize; 2]) -> Option<[usize; 2]> {
        let [w, h] = self.size;
        if x >= w || y >= h {
            return None;
        }
        if self.progressive
            && !self.rows[y]
            && y > 0
            && self.rows[y - 1]
            && (y + 1 == h || self.rows[y + 1])
        {
            y -= 1;
        }
        self.valid[y * w + x].then_some([x, y])
    }

    pub(crate) fn pixel(&self, point: [usize; 2]) -> Option<[u8; 3]> {
        let [x, y] = self.wire_point(point)?;
        let pos = y * self.size[0] + x;
        let start = pos * self.bpp();
        let px = &self.bytes[start..];
        if self.format == p::PIXFMT_RGB888 {
            Some([px[0], px[1], px[2]])
        } else {
            let word = u16::from_le_bytes([px[0], px[1]]);
            Some([10, 5, 0].map(|n| ((word >> n) & 31u16) as u8))
        }
    }

    fn value(&self, point: [usize; 2]) -> String {
        match self.pixel(point) {
            Some([r, g, b]) => format!("R {r:>3}  G {g:>3}  B {b:>3}"),
            None => "未受信".into(),
        }
    }
}

fn sample_at(
    rect: Rect,
    axes: [(f32, f32); 2],
    swapped: bool,
    w: u32,
    h: u32,
    pos: Pos2,
) -> Option<[usize; 2]> {
    let uv = (pos - rect.min) / rect.size();
    let v = [
        axes[0].0 + uv.x * (axes[0].1 - axes[0].0),
        axes[1].0 + uv.y * (axes[1].1 - axes[1].0),
    ];
    let [x, y] = if swapped { [v[1], v[0]] } else { v };
    (x >= 0. && y >= 0. && x < w as f32 && y < h as f32).then_some([x as usize, y as usize])
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Conversion {
    #[default]
    Auto,
    Off,
    Bits(u8),
}

impl Conversion {
    fn bits(self, format: u8) -> Option<u8> {
        match self {
            Self::Auto if format == p::PIXFMT_RGB888 => Some(5),
            Self::Auto if format == p::PIXFMT_RGB555 => Some(3),
            Self::Auto | Self::Off => None,
            Self::Bits(bits) => Some(bits),
        }
    }
}

#[derive(Default)]
pub struct Loupe {
    pub enabled: bool,
    frame: Option<Arc<CompletedFrame>>,
    points: [Option<[usize; 2]>; 2],
    replace: usize,
    conversion: Conversion,
}

impl Loupe {
    pub fn accept(&mut self, frame: &Arc<CompletedFrame>) {
        if !self.enabled {
            return;
        }
        if self.frame.as_ref().is_some_and(|old| {
            (
                old.width,
                old.height,
                old.raw_rgb.as_ref().map(|r| r.format),
            ) != (
                frame.width,
                frame.height,
                frame.raw_rgb.as_ref().map(|r| r.format),
            )
        }) {
            self.points = [None; 2];
            self.replace = 0;
        }
        self.frame = Some(frame.clone());
    }

    pub fn white_point(&self) -> Result<[usize; 2], &'static str> {
        let a = self.points[0].ok_or("ルーペで基準の白をクリックしてAを指定してください")?;
        let raw = self
            .frame
            .as_ref()
            .and_then(|f| f.raw_rgb.as_ref())
            .filter(|r| r.format == p::PIXFMT_RGB888)
            .ok_or("通信の伝送形式をRGB888にしてください")?;
        raw.wire_point(a).ok_or("Aの画素が受信できていません")
    }

    pub fn controls(&mut self, ui: &mut egui::Ui, format: u8) {
        ui.horizontal(|ui| {
            let action = if self.enabled {
                "ルーペを終了"
            } else {
                "ルーペを起動"
            };
            if ui.toggle_value(&mut self.enabled, action).changed() && !self.enabled {
                self.frame = None;
                self.points = [None; 2];
                self.replace = 0;
            }
            ui.label("階調換算");
            let auto_label = Conversion::Auto
                .bits(format)
                .map_or_else(|| "自動".to_owned(), |bits| format!("自動 ({bits}bit)"));
            egui::ComboBox::from_id_salt("loupe_conversion")
                .selected_text(match self.conversion {
                    Conversion::Auto => auto_label.clone(),
                    Conversion::Off => "なし".to_owned(),
                    Conversion::Bits(bits) => format!("{bits}bit"),
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.conversion, Conversion::Auto, auto_label);
                    ui.selectable_value(&mut self.conversion, Conversion::Off, "なし");
                    for bits in [5, 4, 3] {
                        ui.selectable_value(
                            &mut self.conversion,
                            Conversion::Bits(bits),
                            format!("{bits}bit"),
                        );
                    }
                });
        });
        if self.enabled {
            ui.small("映像をクリックして A・B を固定。3回目から順に置き換えます。");
        }
    }

    pub fn paint(
        &mut self,
        ui: &mut egui::Ui,
        tube: Rect,
        panel_left: Option<f32>,
        params: render::Params,
        lock_points: bool,
    ) {
        if !self.enabled {
            return;
        }
        let Some(frame) = self.frame.as_ref() else {
            return;
        };
        let Some(raw) = frame.raw_rgb.as_ref() else {
            return;
        };
        let (w, h) = (frame.width as u32, frame.height as u32);
        let mut aspect = render::tube_aspect(&params, w, h);
        if params.rotate % 2 == 1 {
            aspect = 1. / aspect;
        }
        let height = tube.height().min(tube.width() / aspect);
        let rect = Rect::from_center_size(tube.center(), Vec2::new(height * aspect, height));
        let mut visible = rect.intersect(ui.clip_rect());
        if let Some(left) = panel_left {
            visible.max.x = visible.max.x.min(left);
        }
        if !visible.is_positive() {
            return;
        }
        let axes = render::screen_axes(render::shown_range(&params, w, h), params.rotate);
        let swapped = params.rotate % 2 == 1;
        let sample = |pos| sample_at(rect, axes, swapped, w, h, pos);
        let response = ui.interact(visible, ui.id().with("rgb-loupe"), egui::Sense::click());
        let hover = response
            .hover_pos()
            .and_then(|pos| sample(pos).map(|xy| (pos, xy)));
        if !lock_points && response.clicked() {
            if let Some(xy) = response.interact_pointer_pos().and_then(sample) {
                self.points[self.replace] = Some(xy);
                self.replace = 1 - self.replace;
            }
        }
        let painter = ui.painter().with_clip_rect(visible);
        let layout_label =
            |text| painter.layout_no_wrap(text, egui::FontId::monospace(13.), Color32::WHITE);
        let label = |pos, galley: Arc<egui::Galley>| {
            let bg = Rect::from_min_size(pos, galley.size() + Vec2::splat(6.));
            painter.rect_filled(bg, 3., Color32::from_black_alpha(225));
            painter.galley(pos + Vec2::splat(3.), galley, Color32::WHITE);
        };
        let source_bits = if raw.format == p::PIXFMT_RGB888 { 8 } else { 5 };
        let conversion_bits = self.conversion.bits(raw.format);
        let convert = |rgb: [u8; 3], bits: u8| rgb.map(|v| v >> (source_bits - bits));
        let origin = visible.left_top() + Vec2::splat(4.);
        if let Some(bits) = conversion_bits {
            if self.points.iter().any(Option::is_some) {
                label(
                    origin,
                    layout_label(format!("    RGB 受信{source_bits}bit    RGB {bits}bit換算")),
                );
            }
        }
        for (i, point) in self.points.iter().enumerate() {
            if let Some([x, y]) = *point {
                let v = if swapped { [y, x] } else { [x, y] };
                let uv = [0, 1].map(|j| (v[j] as f32 + 0.5 - axes[j].0) / (axes[j].1 - axes[j].0));
                let pos = rect.min + Vec2::new(uv[0] * rect.width(), uv[1] * rect.height());
                let name = if i == 0 { "A" } else { "B" };
                painter.circle_stroke(pos, 5., (3., Color32::BLACK));
                painter.circle_stroke(pos, 5., (1., Color32::WHITE));
                let badge = layout_label(name.to_owned());
                let size = badge.size() + Vec2::splat(6.);
                let badge_x = if pos.x + 6. + size.x <= visible.right() {
                    pos.x + 6.
                } else {
                    pos.x - 6. - size.x
                };
                let badge_y = if pos.y - 6. - size.y >= visible.top() {
                    pos.y - 6. - size.y
                } else {
                    pos.y + 6.
                };
                if visible.contains(pos) {
                    label(egui::pos2(badge_x, badge_y), badge);
                }
                let (row, text) = if let Some(bits) = conversion_bits {
                    let text = match raw.pixel([x, y]) {
                        Some([r, g, b]) => {
                            let [rr, gg, bb] = convert([r, g, b], bits);
                            format!("{name}   {r:>3} {g:>3} {b:>3}    {rr:>2} {gg:>2} {bb:>2}")
                        }
                        None => format!("{name}   未受信"),
                    };
                    (i + 1, text)
                } else {
                    (
                        i,
                        format!("{name}  {}  {source_bits}bit", raw.value([x, y])),
                    )
                };
                label(origin + Vec2::new(0., 22. * row as f32), layout_label(text));
            }
        }
        if let Some((pos, xy)) = hover {
            let cell = 8.;
            let side = 9. * cell + 6.;
            let mut reading = format!("{}  {source_bits}bit", raw.value(xy));
            if let (Some(bits), Some(rgb)) = (conversion_bits, raw.pixel(xy)) {
                let [r, g, b] = convert(rgb, bits);
                reading.push_str(&format!("\nR {r:>3}  G {g:>3}  B {b:>3}  {bits}bit換算"));
            }
            let galley = layout_label(reading);
            let label_size = galley.size() + Vec2::splat(6.);
            let width = label_size.x.max(side);
            let gap = 14.;
            let flipped = pos.x + gap + width > visible.right();
            let preview_x = if flipped {
                (pos.x - gap - side).max(visible.left())
            } else {
                pos.x + gap
            };
            let top = (pos.y + gap)
                .min(visible.bottom() - side - label_size.y)
                .max(visible.top());
            let preview = Rect::from_min_size(egui::pos2(preview_x, top), Vec2::splat(side));
            painter.rect_filled(preview, 0., Color32::BLACK);
            painter.rect_stroke(
                preview.shrink(2.),
                0.,
                (1., Color32::WHITE),
                egui::StrokeKind::Inside,
            );
            let grid = preview.shrink(3.);
            for j in 0..9 {
                for i in 0..9 {
                    let offset = [i as isize - 4, j as isize - 4];
                    let to_src = |axis: usize| {
                        if axes[axis].0 > axes[axis].1 {
                            -offset[axis]
                        } else {
                            offset[axis]
                        }
                    };
                    let pt = [
                        xy[0].wrapping_add_signed(to_src(swapped as usize)),
                        xy[1].wrapping_add_signed(to_src(!swapped as usize)),
                    ];
                    let box_ = Rect::from_min_size(
                        grid.min + Vec2::new(i as f32 * cell, j as f32 * cell),
                        Vec2::splat(cell),
                    );
                    if let Some(rgb) = raw.pixel(pt) {
                        let [r, g, b] = rgb.map(|v| {
                            if raw.format == p::PIXFMT_RGB555 {
                                v << 3 | v >> 2
                            } else {
                                v
                            }
                        });
                        painter.rect_filled(box_, 0., Color32::from_rgb(r, g, b));
                    }
                }
            }
            // Draw outside the selected pixel, after its neighbours, so the full sample stays visible.
            let center = Rect::from_center_size(grid.center(), Vec2::splat(cell));
            painter.rect_stroke(
                center.expand(2.),
                0.,
                (2., Color32::BLACK),
                egui::StrokeKind::Outside,
            );
            painter.rect_stroke(center, 0., (2., Color32::WHITE), egui::StrokeKind::Outside);
            let label_x = if flipped {
                (preview.right() - label_size.x).max(visible.left())
            } else {
                preview.left()
            };
            label(egui::pos2(label_x, preview.bottom()), galley);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn histogram_counts_only_received_pixels_in_wire_units() {
        let mut raw = RawFrame::default();
        raw.begin(4, 2, p::PIXFMT_RGB888);
        raw.line(1, 0, 2, &[255, 0, 50, 255, 11, 0]);
        let (levels, h) = raw.histogram(false, false);
        assert_eq!(levels, 256);
        assert_eq!([h[0][255], h[1][0], h[2][50], h[2][0]], [2, 1, 1, 1]);
        assert_eq!(h[0].iter().sum::<u32>(), 2);
        raw.begin(4, 2, p::PIXFMT_RGB555);
        raw.line(2, 1, 1, &((31u16 << 10) | (12 << 5) | 5).to_le_bytes());
        let (levels, h) = raw.histogram(false, false);
        assert_eq!(levels, 32);
        assert_eq!([h[0][31], h[1][12], h[2][5]], [1, 1, 1]);
        assert_eq!(h[1].iter().sum::<u32>(), 1);
    }

    #[test]
    fn restored_histogram_uses_only_valid_centers_and_resets_on_recycle() {
        let mut raw = RawFrame::default();
        raw.begin(12, 2, p::PIXFMT_RGB888);
        raw.grid = crate::dots::Grid::manual(1);
        raw.line(2, 0, 4, &[9, 0, 0, 7, 0, 0, 42, 0, 0, 8, 0, 0]);
        raw.line(0, 1, 1, &[99, 0, 0]);
        raw.line(8, 1, 1, &[42, 0, 0]);
        let (_, bins) = raw.histogram(true, false);
        assert_eq!(bins[0][42], 2);
        assert_eq!(bins[0].iter().sum::<u32>(), 2);
        assert_eq!(raw.histogram(false, false).1[0].iter().sum::<u32>(), 6);
        raw.begin(8, 1, p::PIXFMT_RGB555);
        assert_eq!(raw.grid, None);
        raw.grid = crate::dots::Grid::manual(2);
        raw.line(1, 0, 1, &(17u16 << 10).to_le_bytes());
        assert_eq!(raw.histogram(true, false).1[0][17], 1);
    }

    #[test]
    fn inverse_affects_only_restored_histogram() {
        let mut raw = RawFrame::default();
        raw.begin(8, 1, p::PIXFMT_RGB888);
        raw.grid = crate::dots::Grid::manual(5);
        raw.tail = Some(Default::default());
        let rgb: Vec<u8> = [249,249,233,119,38,8,2,0].into_iter().flat_map(|v| [v,0,0]).collect();
        raw.line(0,0,8,&rgb);
        let h = raw.histogram(true,false).1;
        assert_eq!([h[0][244], h[0][8], h[0][38]], [1,1,0]);
        assert_eq!(raw.histogram(false,false).1[0][38],1);
        raw.begin(8,1,p::PIXFMT_RGB888);
        assert!(raw.tail.is_none());
    }

    #[test]
    fn two_sample_histogram_matches_display_and_skips_partial_pairs() {
        let mut raw = RawFrame::default();
        raw.begin(8, 1, p::PIXFMT_RGB888);
        raw.line(0, 0, 8, &[1,0,0, 2,0,0, 3,0,0, 4,0,0, 5,0,0, 6,0,0, 7,0,0, 8,0,0]);
        raw.grid = crate::dots::Grid::manual(6);
        let h = raw.histogram(true, false).1;
        assert_eq!(h[0].iter().sum::<u32>(), 3);
        assert_eq!([h[0][2],h[0][4],h[0][6]], [1;3]);
        assert_eq!(raw.histogram(true, true).1[0][4], 1);
        assert_eq!(raw.histogram(false, false).1[0].iter().sum::<u32>(), 8);
    }

    #[test]
    fn flat_histogram_checks_true_neighbors_and_missing_samples() {
        let mut raw = RawFrame::default();
        raw.begin(16, 2, p::PIXFMT_RGB888);
        raw.grid = crate::dots::Grid::manual(2);
        for (x, g) in [(1, 100), (5, 104), (9, 100), (13, 105)] {
            raw.line(x, 0, 1, &[20, g, 50]);
        }
        raw.line(1, 1, 1, &[20, 105, 50]);
        assert_eq!(raw.histogram(true, true).1[1][104], 1);
        assert_eq!(raw.histogram(true, true).1[0][20], 1);
        assert_eq!(raw.histogram(false, true).1[0][20], 0);
        raw.begin(4, 2, p::PIXFMT_RGB555);
        raw.line(0, 0, 4, &[1, 0, 2, 0, 1, 0, 3, 0]);
        raw.line(0, 1, 2, &[3, 0, 3, 0]);
        let bins = raw.histogram(false, true).1;
        assert_eq!(bins[2][2], 1);
        assert_eq!(bins[2].iter().sum::<u32>(), 1);
    }

    #[test]
    fn rotated_cropped_view_targets_the_same_texel() {
        let rect = Rect::from_min_size(egui::pos2(12., 35.), Vec2::new(100., 200.));
        let range = [4., 10., 12., 20.];
        for (r, expected) in [[6, 27], [11, 27], [11, 17], [6, 17]]
            .into_iter()
            .enumerate()
        {
            let axes = render::screen_axes(range, r as u32);
            let result = sample_at(
                rect,
                axes,
                r % 2 == 1,
                32,
                40,
                rect.min + rect.size() * Vec2::new(0.25, 0.75),
            );
            assert_eq!(result, Some(expected));
        }
    }
}
