//! タイミングチャート(診断ページから開く別ウインドウ)。
//!
//! 1ライン(HSYNC 周期)× 1VSYNC 周期を1枚の矩形に描き、その中に**いま届いている
//! 絵から測った有効映像**と、**仮想CRTの管面**(いまのつまみの値で映している範囲)を
//! 重ねる。上に水平、左に垂直の同期と有効期間の波形と寸法線を置き、右に値の表を置く。
//!
//! ★**描画命令のリスト(`Prim`)を1回作り、画面(egui)と SVG の2つへ出す。** 画面と
//!   保存したファイルが食い違わないようにするため。PNG は SVG を resvg で描いて作る
//!   (ベゼルと同じ道具。bezel.rs)。
//!
//! ★**座標はシェーダと同じ物差し。** 横はラインの (hs_offset + x)/htotal、縦は
//!   1VSYNC 周期の (vbp + y)/vtotal(どちらもスロット)で、0 が同期を検出した位置。
//!   管面は `render::Params::effective_window` をそのまま使う(geometry.rs の
//!   fit_mon と同じ対応)。
//!
//! ★**同期パルスの幅は測っていない。** ボードは同期の位置(エッジ)だけを使い、
//!   幅は MODE に載っていない。だから表では Sync と Back Porch を分けず、
//!   「Sync + Back Porch」(同期の始まり → 有効映像の始まり)として出す。

use crate::protocol::Mode;
use crate::render;
use eframe::egui;

/// 色(RGBA)
pub type Rgba = [u8; 4];

/// 描画命令。座標は論理ピクセル(左上原点)
#[derive(Clone, Debug)]
pub enum Prim {
    Rect { r: [f32; 4], fill: Option<Rgba>, stroke: Option<(Rgba, f32)>, dashed: bool },
    /// 折れ線(閉じない)
    Path { pts: Vec<[f32; 2]>, c: Rgba, w: f32, dashed: bool },
    /// 塗りつぶしの多角形(矢じり)
    Poly { pts: Vec<[f32; 2]>, c: Rgba },
    /// 1行の文字。`h`/`v` は -1=左/上, 0=中央, 1=右/下 で `p` に揃える
    Text { p: [f32; 2], s: String, size: f32, c: Rgba, h: i8, v: i8, bold: bool },
}

/// 同期をどこで測っているか(入力端子で決まる)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncSrc {
    /// 入力1・2: SOGOUT(複合同期)
    Sog,
    /// 入力3: 生HSYNC / 生VSYNC
    Raw,
    /// 入力3 で HSYNC 線に複合同期が来ている(4線)。V の幅は測れない
    RawCsync,
    /// 入力4: デジタルRGB
    Digital,
}

/// ボードが測った同期パルス。None は未測定(古いゲートウェア・信号なし)
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct SyncMeas {
    /// H 同期の幅 [dot]
    pub hsw: Option<f32>,
    /// H 同期の始まりの位置 [dot]。0 が取り込みの x=0(HSOUT)。負は前
    pub hs_start: f32,
    /// H 同期が負極性(Low がパルス)
    pub h_neg: bool,
    /// V 同期の幅 [ライン]
    pub vsw: Option<f32>,
    pub v_neg: bool,
    /// V 同期の始まりの位置 [ライン]。0 が取り込みの行 0(VSOUT の次の HSOUT)。負は前。
    /// 測れていなければ 0(VSOUT の位置から始まるものとして描く)
    pub vs_start: f32,
    /// `vs_start` を測ったか
    pub vs_pos_known: bool,
}

/// 生の同期・SOGOUT から絵のデータまでの遅れ [サンプル]。
///
/// ★**TVP の RGB 出力はアナログ入力から 18 クロック遅れる**(データシート 4:4:4 RGB
///   Output Timing、RGBPD = 18)。生の同期と SOGOUT は TVP の中を通らないので、
///   そのまま比べると同期が早く見える(Back Porch が長く、Front Porch が短く出る)。
///   FPGA 側の受けの段数の差を引いた 16 で、OUTLAW の MSX(H: FP 43 / Sync 50 / BP 79)と
///   一致した(2026-12-08 実機。補正前は FP 35.5 / BP 87 で、ちょうど 8 dot = 16 サンプル)。
///   出力形式は常に RGB 4:4:4(YCC422 は FPGA で詰め直している)ので、4:2:2 の 39 は使わない
pub const TVP_DATA_LAG: f32 = 16.0;

/// そのソースで読むキー
pub fn sync_keys(src: SyncSrc) -> &'static [u16] {
    use crate::protocol::*;
    match src {
        SyncSrc::Sog => &[CFG_KEY_SOG_HS_LEN, CFG_KEY_SOG_HS_POS, CFG_KEY_SOG_VSW],
        SyncSrc::Raw | SyncSrc::RawCsync =>
            &[CFG_KEY_RAW_HS_LEN, CFG_KEY_RAW_HS_POS, CFG_KEY_RAW_VS_LO, CFG_KEY_RAW_VS_HI, CFG_KEY_VS_D],
        SyncSrc::Digital => &[CFG_KEY_DRGB_HSW, CFG_KEY_DRGB_VSW, CFG_KEY_DRGB_HLEN],
    }
}

/// [15:0] と [31:16] に分けた長さから、同期の幅と極性。Low と High の短い方が同期。
/// 足して1ラインにならない(未接続で漂っている・測れていない)なら None
fn pulse(len: u32, htotal: f32) -> Option<(f32, bool)> {
    let (lo, hi) = ((len & 0xFFFF) as f32, (len >> 16) as f32);
    if lo == 0.0 || hi == 0.0 || ((lo + hi) / htotal - 1.0).abs() > 0.05 {
        return None;
    }
    let neg = lo < hi;
    Some((lo.min(hi), neg))
}

/// ラインの中の位置を、HSOUT を中心に ±半ライン へ折り返す
fn fold(pos: u16, htotal: f32) -> f32 {
    let mut p = pos as i16 as f32;
    while p > htotal * 0.5 {
        p -= htotal;
    }
    while p < -htotal * 0.5 {
        p += htotal;
    }
    p
}

/// ボードの読み値を dot / ラインに直す。`get` は CONFIG の読み値(届いていなければ None)
pub fn decode_sync(src: SyncSrc, get: impl Fn(u16) -> Option<u32>, htotal: f32) -> SyncMeas {
    use crate::protocol::*;
    let mut m = SyncMeas::default();
    if htotal <= 0.0 {
        return m;
    }
    let h = |len_key: u16, pos_key: u16, m: &mut SyncMeas| {
        if let (Some((w, neg)), Some(pos)) = (get(len_key).and_then(|v| pulse(v, htotal)), get(pos_key)) {
            // 始まりのエッジ: 負極性なら立ち下がり([15:0])、正極性なら立ち上がり
            let edge = if neg { pos & 0xFFFF } else { pos >> 16 } as u16;
            m.hsw = Some(w);
            m.h_neg = neg;
            // 絵のデータの遅れぶん後ろへ(TVP_DATA_LAG)
            m.hs_start = fold(edge, htotal) + TVP_DATA_LAG;
        }
    };
    match src {
        SyncSrc::Sog => {
            h(CFG_KEY_SOG_HS_LEN, CFG_KEY_SOG_HS_POS, &mut m);
            // 複合同期は負極性(SOGOUT はパルスが Low)
            m.v_neg = true;
            m.vsw = get(CFG_KEY_SOG_VSW).map(|v| v as f32 / htotal).filter(|l| *l > 0.5 && *l < 20.0);
        }
        SyncSrc::Raw | SyncSrc::RawCsync => {
            h(CFG_KEY_RAW_HS_LEN, CFG_KEY_RAW_HS_POS, &mut m);
            if src == SyncSrc::Raw
                && let (Some(lo), Some(hi)) = (get(CFG_KEY_RAW_VS_LO), get(CFG_KEY_RAW_VS_HI))
                && lo > 0 && hi > 0
            {
                let w = lo.min(hi) as f32 / htotal;
                // 垂直同期は周期の 1 割未満。半々に近いのは未接続で漂っているとき
                if (lo.min(hi) as f32) < 0.1 * (lo + hi) as f32 && w > 0.5 {
                    m.vsw = Some(w);
                    m.v_neg = lo < hi;
                }
            }
            // V の位置: 生VSYNC から行 0 までの時間 D(0x2E)。ボードは生VSYNC の
            // **立ち下がり**で数え始めるので、正極性なら同期の終わりから。4線(複合同期)は
            // Low が 1/4 ライン続いた所で V とみなすので、始まりはその 1/4 ライン前
            if let Some(d) = get(CFG_KEY_VS_D).filter(|d| *d > 0 && (*d as f32) < 20.0 * htotal) {
                let mut lines = d as f32 / htotal;
                if src == SyncSrc::RawCsync {
                    lines += 0.25;
                } else if !m.v_neg && let Some(w) = m.vsw {
                    lines += w;
                }
                m.vs_start = -lines;
                m.vs_pos_known = true;
            }
        }
        SyncSrc::Digital => {
            // 幅は sys クロック。1ラインの sys クロック数との比で dot / ラインに直す。
            // ラインの頭(ドット0)が HS のアクティブ開始なので、位置は 0
            if let Some(hlen) = get(CFG_KEY_DRGB_HLEN).filter(|v| *v > 0).map(|v| v as f32) {
                m.hsw = get(CFG_KEY_DRGB_HSW).filter(|v| *v > 0)
                    .map(|v| v as f32 / hlen * htotal).filter(|w| *w < htotal * 0.5);
                m.vsw = get(CFG_KEY_DRGB_VSW).filter(|v| *v > 0)
                    .map(|v| v as f32 / hlen).filter(|l| *l < 50.0);
            }
            // 極性はボードが測って揃えている。図は負極性で描く
            m.h_neg = true;
            m.v_neg = true;
        }
    }
    m
}

