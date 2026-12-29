//! 管面の調整ウインドウ。
//!
//! ★**幅と位置ではなく、四辺の位置で合わせる。** 設定は実機のつまみと同じ
//!   「幅と位置」で持っているが、幅を回すと左右が一緒に動き、位置を回すと合わせた
//!   反対側がずれるので、スライダーでは合わせにくかった。ここでは辺を1つずつ動かし、
//!   ほかの辺が動かないように幅と位置の両方を計算し直す。
//!
//! 辺の位置は [h0, h1, v0, v1]。横はラインの、縦はフレームの1周期に対する割合で、
//! `render::Params::effective_window` と同じもの。
//!
//! 画面には回転した後の向きで出す。「左」は画面で見た左で、回転していれば信号の
//! 上下のどちらかにあたる(`View`)。

use crate::*;
use std::time::{Duration, Instant};

/// 全体図で、1周期の外側に見せる余白(周期に対する割合)。管面が周期より少し広い
/// 設定(640x480 を 90% で映すと縦が 101% になる)でも枠が見えるように取る
const MARGIN: f32 = 0.05;
/// 管面の最小の大きさ(周期に対する割合)。`effective_window` の下限より大きく取る
const MIN_SPAN: f32 = 0.1;

/// 四隅の拡大表示の幅(まわりのキーを含む)
const SIDE_W: f32 = 204.0;
/// 拡大表示の四辺に付けるキーの太さと、間の隙間
const KEY_W: f32 = 26.0;
const KEY_GAP: f32 = 3.0;
/// 拡大表示の大きさ。
///
/// ★**辺の拡大の太さも同じにする。** 1マスの大きさと線の位置がそろうので、四隅と辺の
///   線が1本につながって見える
const ZOOM: f32 = SIDE_W - 2.0 * (KEY_W + KEY_GAP);

/// 窓の四辺 → [H幅, H位置, V幅, V位置]。`effective_window` の逆
pub fn mon_from_edges(e: [f32; 4]) -> [f32; 4] {
    [e[1] - e[0], 0.5 - (e[0] + e[1]) * 0.5, e[3] - e[2], 0.5 - (e[2] + e[3]) * 0.5]
}

/// 中心を保って、四辺の間隔を `k` 倍にする
fn scale_edges(e: [f32; 4], k: f32) -> [f32; 4] {
    let axis = |a: f32, b: f32| {
        let (c, h) = ((a + b) * 0.5, (b - a) * 0.5 * k);
        [c - h, c + h]
    };
    let ([h0, h1], [v0, v1]) = (axis(e[0], e[1]), axis(e[2], e[3]));
    [h0, h1, v0, v1]
}

/// 管面の幅と高さの比(周期に対する割合どうし)が `c` になるように、中心を保って直す。
///
/// 絵が管面に占める割合(横と縦の大きい方)は変えない。広げる側だけを動かすと、比を
/// 何度か切り替えるうちに絵がどんどん小さくなる
fn with_ratio(e: [f32; 4], act: Option<[f32; 2]>, c: f32) -> [f32; 4] {
    let (w, h) = (e[1] - e[0], e[3] - e[2]);
    let (w2, h2) = match act {
        Some([aw, ah]) => {
            let share = (aw / w).max(ah / h);
            let w2 = (aw / share).max(ah / share * c);
            (w2, w2 / c)
        }
        // 絵が測れなければ、どちらの軸も縮めない。縮めると、収まっていた絵が切れうる
        None => { let w2 = w.max(h * c); (w2, w2 / c) }
    };
    let (x, y) = ((e[0] + e[1]) * 0.5, (e[2] + e[3]) * 0.5);
    [x - w2 * 0.5, x + w2 * 0.5, y - h2 * 0.5, y + h2 * 0.5]
}

/// 比を合わせるときに使う、絵の [幅, 高さ](周期に対する割合)。信用できなければ None。
///
/// ★**下限は `autofit_ready` の半分より低く取る。** X68000 の 512 ドットの画面は
///   ラインの 42% しかなく、半分で切ると測れていないことになる。そのとき幅を保って
///   高さを縮めていたので、1:1 に合わせると上下が管面の外に出た(2026-12-29)
fn ratio_act(p: &render::Params) -> Option<[f32; 2]> {
    if p.htotal == 0 || p.vtotal <= 0.0 {
        return None;
    }
    let act = [p.act_w as f32 / p.htotal as f32, p.act_h as f32 / p.vtotal];
    act.iter().all(|v| (0.33..0.98).contains(v)).then_some(act)
}

/// 1ドットが横に何サンプル・縦に何ラインか。絵の変わり目の並びから測る。
///
/// ★**同期からは決まらない。** X68000 の 256 ドットのゲーム(1ドット = 3サンプル × 2ライン)は
///   768x512 と信号が同じなので、画素を見るしかない。
/// 変わり目が、幅 n の区切りの同じ位置に集まっていれば1ドットは n。いちばん大きい n を採る。
/// 絵が少なくて決まらなければ None
fn measure_dots(rgba: &[u8], width: usize, px: usize) -> [Option<u32>; 2] {
    let rows = rgba.len() / 4 / width.max(1);
    // これより小さい差は雑音とみなす(3色の合計)
    const NOISE: u32 = 48;
    let diff = |a: usize, b: usize| {
        let d = (0..3).map(|c| rgba[a * 4 + c].abs_diff(rgba[b * 4 + c]) as u32).sum::<u32>();
        if d > NOISE { d as u64 } else { 0 }
    };
    let mut cols = vec![0u64; width];
    let lines = rows / px.max(1);
    let mut rows_e = vec![0u64; lines];
    // 全部見なくても足りる。横は 3 ラインおき、縦は 5 サンプルおき
    for y in (0..lines).step_by(3) {
        let at = y * px * width;
        for x in 1..width {
            // 1回の変化が2サンプルにまたがっても(X68000 は最初のサンプルで 64%)、
            // 大きい方が残るように2乗する。縦はまたがらないのでそのまま
            cols[x] += diff(at + x, at + x - 1).pow(2);
        }
    }
    for y in 1..lines {
        for x in (0..width).step_by(5) {
            rows_e[y] += diff(y * px * width + x, (y - 1) * px * width + x);
        }
    }
    let period = |e: &[u64], steps: &[usize]| {
        let total: u64 = e.iter().sum();
        // 変わり目のある場所が少ないと、たまたま揃っているだけかもしれない。数本の強い線
        // (色帯の境目など)だけで決まらないように、強さをならした本数で数える
        let sq: f64 = e.iter().map(|v| (*v as f64).powi(2)).sum();
        if sq == 0.0 || (total as f64).powi(2) / sq < 24.0 {
            return None;
        }
        Some(steps.iter().copied().find(|n| {
            let best = (0..*n).map(|p| e.iter().skip(p).step_by(*n).sum::<u64>()).max().unwrap_or(0);
            // 散らばっていれば 1/n。0(散らばり)〜1(1か所)に直して比べる
            let (share, even) = (best as f32 / total as f32, 1.0 / *n as f32);
            // 本当の幅の倍を試すと、大きくても 0.4 ほどにしかならない
            (share - even) / (1.0 - even) > 0.47
        }).unwrap_or(1) as u32)
    };
    [period(&cols, &[6, 4, 3, 2]), period(&rows_e, &[4, 3, 2])]
}

