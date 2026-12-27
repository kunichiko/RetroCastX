//! 配信用のクリーン出力ウィンドウ。
//!
//! 本体ウィンドウとは別に、**映像だけ**を描く OS ウィンドウをもう1枚出す。
//! UI もベゼルも枠線も出さず、背景は黒。OBS の「ウィンドウキャプチャ」で
//! これを掴めば、調整 UI を写り込ませずに配信ソースにできる。
//!
//! ★**Windows の OBS では掴み方が決まっている**(2026-12-11 実機で確認):
//!   - ウィンドウキャプチャの方式は「新方式 (WGC)」にする。「自動」は
//!     この exe に BitBlt を選ぶ。BitBlt は GDI の絵しか取れず、DX12 の
//!     スワップチェーンで描いた中身を追えないので、絵が止まる。
//!   - 「ゲームキャプチャ」は使えない。フックはプロセス単位で、最初に
//!     Present したスワップチェーン(本体の窓)を掴む。どのウィンドウを
//!     選んでも本体が映る。この窓は本体と同じプロセス・同じデバイスで
//!     描いているので、ゲームキャプチャからは区別できない。
//!
//! 本体と同じ `render::Callback`(同じシェーダ)で描くので、見えている絵は
//! 本体ウィンドウと同一。egui のマルチビューポートを使っていて wgpu の
//! デバイスとテクスチャは本体と共有なので、映像の転送は1回で済む。
//!
//! ★**サイズはモード切替で変えない。** 解像度が変わるたびにウィンドウが
//!   伸び縮みすると OBS 側のソースサイズが動いて配信が破綻する。中の映像は
//!   アスペクトを保って収め、余った所は黒で埋める(レターボックス)。
//!
//! ★**immediate viewport を使っている。** deferred だと描画クロージャが
//!   `'static` を要求するので `ViewerApp` を借りられない。immediate は本体の
//!   再描画に同期して描かれるが、本体は映像がある間 8ms 間隔で回している
//!   (main.rs の request_repaint_after 参照)ので、実用上の不足はない。

use eframe::egui;

/// ウィンドウタイトル。Windows ではこれで自分の窓を探す(`fix_frame`)
const TITLE: &str = "RetroCastX 配信出力";

/// プリセット。**物理画素での目安**を併記する(実際の画素数は表示倍率で変わる)。
/// 一覧では見出し付きのグループに分けて並べる。
///
/// ★**4:3 を先に並べ、既定も 4:3 にする。** 映像はほぼ管面の 4:3 で出るので、
///   16:9 の窓だと左右の黒帯がソースに焼き込まれ、OBS で配置するときに邪魔に
///   なる。窓を映像の形に合わせておけば、16:9 のキャンバスの余白にチャットや
///   カメラを置ける。1440x1080 / 960x720 は 1080p / 720p のキャンバスに縦
///   いっぱいで置ける大きさ。16:9 は「OBS で何も組まずに流す」人のために残す。
///   (3:2 の 768x512 は外した。映像は 4:3 で出るので、窓だけ 3:2 にしても
///   黒帯が付くだけ。保存済みならその値のまま動く)
///
/// ★**縦長は縦画面のアーケードを90°/270°回転で映すとき用。** 高さは 1080 までに
///   留める。Windows は既定で窓の大きさを画面の大きさまでに抑える
///   (WM_GETMINMAXINFO の ptMaxTrackSize)ので、フルHDの画面ではそれより背の
///   高い窓は決めたサイズにならない、と考えて 9:16 の 1080x1920 などは置いていない。
///   ただし枠なしの窓は縮まなかった(フルHD・等倍の Windows で 1215x1620 が
///   そのまま開いた。2026-12-26)。枠ありでは未確認。
pub const PRESET_GROUPS: &[(&str, &[(&str, [f32; 2])])] = &[
    ("4:3 横長", &[
        ("1440x1080", [1440.0, 1080.0]),
        ("1024x768", [1024.0, 768.0]),
        ("960x720", [960.0, 720.0]),
        ("640x480", [640.0, 480.0]),
    ]),
    ("3:4 縦長", &[
        ("810x1080", [810.0, 1080.0]),
        ("768x1024", [768.0, 1024.0]),
        ("540x720", [540.0, 720.0]),
        ("480x640", [480.0, 640.0]),
    ]),
    ("16:9 横長", &[
        ("1920x1080", [1920.0, 1080.0]),
        ("1280x720", [1280.0, 720.0]),
    ]),
];