/// カラーバーストの場所
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Burst {
    /// 横の区間 [サンプル、x=0(HSOUT)から]
    pub x: (f32, f32),
    /// 横を信号から測ったか(false は復調器の窓 `ntsc::BURST_US` を同期の始まりに置いたもの)
    pub x_measured: bool,
    /// 縦の範囲 [ライン、行 0 から]。None は規格(V 同期の始まりから 9 ラインは無し)
    pub lines: Option<(f32, f32)>,
}

impl Burst {
    /// 復調器の窓(同期の始まりから `us` µs)を置いただけの、測っていないもの
    pub fn window(us: (f32, f32), sync_start: f32, samples_per_us: f32) -> Burst {
        Burst { x: (sync_start + us.0 * samples_per_us, sync_start + us.1 * samples_per_us),
                x_measured: false, lines: None }
    }
}

/// いまの映像から取り出したタイミング
#[derive(Clone, Debug, PartialEq)]
pub struct Timing {
    /// 1ラインのサンプル数(= TVP の pll_divide)
    pub htotal: f32,
    pub fh_hz: f64,
    pub fv_hz: f64,
    /// 1VSYNC 周期のライン数(インターレースのフィールドは 262.5 のように半端になる)
    pub lines: f32,
    /// MODE の mflags bit0(ゲートウェアが2フィールドを織り込んで1周期にしている)
    pub woven: bool,
    /// インターレースか(測定込み)
    pub interlace: bool,
    /// 有効映像 [x0, x1, y0, y1]。横はドット(HSYNC から)、縦はライン(VSYNC から)
    pub act: Option<[f32; 4]>,
    /// 管面の窓。周期に対する割合 [h0, h1, v0, v1]
    pub tube: [f32; 4],
    /// 見出しに出す解像度(例 "768x512")
    pub title: String,
    /// ボードが測った同期パルス
    pub sync: SyncMeas,
    /// カラーバースト。コンポジット/S端子のときだけ
    pub burst: Option<Burst>,
    /// 1ドットが何サンプルか(オーバーサンプリングの倍率)。H の dot 数とドットクロックを
    /// これで割って見せる。ボードは htotal = pll_divide サンプルで取っているので、機種の
    /// ドットクロックの 2〜4 倍で取っていることがある(利用者が選ぶ)。X68000 の 512 ドットを
    /// 分周 1104 で復元しているときは 1.5(dots512.rs)
    pub dot_div: f32,
}

impl Timing {
    /// `p` は描画に使っている Params(render_params)、`m` は MODE。
    /// 測れていない(モード未受信)なら None
    /// ライン数の表記。織り込まないインターレースはラインがフィールドの数なので、
    /// フレームの行数を「375(750i) ライン」のように添える(見出しやパネルの 750i と
    /// 同じ数が図にも出るように)
    pub fn field_lines(&self, n: f32) -> String {
        if self.interlace && !self.woven {
            format!("{}({}i) ライン", num(n), num(n * 2.0))
        } else {
            format!("{} ライン", num(n))
        }
    }

    pub fn new(p: &render::Params, m: &Mode, interlace: bool, title: String) -> Option<Timing> {
        if p.htotal == 0 || p.vtotal <= 0.0 || m.hfreq_mhz_x1000 == 0 {
            return None;
        }
        let k = if m.mflags & 0x0001 != 0 { 1.0 } else { 2.0 };
        let fh_hz = m.hfreq_mhz_x1000 as f64 / 1000.0;
        let fv_hz = m.vfreq_mhz_x1000 as f64 / 1000.0;
        let act = (p.act_w > 0 && p.act_h > 0).then(|| {
            let x0 = (p.hs_offset + p.act_x) as f32;
            let y0 = (p.vbp + p.act_y) as f32 / k;
            [x0, x0 + p.act_w as f32, y0, y0 + p.act_h as f32 / k]
        });
        Some(Timing {
            htotal: p.htotal as f32,
            fh_hz,
            fv_hz,
            lines: p.vtotal / k,
            woven: k == 1.0,
            interlace,
            act,
            tube: p.effective_window(),
            title,
            sync: SyncMeas::default(),
            burst: None,
            dot_div: 1.0,
        })
    }

    /// 512 ドットに復元しているときの単位にする(1ドット 1.5 サンプル)
    pub fn use_dots512(&mut self) {
        self.dot_div = 1.5;
        if let Some([x0, x1, ..]) = &mut self.act {
            *x1 = *x0 + crate::dots512::dots_wide((*x1 - *x0).round() as u32) as f32 * 1.5;
        }
    }

    /// サンプル数 → 表示する dot 数(`dot_div` で割る)
    fn dot(&self, samples: f32) -> String {
        num(samples / self.dot_div.max(1.0))
    }

    /// ドット数 → µs
    fn us(&self, dots: f32) -> f64 {
        dots as f64 / self.htotal as f64 / self.fh_hz * 1e6
    }

    /// ライン数 → ms
    fn ms(&self, lines: f32) -> f64 {
        lines as f64 / self.fh_hz * 1e3
    }

    /// 表示するドットクロック(サンプリングのクロックを `dot_div` で割ったもの)
    fn dot_clock_mhz(&self) -> f64 {
        self.htotal as f64 * self.fh_hz / 1e6 / self.dot_div.max(1.0) as f64
    }
}

/// 表の1行: 名前・意味・値・単位・時間
pub struct Row {
    pub name: &'static str,
    pub desc: &'static str,
    pub value: String,
    pub unit: &'static str,
    pub time: String,
    /// 区切り(グループの先頭)
    pub sep: bool,
}

/// 整数なら整数で、半端なら小数1桁で
fn num(v: f32) -> String {
    if (v - v.round()).abs() < 0.05 { format!("{:.0}", v) } else { format!("{:.1}", v) }
}

