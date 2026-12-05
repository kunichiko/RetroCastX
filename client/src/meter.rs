//! パネルの見出しに出すステレオのレベルメーター。
//!
//! 卓のピークメーターを横に倒した形: 左が小さく右が大きい。L と R の2本の間に
//! 目盛りを置き、上の方(-12dB から上)は黄・赤。点いていない所も暗い色で見せて、
//! どこから危ないのかが常に分かるようにする。ピークホールドはオレンジの縦線。
//!
//! ★**測るのは出力コールバックで、主系統の音量とミュートを掛ける前。** 横に
//!   ミュートボタンを置くので、消音していても音が来ているかが見えるようにする。
//!   ボード側の ADC で振り切れていれば 0dB に張り付くので分かる(S/PDIF を混ぜて
//!   いるときは、その音量を掛けて足した値)。
//!
//! 値はコールバックがブロックごとのピークを `AudioStats::peak_bits` へ積み、
//! 描画のたびにここで取り出して(0 に戻して)減衰とホールドを掛ける。

use std::time::Instant;

use eframe::egui;

use crate::audio::AudioStats;

/// 目盛りの下端[dBFS]。これより小さい音は振れない
const FLOOR_DB: f32 = -60.0;
/// 戻りの速さ[dB/s]。卓のピークメーター程度(20dB を 1 秒弱で戻る)
const RELEASE_DB_PER_S: f32 = 24.0;
/// ピークホールドを止めておく時間[s]
const HOLD_S: f32 = 1.5;
/// 黄色にする境目と赤にする境目[dBFS]
const WARN_DB: f32 = -12.0;
const CLIP_DB: f32 = -3.0;

/// dBFS を目盛りの位置 0..1 に。**上の方を広く取る。** 聴いていて気になるのは
/// -30dB から上なので、そこへ幅の 7 割を使い、下は 3 割に詰める。
pub fn db_to_pos(db: f32) -> f32 {
    let db = db.clamp(FLOOR_DB, 0.0);
    if db < -30.0 {
        0.3 * (db - FLOOR_DB) / (-30.0 - FLOOR_DB)
    } else {
        0.3 + 0.7 * (db + 30.0) / 30.0
    }
}

pub fn amp_to_db(a: f32) -> f32 {
    if a <= 0.0 {
        FLOOR_DB
    } else {
        (20.0 * a.log10()).max(FLOOR_DB)
    }
}

/// 1 チャンネル分の振れとホールド
#[derive(Clone, Copy, Debug)]
pub struct Channel {
    /// いま出している振れ[dBFS]
    pub level_db: f32,
    /// ピークホールド[dBFS]
    pub hold_db: f32,
    /// ホールドしてからの経過[s]
    pub hold_age: f32,
}

impl Default for Channel {
    fn default() -> Self {
        Self { level_db: FLOOR_DB, hold_db: FLOOR_DB, hold_age: 0.0 }
    }
}

impl Channel {
    /// 前回からの `dt` 秒の間のピーク(振幅 0..)を入れる。
    /// 上がるときは即座、下がるときは `RELEASE_DB_PER_S` で戻す
    pub fn feed(&mut self, peak: f32, dt: f32) {
        let db = amp_to_db(peak);
        self.level_db = db.max(self.level_db - RELEASE_DB_PER_S * dt).max(FLOOR_DB);
        if db >= self.hold_db {
            self.hold_db = db;
            self.hold_age = 0.0;
        } else {
            self.hold_age += dt;
            if self.hold_age > HOLD_S {
                self.hold_db = (self.hold_db - RELEASE_DB_PER_S * dt).max(self.level_db);
            }
        }
    }

    fn idle(&self) -> bool {
        self.level_db <= FLOOR_DB && self.hold_db <= FLOOR_DB
    }
}

#[derive(Default)]
pub struct LevelMeter {
    pub ch: [Channel; 2],
    last: Option<Instant>,
}

impl LevelMeter {
    /// 統計から前回以降のピークを取り出して振れを進める。再生器が無ければ 0 として戻していく
    pub fn update(&mut self, stats: Option<&AudioStats>) {
        let now = Instant::now();
        // 初回とパネルを隠していた後は、間が空いた分で一気に戻す(残像を出さない)
        let dt = self.last.map_or(0.0, |t| (now - t).as_secs_f32()).min(5.0);
        self.last = Some(now);
        let peaks = stats.map_or([0.0; 2], |s| s.take_peaks());
        for (c, p) in self.ch.iter_mut().zip(peaks) {
            c.feed(p, dt);
        }
    }