/// 全プリセットを並び順のまま
pub fn presets() -> impl Iterator<Item = &'static (&'static str, [f32; 2])> {
    PRESET_GROUPS.iter().flat_map(|(_, items)| items.iter())
}

/// 既定は 4:3。それまでの既定 1280x720 と高さを揃え、画面上の大きさの感覚を変えない。
/// 保存済みのサイズがある人はそちらが優先される(変わるのは未設定の人だけ)
pub const DEFAULT_SIZE: [f32; 2] = [960.0, 720.0];

/// ★**ウィンドウごとに別のIDにする。** 1プロセスで複数の本体ウィンドウを開く
///   ようになったので、固定IDだと2つ目の配信出力が1つ目と同じ窓を掴み、
///   後から描いた方だけが映る(先に開いた側は黙って消える)。
fn viewport_id(session: u32) -> egui::ViewportId {
    egui::ViewportId::from_hash_of(("retrocastx-clean-output", session))
}

/// 映像の表示比を決める。**ベゼルは使わない**(クリーン出力の趣旨なので)。
///
/// `aspect` は本体の「枠なし」表示と同じ管面の比(render::tube_aspect)。
/// テクスチャの画素数から決めると、幅を htotal に絞ってあるので形が崩れる
pub fn display_aspect(aspect: f32, rotate: u32) -> egui::Vec2 {
    if rotate % 2 == 1 {
        egui::vec2(1.0, aspect)
    } else {
        egui::vec2(aspect, 1.0)
    }
}

/// 映像(表示比 `aspect`)と `size` の縦横の向きが逆なら、向きを揃えた大きさを返す。
///
/// 高さが同じものを優先し、無ければ縦横を入れ替えたもの、それも無ければ高さの近い
/// ものにする。16:9 のような横に広い窓は、縦画面の左右を空けておくために選ぶので
/// 数えない。映像がほぼ正方形のときも、どちらでも大差ないので数えない
pub fn matching_size(aspect: egui::Vec2, size: [f32; 2]) -> Option<[f32; 2]> {
    let video = aspect.x / aspect.y;
    let portrait = if video < 0.95 { true } else if video > 1.05 { false } else { return None };
    let window = size[0] / size[1];
    if window >= 1.5 || (window < 1.0) == portrait {
        return None;
    }
    let group = if portrait { "3:4 縦長" } else { "4:3 横長" };
    let (_, items) = PRESET_GROUPS.iter().find(|(g, _)| *g == group)?;
    let far = |s: &[f32; 2]| {
        if s[1] == size[1] { -2.0 }
        else if *s == [size[1], size[0]] { -1.0 }
        else { (s[1] - size[1]).abs() }
    };
    items.iter().map(|(_, s)| *s).min_by(|a, b| far(a).total_cmp(&far(b)))
}

/// 与えられた領域に、比を保った最大の矩形を中央寄せで置く。
pub fn fit_centered(area: egui::Rect, aspect: egui::Vec2) -> egui::Rect {
    let scale = (area.width() / aspect.x).min(area.height() / aspect.y);
    egui::Rect::from_center_size(area.center(), aspect * scale)
}

/// クリーン出力ウィンドウを1フレーム分描く。
///
/// `paint` には「映像を描くべき矩形」が渡る。本体の `paint_tube` をそのまま
/// 渡せばよい。戻り値が `false` ならユーザーがウィンドウを閉じたので、
/// 呼び出し側は開閉フラグを下ろすこと。
/// 1フレーム分の描画に必要な指示。
pub struct Opts {
    /// ウィンドウ内寸
    pub size: [f32; 2],
    /// このフレームでサイズを送り直すか(プリセットを変えた直後だけ true)
    pub resize: bool,
    /// タイトルバーを消すか
    pub undecorated: bool,
    /// このフレームで装飾の有無を送り直すか
    pub redecorate: bool,
    /// 映像の表示比
    pub aspect: egui::Vec2,
    /// 映像が来ているか
    pub has_video: bool,
    /// どの本体ウィンドウのものか(ビューポートIDを分けるため)
    pub session: u32,
}