pub fn rows(t: &Timing) -> Vec<Row> {
    let row = |name, desc, value: String, unit, time: String, sep| Row { name, desc, value, unit, time, sep };
    let us = |d: f32| format!("{:.3} µs", t.us(d));
    let ms = |l: f32| format!("{:.3} ms", t.ms(l));
    let none = || "—".to_string();
    let mut v = Vec::new();
    v.push(row("H Freq", "水平同期周波数", format!("{:.3}", t.fh_hz / 1e3), "kHz", String::new(), true));
    v.push(row("V Freq", "垂直同期周波数", format!("{:.3}", t.fv_hz), "Hz", String::new(), false));
    // 分周を選んでいれば、サンプリングのクロックの何分の1かを添える
    let div_note = if t.dot_div > 1.0 { format!("1/{} 分周", t.dot_div) } else { String::new() };
    v.push(row("Dot Clock", "ドットクロック", format!("{:.4}", t.dot_clock_mhz()), "MHz", div_note, false));
    let scan = match (t.interlace, t.woven) {
        (false, _) => "プログレッシブ",
        (true, true) => "インターレース(織り込み)",
        (true, false) => "インターレース",
    };
    // 値の列は右寄せで狭いので、単位の列から左寄せで書く
    v.push(row("Scan", "走査", String::new(), scan, String::new(), false));
    let s = &t.sync;
    // 同期の始まり(次のラインの同期は htotal 後)
    let hs0 = s.hs_start;
    v.push(row("H Total", "水平トータル", t.dot(t.htotal), "dot", us(t.htotal), true));
    match t.act {
        Some([x0, x1, ..]) => {
            v.push(row("H Active", "水平表示期間", t.dot(x1 - x0), "dot", us(x1 - x0), false));
            let fp = t.htotal + hs0 - x1;
            v.push(row("H Front Porch", "フロントポーチ", t.dot(fp), "dot", us(fp), false));
            match s.hsw {
                Some(w) => {
                    v.push(row("H Sync", "水平同期幅", t.dot(w), "dot", us(w), false));
                    let bp = x0 - hs0 - w;
                    v.push(row("H Back Porch", "バックポーチ", t.dot(bp), "dot", us(bp), false));
                }
                None => {
                    v.push(row("H Sync + Back Porch", "同期+バックポーチ", t.dot(x0), "dot", us(x0), false));
                    v.push(row("H Sync", "水平同期幅", none(), "", "未測定".into(), false));
                }
            }
        }
        None => {
            v.push(row("H Active", "水平表示期間", none(), "", "絵が測れていない".into(), false));
            match s.hsw {
                Some(w) => v.push(row("H Sync", "水平同期幅", t.dot(w), "dot", us(w), false)),
                None => v.push(row("H Sync", "水平同期幅", none(), "", "未測定".into(), false)),
            }
        }
    }
    v.push(row("V Total", "垂直トータル", num(t.lines), "ライン", ms(t.lines), true));
    match t.act {
        Some([_, _, y0, y1]) => {
            v.push(row("V Active", "垂直表示期間", num(y1 - y0), "ライン", ms(y1 - y0), false));
            // 同期の始まり(次の周期の同期は lines 後)
            let vs0 = s.vs_start;
            let fp = t.lines + vs0 - y1;
            v.push(row("V Front Porch", "フロントポーチ", num(fp), "ライン", ms(fp), false));
            match s.vsw {
                Some(w) => {
                    v.push(row("V Sync", "垂直同期幅", num(w), "ライン", ms(w), false));
                    let bp = y0 - vs0 - w;
                    v.push(row("V Back Porch", "バックポーチ", num(bp), "ライン", ms(bp), false));
                }
                None => {
                    v.push(row("V Sync + Back Porch", "同期+バックポーチ", num(y0 - vs0), "ライン", ms(y0 - vs0), false));
                    v.push(row("V Sync", "垂直同期幅", none(), "", "未測定".into(), false));
                }
            }
        }
        None => {
            v.push(row("V Active", "垂直表示期間", none(), "", "絵が測れていない".into(), false));
            match s.vsw {
                Some(w) => v.push(row("V Sync", "垂直同期幅", num(w), "ライン", ms(w), false)),
                None => v.push(row("V Sync", "垂直同期幅", none(), "", "未測定".into(), false)),
            }
        }
    }
    if let Some(b) = t.burst {
        // 横は同期の始まりからの時間で出す(規格の書き方と同じ)
        let (b0, b1) = (t.us(b.x.0 - t.sync.hs_start), t.us(b.x.1 - t.sync.hs_start));
        let src = if b.x_measured { "実測" } else { "復調の窓" };
        v.push(row("Color Burst", "バースト(同期から)", format!("{b0:.2}〜{b1:.2}"), "µs", src.into(), true));
        match b.lines {
            Some((l0, l1)) => v.push(row("Burst Lines", "バーストのある行", format!("{}〜{}", num(l0), num(l1)),
                                         "ライン", "実測".into(), false)),
            None => v.push(row("Burst Lines", "バーストのある行", "—".into(), "", "規格(V同期+9〜)".into(), false)),
        }
    }
    let [h0, h1, v0, v1] = t.tube;
    v.push(row("Tube H", "管面の横幅", t.dot((h1 - h0) * t.htotal), "dot",
               us((h1 - h0) * t.htotal), true));
    v.push(row("Tube V", "管面の高さ", num((v1 - v0) * t.lines), "ライン",
               ms((v1 - v0) * t.lines), false));
    v
}

/// 配色
pub struct Palette {
    pub bg: Rgba,
    ink: Rgba,
    muted: Rgba,
    guide: Rgba,
    blank: Rgba,
    active: Rgba,
    active_edge: Rgba,
    tube: Rgba,
    burst: Rgba,
    head: Rgba,
    border: Rgba,
}

pub const DARK: Palette = Palette {
    bg: [0x0F, 0x14, 0x16, 255],
    ink: [0xE3, 0xEB, 0xEA, 255],
    muted: [0x8A, 0x9A, 0x99, 255],
    guide: [0x3A, 0x46, 0x48, 255],
    blank: [0x26, 0x30, 0x33, 255],
    active: [0x1B, 0x38, 0x3C, 255],
    active_edge: [0x9F, 0xB0, 0xAF, 255],
    tube: [0x45, 0xD9, 0xD3, 255],
    burst: [0xE8, 0xB0, 0x4A, 255],
    head: [0x18, 0x20, 0x23, 255],
    border: [0x2B, 0x37, 0x39, 255],
};

pub const LIGHT: Palette = Palette {
    bg: [0xFF, 0xFF, 0xFF, 255],
    ink: [0x11, 0x11, 0x11, 255],
    muted: [0x55, 0x55, 0x55, 255],
    guide: [0xB8, 0xB8, 0xB8, 255],
    blank: [0xC8, 0xC8, 0xC8, 255],
    active: [0xFF, 0xFF, 0xFF, 255],
    active_edge: [0x11, 0x11, 0x11, 255],
    tube: [0x00, 0x8C, 0x86, 255],
    burst: [0xC0, 0x6A, 0x00, 255],
    head: [0xEE, 0xEE, 0xEE, 255],
    border: [0x88, 0x88, 0x88, 255],
};

/// 文字幅の見積もり(英数は 0.58 字幅、それ以外は全角)
fn text_w(s: &str, size: f32) -> f32 {
    s.chars().map(|c| if c.is_ascii() { 0.58 } else { 1.0 }).sum::<f32>() * size
}

/// 描画命令を積む道具
struct Canvas<'a> {
    out: Vec<Prim>,
    pal: &'a Palette,
}

impl Canvas<'_> {
    fn text(&mut self, p: [f32; 2], s: impl Into<String>, size: f32, c: Rgba, h: i8, v: i8) {
        self.out.push(Prim::Text { p, s: s.into(), size, c, h, v, bold: false });
    }

    fn bold(&mut self, p: [f32; 2], s: impl Into<String>, size: f32, c: Rgba, h: i8, v: i8) {
        self.out.push(Prim::Text { p, s: s.into(), size, c, h, v, bold: true });
    }

    fn line(&mut self, a: [f32; 2], b: [f32; 2], c: Rgba, w: f32, dashed: bool) {
        self.out.push(Prim::Path { pts: vec![a, b], c, w, dashed });
    }

    /// 両矢印の寸法線。`horiz` なら a→b が横。ラベル(1〜2行)は線の中央に地色の箱で載せる
    fn dim(&mut self, a: [f32; 2], b: [f32; 2], horiz: bool, label: &[String], c: Rgba) {
        self.dim_side(a, b, horiz, label, c, 0);
    }

    /// `dim` の、ラベルが区間に収まらないときに外へ出す版。`side` は -1 なら a の手前
    /// (左・上)、1 なら b の先(右・下)、0 なら常に中央
    fn dim_side(&mut self, a: [f32; 2], b: [f32; 2], horiz: bool, label: &[String], c: Rgba, side: i8) {
        self.line(a, b, c, 1.0, false);
        let len = if horiz { b[0] - a[0] } else { b[1] - a[1] };
        let ah = 6.0f32.min(len.abs() * 0.4);
        if ah > 1.0 {
            let s = len.signum();
            let head = |p: [f32; 2], dir: f32| -> Vec<[f32; 2]> {
                if horiz {
                    vec![p, [p[0] + dir * ah, p[1] - 3.0], [p[0] + dir * ah, p[1] + 3.0]]
                } else {
                    vec![p, [p[0] - 3.0, p[1] + dir * ah], [p[0] + 3.0, p[1] + dir * ah]]
                }
            };
            self.out.push(Prim::Poly { pts: head(a, s), c });
            self.out.push(Prim::Poly { pts: head(b, -s), c });
        }
        if label.is_empty() {
            return;
        }
        let size = 11.0;
        let lh = 13.0;
        let w = label.iter().map(|s| text_w(s, size)).fold(0.0, f32::max) + 8.0;
        let h = lh * label.len() as f32 + 3.0;
        let mut mid = [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5];
        let room = if horiz { (b[0] - a[0]).abs() } else { (b[1] - a[1]).abs() };
        let need = if horiz { w } else { h };
        if side != 0 && room < need + 4.0 {
            // 区間の外の、端から少し離れた所に置く
            let (lo, hi) = if horiz { (a[0].min(b[0]), a[0].max(b[0])) } else { (a[1].min(b[1]), a[1].max(b[1])) };
            let at = if side < 0 { lo - need * 0.5 - 4.0 } else { hi + need * 0.5 + 4.0 };
            if horiz { mid[0] = at } else { mid[1] = at }
        }
        let bg = self.pal.bg;
        self.out.push(Prim::Rect { r: [mid[0] - w * 0.5, mid[1] - h * 0.5, w, h], fill: Some(bg),
                                   stroke: None, dashed: false });
        let top = mid[1] - h * 0.5 + 1.5 + lh * 0.5;
        for (i, s) in label.iter().enumerate() {
            self.text([mid[0], top + lh * i as f32], s.clone(), size, c, 0, 0);
        }
    }
}