    /// 目盛りを描く。`ui` の残りの幅いっぱいを使う
    pub fn show(&mut self, ui: &mut egui::Ui, stats: Option<&AudioStats>) {
        self.update(stats);
        let w = ui.available_width().max(60.0);
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 24.0), egui::Sense::hover());
        let p = ui.painter_at(rect.expand(1.0));

        const BAR_H: f32 = 5.0;
        const LABEL_W: f32 = 8.0;
        let font = egui::FontId::monospace(7.5);
        let dim_ink = egui::Color32::from_gray(110);
        let x0 = rect.left() + LABEL_W;
        let x1 = rect.right() - 2.0;
        let x_of = |db: f32| x0 + (x1 - x0) * db_to_pos(db);

        let bars = [
            ("L", egui::Rect::from_min_max(egui::pos2(x0, rect.top() + 1.0),
                                           egui::pos2(x1, rect.top() + 1.0 + BAR_H))),
            ("R", egui::Rect::from_min_max(egui::pos2(x0, rect.bottom() - 1.0 - BAR_H),
                                           egui::pos2(x1, rect.bottom() - 1.0))),
        ];
        // (下端, 上端, 点いた色, 消えた色)
        let zones = [
            (FLOOR_DB, WARN_DB, egui::Color32::from_rgb(0x3D, 0xE0, 0x3D),
             egui::Color32::from_rgb(0x13, 0x2B, 0x15)),
            (WARN_DB, CLIP_DB, egui::Color32::from_rgb(0xF5, 0xC5, 0x2A),
             egui::Color32::from_rgb(0x3A, 0x2E, 0x10)),
            (CLIP_DB, 0.0, egui::Color32::from_rgb(0xF0, 0x3A, 0x2A),
             egui::Color32::from_rgb(0x40, 0x16, 0x12)),
        ];
        for ((name, bar), c) in bars.iter().zip(&self.ch) {
            p.text(egui::pos2(rect.left(), bar.center().y), egui::Align2::LEFT_CENTER,
                   *name, font.clone(), dim_ink);
            for &(lo, hi, on, off) in &zones {
                let (a, b) = (x_of(lo), x_of(hi));
                p.rect_filled(egui::Rect::from_x_y_ranges(a..=b, bar.y_range()), 0.0, off);
                let lit = x_of(c.level_db.min(hi));
                if c.level_db > lo && lit > a {
                    p.rect_filled(egui::Rect::from_x_y_ranges(a..=lit, bar.y_range()), 0.0, on);
                }
            }
            if c.hold_db > FLOOR_DB {
                let x = x_of(c.hold_db).min(x1 - 1.0);
                p.rect_filled(egui::Rect::from_x_y_ranges(x..=x + 1.5, bar.y_range()), 0.0,
                              crate::theme::AMBER);
            }
        }
        // 目盛り(2本の間)。端の数字は枠からはみ出さないよう寄せる
        let mid = rect.center().y;
        for db in [-40.0f32, -30.0, -20.0, -12.0, -6.0, -3.0, 0.0] {
            let x = x_of(db);
            let tick = egui::Stroke::new(1.0, egui::Color32::from_gray(70));
            p.line_segment([egui::pos2(x, bars[0].1.bottom() + 1.0),
                            egui::pos2(x, bars[0].1.bottom() + 2.5)], tick);
            p.line_segment([egui::pos2(x, bars[1].1.top() - 2.5),
                            egui::pos2(x, bars[1].1.top() - 1.0)], tick);
            let label = format!("{}", -db as i32);
            let align = if db == 0.0 { egui::Align2::RIGHT_CENTER } else { egui::Align2::CENTER_CENTER };
            let x = if db == 0.0 { x + 2.0 } else { x };
            p.text(egui::pos2(x, mid), align, label, font.clone(), dim_ink);
        }
        resp.on_hover_text(format!(
            "音声のレベル(dBFS、音量・ミュートを掛ける前)\nL {:.1} dB / R {:.1} dB\n\
             右端の赤まで振れたら入力で割れています",
            self.ch[0].level_db, self.ch[1].level_db));

        // 映像が無い間は描画が 250ms おきなので、振れている間だけ細かく描き直す
        if !self.ch.iter().all(Channel::idle) {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(30));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_is_monotonic_and_spans_0_to_1() {
        assert_eq!(db_to_pos(-100.0), 0.0);
        assert_eq!(db_to_pos(FLOOR_DB), 0.0);
        assert!((db_to_pos(0.0) - 1.0).abs() < 1e-6);
        assert!((db_to_pos(-30.0) - 0.3).abs() < 1e-6);
        let mut prev = -1.0;
        for i in 0..=60 {
            let x = db_to_pos(-60.0 + i as f32);
            assert!(x > prev, "{i}");
            prev = x;
        }
    }

    #[test]
    fn full_scale_is_0db() {
        assert!(amp_to_db(1.0).abs() < 1e-6);
        assert!((amp_to_db(0.5) + 6.02).abs() < 0.01);
        assert_eq!(amp_to_db(0.0), FLOOR_DB);
    }

    /// 上がるのは即座、下がるのはゆっくり
    #[test]
    fn rises_instantly_and_falls_slowly() {
        let mut c = Channel::default();
        c.feed(1.0, 0.016);
        assert!(c.level_db.abs() < 1e-6);
        c.feed(0.0, 0.5);
        assert!((c.level_db + RELEASE_DB_PER_S * 0.5).abs() < 1e-3, "{}", c.level_db);
        for _ in 0..200 {
            c.feed(0.0, 0.05);
        }
        assert_eq!(c.level_db, FLOOR_DB);
    }

    /// ホールドは HOLD_S の間動かず、その後に落ちる
    #[test]
    fn hold_stays_then_falls() {
        let mut c = Channel::default();
        c.feed(0.5, 0.016);
        let h = c.hold_db;
        for _ in 0..14 {
            c.feed(0.0, 0.1);
        }
        assert_eq!(c.hold_db, h, "1.4 秒で落ちた");
        for _ in 0..5 {
            c.feed(0.0, 0.1);
        }
        assert!(c.hold_db < h, "1.9 秒経っても落ちない");
        assert!(c.hold_db >= c.level_db);
    }

    /// 統計のピークは取り出すと 0 に戻る(次の描画で同じ山を二度数えない)
    #[test]
    fn peaks_are_taken_once() {
        let s = AudioStats::default();
        s.note_peaks(0.25, 0.75);
        s.note_peaks(0.5, 0.1);
        assert_eq!(s.take_peaks(), [0.5, 0.75]);
        assert_eq!(s.take_peaks(), [0.0, 0.0]);
    }
}