pub fn show(
    ctx: &egui::Context,
    opts: &Opts,
    paint: impl FnOnce(&mut egui::Ui, egui::Rect),
) -> bool {
    let builder = egui::ViewportBuilder::default()
        .with_title(TITLE)
        .with_inner_size(opts.size)
        // ★枠を消すのは見た目の問題ではない。OBS のウィンドウキャプチャは
        //   タイトルバーごと取り込むので、枠があると配信に枠が写る。
        .with_decorations(!opts.undecorated)
        // ★**リサイズさせない。** キャプチャ元はサイズが動かないことの方が、
        //   任意サイズを取れることより価値が高い。OBS のソースサイズが動くと
        //   レイアウトが崩れるので、モード切替で動かさないのと同じ理由で、
        //   手でも動かせないようにする。枠なしだとリサイズ枠が見えないうえ、
        //   映像のどこを掴んでも移動できる作りなので、端を掴んだときに
        //   「動かすつもりがリサイズ」を取り違える事故も防げる。
        //   サイズはプリセットから選ぶ。
        .with_resizable(false);

    let mut keep_open = true;
    let mut paint = Some(paint);
    ctx.show_viewport_immediate(viewport_id(opts.session), builder, |ctx, _class| {
        // 既に開いているウィンドウにはビルダーの指定が効かないので、
        // 設定を変えたときだけ明示的にコマンドを送る。
        if opts.resize {
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(opts.size.into()));
        }
        if opts.redecorate {
            ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(!opts.undecorated));
        }
        #[cfg(windows)]
        fix_frame(opts.undecorated);
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(egui::Color32::BLACK))
            .show(ctx, |ui| {
                let area = ui.available_rect_before_wrap();
                if area.width() < 1.0 || area.height() < 1.0 {
                    return;
                }
                // ★枠なしのときはタイトルバーが無いので、OS の手段では動かせない。
                //   中身のどこを掴んでも動かせるようにする。映像しか無いウィンドウ
                //   なので、ドラッグを他の操作と取り違える心配はない。
                //   閉じるのは本体ウィンドウのチェックボックス。
                if opts.undecorated {
                    let r = ui.interact(
                        area,
                        ui.id().with("clean-drag"),
                        egui::Sense::click_and_drag(),
                    );
                    if r.drag_started() {
                        // 外側の ctx は show() に借りられているので ui 側から送る
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
                    }
                }
                if !opts.has_video {
                    return;   // 黒のまま。映像が無いときに枠だけ描いても意味がない
                }
                let rect = fit_centered(area, opts.aspect);
                if let Some(p) = paint.take() {
                    p(ui, rect);
                }
            });
        if ctx.input(|i| i.viewport().close_requested()) {
            keep_open = false;
        }
    });
    keep_open
}