/// 1周期(H Total : V Total)を描く縦横比
const PERIOD_ASPECT: f32 = 4.0 / 3.0;

/// 表の大きさ(列幅の合計と行の高さ)
const COLS: [f32; 5] = [128.0, 112.0, 74.0, 46.0, 82.0];
const ROW_H: f32 = 21.0;

fn table_w() -> f32 {
    COLS.iter().sum()
}

/// `w`×`h` の絵を作る
pub fn layout(t: &Timing, w: f32, h: f32, pal: &Palette) -> Vec<Prim> {
    let mut c = Canvas { out: Vec::new(), pal };
    c.out.push(Prim::Rect { r: [0.0, 0.0, w, h], fill: Some(pal.bg), stroke: None, dashed: false });

    // 見出し
    c.bold([16.0, 14.0], format!("タイミングチャート  {}", t.title), 16.0, pal.ink, -1, -1);
    c.text([16.0, 36.0],
           format!("{:.3} kHz / {:.3} Hz   ドットクロック {:.4} MHz   1 dot = {} サンプル(PLL 分周 {})",
                   t.fh_hz / 1e3, t.fv_hz, t.dot_clock_mhz(), t.dot_div.max(1.0), num(t.htotal)),
           11.5, pal.muted, -1, -1);

    // 右の表
    let tw = table_w();
    let tx = w - tw - 16.0;
    let table_y = 60.0;
    table(&mut c, t, tx, table_y);

    // チャートの領域
    let (left, top) = (16.0 + 235.0, 60.0 + 118.0);
    let right = tx - 24.0 - 95.0;
    let bottom = h - 16.0 - 70.0;
    if right - left < 120.0 || bottom - top < 80.0 {
        c.text([16.0, 70.0], "ウインドウを広げてください", 13.0, pal.muted, -1, -1);
        return c.out;
    }
    let [h0, h1, v0, v1] = t.tube;
    let pad = |lo: f32, hi: f32| (hi - lo) * 0.02;
    let (vx0, vx1) = (h0.min(0.0), h1.max(1.0));
    let (vx0, vx1) = (vx0 - pad(vx0, vx1), vx1 + pad(vx0, vx1));
    let (vy0, vy1) = (v0.min(0.0), v1.max(1.0));
    let (vy0, vy1) = (vy0 - pad(vy0, vy1), vy1 + pad(vy0, vy1));
    // ★**1周期(H Total × V Total)を 4:3 で描く。** 空いている所いっぱいに伸ばすと
    //   ウインドウの形で縦横比が変わり、管面や有効映像の形が読めなかった。
    //   1周期あたりの横と縦の画素を 4:3 にして、収まる最大の大きさにする
    //   (左上は据え置き。右と下の寸法線は縮めた枠に付いてくる)
    let per_y = ((right - left) / ((vx1 - vx0) * PERIOD_ASPECT)).min((bottom - top) / (vy1 - vy0));
    let right = left + per_y * PERIOD_ASPECT * (vx1 - vx0);
    let bottom = top + per_y * (vy1 - vy0);
    let fx = |f: f32| left + (f - vx0) / (vx1 - vx0) * (right - left);
    let fy = |f: f32| top + (f - vy0) / (vy1 - vy0) * (bottom - top);
    // ドット/ラインから
    let dx = |d: f32| fx(d / t.htotal);
    let ly = |l: f32| fy(l / t.lines);

    // 周期(帰線を含む全体)= ブランキングの地
    let (px0, px1, py0, py1) = (fx(0.0), fx(1.0), fy(0.0), fy(1.0));
    c.out.push(Prim::Rect { r: [px0, py0, px1 - px0, py1 - py0], fill: Some(pal.blank),
                            stroke: Some((pal.ink, 1.0)), dashed: false });
    c.text([px1 - 6.0, py0 - 4.0], "ブランキング", 11.0, pal.muted, 1, 1);

    // 補助線(同期・有効の境目)
    let s = t.sync;
    let mut xs = vec![0.0, t.htotal];
    let mut ys = vec![0.0, t.lines];
    if let Some([x0, x1, y0, y1]) = t.act {
        xs.extend([x0, x1]);
        ys.extend([y0, y1]);
    }
    if let Some(w) = s.hsw {
        xs.extend([s.hs_start, s.hs_start + w, s.hs_start + t.htotal]);
    }
    if let Some(w) = s.vsw {
        ys.extend([s.vs_start, s.vs_start + w, s.vs_start + t.lines]);
    } else if s.vs_pos_known {
        ys.extend([s.vs_start, s.vs_start + t.lines]);
    }
    let wave_top = top - 64.0;
    let wave_left = left - 70.0;
    for &x in &xs {
        c.line([dx(x), wave_top - 46.0], [dx(x), bottom], pal.guide, 1.0, true);
    }
    for &y in &ys {
        c.line([wave_left - 156.0, ly(y)], [right, ly(y)], pal.guide, 1.0, true);
    }

    // 有効映像
    if let Some([x0, x1, y0, y1]) = t.act {
        c.out.push(Prim::Rect { r: [dx(x0), ly(y0), dx(x1) - dx(x0), ly(y1) - ly(y0)],
                                fill: Some(pal.active), stroke: Some((pal.active_edge, 1.0)),
                                dashed: false });
        let cx = (dx(x0) + dx(x1)) * 0.5;
        let cy = (ly(y0) + ly(y1)) * 0.5;
        c.text([cx, cy - 9.0], "有効映像", 14.0, pal.ink, 0, 0);
        c.text([cx, cy + 10.0], format!("{} dot × {}", t.dot(x1 - x0), t.field_lines(y1 - y0)),
               11.5, pal.muted, 0, 0);
    } else {
        c.text([(px0 + px1) * 0.5, (py0 + py1) * 0.5], "有効映像が測れていません(絵が暗い・無信号)",
               12.0, pal.muted, 0, 0);
    }

    // カラーバーストの帯: 1周期の枠の中で、バーストが乗っている所。縦は実測した
    // 行の範囲、測れていなければ規格(NTSC は V 同期の始まりから 9 ラインは送らない)
    if let Some(bu) = t.burst {
        let (a, b) = (dx(bu.x.0), dx(bu.x.1));
        let (ya, yb) = match bu.lines {
            Some((l0, l1)) => (ly(l0), ly(l1)),
            None => (ly(s.vs_start + 9.0), ly(s.vs_start + t.lines)),
        };
        let [r, g, bl, _] = pal.burst;
        c.out.push(Prim::Rect { r: [a, ya, b - a, yb - ya], fill: Some([r, g, bl, 70]),
                                stroke: Some((pal.burst, 1.0)), dashed: false });
        // 名前は上の波形の箱に付けてある(同じ色)。ここに書くと管面のラベルと重なる
    }

    // 仮想CRTの管面
    let (tx0, tx1, ty0, ty1) = (fx(h0), fx(h1), fy(v0), fy(v1));
    c.out.push(Prim::Rect { r: [tx0, ty0, tx1 - tx0, ty1 - ty0], fill: None,
                            stroke: Some((pal.tube, 2.0)), dashed: true });
    c.text([tx0 + 6.0, ty0 + 5.0], "仮想CRT の管面", 12.0, pal.tube, -1, -1);

    // ---- 水平: 波形と寸法
    let hi = |y: f32| y;
    let lo = |y: f32| y + 14.0;
    // HSYNC。幅を測れていれば極性どおりに描く。測れていなければ負極性で、
    // 位置だけ(立ち上がりは点線で、幅は仮)
    let sy = wave_top;
    c.text([left - 8.0, sy + 7.0], "HSYNC", 11.0, pal.ink, 1, 0);
    let notch = 10.0;
    if let Some(w) = s.hsw {
        let (idle, act) = if s.h_neg { (hi(sy), lo(sy)) } else { (lo(sy), hi(sy)) };
        c.out.push(Prim::Path { pts: pulses(left, right, idle, act, |k| {
            (dx(s.hs_start + k * t.htotal), dx(s.hs_start + w + k * t.htotal))
        }), c: pal.ink, w: 1.5, dashed: false });
    } else {
        let mut seg: Vec<[f32; 2]> = vec![[left, hi(sy)]];
        for e in [0.0, 1.0] {
            if e >= vx0 && e <= vx1 {
                let x = fx(e);
                seg.extend([[x, hi(sy)], [x, lo(sy)], [x + notch, lo(sy)]]);
                c.out.push(Prim::Path { pts: std::mem::take(&mut seg), c: pal.ink, w: 1.5, dashed: false });
                c.out.push(Prim::Path { pts: vec![[x + notch, lo(sy)], [x + notch * 1.8, lo(sy)],
                                                  [x + notch * 1.8, hi(sy)]],
                                        c: pal.ink, w: 1.5, dashed: true });
                seg = vec![[x + notch * 1.8, hi(sy)]];
            }
        }
        seg.push([right, hi(sy)]);
        c.out.push(Prim::Path { pts: seg, c: pal.ink, w: 1.5, dashed: false });
    }
    // カラーバースト: 区間を箱で囲み、中に包絡の付いたサイン波を描く
    // (同期の後のバックポーチ、ブランキングのレベルに乗っている)
    if let Some(bu) = t.burst {
        let (a, b) = (dx(bu.x.0), dx(bu.x.1));
        let base = if s.hsw.is_none() || s.h_neg { hi(sy) } else { lo(sy) };
        let (bt, bb) = (base - 8.0, base + 8.0);
        c.out.push(Prim::Rect { r: [a, bt, b - a, bb - bt], fill: Some(pal.bg),
                                stroke: Some((pal.burst, 1.0)), dashed: false });
        c.out.push(Prim::Path { pts: burst_wave(a, b, base, 5.5), c: pal.burst, w: 1.2, dashed: false });
        c.text([(a + b) * 0.5, bb + 2.0], "バースト", 9.5, pal.burst, 0, -1);
    }
    // 有効期間
    let ay = wave_top + 28.0;
    c.text([left - 8.0, ay + 7.0], "有効", 11.0, pal.ink, 1, 0);
    if let Some([x0, x1, ..]) = t.act {
        c.out.push(Prim::Path { pts: pulses(left, right, lo(ay), hi(ay), |k| {
            (dx(x0 + k * t.htotal), dx(x1 + k * t.htotal))
        }), c: pal.ink, w: 1.5, dashed: false });
    }
    // 寸法
    let d1 = wave_top - 44.0;
    let d2 = wave_top - 16.0;
    c.dim([px0, d1], [px1, d1], true,
          &[format!("H Total {} dot · {:.2} µs", t.dot(t.htotal), t.us(t.htotal))], pal.ink);
    if let Some([x0, x1, ..]) = t.act {
        // 次のラインの同期の始まり(フロントポーチの終わり)
        let next = s.hs_start + t.htotal;
        match s.hsw {
            Some(w) => {
                c.dim_side([dx(s.hs_start), d2], [dx(s.hs_start + w), d2], true,
                           &[format!("Sync {}", t.dot(w))], pal.ink, -1);
                c.dim([dx(s.hs_start + w), d2], [dx(x0), d2], true,
                      &[format!("BP {}", t.dot(x0 - s.hs_start - w))], pal.ink);
            }
            None => c.dim([dx(0.0), d2], [dx(x0), d2], true, &[format!("同期+BP {}", t.dot(x0))], pal.ink),
        }
        c.dim([dx(x0), d2], [dx(x1), d2], true,
              &[format!("H Active {} dot · {:.2} µs", t.dot(x1 - x0), t.us(x1 - x0))], pal.ink);
        c.dim_side([dx(x1), d2], [dx(next), d2], true, &[format!("FP {}", t.dot(next - x1))], pal.ink, 1);
    }

    // ---- 垂直: 波形と寸法
    let vl = |x: f32| x;
    let vr = |x: f32| x + 14.0;
    let vsx = wave_left;
    c.text([vsx + 7.0, top - 8.0], "VSYNC", 11.0, pal.ink, 0, 1);
    // 縦の波形は横の波形を90度回したもの(pulses は横向きで作って x と y を入れ替える)
    let swap = |v: Vec<[f32; 2]>| v.into_iter().map(|p| [p[1], p[0]]).collect::<Vec<_>>();
    if let Some(w) = s.vsw {
        // 位置を測れていなければ vs_start = 0(VSOUT の位置から始まるものとして描く)
        let (idle, act) = if s.v_neg { (vr(vsx), vl(vsx)) } else { (vl(vsx), vr(vsx)) };
        c.out.push(Prim::Path { pts: swap(pulses(top, bottom, idle, act, |k| {
            (ly(s.vs_start + k * t.lines), ly(s.vs_start + w + k * t.lines))
        })), c: pal.ink, w: 1.5, dashed: false });
    } else {
        let mut seg: Vec<[f32; 2]> = vec![[vr(vsx), top]];
        for e in [0.0, 1.0] {
            let e = e + s.vs_start / t.lines;
            if e >= vy0 && e <= vy1 {
                let y = fy(e);
                seg.extend([[vr(vsx), y], [vl(vsx), y], [vl(vsx), y + notch]]);
                c.out.push(Prim::Path { pts: std::mem::take(&mut seg), c: pal.ink, w: 1.5, dashed: false });
                c.out.push(Prim::Path { pts: vec![[vl(vsx), y + notch], [vl(vsx), y + notch * 1.8],
                                                  [vr(vsx), y + notch * 1.8]],
                                        c: pal.ink, w: 1.5, dashed: true });
                seg = vec![[vr(vsx), y + notch * 1.8]];
            }
        }
        seg.push([vr(vsx), bottom]);
        c.out.push(Prim::Path { pts: seg, c: pal.ink, w: 1.5, dashed: false });
    }
    let avx = wave_left + 34.0;
    c.text([avx + 7.0, top - 8.0], "有効", 11.0, pal.ink, 0, 1);
    if let Some([_, _, y0, y1]) = t.act {
        c.out.push(Prim::Path { pts: swap(pulses(top, bottom, vl(avx), vr(avx), |k| {
            (ly(y0 + k * t.lines), ly(y1 + k * t.lines))
        })), c: pal.ink, w: 1.5, dashed: false });
    }
    let c1 = wave_left - 136.0;
    let c2 = wave_left - 46.0;
    c.dim([c1, py0], [c1, py1], false,
          &["V Total".into(), format!("{} ライン", num(t.lines)), format!("{:.2} ms", t.ms(t.lines))],
          pal.ink);
    if let Some([_, _, y0, y1]) = t.act {
        let vs0 = s.vs_start;
        match s.vsw {
            Some(w) => {
                c.dim_side([c2, ly(vs0)], [c2, ly(vs0 + w)], false, &[format!("Sync {}", num(w))], pal.ink, -1);
                c.dim([c2, ly(vs0 + w)], [c2, ly(y0)], false, &["BP".into(), num(y0 - vs0 - w)], pal.ink);
            }
            None => c.dim([c2, ly(vs0)], [c2, ly(y0)], false, &["同期+BP".into(), num(y0 - vs0)], pal.ink),
        }
        c.dim([c2, ly(y0)], [c2, ly(y1)], false,
              &["V Active".into(), t.field_lines(y1 - y0)], pal.ink);
        let next = t.lines + vs0;
        c.dim_side([c2, ly(y1)], [c2, ly(next)], false, &["FP".into(), num(next - y1)], pal.ink, 1);
    }

    // ---- 管面の寸法(下と右)
    let by = bottom + 22.0;
    c.line([tx0, ty1], [tx0, by + 6.0], pal.tube, 1.0, true);
    c.line([tx1, ty1], [tx1, by + 6.0], pal.tube, 1.0, true);
    c.dim([tx0, by], [tx1, by], true,
          &[format!("管面の横幅 {:.2} µs(1ラインの {:.0}%)", t.us((h1 - h0) * t.htotal),
                    (h1 - h0) * 100.0)], pal.tube);
    let rx = right + 40.0;
    c.line([tx1, ty0], [rx + 6.0, ty0], pal.tube, 1.0, true);
    c.line([tx1, ty1], [rx + 6.0, ty1], pal.tube, 1.0, true);
    c.dim([rx, ty0], [rx, ty1], false,
          &["管面の高さ".into(), format!("{:.2} ms", t.ms((v1 - v0) * t.lines)),
            format!("(周期の {:.0}%)", (v1 - v0) * 100.0)], pal.tube);

    // 注記
    let ny = h - 34.0;
    let h_note = if s.hsw.is_some() { "H の同期: 幅と位置を実測" } else { "H の同期: 幅は未測定(点線は仮)" };
    let v_note = match (s.vsw.is_some(), s.vs_pos_known) {
        (true, true) => "V の同期: 幅と位置を実測",
        (true, false) => "V の同期: 幅は実測、位置は VSOUT からとみなす",
        (false, true) => "V の同期: 位置は実測、幅は未測定(点線は仮)",
        (false, false) => "V の同期: 幅は未測定(点線は仮)、位置は VSOUT からとみなす",
    };
    c.text([16.0, ny], format!("・{h_note}。{v_note}"), 10.5, pal.muted, -1, 0);
    c.text([16.0, ny + 15.0], "・有効映像はいま映っている絵の明るい範囲から測った値(縁が黒い絵では狭く出る)。管面はいまの H幅/H位置/V幅/V位置",
           10.5, pal.muted, -1, 0);
    c.out
}