/// 1ドットの大きさの測定。続けて同じ答えが出たら採る
#[derive(Default)]
struct DotSize {
    wait: u32,
    key: u64,
    next: [(u32, u32); 2],
    now: [Option<u32>; 2],
}

impl DotSize {
    fn feed(&mut self, key: u64, measure: impl FnOnce() -> [Option<u32>; 2]) {
        if key != self.key {
            *self = Self { key, ..Default::default() };
        }
        // 測るのは描画の 10 回に1回
        self.wait = (self.wait + 1) % 10;
        if self.wait != 1 {
            return;
        }
        for (i, v) in measure().into_iter().enumerate() {
            let Some(v) = v else { continue };
            self.next[i] = if self.next[i].0 == v { (v, self.next[i].1 + 1) } else { (v, 1) };
            if self.next[i].1 >= 3 {
                self.now[i] = Some(v);
            }
        }
    }
}

/// 辺 `i` を `v` へ。向かいの辺を越えず、周期から離れすぎない範囲に収める
fn set_edge(e: &mut [f32; 4], i: usize, v: f32) {
    let other = e[i ^ 1];
    e[i] = if i % 2 == 0 { v.clamp(-1.0, (other - MIN_SPAN).max(-1.0)) }
           else { v.clamp((other + MIN_SPAN).min(2.0), 2.0) };
}

/// 辺 `i` を `steps` 目盛り動かす。`units` は1周期の目盛りの数(サンプルかライン)、
/// `origin` は周期の頭が目盛りのいくつにあたるか。半端な位置にあれば、まず目盛りに乗せる
pub fn step_edge(e: &mut [f32; 4], i: usize, steps: i32, units: f32, origin: f32) {
    if steps == 0 || units <= 0.0 {
        return;
    }
    let pos = e[i] * units - origin;
    // 乗っているかの判定。f32 の誤差(1000 目盛りで 0.0001 ほど)より大きく取る
    let near = pos.round();
    let base = if (pos - near).abs() < 0.02 { near }
               else if steps > 0 { pos.floor() } else { pos.ceil() };
    set_edge(e, i, (base + steps as f32 + origin) / units);
}

/// 画面の向きと信号の向きの対応。`render::screen_axes` と同じ回し方
#[derive(Clone, Copy, Debug)]
pub struct View {
    rotate: u32,
}

impl View {
    /// 画面の軸(0=横 1=縦)に並ぶ信号の軸(0=ラインの中 1=ライン)
    fn axis(self, screen: usize) -> usize {
        if self.rotate % 2 == 1 { 1 - screen } else { screen }
    }

    /// 画面の軸に、信号が逆向きに並ぶか
    fn reversed(self, screen: usize) -> bool {
        matches!((self.rotate % 4, screen), (1, 0) | (2, _) | (3, 1))
    }

    /// 画面の辺(軸と、左・上=0 / 右・下=1)→ 窓の辺の番号
    pub fn edge(self, screen: usize, side: usize) -> usize {
        self.axis(screen) * 2 + (side ^ self.reversed(screen) as usize)
    }

    /// 画面で正の向き(右・下)が、信号ではどちらか
    fn sign(self, screen: usize) -> i32 {
        if self.reversed(screen) { -1 } else { 1 }
    }
}

/// 押しっぱなしで繰り返すキー。押した瞬間に1つ、少し待ってから続けて動く
#[derive(Default)]
struct Hold {
    /// (キー, 押した時刻, 次に動かす時刻)
    held: Option<(usize, Instant, Instant)>,
}

impl Hold {
    /// 今回動かす数。`down` は押されているか、`clicked` は離された瞬間か
    fn poll(&mut self, key: usize, down: bool, clicked: bool, now: Instant) -> i32 {
        const WAIT: Duration = Duration::from_millis(400);
        const EVERY: Duration = Duration::from_millis(50);
        const FAST_AFTER: Duration = Duration::from_millis(2000);
        match self.held {
            Some((k, since, next)) if k == key => {
                if !down {
                    self.held = None;
                    0
                } else if now < next {
                    0
                } else {
                    self.held = Some((k, since, now + EVERY));
                    if now - since > FAST_AFTER { 4 } else { 1 }
                }
            }
            _ if down => {
                self.held = Some((key, now, now + WAIT));
                1
            }
            // 描画の間に押して離されると、押されている状態を見ない
            _ => clicked as i32,
        }
    }
}

/// 全体図でつかんでいるもの
struct Grab {
    /// 画面の軸ごとの、動かす辺(左・上, 右・下)
    sides: [[bool; 2]; 2],
    edges: [f32; 4],
    at: egui::Pos2,
    /// つかんだときのモード。替わったら放す(前のモードの位置を書かない)
    key: u32,
    /// 全体図の比。動かすと比が変わるので、つかんでいる間は止めておく
    aspect: f32,
}

/// 調整ウインドウの状態(保存しない)
#[derive(Default)]
pub struct State {
    pub open: bool,
    /// 拡大表示に使う、いまの絵。開いている間だけ持つ
    pub frame: Option<Arc<assembler::CompletedFrame>>,
    /// 拡大表示の広さ(0 は未設定で、7 とみなす)
    cells: usize,
    /// 合わせる位置(管面に対する割合。0.9 か 1.0)と、決めたときのモード。
    ///
    /// ★**「90% で合わせる」では、絵の端は管面の端ではなく 90% の位置に来る。**
    ///   管面の端を拡大しても黒しか映らないので、拡大も矢印もこの位置で行う
    fill: Option<(f32, u32)>,
    dots: DotSize,
    /// 1ドットの [横のサンプル数, 縦のライン数] を手で選んだ値。0 は自動
    dots_manual: [f32; 2],
    /// 「合わせる」の欄のドット比 [横, 縦]。0 は未入力(1 とみなす)
    want: [f32; 2],
    hold: Hold,
    grab: Option<Grab>,
}

impl State {
    /// 「90% / 100% で合わせる」に合わせて、拡大する位置を替える
    pub fn follow(&mut self, fill: f32, key: u32) {
        self.fill = Some((fill, key));
    }

    /// いまの合わせ方から決め直す
    pub fn forget_fill(&mut self) {
        self.fill = None;
    }
}

/// 拡大する場所。画面の軸ごとに決める
#[derive(Clone, Copy, PartialEq)]
enum Spot {
    /// 合わせる位置の辺(左・上=0 / 右・下=1)
    Edge(usize),
    /// 2つの辺の中央
    Middle,
}

/// 信号の1軸の目盛り
#[derive(Clone, Copy)]
struct Units {
    /// 1周期の目盛りの数(サンプル / ライン)
    per: f32,
    /// 周期の頭から絵の 0 番目まで
    origin: f32,
    /// 1目盛りがバッファの何画素か(プログレッシブの縦は2行で1ライン)
    px: usize,
}

const TUBE: egui::Color32 = theme::ACCENT;
const VIDEO: egui::Color32 = theme::AMBER;

impl Session {
    /// いま管面に映している範囲(四辺)
    fn tube_edges(&self) -> [f32; 4] {
        self.render_params().effective_window()
    }