/// ★**Windows では窓の縁を OS 任せにしない。** 次の2つを直す。
///
/// 1. **角丸と縁取り。** Windows 11 は枠なしの窓でも角を丸め、1px の縁取りを
///    付ける。丸めた角は透けるので、OBS の WGC キャプチャでは角に背景
///    (デスクトップや OBS の下地)が写る。DWM に「丸めない・縁取りしない」を
///    指示する。Windows 10 では属性が無く失敗するが、元々角は立っている。
/// 2. **上端の白い 1px。** egui は枠なしの窓に winit の「影を付ける」設定を
///    必ず入れる(egui-winit の `with_undecorated_shadow(!decorations)`)。
///    winit は影を出すために WM_NCCALCSIZE で上端 1px を非クライアント領域に
///    残し、そこを DWM が白く塗る(winit 自身のコメントにも「上に 1px の線が
///    出る」とある)。WGC はクライアント領域しか取らないので配信には写らないが、
///    画面では映像の上に白線が見える。窓をサブクラス化して、枠なしの間は
///    WM_NCCALCSIZE で窓全体をクライアント領域にする。影は出なくなるが、
///    キャプチャには元々写らないので失うものはない。
///
/// egui のビューポートからは winit の窓に手が届かないので、自スレッドの窓を
/// タイトルで探して HWND に直接指示する。egui は窓をメインスレッドで作り、
/// この関数もそこで呼ばれる。窓は開閉のたびに作り直されるので毎フレーム
/// 探し、済んだ HWND は枠なしかどうかと一緒に覚えて飛ばす。
#[cfg(windows)]
fn fix_frame(undecorated: bool) {
    use std::cell::{Cell, RefCell};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_WINDOW_CORNER_PREFERENCE,
        DWMWCP_DONOTROUND, DwmSetWindowAttribute,
    };
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumThreadWindows, GetWindowTextW, IsWindow, IsZoomed, SWP_FRAMECHANGED, SWP_NOACTIVATE,
        SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, WM_NCCALCSIZE,
    };
    use windows_sys::core::BOOL;

    /// サブクラスの識別子(同じ窓に他から付くものと区別できれば何でもよい)
    const SUBCLASS_ID: usize = 0x5243_5821;

    thread_local! {
        /// 指示済みの HWND と、そのときの「枠なし」。閉じた窓の分は毎回捨てる
        /// (番号は使い回されるので)
        static DONE: RefCell<Vec<(usize, bool)>> = const { RefCell::new(Vec::new()) };
        /// EnumThreadWindows のコールバックへ渡す今回の「枠なし」
        static WANT: Cell<bool> = const { Cell::new(false) };
    }

    /// `refdata` が 1 の間(枠なし)は窓全体をクライアント領域にする。
    /// 返す 0 は「渡された矩形をそのままクライアント領域にする」の意味。
    /// 最大化中と枠ありのときは元の処理(winit)に任せる。
    unsafe extern "system" fn subclass(
        hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, refdata: usize,
    ) -> LRESULT {
        if msg == WM_NCCALCSIZE && wparam != 0 && refdata == 1 && unsafe { IsZoomed(hwnd) } == 0 {
            return 0;
        }
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }

    unsafe extern "system" fn visit(hwnd: HWND, _: LPARAM) -> BOOL {
        let key = hwnd as usize;
        let want = WANT.get();
        let prev = DONE.with_borrow(|d| d.iter().find(|e| e.0 == key).map(|e| e.1));
        if prev == Some(want) {
            return 1;
        }
        let mut buf = [0u16; 64];
        let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if n <= 0 || String::from_utf16_lossy(&buf[..n as usize]) != TITLE {
            return 1;
        }
        unsafe {
            if prev.is_none() {
                let corner = DWMWCP_DONOTROUND;
                let border = DWMWA_COLOR_NONE;
                DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                    (&raw const corner).cast(), size_of_val(&corner) as u32);
                DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR as u32,
                    (&raw const border).cast(), size_of_val(&border) as u32);
            }
            // 2回目以降の呼び出しは refdata の差し替えになる
            SetWindowSubclass(hwnd, Some(subclass), SUBCLASS_ID, want as usize);
            // WM_NCCALCSIZE を出し直させて、今の設定で領域を計算させる
            SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, 0, 0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
        DONE.with_borrow_mut(|d| {
            d.retain(|e| e.0 != key);
            d.push((key, want));
        });
        1
    }

    WANT.set(undecorated);
    DONE.with_borrow_mut(|d| d.retain(|e| unsafe { IsWindow(e.0 as HWND) } != 0));
    unsafe { EnumThreadWindows(GetCurrentThreadId(), Some(visit), 0) };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 横長の領域に 4:3 を置いたら、高さいっぱいで左右が余ること。
    #[test]
    fn fit_letterboxes_on_wide_area() {
        let area = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1920.0, 1080.0));
        let r = fit_centered(area, egui::vec2(4.0 / 3.0, 1.0));
        assert!((r.height() - 1080.0).abs() < 0.01, "高さが領域いっぱいでない: {}", r.height());
        assert!((r.width() - 1440.0).abs() < 0.01, "幅が 4:3 になっていない: {}", r.width());
        assert!((r.center() - area.center()).length() < 0.01, "中央寄せされていない");
    }

    /// 縦長の領域なら幅いっぱいで上下が余ること。
    #[test]
    fn fit_pillarboxes_on_tall_area() {
        let area = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(600.0, 1000.0));
        let r = fit_centered(area, egui::vec2(4.0 / 3.0, 1.0));
        assert!((r.width() - 600.0).abs() < 0.01, "幅が領域いっぱいでない: {}", r.width());
        assert!((r.height() - 450.0).abs() < 0.01, "高さが 4:3 になっていない: {}", r.height());
    }

    /// ★**モード切替で表示比が動いても、置き場所の計算だけで完結すること。**
    ///   ウィンドウサイズは呼び出し側が固定するので、ここが解像度に依存して
    ///   はいけない。768x512 と 640x480 で「同じ領域」に収まるかを見る。
    #[test]
    fn window_area_is_independent_of_source_resolution() {
        let area = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1280.0, 720.0));
        for aspect in [1.5f32, 4.0 / 3.0, 1.0, 16.0 / 9.0] {
            let a = display_aspect(aspect, 0);
            let r = fit_centered(area, a);
            assert!(area.contains_rect(r), "{aspect} が領域からはみ出した: {r:?}");
        }
    }

    /// 各グループの名前どおりの形であること。縦長は回転した映像を縦いっぱいに
    /// 収められ、どれも高さ 1080 以下であること。
    #[test]
    fn preset_groups_match_their_names() {
        for (group, items) in PRESET_GROUPS {
            let (w, h) = match group.split(' ').next() {
                Some("4:3") => (4.0, 3.0),
                Some("3:4") => (3.0, 4.0),
                Some("16:9") => (16.0, 9.0),
                other => panic!("{group}: 知らない比 {other:?}"),
            };
            let portrait = group.ends_with("縦長");
            for (label, s) in *items {
                assert_eq!(*label, format!("{:.0}x{:.0}", s[0], s[1]), "表記と値が違う");
                assert!(s[1] <= 1080.0, "{label}: 高さ1080超はフルHDの画面に収まらない");
                assert_eq!(portrait, s[1] > s[0], "{group} に {label} は向きが違う");
                assert!((s[0] / s[1] - w / h).abs() < 1e-6, "{group} に {label} は比が違う");
                if portrait {
                    let area = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(s[0], s[1]));
                    let r = fit_centered(area, display_aspect(4.0 / 3.0, 1));
                    assert!((r.height() - s[1]).abs() < 0.01, "{label}: 回転した 4:3 が縦いっぱいにならない");
                }
            }
        }
    }

    /// 既定のサイズは一覧にあり、4:3 であること(一覧に無いと選択中の表示が出ない)。
    #[test]
    fn default_size_is_a_4_3_preset() {
        assert!(presets().any(|(_, s)| *s == DEFAULT_SIZE), "既定が一覧に無い");
        assert!((DEFAULT_SIZE[0] / DEFAULT_SIZE[1] - 4.0 / 3.0).abs() < 1e-6, "既定が 4:3 でない");
    }

    /// 映像と窓の向きが逆のときだけ、向きを揃えた大きさを勧める
    #[test]
    fn suggests_a_size_only_when_the_direction_differs() {
        let tall = display_aspect(4.0 / 3.0, 1);
        let wide = display_aspect(4.0 / 3.0, 0);
        for (from, to) in [([1440.0, 1080.0], [810.0, 1080.0]), ([1024.0, 768.0], [768.0, 1024.0]),
                           ([960.0, 720.0], [540.0, 720.0]), ([640.0, 480.0], [480.0, 640.0])] {
            assert_eq!(matching_size(tall, from), Some(to));
            assert_eq!(matching_size(wide, to), Some(from));
            assert_eq!(matching_size(wide, from), None);
            assert_eq!(matching_size(tall, to), None);
        }
        // 一覧に無い、保存済みの大きさでも選べる
        assert_eq!(matching_size(tall, [1000.0, 750.0]), Some([540.0, 720.0]));
        // 16:9 と、ほぼ正方形の映像では勧めない
        assert_eq!(matching_size(tall, [1920.0, 1080.0]), None);
        assert_eq!(matching_size(egui::vec2(1.0, 1.0), [960.0, 720.0]), None);
    }

    /// 90度回転では縦横が入れ替わること。
    #[test]
    fn rotation_swaps_the_ratio() {
        let a = display_aspect(640.0 / 480.0, 1);
        assert!((a.x - 1.0).abs() < 0.001 && (a.y - 640.0 / 480.0).abs() < 0.001, "{a:?}");
    }
}