/// カラーバーストの絵。`a`..`b` の中央に、立ち上がりと立ち下がりのある包絡のサイン波。
/// 本物は 3.58MHz で9周期ほどだが、狭い箱に詰めると潰れるので、周期の数は箱の幅で決める
/// (1周期に 4px 以上、最大9周期)
fn burst_wave(a: f32, b: f32, base: f32, amp: f32) -> Vec<[f32; 2]> {
    let w = (b - a) * 0.8;
    let x0 = (a + b) * 0.5 - w * 0.5;
    let cycles = (w / 4.0).floor().clamp(1.0, 9.0);
    let n = (cycles * 12.0) as usize;
    (0..=n).map(|i| {
        let u = i as f32 / n as f32;
        // 両端の 15% で振幅を上げ下げする
        let env = (u / 0.15).min((1.0 - u) / 0.15).min(1.0);
        let y = base - amp * env * (u * cycles * std::f32::consts::TAU).sin();
        [x0 + u * w, y]
    }).collect()
}

/// 繰り返すパルスの折れ線(横向き)。`span(k)` が k 周期目のパルスの両端 [px]、
/// `idle` / `act` は休みとパルスの縦位置。`lo`..`hi` の外は切る
fn pulses(lo: f32, hi: f32, idle: f32, act: f32, span: impl Fn(f32) -> (f32, f32))
    -> Vec<[f32; 2]>
{
    let mut pts = vec![[lo, idle]];
    for k in [-1.0f32, 0.0, 1.0] {
        let (a, b) = span(k);
        if b < lo || a > hi {
            continue;
        }
        let (a, b) = (a.max(lo), b.min(hi));
        pts.extend([[a, idle], [a, act], [b, act], [b, idle]]);
    }
    pts.push([hi, idle]);
    pts
}