    /// 合わせる位置(0.9 か 1.0)。まだ決めていないモードでは、いまの絵が管面に
    /// 占める割合から決める。機種の初期値は 90% なので、測れないときも 90%
    fn adjust_fill(&mut self) -> f32 {
        if let Some((f, key)) = self.tube_adjust.fill && key == self.mon_key {
            return f;
        }
        let p = self.render_params();
        let e = self.tube_edges();
        let share = if self.mon_key == MON_KEY_NTSC {
            MON_NTSC[0] / (e[1] - e[0]).max(0.01)
        } else if geometry::autofit_ready(&p) {
            p.act_w as f32 / p.htotal as f32 / (e[1] - e[0]).max(0.01)
        } else {
            return geometry::FIT_FILL;
        };
        let f = if share > 0.95 { 1.0 } else { geometry::FIT_FILL };
        self.tube_adjust.fill = Some((f, self.mon_key));
        f
    }

    /// 1ドットの [横のサンプル数, 縦のライン数]。測れなければ機種の分周から
    fn dot_size(&self) -> [f32; 2] {
        let st = &self.tube_adjust;
        let auto = [
            if self.frame_dots512.is_some() { 1.5 }
            else { st.dots.now[0].unwrap_or_else(|| self.oversample_now().max(1)) as f32 },
            st.dots.now[1].unwrap_or(1) as f32,
        ];
        [0, 1].map(|i| if st.dots_manual[i] > 0.0 { st.dots_manual[i] } else { auto[i] })
    }

    /// 1サンプル × 1ラインの、画面での [横, 縦] の大きさ(比だけに意味がある)
    fn cell_shape(&self, p: &render::Params, units: [Units; 2]) -> [f32; 2] {
        let e = p.effective_window();
        let w = self.shown_tube_aspect() / ((e[1] - e[0]) * units[0].per);
        let h = 1.0 / ((e[3] - e[2]) * units[1].per);
        if p.rotate % 2 == 1 { [h, w] } else { [w, h] }
    }

    /// 画面で見たドット比。横を 1 としたときの縦
    fn dot_ratio(&self) -> f32 {
        let p = self.render_params();
        let c = self.cell_shape(&p, self.units(&p));
        let d = self.dot_size();
        let d = if p.rotate % 2 == 1 { [d[1], d[0]] } else { d };
        (c[1] * d[1]) / (c[0] * d[0])
    }

    /// ドット比が 1:`want` になるように、映す範囲を変える
    fn fit_dot_ratio(&mut self, want: f32) {
        let p = self.render_params();
        let g = self.guide_edges();
        let now = self.dot_ratio();
        if !(want > 0.0 && now.is_finite() && now > 0.0) {
            return;
        }
        // 縦に伸ばすには、信号の横を広く(回転していれば縦を広く)映す
        let k = if p.rotate % 2 == 1 { now / want } else { want / now };
        let c = (g[1] - g[0]) / (g[3] - g[2]) * k;
        let act = if self.mon_key == MON_KEY_NTSC {
            Some([MON_NTSC[0], MON_NTSC[2]])
        } else {
            ratio_act(&p)
        };
        self.set_guide_edges(with_ratio(g, act, c));
    }

    /// ドット比の表示と、合わせるボタン
    fn dot_ratio_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let now = self.dot_ratio();
            ui.label("ドット比(横:縦)");
            ui.label(egui::RichText::new(format!("1 : {now:.3}")).monospace().strong().color(TUBE))
                .on_hover_text("画面で見た1ドットの形です。管面の縦横比と、映している範囲から計算しています");
            ui.separator();
            // 管面の比が映す範囲で決まる設定では、範囲を変えてもドットの形は変わらない
            let can = self.tube_time_based || self.tube_aspect_eff() > 0.0;
            ui.add_enabled_ui(can, |ui| {
                let mut v = self.tube_adjust.want.map(|v| if v > 0.0 { v } else { 1.0 });
                let mut changed = false;
                for i in 0..2 {
                    if i == 1 {
                        ui.label(":");
                    }
                    changed |= ui.add(egui::DragValue::new(&mut v[i]).speed(0.01).range(0.1..=100.0)
                                      .max_decimals(3))
                        .on_hover_text(["横", "縦"][i]).changed();
                }
                if changed {
                    self.tube_adjust.want = v;
                }
                if ui.button("に合わせる")
                    .on_hover_text("映す範囲の幅と高さを変えて、この比に合わせます。中心は動かず、\n\
                                    映像が今より大きくはみ出すこともありません")
                    .clicked()
                {
                    self.fit_dot_ratio(v[1] / v[0]);
                }
            });
            // ドット比を合わせる操作とは別のものなので、右端に離す
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| self.dot_size_ui(ui));
        });
    }

    /// 1ドットの大きさ。右から左へ並べる
    fn dot_size_ui(&mut self, ui: &mut egui::Ui) {
        let size = self.dot_size();
        let steps: [&[f32]; 2] = [&[1.0, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0], &[1.0, 2.0, 3.0, 4.0]];
        for i in [1, 0] {
            let cur = &mut self.tube_adjust.dots_manual[i];
            let unit = ["サンプル", "ライン"][i];
            ui.label(unit);
            egui::ComboBox::from_id_salt(("dot_size", i))
                .width(76.0)
                .selected_text(if *cur > 0.0 { format!("{cur}") } else { format!("自動({})", size[i]) })
                .show_ui(ui, |ui| {
                    ui.selectable_value(cur, 0.0, "自動");
                    for v in steps[i] {
                        ui.selectable_value(cur, *v, format!("{v}"));
                    }
                })
                .response
                .on_hover_text(format!("機種の1ドットが何{unit}か。自動は、映像の変わり目の並びから測ります。\n\
                                        違っていたら選んでください"));
            ui.label(["横", "縦"][i]);
        }
        ui.label("1ドット =");
    }

    /// 合わせる位置の四辺
    fn guide_edges(&mut self) -> [f32; 4] {
        let f = self.adjust_fill();
        scale_edges(self.tube_edges(), f)
    }

    fn set_guide_edges(&mut self, g: [f32; 4]) {
        let f = self.adjust_fill();
        self.set_tube_edges(scale_edges(g, 1.0 / f));
    }

    fn set_tube_edges(&mut self, e: [f32; 4]) {
        if self.tube_time_based {
            self.mon = mon_from_edges(e);
        } else {
            self.window = e;
        }
        self.fit_full_next = false;
        self.mark_settings_dirty();
    }

    /// 管面の調整の別ウインドウを1フレーム描く。モバイルは別ウインドウを持てないので
    /// パネルのスライダーのまま
    pub(crate) fn tube_adjust_window(&mut self, ctx: &egui::Context) {
        if MOBILE || !self.tube_adjust.open {
            return;
        }
        self.poll_timing_sync();
        let builder = egui::ViewportBuilder::default()
            .with_title("管面の調整")
            .with_inner_size([1200.0, 870.0])
            .with_min_inner_size([940.0, 710.0]);
        let id = egui::ViewportId::from_hash_of(("retrocastx-tube-adjust", self.slot_id));
        ctx.show_viewport_immediate(id, builder, |ui, _class| {
            if ui.ctx().input(|i| i.viewport().close_requested()) {
                self.tube_adjust.open = false;
            }
            self.fit_shortcut(ui.ctx());
            self.tube_adjust_ui(ui);
        });
        if !self.tube_adjust.open {
            self.tube_adjust = State::default();
        }
    }

    pub(crate) fn tube_adjust_ui(&mut self, ui: &mut egui::Ui) {
        if self.tube_adjust.cells == 0 {
            self.tube_adjust.cells = 7;
        }
        if let Some(f) = self.tube_adjust.frame.clone().filter(|f| f.width > 1) {
            let key = {
                let m = self.shared.mode.lock().unwrap();
                // 262/263 の交互は同じモードなので、ライン数は粗く見る
                m.as_ref().map_or(0, |m| (m.htotal as u64) << 32 | (m.vtotal as u64 / 8) << 8
                                  | (m.mflags & 1) as u64)
            };
            let px = geometry::slot_k(self.shared.mode.lock().unwrap().as_ref()) as usize;
            // 手で選んだ大きさは、選んだときのモードだけのもの
            if key != self.tube_adjust.dots.key {
                self.tube_adjust.dots_manual = [0.0; 2];
            }
            self.tube_adjust.dots.feed(key, || measure_dots(&f.rgba, f.width, px));
        }
        egui::Panel::top("tube_adjust_bar").show(ui, |ui| {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                self.fit_button_ui(ui);
                ui.separator();
                ui.label("拡大");
                let now = self.adjust_fill();
                let mut fill = now;
                for f in [geometry::FIT_FILL, 1.0] {
                    ui.selectable_value(&mut fill, f, format!("{:.0}%の位置", f * 100.0))
                        .on_hover_text("まわりに拡大する位置です。矢印もこの位置を動かします。\n\
                                        選んだだけでは映る範囲は変わりません");
                }
                // 測れるまでの仮の値は控えない
                if fill != now {
                    self.tube_adjust.follow(fill, self.mon_key);
                }
                ui.add_space(8.0);
                for n in [7usize, 15, 31] {
                    ui.selectable_value(&mut self.tube_adjust.cells, n, format!("{n}×{n}"))
                        .on_hover_text("拡大表示に並べるマスの数の目安です。1マスは1サンプル × 1ラインで、\n\
                                        画面で見た形で描くので、細い方の向きには多めに並びます");
                }
            });
            ui.add_space(2.0);
            if self.render_params().htotal > 0 {
                self.dot_ratio_ui(ui);
                ui.add_space(2.0);
            }
        });
        let ready = {
            let p = self.render_params();
            p.htotal > 0 && p.vtotal > 0.0
        };
        egui::CentralPanel::default().show(ui, |ui| {
            if !ready {
                ui.centered_and_justified(|ui| ui.weak("映像のモードをまだ受けていません"));
                return;
            }
            let area = ui.available_rect_before_wrap();
            // 四隅。下の2つは下端にそろえ、間に左右の辺の拡大を置く
            let inset = KEY_W + KEY_GAP;
            for side in 0..2 {
                let x = if side == 0 { area.left() } else { area.right() - SIDE_W };
                for row in 0..2 {
                    let y = if row == 0 { area.top() } else { area.bottom() - SIDE_W };
                    let r = egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(SIDE_W, SIDE_W));
                    ui.scope_builder(egui::UiBuilder::new().max_rect(r), |ui| {
                        self.corner_ui(ui, [side, row]);
                    });
                }
                let gap = egui::Rect::from_center_size(
                    egui::pos2(x + SIDE_W * 0.5, area.center().y),
                    egui::vec2(ZOOM, area.height() - 2.0 * SIDE_W - 16.0));
                self.side_ui(ui, gap, [Spot::Edge(side), Spot::Middle]);
            }
            let mid = egui::Rect::from_min_max(
                egui::pos2(area.left() + SIDE_W + 16.0, area.top()),
                egui::pos2(area.right() - SIDE_W - 16.0, area.bottom()));
            let strip = |y: f32| egui::Rect::from_min_size(egui::pos2(mid.left(), y), egui::vec2(mid.width(), ZOOM));
            self.side_ui(ui, strip(mid.top() + inset), [Spot::Middle, Spot::Edge(0)]);
            self.side_ui(ui, strip(mid.bottom() - inset - ZOOM), [Spot::Middle, Spot::Edge(1)]);
            let mid = mid.shrink2(egui::vec2(0.0, inset + ZOOM + 10.0));
            ui.scope_builder(egui::UiBuilder::new().max_rect(mid), |ui| self.overview_ui(ui));
        });
    }

    /// 信号の軸ごとの目盛り(0=横、サンプル / 1=縦、ライン)
    fn units(&self, p: &render::Params) -> [Units; 2] {
        let k = geometry::slot_k(self.shared.mode.lock().unwrap().as_ref());
        [Units { per: p.htotal as f32, origin: p.hs_offset as f32, px: 1 },
         Units { per: p.vtotal / k as f32, origin: p.vbp as f32 / k as f32, px: k as usize }]
    }

    /// 角1つぶん(管面の角か、その 90% の位置): 拡大表示と上下左右のキー。`corner` は [右か, 下か]
    fn corner_ui(&mut self, ui: &mut egui::Ui, corner: [usize; 2]) {
        let p = self.render_params();
        let view = View { rotate: p.rotate };
        let units = self.units(&p);
        let mut e = self.guide_edges();
        let whole = self.adjust_fill() == 1.0;

        // 拡大表示の四辺にキーを付けて、ひとまとまりにする
        let (all, _) = ui.allocate_exact_size(egui::Vec2::splat(SIDE_W), egui::Sense::hover());
        let r = all.shrink(KEY_W + KEY_GAP);
        self.magnifier(ui.painter(), r, corner.map(Spot::Edge), view, units, e, whole);

        // キー。横のキーは縦の辺(左か右)、縦のキーは横の辺(上か下)を動かす
        let mut moves = [0i32; 2];
        let now = Instant::now();
        let fast = if ui.input(|i| i.modifiers.shift) { 10 } else { 1 };
        let hold = &mut self.tube_adjust.hold;
        let mut key = |text: &str, axis: usize, dir: i32| {
            // その向きの辺に沿って、拡大表示と同じ長さに伸ばす
            let mut at = r;
            if dir < 0 {
                (at.min[axis], at.max[axis]) = (all.min[axis], all.min[axis] + KEY_W);
            } else {
                (at.min[axis], at.max[axis]) = (all.max[axis] - KEY_W, all.max[axis]);
            }
            let id = corner[0] * 8 + corner[1] * 4 + axis * 2 + (dir > 0) as usize;
            let edge = [["左の辺", "右の辺"], ["上の辺", "下の辺"]][axis][corner[axis]];
            let to = [["左", "右"], ["上", "下"]][axis][(dir > 0) as usize];
            let b = ui.put(at, egui::Button::new(text).sense(egui::Sense::click_and_drag()))
                .on_hover_text(format!("{edge}を{to}へ動かします。ほかの辺は動きません。\n\
                                        押し続けると続けて動き、Shift を押しながらだと10倍動きます"));
            let down = b.is_pointer_button_down_on();
            moves[axis] += dir * hold.poll(id, down, b.clicked(), now);
        };
        key("⏶", 1, -1);
        key("⏴", 0, -1);
        key("⏵", 0, 1);
        key("⏷", 1, 1);
        if moves != [0, 0] {
            for axis in 0..2 {
                let u = units[view.axis(axis)];
                step_edge(&mut e, view.edge(axis, corner[axis]),
                          moves[axis] * view.sign(axis) * fast, u.per, u.origin);
            }
            self.set_guide_edges(e);
        }
    }

    /// 映像の一部を拡大して描く。`at` は画面の軸(横, 縦)ごとの場所。
    /// 線の外側は、管面の端なら(`whole`)映らないので暗くする。
    ///
    /// ★**マスの形は、画面で見た形にそろえる。** 1マスは1サンプル × 1ラインで、長い方の辺が
    ///   `ZOOM` の n 分の1。四隅と辺で同じ大きさ・同じ線の位置になる
    #[allow(clippy::too_many_arguments)]
    fn magnifier(&self, painter: &egui::Painter, area: egui::Rect, at: [Spot; 2],
                 view: View, units: [Units; 2], e: [f32; 4], whole: bool) {
        let n = self.tube_adjust.cells as f32;
        // 線の外側に見せる割合。7 マスなら外 2・内 5
        let out = ZOOM * ((n + 1.0) / 4.0).floor() / n;
        let shape = self.cell_shape(&self.render_params(), units);
        let long = shape[0].max(shape[1]);
        // 極端に細くなってマスが増えすぎないようにする
        let cell = shape.map(|v| (v / long).max(0.1) * ZOOM / n);
        // 画面の軸ごとに、線(無ければ中央)の描画位置と、そこにあたる目盛り
        let place = |a: usize, side: usize| {
            let u = units[view.axis(a)];
            e[view.edge(a, side)] * u.per - u.origin
        };
        let anchor = [0, 1].map(|a| match at[a] {
            Spot::Edge(0) => (area.min[a] + out, place(a, 0)),
            Spot::Edge(_) => (area.max[a] - out, place(a, 1)),
            Spot::Middle => (area.center()[a], (place(a, 0) + place(a, 1)) * 0.5),
        });
        // 目盛り k の境目の位置と、見えている目盛りの範囲
        let x_of = |a: usize, k: i32| {
            anchor[a].0 + (k as f32 - anchor[a].1) * cell[a] * view.sign(a) as f32
        };
        let range = [0, 1].map(|a| {
            let k = |x: f32| anchor[a].1 + (x - anchor[a].0) / cell[a] * view.sign(a) as f32;
            let (p, q) = (k(area.min[a]), k(area.max[a]));
            (p.min(q).floor() as i32)..(p.max(q).ceil() as i32)
        });
        let clip = painter.with_clip_rect(area.intersect(painter.clip_rect()));
        clip.rect_filled(area, 0.0, egui::Color32::from_gray(0x2A));
        let shown = !self.no_signal() && !self.mode_switch.blanking();
        if let Some(f) = self.tube_adjust.frame.as_ref().filter(|_| shown) {
            // 31 マスでは数千になるので、1つのメッシュにまとめる
            let mut mesh = egui::Mesh::default();
            for j in range[1].clone() {
                for i in range[0].clone() {
                    let (sx, sy) = if view.axis(0) == 0 { (i, j) } else { (j, i) };
                    if sx < 0 || sy < 0 {
                        continue;
                    }
                    let (x, y) = (sx as usize, sy as usize * units[1].px);
                    if x >= f.width || y >= f.height {
                        continue;
                    }
                    let Some(c) = f.rgba.get((y * f.width + x) * 4..).and_then(|b| b.get(..3)) else {
                        continue;
                    };
                    mesh.add_colored_rect(
                        egui::Rect::from_two_pos(egui::pos2(x_of(0, i), x_of(1, j)),
                                                 egui::pos2(x_of(0, i + 1), x_of(1, j + 1))),
                        egui::Color32::from_rgb(c[0], c[1], c[2]));
                }
            }
            clip.add(mesh);
        }
        if n <= 15.0 {
            let s = egui::Stroke::new(0.5, egui::Color32::from_white_alpha(28));
            for i in range[0].clone() {
                clip.vline(x_of(0, i), area.y_range(), s);
            }
            for j in range[1].clone() {
                clip.hline(area.x_range(), x_of(1, j), s);
            }
        }
        // 線の内側の矩形
        let mut inner = area;
        for a in 0..2 {
            match at[a] {
                Spot::Edge(0) => inner.min[a] = anchor[a].0,
                Spot::Edge(_) => inner.max[a] = anchor[a].0,
                Spot::Middle => {}
            }
        }
        if whole {
            shade_outside(&clip, area, inner, 130);
        }
        let s = egui::Stroke::new(2.0, TUBE);
        if at[0] != Spot::Middle {
            clip.vline(anchor[0].0, inner.y_range(), s);
        }
        if at[1] != Spot::Middle {
            clip.hline(inner.x_range(), anchor[1].0, s);
        }
        painter.rect_stroke(area, 0.0, (1.0, egui::Color32::from_gray(0x50)), egui::StrokeKind::Outside);
    }

    /// 四隅の間に、上下左右の辺の中央を拡大して出す(見るだけ)。
    /// `at` は画面の軸ごとの場所で、片方が辺、もう片方が中央
    fn side_ui(&mut self, ui: &egui::Ui, area: egui::Rect, at: [Spot; 2]) {
        // 小さいウインドウで場所が無ければ出さない
        if area.width() < 40.0 || area.height() < 40.0 {
            return;
        }
        let p = self.render_params();
        let units = self.units(&p);
        let e = self.guide_edges();
        let whole = self.adjust_fill() == 1.0;
        self.magnifier(ui.painter(), area, at, View { rotate: p.rotate }, units, e, whole);
    }

    /// 1周期まるごとの図。映像の上に、管面に映る範囲の枠を重ねる
    fn overview_ui(&mut self, ui: &mut egui::Ui) {
        const STRIP: f32 = 26.0;
        const NOTES: f32 = 66.0;
        let p = self.render_params();
        let view = View { rotate: p.rotate };
        let units = self.units(&p);
        let area = ui.available_rect_before_wrap();
        // 映像が画面で見たとおりの形になる比。辺を動かすと変わるので、ドラッグしている
        // 間は止めておく(図の形が手元で変わると、狙った所に合わせられない)
        let aspect = match &self.tube_adjust.grab {
            Some(g) => g.aspect,
            None => {
                let c = self.cell_shape(&p, units);
                let per = [0, 1].map(|a| units[view.axis(a)].per);
                (c[0] * per[0] / (c[1] * per[1])).clamp(0.3, 3.5)
            }
        };
        let room = egui::vec2(area.width() - STRIP, area.height() - STRIP - NOTES).max(egui::Vec2::splat(80.0));
        let h = room.y.min(room.x / aspect);
        let size = egui::vec2(h * aspect, h);
        let r = egui::Rect::from_min_size(
            egui::pos2(area.left() + STRIP + (room.x - size.x) * 0.5, area.top() + STRIP), size);
        let painter = ui.painter().clone();

        painter.rect_filled(r, 0.0, egui::Color32::BLACK);
        if self.frame_size.0 > 0 && !self.no_signal() && !self.mode_switch.blanking()
            && !self.standby()
        {
            let ppp = ui.ctx().pixels_per_point();
            let params = render::Params {
                time_based: false,
                window: [-MARGIN, 1.0 + MARGIN, -MARGIN, 1.0 + MARGIN],
                tube: if p.rotate % 2 == 1 { 1.0 / aspect } else { aspect },
                ..p
            };
            painter.add(eframe::egui_wgpu::Callback::new_paint_callback(r, render::Callback {
                session: self.slot_id, params, dst: (size.x * ppp, size.y * ppp),
            }));
        } else {
            painter.text(r.center(), egui::Align2::CENTER_CENTER, "信号がありません",
                         egui::FontId::proportional(14.0), egui::Color32::from_gray(140));
        }

        // 周期に対する割合 → 画面。軸 a は画面の軸
        let to = |a: usize, v: f32| {
            let t = (v + MARGIN) / (1.0 + 2.0 * MARGIN);
            r.min[a] + if view.reversed(a) { 1.0 - t } else { t } * r.size()[a]
        };
        let rect_of = |e: [f32; 4]| {
            let v = |a: usize, s: usize| to(a, e[view.edge(a, s)]);
            egui::Rect::from_min_max(egui::pos2(v(0, 0), v(1, 0)), egui::pos2(v(0, 1), v(1, 1)))
        };

        // 操作は描く前に(つかんだ辺を、この周の図に反映する)
        let resp = ui.interact(r.expand(6.0), ui.id().with("tube-overview"), egui::Sense::drag());
        let guide = self.guide_edges();
        self.drag_edges(ui, &resp, view, units, rect_of(guide), r.size(), aspect);
        let tube = rect_of(self.tube_edges());
        let fill = self.adjust_fill();
        // e: 合わせる位置。100% なら管面の端と同じ
        let e = self.guide_edges();
        let guide = rect_of(e);
        let t = self.timing_now();

        // 同期の期間。周期の継ぎ目をまたぐので、前後の周期の分も描いて切り取る
        let clip = painter.with_clip_rect(r);
        for a in 0..2 {
            let vertical = view.axis(a) == 1;
            let sync = t.as_ref().and_then(|t| if vertical {
                t.sync.vsw.map(|w| (t.sync.vs_start / t.lines, w / t.lines, t.sync.v_neg))
            } else {
                t.sync.hsw.map(|w| (t.sync.hs_start / t.htotal, w / t.htotal, t.sync.h_neg))
            });
            // 波形の帯: 横は図の上、縦は図の左
            let base = r.min[1 - a] - STRIP;
            let (lo, hi) = (base + STRIP - 6.0, base + STRIP - 16.0);
            let pt = |along: f32, across: f32| if a == 0 { egui::pos2(along, across) }
                                               else { egui::pos2(across, along) };
            let wave = egui::Stroke::new(1.5, egui::Color32::from_gray(0xB0));
            let (idle, act) = match sync { Some((.., false)) => (lo, hi), _ => (hi, lo) };
            let mut pts = vec![pt(r.min[a], idle)];
            if let Some((s, w, _)) = sync {
                let mut spans: Vec<(f32, f32)> = [-1.0, 0.0, 1.0].iter()
                    .map(|n| (to(a, s + n), to(a, s + w + n)))
                    .map(|(x, y)| (x.min(y).max(r.min[a]), x.max(y).min(r.max[a])))
                    .filter(|(x, y)| y > x).collect();
                spans.sort_by(|x, y| x.0.total_cmp(&y.0));
                for (x0, x1) in spans {
                    pts.extend([pt(x0, idle), pt(x0, act), pt(x1, act), pt(x1, idle)]);
                    let mut band = r;
                    (band.min[a], band.max[a]) = (x0, x1);
                    clip.rect_filled(band, 0.0, egui::Color32::from_rgba_unmultiplied(0x9A, 0x8C, 0xFF, 60));
                }
            }
            pts.push(pt(r.max[a], idle));
            painter.add(egui::Shape::line(pts, wave));
            let text = if vertical { "垂直同期" } else { "水平同期" };
            let c = egui::Color32::from_gray(0x90);
            let g = painter.layout_no_wrap(text.into(), egui::FontId::proportional(10.5), c);
            let mid = (r.min[a] + r.max[a]) * 0.5;
            if a == 0 {
                painter.galley(egui::pos2(mid - g.size().x * 0.5, base - 4.0), g, c);
            } else {
                // 左の帯は狭いので、下から上へ寝かせて書く
                let at = egui::pos2(base - 6.0, mid + g.size().x * 0.5);
                painter.add(egui::epaint::TextShape::new(at, g, c)
                    .with_angle(-std::f32::consts::FRAC_PI_2));
            }
        }

        shade_outside(&clip, r, tube, 120);
        if let Some([x0, x1, y0, y1]) = t.as_ref().and_then(|t| t.act) {
            let v = rect_of([x0 / units[0].per, x1 / units[0].per, y0 / units[1].per, y1 / units[1].per]);
            clip.rect_stroke(v, 0.0, (1.0, VIDEO), egui::StrokeKind::Outside);
        }
        clip.rect_stroke(tube, 0.0, (2.0, TUBE), egui::StrokeKind::Outside);
        if fill < 1.0 {
            clip.rect_stroke(guide, 0.0, (1.0, TUBE), egui::StrokeKind::Outside);
        }
        for c in [guide.left_top(), guide.right_top(), guide.left_bottom(), guide.right_bottom()] {
            clip.rect_filled(egui::Rect::from_center_size(c, egui::Vec2::splat(8.0)), 1.0, TUBE);
        }
        painter.rect_stroke(r, 0.0, (1.0, egui::Color32::from_gray(0x40)), egui::StrokeKind::Outside);

        // 説明と数値
        let notes = egui::Rect::from_min_max(egui::pos2(area.left(), r.bottom() + 8.0), area.max);
        ui.scope_builder(egui::UiBuilder::new().max_rect(notes), |ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(TUBE, if fill < 1.0 { "■ 管面に映る範囲(細い線は 90% の位置)" }
                                       else { "■ 管面に映る範囲" });
                ui.colored_label(VIDEO, "■ 映像のある範囲(実測)");
                let known = t.as_ref().is_some_and(|t| t.sync.hsw.is_some() || t.sync.vsw.is_some());
                ui.colored_label(egui::Color32::from_rgb(0x9A, 0x8C, 0xFF),
                                 if known { "■ 同期" } else { "■ 同期(測れていません)" });
            });
            ui.weak("枠や角をドラッグするとおおまかに動きます。細かくは四隅の矢印で合わせます。")
                .on_hover_text("枠の中をドラッグすると、大きさを変えずに全体が動きます");
            let at = |a: usize, s: usize| {
                let u = units[view.axis(a)];
                e[view.edge(a, s)] * u.per - u.origin
            };
            ui.monospace(format!("{:.0}%の位置  左 {:.1}  右 {:.1}  上 {:.1}  下 {:.1}",
                                 fill * 100.0, at(0, 0), at(0, 1), at(1, 0), at(1, 1)))
                .on_hover_text("まわりに拡大している位置が、取り込んだ絵のどこにあるか。信号の横はサンプル、縦はラインの番号です");
        });
    }

    /// 全体図の枠をドラッグして動かす
    #[allow(clippy::too_many_arguments)]
    fn drag_edges(&mut self, ui: &egui::Ui, resp: &egui::Response, view: View,
                  units: [Units; 2], tube: egui::Rect, size: egui::Vec2, aspect: f32) {
        // `tube` は合わせる位置の枠。その位置でつかめる辺。辺から離れた内側なら四辺とも(全体を動かす)
        let pick = |pos: egui::Pos2| {
            let near = |a: usize| {
                let (lo, hi) = ((pos[a] - tube.min[a]).abs(), (pos[a] - tube.max[a]).abs());
                [lo < 9.0 && lo <= hi, hi < 9.0 && hi < lo]
            };
            let s = [near(0), near(1)];
            if !tube.expand(9.0).contains(pos) { [[false; 2]; 2] }
            else if s == [[false; 2]; 2] { [[true; 2]; 2] }
            else { s }
        };
        let guide = self.guide_edges();
        if resp.drag_started()
            && let Some(at) = ui.input(|i| i.pointer.press_origin())
        {
            let sides = pick(at);
            self.tube_adjust.grab = (sides != [[false; 2]; 2]).then(|| Grab {
                sides, edges: guide, at, aspect, key: self.mon_key,
            });
        }
        if !resp.dragged() || self.tube_adjust.grab.as_ref().is_some_and(|g| g.key != self.mon_key) {
            self.tube_adjust.grab = None;
        }
        let shape = |s: [[bool; 2]; 2]| {
            use egui::CursorIcon::*;
            match s.map(|x| (x[0], x[1])) {
                [(false, false), (false, false)] => Default,
                [(true, true), _] => Move,
                [(false, false), _] => ResizeVertical,
                [_, (false, false)] => ResizeHorizontal,
                [(l, _), (t, _)] if l == t => ResizeNwSe,
                _ => ResizeNeSw,
            }
        };
        let sides = self.tube_adjust.grab.as_ref().map(|g| g.sides)
            .or_else(|| resp.hover_pos().map(pick));
        if let Some(s) = sides {
            ui.ctx().set_cursor_icon(shape(s));
        }
        let Some((g, pos)) = self.tube_adjust.grab.as_ref().zip(resp.interact_pointer_pos()) else {
            return;
        };
        let mut e = g.edges;
        for a in 0..2 {
            let u = units[view.axis(a)];
            // 目盛りの数に丸めてから足す。全体を動かしても大きさは変わらない
            let d = (pos[a] - g.at[a]) / size[a] * (1.0 + 2.0 * MARGIN) * view.sign(a) as f32;
            let d = (d * u.per).round() / u.per;
            if g.sides[a] == [true; 2] {
                let (i, j) = (view.axis(a) * 2, view.axis(a) * 2 + 1);
                let d = d.clamp(-1.0 - e[i], 2.0 - e[j]);
                (e[i], e[j]) = (e[i] + d, e[j] + d);
            } else {
                for s in 0..2 {
                    if g.sides[a][s] {
                        let i = view.edge(a, s);
                        let v = e[i] + d;
                        set_edge(&mut e, i, v);
                    }
                }
            }
        }
        if e != guide && pos != g.at {
            self.set_guide_edges(e);
        }
    }
}