fn table(c: &mut Canvas, t: &Timing, x: f32, y: f32) {
    let pal = c.pal;
    let heads = ["名前", "意味", "値", "単位", "時間"];
    let tw = table_w();
    let rs = rows(t);
    let n = rs.len() as f32 + 1.0;
    c.out.push(Prim::Rect { r: [x, y, tw, ROW_H], fill: Some(pal.head), stroke: None, dashed: false });
    let mut cx = x;
    for (i, hd) in heads.iter().enumerate() {
        c.bold([cx + COLS[i] * 0.5, y + ROW_H * 0.5], *hd, 11.5, pal.ink, 0, 0);
        cx += COLS[i];
    }
    for (r, row) in rs.iter().enumerate() {
        let ry = y + ROW_H * (r as f32 + 1.0);
        let mid = ry + ROW_H * 0.5;
        if row.sep {
            c.line([x, ry], [x + tw, ry], pal.border, 1.5, false);
        } else {
            c.line([x, ry], [x + tw, ry], pal.border, 0.5, false);
        }
        let mut cx = x;
        c.text([cx + 5.0, mid], row.name, 11.0, pal.ink, -1, 0);
        cx += COLS[0];
        c.text([cx + 5.0, mid], row.desc, 11.0, pal.ink, -1, 0);
        cx += COLS[1];
        c.text([cx + COLS[2] - 5.0, mid], row.value.clone(), 11.0, pal.ink, 1, 0);
        cx += COLS[2];
        c.text([cx + 5.0, mid], row.unit, 11.0, pal.ink, -1, 0);
        cx += COLS[3];
        c.text([cx + COLS[4] - 5.0, mid], row.time.clone(), 11.0, pal.muted, 1, 0);
    }
    c.out.push(Prim::Rect { r: [x, y, tw, ROW_H * n], fill: None, stroke: Some((pal.border, 1.5)),
                            dashed: false });
    let mut cx = x;
    for w in &COLS[..4] {
        cx += w;
        c.line([cx, y], [cx, y + ROW_H * n], pal.border, 0.5, false);
    }
}

// ------------------------------------------------------------------ 出力

fn c32(c: Rgba) -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(c[0], c[1], c[2], c[3])
}

const DASH: (f32, f32) = (5.0, 4.0);