/// `r` のうち `inner` の外側を暗くする
fn shade_outside(p: &egui::Painter, r: egui::Rect, inner: egui::Rect, alpha: u8) {
    let c = egui::Color32::from_black_alpha(alpha);
    let i = egui::Rect::from_min_max(inner.min.clamp(r.min, r.max), inner.max.clamp(r.min, r.max));
    for q in [
        egui::Rect::from_min_max(r.min, egui::pos2(r.right(), i.top())),
        egui::Rect::from_min_max(egui::pos2(r.left(), i.bottom()), r.max),
        egui::Rect::from_min_max(egui::pos2(r.left(), i.top()), egui::pos2(i.left(), i.bottom())),
        egui::Rect::from_min_max(egui::pos2(i.right(), i.top()), egui::pos2(r.right(), i.bottom())),
    ] {
        if q.is_positive() {
            p.rect_filled(q, 0.0, c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(mon: [f32; 4], rotate: u32) -> render::Params {
        render::Params {
            htotal: 1104, vtotal: 1136.0, vbp: 70, time_based: true, rotate,
            h_size: mon[0], h_pos: mon[1], v_size: mon[2], v_pos: mon[3],
            ..Default::default()
        }
    }

    /// ★**どの回転でも、画面で見た1辺だけが1目盛り動き、ほかの3辺は動かないこと。**
    ///   描画と同じ `shown_range` / `screen_axes` で答え合わせする
    #[test]
    fn one_key_moves_only_that_edge_on_screen() {
        let mon = [0.7713, -0.0431, 0.9127, 0.0213];
        // 画面の四辺が、信号のどの座標にあるか
        let ends = |mon, rot| render::screen_axes(
            render::shown_range(&params(mon, rot), 1104, 1136), rot).map(|(a, b)| [a, b]);
        for rot in 0..4 {
            let view = View { rotate: rot };
            for (axis, side) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                // 縦はライン(2行)で数える
                let (per, origin, px) = [(1104.0, 0.0, 1.0), (568.0, 35.0, 2.0)][view.axis(axis)];
                let mut m = mon;
                let press = |m: &mut [f32; 4], dir: i32| {
                    let mut e = params(*m, rot).effective_window();
                    step_edge(&mut e, view.edge(axis, side), dir * view.sign(axis), per, origin);
                    *m = mon_from_edges(e);
                };
                // 1回目は半端な位置から目盛りに乗る。そこから右(下)へ3回
                press(&mut m, 1);
                let from = ends(m, rot);
                for _ in 0..3 { press(&mut m, 1); }
                let now = ends(m, rot);
                let first = ends(mon, rot);
                for (a, s) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                    if (a, s) == (axis, side) {
                        // 画面で右(下)へ動く = 並びの向きに進む
                        let fwd = (from[a][1] - from[a][0]).signum();
                        let d = (now[a][s] - from[a][s]) * fwd;
                        assert!((d - 3.0 * px).abs() < 0.01, "回転{rot} 軸{a} 辺{s}: {d}");
                        let units = now[a][s] / px;
                        assert!((units - units.round()).abs() < 0.01, "目盛りに乗らない {units}");
                    } else {
                        assert!((now[a][s] - first[a][s]).abs() < 0.01,
                                "回転{rot}: 触っていない辺 軸{a} 辺{s} が {} 動いた",
                                now[a][s] - first[a][s]);
                    }
                }
            }
        }
    }

    /// 90% の位置で合わせるとき、動かした辺だけが1目盛り動き、反対の 90% の位置は
    /// 動かない。「90% で合わせる」の直後は、その位置が絵の端に一致する
    #[test]
    fn ninety_percent_guide_sits_on_the_picture_edges() {
        let p = render::Params { act_x: 210, act_w: 768, act_y: 12, act_h: 1024, ..params([1.0, 0.0, 1.0, 0.0], 0) };
        let mut m = geometry::fit_mon_fill(&p, 0.9).unwrap();
        let guide = |m| scale_edges(params(m, 0).effective_window(), 0.9);
        let px = |g: [f32; 4]| [g[0] * 1104.0, g[1] * 1104.0, g[2] * 1136.0 - 70.0, g[3] * 1136.0 - 70.0];
        let near = |a: [f32; 4], b: [f32; 4]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.02);
        assert!(near(px(guide(m)), [210.0, 978.0, 12.0, 1036.0]), "{:?}", px(guide(m)));
        for _ in 0..300 {
            let mut g = guide(m);
            step_edge(&mut g, 0, 1, 1104.0, 0.0);
            m = mon_from_edges(scale_edges(g, 1.0 / 0.9));
        }
        assert!(near(px(guide(m)), [510.0, 978.0, 12.0, 1036.0]), "{:?}", px(guide(m)));
    }

    /// 指定した比になり、中心は動かず、絵が占める割合は大きくならない。
    /// 何度切り替えても、同じ比に戻せば同じ窓に戻る
    #[test]
    fn changing_the_ratio_keeps_center_and_size() {
        let e = [0.25f32, 0.95, 0.05, 0.98];
        let act = Some([0.60, 0.88]);
        let a = with_ratio(e, act, 0.8);
        let b = with_ratio(a, act, 1.3);
        for (w, c) in [(a, 0.8), (b, 1.3)] {
            assert!(((w[1] - w[0]) / (w[3] - w[2]) - c).abs() < 1e-5);
            assert!((w[0] + w[1] - 1.2).abs() < 1e-5 && (w[2] + w[3] - 1.03).abs() < 1e-5);
            let share = |w: [f32; 4]| (0.60 / (w[1] - w[0])).max(0.88 / (w[3] - w[2]));
            assert!((share(w) - share(e)).abs() < 1e-5);
        }
        let back = with_ratio(b, act, 0.8);
        assert!(a.iter().zip(back).all(|(x, y)| (x - y).abs() < 1e-5));
    }

    /// ★**100% に合わせた絵が、比を変えても管面の外へ出ないこと。** 絵の幅がラインの
    ///   半分に満たない画面(X68000 の 512 ドット)と、絵が測れないときも同じ
    #[test]
    fn changing_the_ratio_never_cuts_a_fitted_picture() {
        let p = render::Params { htotal: 1232, act_x: 365, act_w: 512, act_y: 82, act_h: 1024,
                                 ..params([1.0, 0.0, 1.0, 0.0], 0) };
        assert!(!geometry::autofit_ready(&p), "幅が半分に満たない例であること");
        let act = ratio_act(&p).expect("この広さなら実測を使う");
        let m = geometry::fit_mon_fill(&p, 1.0).unwrap();
        let fit = render::Params { h_size: m[0], h_pos: m[1], v_size: m[2], v_pos: m[3], ..p }
            .effective_window();
        let now = (fit[1] - fit[0]) / (fit[3] - fit[2]);
        for act in [Some(act), None] {
            // 1:0.75 → 1:1 と、その逆
            for (k, grows) in [(1.0 / 0.75, 0), (0.75, 2)] {
                let w = with_ratio(fit, act, now * k);
                assert!(((w[1] - w[0]) / (w[3] - w[2]) - now * k).abs() < 1e-4);
                let keep = 2 - grows;
                assert!((w[keep] - fit[keep]).abs() < 1e-5 && (w[keep + 1] - fit[keep + 1]).abs() < 1e-5);
                assert!(w[grows] < fit[grows] && w[grows + 1] > fit[grows + 1]);
            }
        }
        // 暗い場面の小さな塊は使わない
        assert!(ratio_act(&render::Params { act_w: 200, act_h: 300, ..p }).is_none());
    }

    /// 1ドットの大きさを画素から当てる。位相がずれていても、端が少しなまっていても
    #[test]
    fn measures_dot_size_from_pixels() {
        let (w, lines) = (660usize, 300usize);
        for (dw, dh, amp) in [(1, 1, 85), (2, 1, 85), (3, 2, 85), (4, 1, 85), (3, 1, 85), (1, 2, 85),
                              (1, 1, 64), (2, 1, 64), (3, 2, 64), (4, 2, 64)] {
            let mut img = vec![0u8; w * lines * 2 * 4];
            for y in 0..lines * 2 {
                let mut last = 0u32;
                for x in 0..w {
                    // 位相 1 だけずらした、ドットごとにばらばらの色
                    let (cx, cy) = ((x + 1) / dw, (y / 2 + 1) / dh);
                    let v = ((cx * 7919 + cy * 104_729) ^ (cx * cy * 31)) as u32 % 251;
                    // 変わり目の最初のサンプルは amp % まで
                    let out = (last * (100 - amp) + v * amp) / 100;
                    last = v;
                    img[(y * w + x) * 4..][..3].fill(out as u8);
                }
            }
            assert_eq!(measure_dots(&img, w, 2), [Some(dw as u32), Some(dh as u32)], "{dw}x{dh} {amp}%");
        }
        // 4の倍数にある強い線が数本と、弱い文字だけの絵では決めない
        let mut img = vec![0u8; w * lines * 4];
        for y in 0..lines {
            for x in 0..w {
                let text = if (200..216).contains(&y) { (x * 7919 + y * 104_729) % 61 } else { 0 };
                img[(y * w + x) * 4..][..3].fill((y / 60 % 2 * 190 + text) as u8);
            }
        }
        assert_eq!(measure_dots(&img, w, 1)[1], None);
        // 絵が無ければ決めない
        assert_eq!(measure_dots(&vec![0; w * lines * 4], w, 1), [None, None]);
    }

    /// 往復して元の目盛りに戻り、何百回動かしても反対の辺がずれていかない
    #[test]
    fn many_steps_do_not_drift() {
        let mut m = [0.7713f32, -0.0431, 0.9127, 0.0213];
        let start = params(m, 0).effective_window();
        for i in 0..600 {
            let mut e = params(m, 0).effective_window();
            step_edge(&mut e, 0, if i < 300 { 1 } else { -1 }, 1104.0, 0.0);
            m = mon_from_edges(e);
        }
        let end = params(m, 0).effective_window();
        assert!(((end[1] - start[1]) * 1104.0).abs() < 0.05, "右の辺が {}", (end[1] - start[1]) * 1104.0);
        assert!(((end[0] - start[0]) * 1104.0).abs() <= 1.0);
        assert_eq!(&end[2..], &start[2..]);
    }

    /// 辺は向かいの辺を越えない
    #[test]
    fn edges_do_not_cross() {
        let mut e = [0.2, 0.8, 0.1, 0.9];
        step_edge(&mut e, 0, 5000, 1000.0, 0.0);
        assert!((e[1] - e[0] - MIN_SPAN).abs() < 1e-6 && e[1] == 0.8);
        step_edge(&mut e, 3, -5000, 1000.0, 0.0);
        assert!((e[3] - e[2] - MIN_SPAN).abs() < 1e-6 && e[2] == 0.1);
    }

    /// 1回押せば1つ、押し続けると続けて動く。すぐ離しても取りこぼさない
    #[test]
    fn holding_repeats() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut h = Hold::default();
        assert_eq!(h.poll(1, true, false, at(0)), 1);
        assert_eq!(h.poll(2, false, false, at(0)), 0); // ほかのキーは関係しない
        assert_eq!(h.poll(1, true, false, at(200)), 0);
        assert_eq!(h.poll(1, true, false, at(410)), 1);
        assert_eq!(h.poll(1, true, false, at(470)), 1);
        assert_eq!(h.poll(1, false, true, at(480)), 0); // 離しただけでは動かない
        assert_eq!(h.poll(1, false, true, at(900)), 1); // 描画の間に押して離した
    }
}