/// 画面へ描く。`origin` が絵の左上
pub fn paint(painter: &egui::Painter, origin: egui::Pos2, prims: &[Prim]) {
    let p = |q: [f32; 2]| origin + egui::vec2(q[0], q[1]);
    let path = |pts: Vec<egui::Pos2>, st: egui::Stroke, dashed: bool| {
        if dashed {
            painter.extend(egui::Shape::dashed_line(&pts, st, DASH.0, DASH.1));
        } else {
            painter.add(egui::Shape::line(pts, st));
        }
    };
    for pr in prims {
        match pr {
            Prim::Rect { r, fill, stroke, dashed } => {
                let rect = egui::Rect::from_min_size(p([r[0], r[1]]), egui::vec2(r[2], r[3]));
                if let Some(f) = fill {
                    painter.rect_filled(rect, 0.0, c32(*f));
                }
                if let Some((c, w)) = stroke {
                    let st = egui::Stroke::new(*w, c32(*c));
                    if *dashed {
                        let pts = vec![rect.left_top(), rect.right_top(), rect.right_bottom(),
                                       rect.left_bottom(), rect.left_top()];
                        path(pts, st, true);
                    } else {
                        painter.rect_stroke(rect, 0.0, st, egui::StrokeKind::Middle);
                    }
                }
            }
            Prim::Path { pts, c, w, dashed } => {
                path(pts.iter().map(|q| p(*q)).collect(), egui::Stroke::new(*w, c32(*c)), *dashed);
            }
            Prim::Poly { pts, c } => {
                painter.add(egui::Shape::convex_polygon(pts.iter().map(|q| p(*q)).collect(),
                                                        c32(*c), egui::Stroke::NONE));
            }
            Prim::Text { p: q, s, size, c, h, v, .. } => {
                let ax = [egui::Align::Min, egui::Align::Center, egui::Align::Max];
                let align = egui::Align2([ax[(*h + 1) as usize], ax[(*v + 1) as usize]]);
                painter.text(p(*q), align, s, egui::FontId::proportional(*size), c32(*c));
            }
        }
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn hex(c: Rgba) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

/// SVG にする
pub fn to_svg(prims: &[Prim], w: f32, h: f32) -> String {
    use std::fmt::Write;
    let mut s = String::new();
    let _ = writeln!(s, r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}" font-family="Hiragino Sans, 'Hiragino Kaku Gothic ProN', 'Yu Gothic', Meiryo, 'Noto Sans CJK JP', sans-serif">"#);
    let dash = format!(r#" stroke-dasharray="{} {}""#, DASH.0, DASH.1);
    let pts = |v: &[[f32; 2]]| v.iter().map(|q| format!("{:.1},{:.1}", q[0], q[1])).collect::<Vec<_>>().join(" ");
    for pr in prims {
        match pr {
            Prim::Rect { r, fill, stroke, dashed } => {
                // 半透明の塗り(バーストの帯)は fill-opacity で出す
                let f = match fill {
                    Some(c) if c[3] < 255 => format!(r#"{}" fill-opacity="{:.3}"#, hex(*c), c[3] as f32 / 255.0),
                    Some(c) => hex(*c),
                    None => "none".to_string(),
                };
                let st = stroke.map_or(String::new(), |(c, w)| {
                    format!(r#" stroke="{}" stroke-width="{w}"{}"#, hex(c), if *dashed { dash.as_str() } else { "" })
                });
                let _ = writeln!(s, r#"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" fill="{f}"{st}/>"#,
                                 r[0], r[1], r[2], r[3]);
            }
            Prim::Path { pts: v, c, w, dashed } => {
                let _ = writeln!(s, r#"<polyline points="{}" fill="none" stroke="{}" stroke-width="{w}" stroke-linejoin="round"{}/>"#,
                                 pts(v), hex(*c), if *dashed { dash.as_str() } else { "" });
            }
            Prim::Poly { pts: v, c } => {
                let _ = writeln!(s, r#"<polygon points="{}" fill="{}"/>"#, pts(v), hex(*c));
            }
            Prim::Text { p, s: t, size, c, h, v, bold } => {
                let anchor = ["start", "middle", "end"][(*h + 1) as usize];
                // ベースラインを手で合わせる(dominant-baseline は描き手ごとに違う)
                let y = p[1] + size * [0.88, 0.36, -0.2][(*v + 1) as usize];
                let _ = writeln!(s, r#"<text x="{:.1}" y="{:.1}" font-size="{size}" fill="{}" text-anchor="{anchor}"{}>{}</text>"#,
                                 p[0], y, hex(*c), if *bold { r#" font-weight="bold""# } else { "" }, esc(t));
            }
        }
    }
    s.push_str("</svg>\n");
    s
}

/// SVG を PNG にする(`scale` 倍の画素で)
pub fn svg_to_png(svg: &str, w: f32, h: f32, scale: f32) -> Option<Vec<u8>> {
    let mut opt = resvg::usvg::Options::default();
    opt.fontdb_mut().load_system_fonts();
    let tree = resvg::usvg::Tree::from_str(svg, &opt).ok()?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new((w * scale).ceil() as u32, (h * scale).ceil() as u32)?;
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    pixmap.encode_png().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Timing {
        // X68000 768x512(31.5kHz)相当
        Timing {
            htotal: 1104.0, fh_hz: 31_500.0, fv_hz: 55.46, lines: 568.0, woven: false,
            interlace: false, act: Some([210.0, 978.0, 35.0, 547.0]),
            tube: [0.15, 0.95, 0.03, 0.99], title: "768x512".into(),
            sync: SyncMeas::default(),
            burst: None,
            dot_div: 1.0,
        }
    }

    /// コンポジット(NTSC 8fsc、1ライン 1820 サンプル)の見本
    fn composite() -> Timing {
        Timing {
            htotal: 1820.0, fh_hz: 15_734.26, fv_hz: 59.94, lines: 262.5, woven: false,
            interlace: true, act: Some([285.0, 1745.0, 20.0, 260.0]),
            tube: [0.14, 0.97, 0.06, 0.98], title: "720x480i".into(),
            sync: SyncMeas { hsw: Some(135.0), hs_start: -4.0, h_neg: true, vsw: Some(3.0), v_neg: true,
                              ..Default::default() },
            burst: Some(Burst { x: (-4.0 + 155.0, -4.0 + 220.0), x_measured: true,
                                lines: Some((9.0, 262.0)) }),
            dot_div: 1.0,
        }
    }

    /// 織り込まないインターレースは、フィールドのライン数にフレームの行数を添える
    #[test]
    fn interlace_lines_show_frame_rows() {
        assert_eq!(composite().field_lines(375.0), "375(750i) ライン");
        assert_eq!(sample().field_lines(400.0), "400 ライン");
        let mut w = composite();
        w.woven = true;
        assert_eq!(w.field_lines(480.0), "480 ライン");
    }

    /// 同期を測れた見本(HSOUT の 8 dot 前から 96 dot、V は 4 ライン)
    fn measured() -> Timing {
        Timing {
            sync: SyncMeas { hsw: Some(96.0), hs_start: -8.0, h_neg: true, vsw: Some(4.0), v_neg: true,
                              ..Default::default() },
            ..sample()
        }
    }

    /// 測れたときは Sync と Back Porch を分け、4つ足して Total になる
    #[test]
    fn measured_parts_add_up_to_total() {
        let r = rows(&measured());
        let v = |n: &str| r.iter().find(|x| x.name == n)
            .unwrap_or_else(|| panic!("{n} が無い")).value.parse::<f32>().unwrap();
        assert_eq!(v("H Sync"), 96.0);
        assert_eq!(v("H Back Porch"), 210.0 + 8.0 - 96.0);
        assert_eq!(v("H Front Porch"), 1104.0 - 8.0 - 978.0);
        assert_eq!(v("H Active") + v("H Front Porch") + v("H Sync") + v("H Back Porch"), v("H Total"));
        assert_eq!(v("V Sync") + v("V Back Porch") + v("V Active") + v("V Front Porch"), v("V Total"));
        assert!(r.iter().all(|x| x.name != "H Sync + Back Porch"));
    }

    /// ★**OUTLAW の MSX(2026-12-08 実機)と合うこと。** OUTLAW の値は
    ///   H: Active 512 / FP 43 / Sync 50 / BP 79 / Total 684(ドット)、V: FP 28 / Sync 3 / BP 39。
    ///   ボードは 2 倍(1368 サンプル)で取っている。補正前は FP 35.5 / BP 87 と 8 dot ずれた
    #[test]
    fn matches_outlaw_msx() {
        use crate::protocol::*;
        use std::collections::HashMap;
        let ht = 1368.0;
        // 実機の読み値の形: 生HSYNC は HSOUT の 19 サンプル前から 99 サンプル(負極性)、
        // 生VSYNC から行 0 までが 1 ライン
        let regs: HashMap<u16, u32> = [
            (CFG_KEY_RAW_HS_LEN, (1269 << 16) | 99),
            (CFG_KEY_RAW_HS_POS, (80 << 16) | (1368 - 19)),
            (CFG_KEY_RAW_VS_LO, 3 * 1368),
            (CFG_KEY_RAW_VS_HI, 259 * 1368),
            (CFG_KEY_VS_D, 1368),
        ].into();
        let sync = decode_sync(SyncSrc::Raw, |k| regs.get(&k).copied(), ht);
        // 絵は補正前の表示で BP 87 dot = 174 サンプル、FP 35.5 dot = 71 サンプル。
        // 縦は補正前に「同期+BP 41 / FP 29」(行 0 = VSOUT 基準)
        let x0 = -19.0 + 99.0 + 174.0;
        let t = Timing {
            htotal: ht, fh_hz: 15_699.0, fv_hz: 59.92, lines: 262.0, woven: false, interlace: false,
            act: Some([x0, x0 + 1024.0, 41.0, 41.0 + 192.0]), tube: [0.0, 1.0, 0.0, 1.0],
            title: String::new(), sync, burst: None, dot_div: 2.0,
        };
        let r = rows(&t);
        let v = |n: &str| r.iter().find(|x| x.name == n)
            .unwrap_or_else(|| panic!("{n} が無い")).value.parse::<f32>().unwrap();
        assert_eq!(v("H Sync"), 49.5);
        assert_eq!(v("H Back Porch"), 79.0);
        assert_eq!(v("H Front Porch"), 43.5);
        assert_eq!(v("V Sync"), 3.0);
        assert_eq!(v("V Back Porch"), 39.0);
        assert_eq!(v("V Front Porch"), 28.0);
    }

    /// 4線(複合同期)は V を 1/4 ライン遅れて見つけるので、そのぶん前へ戻す
    #[test]
    fn raw_csync_v_position_adds_quarter_line() {
        use crate::protocol::*;
        let get = |k: u16| (k == CFG_KEY_VS_D).then_some(1000u32);
        let m = decode_sync(SyncSrc::RawCsync, get, 1000.0);
        assert!(m.vs_pos_known);
        assert_eq!(m.vs_start, -1.25);
    }

    /// オーバーサンプリングの分周: H の dot 数とドットクロックだけを割り、時間は変えない
    #[test]
    fn dot_div_scales_dots_not_time() {
        let t = Timing { dot_div: 2.0, ..measured() };
        let r = rows(&t);
        let get = |n: &str| r.iter().find(|x| x.name == n).unwrap();
        assert_eq!(get("H Total").value, "552");
        assert_eq!(get("H Sync").value, "48");
        assert_eq!(get("H Total").time, rows(&measured()).iter().find(|x| x.name == "H Total").unwrap().time);
        assert_eq!(get("Dot Clock").value, "17.3880");
        assert_eq!(get("Dot Clock").time, "1/2 分周");
        // 縦はそのまま
        assert_eq!(get("V Total").value, "568");
        // 割り切れない分周は小数で出る(分周が合っていない目安)
        let t3 = Timing { dot_div: 3.0, ..measured() };
        assert_eq!(rows(&t3).iter().find(|x| x.name == "H Active").unwrap().value, "256");
        assert_eq!(rows(&t3).iter().find(|x| x.name == "H Total").unwrap().value, "368");
        let t5 = Timing { dot_div: 5.0, ..measured() };
        assert_eq!(rows(&t5).iter().find(|x| x.name == "H Total").unwrap().value, "220.8");
    }

    /// X68000 の 512 ドットを分周 1104 で復元中: 1ドット 1.5 サンプルで、分周 736 で
    /// 取ったときと同じ値になる。右へ広がって測れた 770 は 512 ドットに直す
    #[test]
    fn restored_512_dots_read_like_736() {
        let mut t = Timing { act: Some([210.0, 980.0, 35.0, 547.0]), ..measured() };
        t.use_dots512();
        let r = rows(&t);
        let get = |n: &str| r.iter().find(|x| x.name == n).unwrap();
        assert_eq!(get("H Total").value, "736");
        assert_eq!(get("H Active").value, "512");
        assert_eq!(get("Dot Clock").value, "23.1840");
        assert_eq!(get("Dot Clock").time, "1/1.5 分周");
        assert_eq!(get("H Total").time, rows(&measured()).iter().find(|x| x.name == "H Total").unwrap().time);
    }

    /// ボードの読み値の解き方。ゲートウェアのシミュレーション
    /// (gateware/sim_capture_syncwidth.py)と同じ形の値で確かめる
    #[test]
    fn decode_sync_values() {
        use crate::protocol::*;
        use std::collections::HashMap;
        let ht = 1104.0;
        // SOGOUT: Low 81 / High 1023、立ち下がりは次のラインの頭で 1104-5 = 1099(→ -5)
        let regs: HashMap<u16, u32> = [
            (CFG_KEY_SOG_HS_LEN, (1023 << 16) | 81),
            (CFG_KEY_SOG_HS_POS, (76 << 16) | 1099),
            (CFG_KEY_SOG_VSW, 3 * 1104 + 552),
        ].into();
        let m = decode_sync(SyncSrc::Sog, |k| regs.get(&k).copied(), ht);
        assert_eq!(m.hsw, Some(81.0));
        assert!(m.h_neg);
        // 絵のデータの遅れ(TVP_DATA_LAG)ぶん後ろへ
        assert_eq!(m.hs_start, -5.0 + TVP_DATA_LAG);
        assert_eq!(m.vsw, Some(3.5));

        // 生HSYNC が正極性(High が短い): 始まりは立ち上がり([31:16])
        let regs: HashMap<u16, u32> = [
            (CFG_KEY_RAW_HS_LEN, (100 << 16) | 1004),
            (CFG_KEY_RAW_HS_POS, (12 << 16) | 112),
            (CFG_KEY_RAW_VS_LO, 4 * 1104),
            (CFG_KEY_RAW_VS_HI, 564 * 1104),
        ].into();
        let m = decode_sync(SyncSrc::Raw, |k| regs.get(&k).copied(), ht);
        assert_eq!((m.hsw, m.h_neg, m.hs_start), (Some(100.0), false, 12.0 + TVP_DATA_LAG));
        assert_eq!((m.vsw, m.v_neg), (Some(4.0), true));
        // 4線(HSYNC に複合同期)は V を読まない
        assert_eq!(decode_sync(SyncSrc::RawCsync, |k| regs.get(&k).copied(), ht).vsw, None);

        // 足して1ラインにならない(未接続で漂っている)・古いゲートウェアの 0 は未測定
        let regs: HashMap<u16, u32> = [(CFG_KEY_RAW_HS_LEN, (300 << 16) | 200), (CFG_KEY_RAW_HS_POS, 0)].into();
        assert_eq!(decode_sync(SyncSrc::Raw, |k| regs.get(&k).copied(), ht).hsw, None);
        assert_eq!(decode_sync(SyncSrc::Sog, |_| Some(0), ht), SyncMeas { v_neg: true, ..Default::default() });

        // デジタルRGB: sys クロックを1ラインの sys クロック数で割る
        let regs: HashMap<u16, u32> = [
            (CFG_KEY_DRGB_HLEN, 2860), (CFG_KEY_DRGB_HSW, 286), (CFG_KEY_DRGB_VSW, 3 * 2860),
        ].into();
        let m = decode_sync(SyncSrc::Digital, |k| regs.get(&k).copied(), 896.0);
        assert!((m.hsw.unwrap() - 89.6).abs() < 1e-3);
        assert_eq!((m.hs_start, m.vsw), (0.0, Some(3.0)));
    }

    /// 表の値: Total = Active + Front Porch + Sync+BP
    #[test]
    fn parts_add_up_to_total() {
        let r = rows(&sample());
        let v = |n: &str| r.iter().find(|x| x.name == n).unwrap().value.parse::<f32>().unwrap();
        assert_eq!(v("H Active") + v("H Front Porch") + v("H Sync + Back Porch"), v("H Total"));
        assert_eq!(v("V Active") + v("V Front Porch") + v("V Sync + Back Porch"), v("V Total"));
        assert_eq!(v("H Active"), 768.0);
        assert_eq!(v("V Active"), 512.0);
    }

    /// Params(スロット)から: プログレッシブは縦を2で割ってラインにする
    #[test]
    fn from_params_converts_slots_to_lines() {
        let p = render::Params {
            htotal: 1104, vtotal: 1136.0, vbp: 70, act_x: 210, act_y: 0, act_w: 768, act_h: 1024,
            time_based: true, h_size: 1.0, v_size: 1.0, ..Default::default()
        };
        let m = Mode {
            mode_id: 1, pixfmt: 0, mflags: 0, hactive: 2048, htotal: 1104, vactive: 1136, vtotal: 568,
            dotclk_hz: 0, hfreq_mhz_x1000: 31_500_000, vfreq_mhz_x1000: 55_460,
            frame_clocks: 0, frame_lines: 0, frame_vsyncs: 0, sys_clk_hz: 0, seq: 0,
        };
        let t = Timing::new(&p, &m, false, String::new()).unwrap();
        assert_eq!(t.lines, 568.0);
        assert_eq!(t.act, Some([210.0, 978.0, 35.0, 547.0]));
        assert_eq!(t.tube, [0.0, 1.0, 0.0, 1.0]);
    }

    /// 見本の絵を書き出す(見た目の確認用)。
    /// `RCX_TIMING_OUT=/path/prefix cargo test timing::tests::write_sample -- --ignored`
    #[test]
    #[ignore]
    fn write_sample() {
        let out = std::env::var("RCX_TIMING_OUT").expect("RCX_TIMING_OUT");
        // 管面が周期より広い(H幅 1.2)
        let wide = Timing { tube: [-0.15, 1.05, -0.05, 1.02], ..sample() };
        for (t, pal, name) in [(sample(), &DARK, "dark"), (sample(), &LIGHT, "light"), (wide, &LIGHT, "wide"),
                               (measured(), &LIGHT, "measured"), (composite(), &LIGHT, "composite"),
                               (composite(), &DARK, "composite-dark")] {
            let svg = to_svg(&layout(&t, 1240.0, 660.0, pal), 1240.0, 660.0);
            std::fs::write(format!("{out}-{name}.svg"), &svg).unwrap();
            std::fs::write(format!("{out}-{name}.png"), svg_to_png(&svg, 1240.0, 660.0, 1.0).unwrap()).unwrap();
        }
    }

    /// SVG は resvg が読めて PNG になる(日本語の文字を含めて)
    #[test]
    fn svg_renders_to_png() {
        let prims = layout(&sample(), 1200.0, 680.0, &LIGHT);
        let svg = to_svg(&prims, 1200.0, 680.0);
        assert!(svg.contains("仮想CRT"));
        let png = svg_to_png(&svg, 1200.0, 680.0, 1.0).expect("PNG にならない");
        assert_eq!(&png[1..4], b"PNG");
    }
}
