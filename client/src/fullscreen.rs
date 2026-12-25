//! フルスクリーン低遅延presentモード。
//!
//! pace_probe での実測(client/README.md)に基づく構成:
//! - winitの再描画スケジューリング(macOSでは60Hz量子化)を使わず、
//!   専用スレッドがフレーム到着を待って即present(タイミングはソース駆動)
//! - フルスクリーン(direct-to-display) + PresentMode::Immediate
//! - VRR対応パネル(ProMotion / Adaptive-Sync)ならパネルがソースレートに追従する
//!
//! UIはなし(統計はstderrに毎秒出力)。ESCまたはウィンドウクローズで終了。
//! 受信・帯域とモードの追従(PLL・位相・管面)・簡易スキャンは、ウィンドウと同じ
//! `Session` を UI なしで回す(`Session::tick`)。S で簡易スキャン。
//! ⌘L(Windows/Linux は Ctrl+L)で表示遅延の計測を開始/停止する(photo_lat.rs)。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::wgpu;
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{Key, KeyCode, NamedKey, NativeKeyCode, PhysicalKey};
use winit::window::{Fullscreen, Window, WindowId};

use crate::receiver;
use crate::remote_input;
use crate::render;

/// `vsync`: true なら present をモニタのリフレッシュに合わせる(Fifo)。
/// 既定(false)は Immediate で、遅延は小さいが画面の途中に継ぎ目(ティアリング)が出る。
/// 60Hz で present→画面 は Immediate 中央値 4.7ms / vsync 27ms(実測)。
/// 高リフレッシュのモニタほど vsync の代償は小さい(1リフレッシュ周期に比例)。
#[allow(clippy::too_many_arguments)]
pub fn run(port: u16, bind: String, subscribe_to: Option<String>, target_mac: Option<[u8; 6]>, decay: f32,
           interlace_decay: f32,
           audio: receiver::AudioOpts,
           #[cfg_attr(not(target_os = "macos"), allow(unused_mut))] mut params: FsGeom,
           vsync: bool,
           return_window: bool, photo_lat_high: bool,
           cfg: crate::settings::Settings, slot_id: u32) -> ! {
    // Metal の HUD(⌘I で出し入れ)。HUD は Metal を初期化するときに環境変数を見て
    // 読み込まれるので、ここで入れておき、出すかどうかは layer の設定で切り替える。
    // 自分で MTL_HUD_ENABLED を付けて起動したときは最初から出す。
    // ★**右下に置く。** 既定の右上は macOS のメニュー(上端にカーソルを持って
    //   いくと出る)と重なる。MTL_HUD_ALIGNMENT を自分で指定したときはそちらに従う
    let hud_given = std::env::var_os("MTL_HUD_ENABLED").is_some();
    let align_given = std::env::var_os("MTL_HUD_ALIGNMENT").is_some();
    // SAFETY: まだ他のスレッドを立てていない(受信スレッドはこの後で作る)
    unsafe {
        if !hud_given {
            std::env::set_var("MTL_HUD_ENABLED", "1");
        }
        if !align_given {
            std::env::set_var("MTL_HUD_ALIGNMENT", "bottomright");
        }
    }
    let hud = Arc::new(AtomicBool::new(hud_given));
    let subscribe_dest = subscribe_to.clone();
    // 描画側は最新フレームと全帯を一度に拾う。未処理の通知は1つで足りる。
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    // ★**ウィンドウと同じ Session を UI なしで動かす(main.rs の `Session::tick`)。**
    //   受信・入力設定・帯域とモードの追従(PLL・位相・管面)・簡易スキャン・設定の
    //   保存はすべて Session が持つ。全画面がするのは表示だけ。以前は全画面が自前で
    //   受信して幾何だけを作っていたので、全画面の中でモードが変わると PLL・位相が
    //   前のモードのまま、管面も保存値しか引かずに右下へ寄った(2026-12-06)
    let egui_ctx = eframe::egui::Context::default();
    let session = crate::Session::new(
        slot_id, &egui_ctx, None, port, subscribe_to, target_mac, bind, false, decay,
        interlace_decay, audio, cfg,
        Some(Box::new(move || {
            let _ = tx.try_send(());
        })),
    );
    if let Some(e) = &session.rx_error {
        eprintln!("{e}");
        std::process::exit(1);
    }
    let shared = session.shared.clone();

    // このモードには UI 層が無いので、受信バッファーの警告は stderr にしか出せない。
    // 起動時に一度だけ。判定できないとき(Unsupported/Unknown)は黙る
    {
        let dest = subscribe_dest.unwrap_or_else(|| "255.255.255.255".to_string());
        let b = crate::netcheck::probe(&dest);
        if b.should_warn() {
            eprintln!(
                "警告: {}。\n\
                 　　  このままだとパケットを取りこぼし、映像に穴が開き音が途切れます。",
                b.headline(),
            );
            if b.can_fix() {
                eprintln!("　　  管理者のPowerShellで: {}", b.fix_command());
            }
            if b.nic_limited() {
                eprintln!("　　  {}", crate::netcheck::NIC_ADVICE.replace('\n', ""));
            }
        }
    }

    // 整数倍同期は vsync が前提。可変リフレッシュのモードが無ければ固定のまま続ける
    // (同期はしないが、映りはする)
    if params.sync_multiple {
        if params.auto_multiple {
            eprintln!("fullscreen: 整数倍同期(実験、倍率は自動)");
        } else {
            eprintln!("fullscreen: {} 倍同期(実験)", params.slices);
        }
        #[cfg(target_os = "macos")]
        let range = if params.auto_multiple && crate::vrr::is_builtin(params.monitor_at) {
            eprintln!("vrr: 内蔵ディスプレイは信号に同期できないので、ふだんの描き方で出す");
            None
        } else {
            crate::vrr::enter(params.monitor_at)
        };
        #[cfg(target_os = "macos")]
        match range {
            Some(r) => params.max_hz = Some(1.0 / r.min),
            // パネルから選んだときは、ふだんの描き方(分割と vsync の設定)に戻す
            None if params.auto_multiple => {
                params.sync_multiple = false;
                params.auto_multiple = false;
            }
            None => {}
        }
        #[cfg(not(target_os = "macos"))]
        eprintln!("整数倍同期: モードを切り替えるのは macOS だけ。先に可変リフレッシュにしておくこと");
    }
    let vsync = vsync || params.sync_multiple;

    // 鳴らす系統と音量は receiver::spawn が AudioOpts から MixCtl へ入れる
    let event_loop = EventLoop::new().unwrap();
    let shared_at_exit = shared.clone();
    let mut app = App { lat_shared: shared.clone(), lat_on: false, lat_high: photo_lat_high,
                        shared: Some((shared, rx)), window: None, hud, cursor_hidden: false,
                        session, egui_ctx, live: Default::default(),
                        size: Arc::new(AtomicU64::new(0)), params, vsync,
                        remote: remote_input::RemoteInput::default(),
                        remote_toggle: Default::default(), remote_mods: Default::default(),
                        any_modifier: false,
                        awake: crate::awake::KeepAwake::new() };
    // 最初の1回は窓を作る前に回して、最初のフレームから幾何が入っているようにする
    app.tick();
    event_loop.run_app(&mut app).unwrap();
    // 全画面の中で合わせた位相や管面を、戻ったウィンドウが読めるように書いておく
    app.session.on_close();
    // 計測したまま抜けたら止める。切り替えのあいだの点滅を測らない
    if app.lat_on {
        app.toggle_photo_lat();
        crate::photo_lat::flush(&shared_at_exit, Duration::from_millis(300));
    }
    // パネルの「低遅延全画面」から来たときは、ウィンドウ表示へ戻す。
    // 受信中のボードを指定して戻る(戻った先で別のボードを掴まないように)
    if return_window {
        // 入れた HUD の環境変数を戻ったウィンドウ表示へ持ち込まない
        // (ウィンドウ表示には HUD を消す手段が無く、出しっぱなしになる)
        // SAFETY: 描画スレッドは event loop と一緒に終わっている。受信スレッドは
        // 環境変数を読まない
        unsafe {
            if !hud_given {
                std::env::remove_var("MTL_HUD_ENABLED");
            }
            if !align_given {
                std::env::remove_var("MTL_HUD_ALIGNMENT");
            }
        }
        let mac = *shared_at_exit.claimed.lock().unwrap();
        let extra: Vec<String> = mac
            .map(|m| vec!["--mac".into(), crate::format_mac(&m)])
            .unwrap_or_default();
        crate::relaunch(&extra);
    }
    std::process::exit(0);
}

/// 整数倍同期の倍率。垂直周波数の N 倍がモニタの上限に収まる、いちばん大きい N(1〜8)。
///
/// ★**上限から 2% 空ける。** ちょうど上限だと(60Hz × 4 = 240Hz)、帯が少しでも
///   早く届いたときに次の走査まで待たされ、遅れが溜まっていく
fn auto_multiple(vfreq: f64, max_hz: Option<f64>) -> u32 {
    match max_hz {
        Some(max) if vfreq > 1.0 => ((max / 1.02 / vfreq) as u32).clamp(1, 8),
        _ => 1,
    }
}

/// 全画面の表示だけの設定。幾何(管面・回転・フィルタ)と受信スレッドへの設定は
/// Session が持つ(`Live` で描画スレッドへ渡す)
#[derive(Clone)]
pub struct FsGeom {
    /// 1フレームを何本の帯に分けて、届いたそばから出すか(0 = フレーム全体だけ)
    pub slices: u32,
    /// 実験(`--sync-multiple N`): 帯が届くたびに vsync で1回だけ present し、
    /// 可変リフレッシュのモニタを信号の `slices` 倍に同期させる。
    ///
    /// ★**タイマーは使わない。** 帯の届く時刻が信号そのものなので、位相は勝手に合う。
    ///   同じ絵を出し直す present を混ぜると1フレームあたりの走査が増えてずれるので、
    ///   フレーム全体が閉じただけのとき(帯で全部描いてある)は present しない
    pub sync_multiple: bool,
    /// 倍率を信号とモニタから選ぶ([`auto_multiple`])。モードが変わったら選び直す。
    /// 同期できないモニタでは `slices` をふだんの分割数として使う
    pub auto_multiple: bool,
    /// モニタの上限のリフレッシュ [Hz]。macOS は切り替えた後の幅から、ほかは
    /// 窓を開いたモニタから入れる
    pub max_hz: Option<f64>,
    /// どのモニタに開くか。パネルから入ったときの Viewer の窓の中心
    /// (`--monitor-at`、単位は [`desktop_point`])。無ければメインモニタ
    pub monitor_at: Option<(i32, i32)>,
}

/// Session(イベントループのスレッド)から描画スレッドへ渡す、いまの表示の状態
#[derive(Default)]
struct Live {
    /// シェーダへ渡す幾何(`Session::render_params`。ウィンドウと同じもの)
    params: Option<render::Params>,
    /// モードの切り替わりの間は黒(ウィンドウの `paint_tube` と同じ、modeswitch.rs)
    blank: bool,
}

/// 窓の中心をデスクトップの座標にする。全画面へ `--monitor-at` で渡す。
///
/// ★**単位は OS で違う。** winit の位置は物理ピクセルだが、macOS はそれを
///   「論理座標 × その画面の倍率」で作るので、倍率の違うモニタが並ぶと
///   窓とモニタで掛かっている倍率が食い違う(Retina の横に等倍の外部モニタ)。
///   macOS はどの画面でも共通の論理座標(ポイント)で比べる。Windows / X11 は
///   物理ピクセルがそのまま共通の座標。
///
/// `rect` は egui の `outer_rect`(ポイント)、`ppp` はズーム込みの
/// `pixels_per_point`(egui-winit はこれで割っている)、`native` は窓の倍率
pub fn desktop_point(rect: eframe::egui::Rect, ppp: f32, native: f32) -> (i32, i32) {
    let c = rect.center() * ppp; // winit の物理ピクセルに戻す
    let c = if cfg!(target_os = "macos") { c / native.max(0.1) } else { c };
    (c.x.round() as i32, c.y.round() as i32)
}

/// `pt` を含むモニタの番号。モニタは (位置, 大きさ, 倍率) で、winit の値そのまま
fn monitor_containing(pt: (i32, i32), mons: &[((i32, i32), (u32, u32), f64)]) -> Option<usize> {
    mons.iter().position(|&((x, y), (w, h), scale)| {
        let s = if cfg!(target_os = "macos") { scale.max(0.1) } else { 1.0 };
        let (x0, y0) = (x as f64 / s, y as f64 / s);
        let (x1, y1) = (x0 + w as f64 / s, y0 + h as f64 / s);
        let (px, py) = (pt.0 as f64, pt.1 as f64);
        px >= x0 && px < x1 && py >= y0 && py < y1
    })
}

struct App {
    shared: Option<(Arc<receiver::Shared>, Receiver<()>)>,
    /// ウィンドウと同じ Session(UI なし)。このスレッドで `tick` を回す
    session: crate::Session,
    /// Session が求める egui の Context(描かないので空のまま)
    egui_ctx: eframe::egui::Context,
    /// 描画スレッドへ渡す幾何と黒画面
    live: Arc<std::sync::Mutex<Live>>,
    /// 表示遅延の計測(⌘L)。受信の Shared は render スレッドへ渡すので別に持つ
    lat_shared: Arc<receiver::Shared>,
    lat_on: bool,
    /// センサーが光ると High(`--photo-lat-high`)
    lat_high: bool,
    /// Metal の HUD を出すか(⌘I)。描画スレッドが layer に反映する
    hud: Arc<AtomicBool>,
    /// NSCursor.hide を呼んで、まだ unhide していないか(hide/unhide は回数で数える
    /// ので、前面に来たら1回隠し、裏へ回ったら1回戻す)
    cursor_hidden: bool,
    window: Option<Arc<Window>>,
    size: Arc<AtomicU64>, // (w<<32)|h — リサイズをrenderスレッドへ伝える
    params: FsGeom,
    /// present をリフレッシュに合わせるか(`--vsync`)
    vsync: bool,
    /// MimicX へのキー転送。この経路は winit の生イベントを直接見られるので、
    /// テンキーやJIS配列のキー(かな/変換/¥/ろ)も区別して送れる
    /// (通常モードは egui の変換を経るためテンキーが最上段と同じになる)
    remote: remote_input::RemoteInput,
    remote_toggle: remote_input::ToggleDetect,
    /// いまの修飾(⌘ / Shift)。転送ON/OFFの組み合わせ判定に使う
    remote_mods: remote_input::Mods,
    any_modifier: bool,
    /// 前面にある間は OS のスリープを止める(awake.rs)。全画面は映像を見るための
    /// 起動形態なので、受信の有無は見ずにフォーカスだけで決める
    awake: crate::awake::KeepAwake,
}

impl App {
    /// 前面にいる間はカーソルを隠す(macOS)。hide/unhide は回数で数えるので
    /// 状態を持って釣り合わせる
    fn set_cursor(&mut self, hide: bool) {
        #[cfg(target_os = "macos")]
        if hide != self.cursor_hidden {
            use objc2_app_kit::NSCursor;
            if hide { NSCursor::hide() } else { NSCursor::unhide() }
            self.cursor_hidden = hide;
        }
        #[cfg(not(target_os = "macos"))]
        let _ = hide;
    }

    /// ⌘L。止めたら少し待って集計を読み、stderr に出す
    /// (パネルが無いので。ウィンドウ表示に戻ればパネルでも読める)
    fn toggle_photo_lat(&mut self) {
        use crate::photo_lat;
        let sh = &self.lat_shared;
        self.lat_on = !self.lat_on;
        if self.lat_on {
            photo_lat::send_start(sh, self.lat_high);
            eprintln!("表示遅延: 計測を開始(⌘L で停止)");
        } else {
            photo_lat::send_stop(sh, self.lat_high);
            eprintln!("表示遅延: 計測を停止");
            let sh = sh.clone();
            // 応答が1つでも落ちると揃わないので、揃うまで何度か頼み直す
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                for _ in 0..10 {
                    photo_lat::request_stats(&sh);
                    std::thread::sleep(Duration::from_millis(300));
                    if let Some(t) = photo_lat::summary(&sh) {
                        eprintln!("表示遅延: {t}");
                        return;
                    }
                }
                eprintln!("表示遅延: 集計を読めませんでした");
            });
        }
    }
}

impl App {
    /// Session の毎フレームの処理を回し、幾何を描画スレッドへ渡す
    fn tick(&mut self) {
        self.session.tick(&self.egui_ctx);
        let p = self.session.render_params();
        let blank = self.session.mode_switch.blanking();
        *self.live.lock().unwrap() = Live { params: Some(p), blank };
    }
}

/// Session を回す間隔。表示は描画スレッドがフレーム到着で行うので、ここは
/// モードの追従と簡易スキャンが進めば足りる(ウィンドウの再描画と同じくらい)
const TICK: Duration = Duration::from_millis(16);

impl ApplicationHandler for App {
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.tick();
        event_loop.set_control_flow(winit::event_loop::ControlFlow::WaitUntil(
            Instant::now() + TICK));
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        // Borderless(None)は不可視のディスプレイ(TV/キャプチャ等)に開くことが
        // あるためプライマリモニタを明示する
        let mut monitor = event_loop.primary_monitor();
        // パネルから入ったときは Viewer の窓があったモニタへ。見つからなければ
        // (窓が画面の外 / Wayland で位置が取れない)メインモニタのまま
        if let Some(pt) = self.params.monitor_at {
            let mons: Vec<_> = event_loop.available_monitors().collect();
            let rects: Vec<_> = mons.iter().map(|m| {
                let (p, s) = (m.position(), m.size());
                ((p.x, p.y), (s.width, s.height), m.scale_factor())
            }).collect();
            match monitor_containing(pt, &rects) {
                Some(i) => monitor = Some(mons[i].clone()),
                None => eprintln!("fullscreen: {pt:?} を含むモニタが無いのでメインモニタへ"),
            }
        }
        // 調査用: RCX_MONITOR=番号 で出すモニタを選ぶ(一覧は起動時に出す)。
        // スケーリング表示のモニタと等倍のモニタで present の経路を比べるため
        for (i, m) in event_loop.available_monitors().enumerate() {
            eprintln!("fullscreen: monitor #{i} {:?} {:?} {:?}mHz scale {}",
                      m.name().unwrap_or_default(), m.size(),
                      m.refresh_rate_millihertz(), m.scale_factor());
        }
        if let Some(i) = std::env::var("RCX_MONITOR").ok().and_then(|v| v.parse::<usize>().ok()) {
            monitor = event_loop.available_monitors().nth(i).or(monitor);
        }
        if let Some(m) = &monitor {
            eprintln!("fullscreen: on monitor {:?}", m.name().unwrap_or_default());
        }
        let monitor_hz = monitor.as_ref().and_then(|m| m.refresh_rate_millihertz())
            .map(|mhz| mhz as f64 / 1000.0);
        let window = Arc::new(
            event_loop
                .create_window(
                    {
                        let attrs = Window::default_attributes()
                            .with_title("RetroCast X (fullscreen)")
                            .with_fullscreen(Some(Fullscreen::Borderless(monitor)));
                        // ★**メニューバーとDockを完全に隠す。** winit の既定(自動で隠す)だと、
                        //   全画面に入った後もメニューバーとウィンドウの枠が上に重なって
                        //   しばらく残ることがある(17秒ほど残った例あり)。見た目だけでなく、
                        //   その間 macOS は直接表示をやめて合成に戻すので遅れも増える
                        //   (帯→画面 8〜10ms → 3.5ms、実測)。上端にカーソルを持って
                        //   いってもメニューは出なくなる。抜けるのは ESC か ⌘F
                        #[cfg(target_os = "macos")]
                        let attrs = {
                            use winit::platform::macos::WindowAttributesExtMacOS;
                            attrs.with_borderless_game(true)
                        };
                        match crate::appicon::winit_icon() {
                            Some(icon) => attrs.with_window_icon(Some(icon)),
                            None => attrs,
                        }
                    },
                )
                .unwrap(),
        );
        // ★**カーソルは隠す。** 全画面にマウスで触るものは無い。カーソルが出て
        //   いると macOS は直接表示(Direct)をやめて合成に戻し、出るまでの間隔が
        //   延びる(Metal HUD の Frame Interval が 2.5ms → 20ms 前後、実測)。
        //   macOS は winit の set_cursor_visible では消えなかったので NSCursor で
        //   隠す(set_cursor)。他の OS 向けに winit の方も呼んでおく
        window.set_cursor_visible(false);
        self.set_cursor(true);
        self.window = Some(window.clone());
        let sz = window.inner_size();
        self.size
            .store(((sz.width as u64) << 32) | sz.height as u64, Ordering::Relaxed);
        // サーフェス作成はmacOSではメインスレッド限定なのでここで初期化し、
        // present一式を専用スレッドへ移す
        let gpu = Gpu::new(window, self.vsync);
        let (shared, rx) = self.shared.take().unwrap();
        let size = self.size.clone();
        let mut p = self.params.clone();
        if p.max_hz.is_none() {
            p.max_hz = monitor_hz;
        }
        let hud = self.hud.clone();
        let live = self.live.clone();
        std::thread::spawn(move || render_thread(gpu, shared, rx, size, p, live, hud));
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            // ⌘の状態。転送ON/OFFの組み合わせ(⌘+ESC)の判定に使う
            WindowEvent::ModifiersChanged(m) => {
                let s = m.state();
                self.any_modifier = !s.is_empty();
                self.remote_mods = remote_input::Mods {
                    command: if cfg!(target_os = "macos") {
                        s.super_key()
                    } else {
                        s.control_key()
                    },
                    shift: s.shift_key(),
                };
                if !self.remote_mods.is_toggle_combo() {
                    // 修飾が揃っていない間はラッチを戻す。macOS は ⌘ を押し
                    // ながらの keyUp を配送しないことがあり、これが無いと
                    // 2回目が効かない
                    self.remote_toggle.rearm_chord();
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let (code, vk) = match event.physical_key {
                    PhysicalKey::Code(c) => (Some(c), None),
                    // winit は macOS の JIS キー(ろ/かな/英数、テンキーの ,)を
                    // 未対応のまま残しているので、生のキーコードから補う
                    PhysicalKey::Unidentified(NativeKeyCode::MacOS(vk)) => {
                        (remote_input::keycode_from_mac_vk(vk), Some(vk))
                    }
                    PhysicalKey::Unidentified(_) => (None, None),
                };
                // 転送のON/OFF(⌘+ESC / F12)。転送中でも必ず効く(唯一の抜け道)。
                // ESC 単独は横取りされないので、下の終了判定と実機への転送へ流れる
                // ⌘L で表示遅延の計測を開始/停止。⌘ 付きの押下は実機へ送らないので、
                // キー転送中でも横取りしてよい
                if code == Some(KeyCode::KeyL) && self.remote_mods.command
                    && event.state.is_pressed() && !event.repeat
                {
                    self.toggle_photo_lat();
                    return;
                }
                // ⌘I で Metal の HUD を出し入れ、⌘F で全画面を抜ける(ウィンドウ表示の
                // ⌘F で入るのと対)。⌘ 付きなので、キー転送中でも横取りしてよい
                if code == Some(KeyCode::KeyI) && self.remote_mods.command
                    && event.state.is_pressed() && !event.repeat
                {
                    let on = !self.hud.load(Ordering::Relaxed);
                    self.hud.store(on, Ordering::Relaxed);
                    return;
                }
                if code == Some(KeyCode::KeyF) && self.remote_mods.command
                    && event.state.is_pressed() && !event.repeat
                {
                    event_loop.exit();
                    return;
                }
                if let Some(code) = code {
                    remote_input::log_key(code, vk, event.state.is_pressed(), self.remote_mods);
                    let (toggle, eat) =
                        self.remote_toggle
                            .feed(code, event.state.is_pressed(), self.remote_mods);
                    if toggle {
                        self.remote.toggle();
                        self.remote.update(true);
                        eprintln!(
                            "remote input: {}{}",
                            if self.remote.enabled() { "on" } else { "off" },
                            if self.remote.enabled() && !self.remote.connected() {
                                format!(" — {}", self.remote.status())
                            } else {
                                String::new()
                            }
                        );
                    }
                    if eat {
                        return;
                    }
                }
                // 転送中の ESC は X68000 の ESC として送る。抜けるには先に
                // 転送を切る(borderless フルスクリーンには閉じるボタンが無いので、
                // ESC が唯一の終了手段になる)
                if !self.remote.enabled() && event.logical_key == Key::Named(NamedKey::Escape) {
                    event_loop.exit();
                    return;
                }
                let fit_key = code == Some(KeyCode::KeyF)
                    || matches!(&event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("f"));
                if !self.remote.enabled() && fit_key
                    && event.state.is_pressed() && !event.repeat && !self.any_modifier
                {
                    self.session.toggle_fit();
                    return;
                }
                // S で簡易スキャン(ウィンドウの S と同じ)。キー転送中は実機の S として送る
                if !self.remote.enabled() && code == Some(KeyCode::KeyS)
                    && event.state.is_pressed() && !event.repeat
                    && !self.remote_mods.command && self.session.auto.is_none()
                {
                    eprintln!("スキャンを始めます");
                    self.session.auto_start_quick();
                    return;
                }
                if !self.remote.active() {
                    return;
                }
                // 送るのは押下と解放のエッジだけ。リピートは MimicX が自前の
                // Timer で作るので転送すると二重にかかる
                if event.repeat {
                    return;
                }
                let Some(code) = code else { return };
                // ⌘ を押している間は Mac の操作(⌘Q で終了など)。押下は実機へ
                // 送らない。X68000 のキーボードに ⌘ は無いので、⌘ 付きの打鍵が
                // 実機向けであることはない。
                // **解放は ⌘ の有無に関わらず送る** — 押している途中で ⌘ を
                // 足すと、解放だけ落ちて実機にキーが残る。
                if event.state.is_pressed() && self.remote_mods.command {
                    return;
                }
                // ⌘ 自体も送らない(実機に無いキーで、MimicX も捨てる)
                if matches!(code, KeyCode::SuperLeft | KeyCode::SuperRight) {
                    return;
                }
                if let Some(usage) = remote_input::usage_from_keycode(code) {
                    self.remote.key(usage, event.state.is_pressed());
                }
            }
            // フォーカスを失うと以後のキー解放が届かない。全解放しないと
            // キーが押しっぱなしで実機に残る。押下状態も忘れる(⌘+ESC の
            // 解放が届かないまま残ると次のトグルが効かなくなる)
            WindowEvent::Focused(focused) => {
                if !focused {
                    self.remote_toggle.reset();
                    self.remote_mods = Default::default();
                    self.any_modifier = false;
                }
                self.remote.update(focused);
                self.awake.set(focused);
                // ⌘Tab などで裏へ回ったらカーソルを戻し、前面に戻ったらまた隠す
                self.set_cursor(focused);
            }
            WindowEvent::Resized(sz) => {
                self.size
                    .store(((sz.width as u64) << 32) | sz.height as u64, Ordering::Relaxed);
            }
            _ => {}
        }
    }

    /// 終了時にも全解放する。`run` は exit(0) するので Drop は走らない
    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.remote.set_enabled(false);
    }
}

struct Gpu {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    blit: render::Pipeline,
    uniform: wgpu::Buffer,
}


impl Gpu {
    fn new(window: Arc<Window>, vsync: bool) -> Self {
        // 既定の API(Windows は DX12)で取れなければ、指定が無い限り wgpu の既定へ逃げる
        let open = |backends: Option<wgpu::Backends>| {
            let instance = match backends {
                Some(backends) => wgpu::Instance::new(wgpu::InstanceDescriptor {
                    backends,
                    ..wgpu::InstanceDescriptor::new_without_display_handle()
                }),
                None => wgpu::Instance::default(),
            };
            let surface = instance.create_surface(window.clone()).ok()?;
            let adapter =
                pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    compatible_surface: Some(&surface),
                    ..Default::default()
                }))
                .ok()?;
            Some((instance, surface, adapter))
        };
        let preferred = render::preferred_backends();
        let (_instance, surface, adapter) = match open(preferred) {
            Some(v) => v,
            None if preferred.is_some() && !render::backend_overridden() => {
                eprintln!("fullscreen: {preferred:?} が使えないので wgpu の既定で開きます");
                open(None).expect("fullscreen: 描画アダプタが見つからない")
            }
            None => panic!("fullscreen: {preferred:?} で描画アダプタが見つからない"),
        };
        eprintln!("fullscreen: adapter {}", render::describe_adapter(&adapter.get_info()));
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                .unwrap();

        let caps = surface.get_capabilities(&adapter);
        // `--vsync` なら Fifo。継ぎ目(ティアリング)を出さない代わりに、次の
        // リフレッシュまで待つぶん遅れる。計測の対照にもなる(vsync なら画面に出る
        // 時刻はリフレッシュ格子に乗る)
        let mode = if vsync {
            wgpu::PresentMode::Fifo
        } else if caps.present_modes.contains(&wgpu::PresentMode::Immediate) {
            wgpu::PresentMode::Immediate
        } else if caps.present_modes.contains(&wgpu::PresentMode::Mailbox) {
            wgpu::PresentMode::Mailbox
        } else {
            eprintln!("fullscreen: no unsynced present mode; falling back to Fifo (vsync)");
            wgpu::PresentMode::Fifo
        };
        let sz = window.inner_size();
        let mut config = surface
            .get_default_config(&adapter, sz.width.max(1), sz.height.max(1))
            .unwrap();
        config.present_mode = mode;
        // 調査用: RCX_FRAME_LATENCY で drawable の段数を変えられる。
        // ★Windows の既定は 1。present 間隔はソース(55.46Hz)に追従しているので
        //   段数を積んでも詰まりは減らず、積んだぶん遅れるだけ(render::preferred_backends
        //   の実測を参照)。macOS は 3 のまま
        let default_latency = if cfg!(windows) { 1 } else { 3 };
        config.desired_maximum_frame_latency = std::env::var("RCX_FRAME_LATENCY").ok()
            .and_then(|v| v.parse().ok()).unwrap_or(default_latency);
        surface.configure(&device, &config);
        eprintln!("fullscreen: present mode {mode:?}, {}x{}, surface {:?}, frame latency {}",
                  config.width, config.height, config.format,
                  config.desired_maximum_frame_latency);

        let blit = render::Pipeline::new(&device, config.format);
        let uniform = blit.make_uniform_buffer(&device);
        Self { surface, device, queue, config, blit, uniform }
    }
}

/// テクスチャの `y0` 行目から `rgba` の行数ぶんを書き換える
fn write_rows(queue: &wgpu::Queue, tex: &wgpu::Texture, w: u32, y0: u32, rgba: &[u8]) {
    let rows = (rgba.len() / (w as usize * 4)) as u32;
    if rows == 0 {
        return;
    }
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: tex,
            mip_level: 0,
            origin: wgpu::Origin3d { x: 0, y: y0, z: 0 },
            aspect: wgpu::TextureAspect::All,
        },
        &rgba[..(rows * w * 4) as usize],
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4 * w),
            rows_per_image: Some(rows),
        },
        wgpu::Extent3d { width: w, height: rows, depth_or_array_layers: 1 },
    );
}

/// 調査用(white.csv): 暗→明を見る行。プログレッシブは1行おきにしか埋まらないので
/// この行と次の行の明るい方を見る
const WHITE_ROW: u32 = 16;

/// `rgba`(`y0` 行目から始まる幅 `w` の行)の `row` 行目・中央が明るいか
fn bright_at(rgba: &[u8], w: usize, y0: usize, row: usize) -> bool {
    [row, row + 1].iter().any(|&r| {
        let o = ((r - y0) * w + w / 2) * 4;
        rgba.get(o..o + 3).is_some_and(|p| p.iter().any(|&c| c > 128))
    })
}

/// 帯が届いてから、それを載せた present が画面に出るまでの計測。
///
/// present が捨てられたら、その帯は次に出た present で画面に出たとみなす。
/// `RCX_PRESENT_CSV=パス` なら <パス>.band.csv に1本ずつ書く。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct BandMeter {
    t_origin: Instant,
    /// まだ画面に出ていない帯: (届いた時刻, 先頭行, 載せた present)
    waiting: Vec<(Instant, usize, Option<u64>)>,
    ms: Vec<f64>,
    shown_at: Vec<Instant>,
    dropped: u32,
    csv: Option<std::io::BufWriter<std::fs::File>>,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl BandMeter {
    fn new(t_origin: Instant) -> Self {
        use std::io::Write;
        let mut csv = std::env::var("RCX_PRESENT_CSV").ok()
            .and_then(|p| std::fs::File::create(format!("{p}.band.csv")).ok())
            .map(std::io::BufWriter::new);
        if let Some(w) = csv.as_mut() {
            let _ = writeln!(w, "rx_ms,y0,present_id,presented_ms");
        }
        Self { t_origin, waiting: Vec::new(), ms: Vec::new(), shown_at: Vec::new(),
               dropped: 0, csv }
    }

    fn arrived(&mut self, t: Instant, y0: usize) {
        // 画面に出た時刻が取れない環境や、窓が隠れている間に溜め続けない
        if self.waiting.len() >= 256 {
            self.waiting.clear();
        }
        self.waiting.push((t, y0, None));
    }

    fn presented(&mut self, id: u64) {
        for b in self.waiting.iter_mut().filter(|b| b.2.is_none()) {
            b.2 = Some(id);
        }
    }

    fn shown(&mut self, id: u64, at: Option<Instant>) {
        let Some(at) = at else {
            self.dropped += 1;
            return;
        };
        self.shown_at.push(at);
        let (ms, csv, t0) = (&mut self.ms, &mut self.csv, self.t_origin);
        self.waiting.retain(|&(rx, y0, pid)| {
            if !pid.is_some_and(|pid| pid <= id) {
                return true;
            }
            ms.push(at.saturating_duration_since(rx).as_secs_f64() * 1000.0);
            if let Some(w) = csv.as_mut() {
                use std::io::Write;
                let f = |x: Instant| x.saturating_duration_since(t0).as_secs_f64() * 1000.0;
                let _ = writeln!(w, "{:.3},{y0},{id},{:.3}", f(rx), f(at));
            }
            false
        });
    }

    /// 前回からの集計を1行で(帯が1本も出ていなければ None)
    fn describe(&mut self) -> Option<String> {
        if self.ms.is_empty() || self.shown_at.len() < 3 {
            return None;
        }
        self.shown_at.sort();
        let d: Vec<f64> = self.shown_at.windows(2)
            .map(|w| w[1].duration_since(w[0]).as_secs_f64() * 1000.0).collect();
        let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
        let m = mean(&d);
        let sd = mean(&d.iter().map(|x| (x - m) * (x - m)).collect::<Vec<_>>()).sqrt();
        let line = format!(
            "帯→画面 平均 {:.2}ms 最大 {:.2}ms | 表示 {:.1}回/秒 間隔 {m:.2}ms σ{sd:.2} 捨て {}",
            mean(&self.ms), self.ms.iter().cloned().fold(0.0, f64::max), 1000.0 / m, self.dropped);
        self.ms.clear();
        self.shown_at.drain(..self.shown_at.len() - 1);
        self.dropped = 0;
        if let Some(w) = self.csv.as_mut() {
            use std::io::Write;
            let _ = w.flush(); // 全画面は exit で抜けるので、毎秒書き出しておく
        }
        Some(line)
    }
}

fn render_thread(
    mut gpu: Gpu,
    shared: Arc<receiver::Shared>,
    rx: Receiver<()>,
    size: Arc<AtomicU64>,
    geom: FsGeom,
    live: Arc<std::sync::Mutex<Live>>,
    hud: Arc<AtomicBool>,
) {
    // Windows は描画スレッドも上げる。帯ごとに present するので、帯が届いてから
    // 起きるまでの遅れがそのまま画面の遅れになる
    #[cfg(windows)]
    crate::receiver::raise_thread_qos();
    let mut texture: Option<(wgpu::Texture, wgpu::BindGroup, u32, u32)> = None;
    let mut fail_count = 0u64;
    let mut seen_gen = 0u64;
    let mut last_paint: Option<Instant> = None;
    let mut intervals: Vec<f64> = Vec::new();
    let mut last_log = Instant::now();
    // 画面上の管面の矩形 (x, y, w, h)。比を保って画面いっぱいに置く
    let mut tube_rect: Option<(f32, f32, f32, f32)> = None;
    // 描画遅延の計測(latency.rs)。macOS では present を自前で行い、
    // 実際に画面に出た時刻(presentedTime)まで測る
    #[cfg(target_os = "macos")]
    let mut presenter = crate::metal_present::MetalPresenter::new(&gpu.surface, &gpu.queue);
    #[cfg(target_os = "macos")]
    eprintln!("present: {}", if presenter.is_some() {
        "自前(Metal, presentedTime で画面に出た時刻を測る)"
    } else {
        "wgpu(画面に出た時刻は測れない)"
    });
    let mut meter = crate::latency::LatencyMeter::default();
    // Metal の HUD を layer に反映した値(⌘I で変わったら設定し直す)
    #[cfg(target_os = "macos")]
    let mut hud_applied: Option<bool> = None;
    #[cfg(not(target_os = "macos"))]
    let _ = &hud;
    // 届いたラインから順に描く(帯)。受信側に分け方を伝える
    // 倍率が自動のときは、信号の垂直周波数が分かるまで1本(フレーム全体)
    let mut n_slices = if geom.auto_multiple { 1 } else { geom.slices };
    shared.slices.store(n_slices, Ordering::Relaxed);
    // 帯を描いたフレームと、そのフレームで描き終えた行の末尾。
    // ★**フレーム全体は「次のフレームの先頭」が届いて初めて閉じるので、
    //   次のフレームの帯より後に来ることがある。** そのまま全部書くと、描いた
    //   ばかりの上の帯が1つ前のフレームに戻って一瞬ちらつく。帯が先へ進んで
    //   いる行は書かない
    let mut slice_at: Option<(u16, usize)> = None;
    // 最後に書いたフレーム全体。これより古い帯(同じフレームの帯)は捨てる
    let mut last_full: Option<u16> = None;
    // 前の1枚が画面に出るのを待って出しそびれたか、そのとき拾ったフレームの時刻
    let mut owed = false;
    let mut carry_pick: Option<(crate::latency::FrameStamps, Instant)> = None;
    // 調査用: RCX_PRESENT_CSV=パス で、フレームごとの present 呼び出しと画面に出た
    // 時刻を書き出す(ms, 起動からの経過)。present→画面 の分布や、出る時刻が
    // モニタのリフレッシュ格子に乗っているか(=vsync待ち/コンポジタ経由)を見る
    let t_origin = Instant::now();
    let mut present_csv = std::env::var("RCX_PRESENT_CSV").ok()
        .and_then(|p| std::fs::File::create(p).ok())
        .map(std::io::BufWriter::new);
    if let Some(w) = present_csv.as_mut() {
        use std::io::Write;
        let _ = writeln!(w, "id,fresh,acquire_ms,submit_ms,presented_ms,drained_ms,\
                             first_ms,last_ms,trigger_ms,published_ms,picked_ms");
    }
    // present 済みで画面に出るのを待っているもの:
    // (id, 新フレームなら(時刻, 拾った), drawable 取得に掛かった時間, present した)。
    // 新フレームでない present(ハートビート・溜まった起床)も追う: それが新フレームを
    // 差し替えて「捨てられた」に見せている可能性があるため
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut, unused_variables))]
    // ★**id で引く。** presented handler は id 順に来るとは限らない。以前は先頭から
    //   順に突き合わせ、来た id より前のものを黙って捨てていたので、順序が入れ替わる
    //   と記録が抜け、残った行だけを見て「フレームが届いていない」と誤読した。
    let mut in_flight: std::collections::HashMap<
        u64, (Option<(crate::latency::FrameStamps, Instant)>, Duration, Instant)> =
        Default::default();
    // 調査用: present の CSV と並べて、センサーの1回ごとの値を <パス>.photo.csv に
    // 書く(同じ時刻の基準)。ボードは集計しか返さないので、回数が増えたら直近の値を拾う
    let mut photo_csv = std::env::var("RCX_PRESENT_CSV").ok()
        .and_then(|p| std::fs::File::create(format!("{p}.photo.csv")).ok())
        .map(std::io::BufWriter::new);
    if let Some(w) = photo_csv.as_mut() {
        use std::io::Write;
        let _ = writeln!(w, "seen_ms,count,last_us");
    }
    let mut photo_polled = Instant::now();
    let mut photo_count: Option<u32> = None;
    // 調査用: 画面上端の近く(WHITE_ROW 行目の中央)が暗→明に変わった瞬間を
    // <パス>.white.csv に書く。帯/フレーム全体のどちらで書いたか、帯が届いた時刻、
    // それを載せた present とその presentedTime。センサーの値と時刻で突き合わせる
    let mut white_csv = std::env::var("RCX_PRESENT_CSV").ok()
        .and_then(|p| std::fs::File::create(format!("{p}.white.csv")).ok())
        .map(std::io::BufWriter::new);
    if let Some(w) = white_csv.as_mut() {
        use std::io::Write;
        let _ = writeln!(w, "src,rx_ms,written_ms,submit_ms,presented_ms");
    }
    let mut top_bright = false;
    // 直近2フレームで帯を何本描いたか(整数倍同期で、フレーム全体を出し直すか決める)
    let mut bands_of = [(0u16, 0u32); 2];
    let mut last_present = Instant::now();
    // 帯が届いてから画面に出るまでの計測
    let mut bands = BandMeter::new(t_origin);
    // 明るくなったがまだ present していないもの: (帯/全体, 届いた, 書いた)
    let mut white_pending: Option<(&'static str, Option<Instant>, Instant)> = None;
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut white_inflight: std::collections::HashMap<
        u64, (&'static str, Option<Instant>, Instant)> = Default::default();

    loop {
        #[cfg(target_os = "macos")]
        if let Some(p) = presenter.as_ref() {
            let want = hud.load(Ordering::Relaxed);
            if hud_applied != Some(want) {
                p.set_hud(want);
                hud_applied = Some(want);
            }
        }
        // 新フレーム到着まで待つ(タイムアウトでハートビート描画: 統計・黒画面維持)
        // 出しそびれた絵があるときは、前の1枚が画面に出たらすぐ出せるよう短く待つ
        let _ = rx.recv_timeout(Duration::from_millis(if owed { 1 } else { 250 }));
        let generation = shared.frame_gen.load(Ordering::Acquire);
        let fresh = generation != seen_gen;

        if geom.auto_multiple {
            let vfreq = shared.mode.lock().unwrap().as_ref()
                .map_or(0.0, |m| m.vfreq_mhz_x1000 as f64 / 1000.0);
            let n = auto_multiple(vfreq, geom.max_hz);
            if n != n_slices {
                eprintln!("整数倍同期: {vfreq:.2}Hz × {n}(モニタの上限 {:.1}Hz)",
                          geom.max_hz.unwrap_or(0.0));
                n_slices = n;
                shared.slices.store(n_slices, Ordering::Relaxed);
            }
        }

        // リサイズ反映
        let packed = size.load(Ordering::Relaxed);
        let (sw, sh) = ((packed >> 32) as u32, packed as u32);
        if sw > 0 && sh > 0 && (sw != gpu.config.width || sh != gpu.config.height) {
            gpu.config.width = sw;
            gpu.config.height = sh;
            gpu.surface.configure(&gpu.device, &gpu.config);
        }

        // まだ画面に出していない行をテクスチャに書いたか
        let mut wrote = false;
        // 今回拾ったフレームの時刻(present したら計測に回す)
        let mut picked: Option<(crate::latency::FrameStamps, Instant)> = None;
        if fresh {
            let (generation, latest) = shared.frame_snapshot();
            seen_gen = generation;
            // 作れない寸法(高さ 0 など)のフレームは描かない(render::texture_fits)
            let frame = latest.as_ref().filter(|f| {
                render::texture_fits(&gpu.device, &f.rgba, f.width as u32, f.height as u32)
            });
            if let Some(frame) = frame {
                picked = frame.stamps.map(|st| (st, Instant::now()));
                let (w, h) = (frame.width as u32, frame.height as u32);
                if texture.as_ref().map(|t| (t.2, t.3)) != Some((w, h)) {
                    let tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
                        label: Some("video"),
                        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        // 描画先(サーフェス)の sRGB 性に合わせる。
                        // 詳細は render::video_tex_format のコメント。
                        format: crate::render::video_tex_format(gpu.config.format),
                        usage: wgpu::TextureUsages::TEXTURE_BINDING
                            | wgpu::TextureUsages::COPY_DST,
                        view_formats: &[],
                    });
                    let view = tex.create_view(&Default::default());
                    let bind = gpu.blit.bind_group(&gpu.device, &view, &gpu.uniform);
                    texture = Some((tex, bind, w, h));
                }
                // 画面と画の縦横比から letterbox 係数を決める。回転する場合は
                // 画面に占める向きが入れ替わるので、幅と高さを入れ替えて考える。
                {
                    // 幾何は Session が作ったもの(ウィンドウと同じ render_params)。
                    // 管面の形はシェーダと同じ計算で決める(render::tube_aspect。テクスチャの
                    // 画素数の比は htotal に絞った幅なので使えない)
                    let mut p = live.lock().unwrap().params.clone().unwrap_or_default();
                    p.dots512 = frame.dots512.map(|g| g.uniform());
                    let a = render::tube_aspect(&p, w, h);
                    let aspect = crate::geometry::display_aspect((w as f32, h as f32), a, p.rotate);
                    let (sw, sh) = (gpu.config.width.max(1) as f32,
                                    gpu.config.height.max(1) as f32);
                    let r = crate::geometry::fit_centered(sw, sh, aspect);
                    tube_rect = Some(r);
                    gpu.blit.write_uniforms(&gpu.queue, &gpu.uniform, &p, w, h, r.2, r.3);
                }
                let (tex, _, _, _) = texture.as_ref().unwrap();
                let y0 = match slice_at {
                    Some((f, end)) if f != frame.frame_idx => (end as u32).min(h),
                    _ => 0,
                };
                if slice_at.is_some_and(|(f, _)| f == frame.frame_idx) {
                    slice_at = None;
                }
                last_full = Some(frame.frame_idx);
                // 帯が揃っていれば全部の行がもう出ている。欠けたとき・帯に分けない
                // 信号(YC8)のときだけ、フレーム全体で出す
                wrote |= !bands_of.iter().any(|&(f, n)| f == frame.frame_idx && n >= n_slices);
                if y0 < h {
                    write_rows(&gpu.queue, tex, w, y0,
                               &frame.rgba[(y0 * w * 4) as usize..]);
                    if white_csv.is_some() && y0 <= WHITE_ROW {
                        let b = bright_at(&frame.rgba, w as usize, 0, WHITE_ROW as usize);
                        if b && !top_bright {
                            white_pending = Some(("full", None, Instant::now()));
                        }
                        top_bright = b;
                    }
                }
            }
        }
        // 届いている帯を描く。大きさが違う(モードが変わった直後)ものは捨てる
        let slices: Vec<crate::assembler::Slice> =
            shared.slices_q.lock().unwrap().drain(..).collect();
        if let Some((tex, _, tw, th)) = texture.as_ref() {
            for sl in slices {
                if (sl.width as u32, sl.height as u32) != (*tw, *th)
                    || last_full == Some(sl.frame_idx)
                {
                    continue;
                }
                let end = sl.y0 + sl.rgba.len() / (sl.width * 4);
                write_rows(&gpu.queue, tex, *tw, sl.y0 as u32, &sl.rgba);
                wrote = true;
                if bands_of[0].0 != sl.frame_idx {
                    bands_of = [(sl.frame_idx, 0), bands_of[0]];
                }
                bands_of[0].1 += 1;
                bands.arrived(sl.t, sl.y0);
                if white_csv.is_some() && (sl.y0..end).contains(&(WHITE_ROW as usize)) {
                    let b = bright_at(&sl.rgba, sl.width, sl.y0, WHITE_ROW as usize);
                    if b && !top_bright {
                        white_pending = Some(("slice", Some(sl.t), Instant::now()));
                    }
                    top_bright = b;
                }
                slice_at = Some((sl.frame_idx, match slice_at {
                    Some((f, e)) if f == sl.frame_idx => e.max(end),
                    _ => end,
                }));
            }
        }

        if last_log.elapsed().as_secs_f64() >= 1.0 {
            let s = shared.stats.lock().unwrap().clone();
            if intervals.is_empty() {
                eprintln!("no presents | frames={} pkts={} {:.1} Mbps (window occluded?)",
                          s.frames, s.packets, s.mbps);
            } else {
                let n = intervals.len() as f64;
                let mean = intervals.iter().sum::<f64>() / n;
                let var =
                    intervals.iter().map(|x| (x - mean) * (x - mean)).sum::<f64>() / n;
                eprintln!(
                    "present {:.2}ms σ{:.2} → {:.2}Hz | {:.1} Mbps lost={}",
                    mean,
                    var.sqrt(),
                    1000.0 / mean,
                    s.mbps,
                    s.lost_packets
                );
                intervals.clear();
            }
            if let Some(line) = bands.describe() {
                eprintln!("{line}");
            }
            let snap = meter.take();
            if snap.frames > 0 {
                let frame_ms = shared.mode.lock().unwrap().as_ref()
                    .filter(|m| m.vfreq_mhz_x1000 > 0)
                    .map(|m| 1.0e6 / m.vfreq_mhz_x1000 as f32);
                eprintln!("{}", snap.describe(frame_ms));
            }
            if let Some(line) = shared.rtt.lock().unwrap().describe() {
                eprintln!("{line}");
            }
            *shared.latency.lock().unwrap() = snap;
            last_log = Instant::now();
        }

        // 画面に出たものを計測へ回す。出なかった(捨てられた)ものは数えない
        #[cfg(target_os = "macos")]
        if let Some(p) = presenter.as_ref() {
            for (id, presented) in p.drain() {
                bands.shown(id, presented);
                if let (Some((src, rx, wr)), Some(w)) =
                    (white_inflight.remove(&id), white_csv.as_mut())
                {
                    use std::io::Write;
                    let ms = |x: Instant| format!("{:.3}", x.saturating_duration_since(t_origin)
                        .as_secs_f64() * 1000.0);
                    let sub = in_flight.get(&id).map(|v| ms(v.2)).unwrap_or_default();
                    let _ = writeln!(w, "{src},{},{},{sub},{}",
                        rx.map(ms).unwrap_or_default(), ms(wr),
                        presented.map(ms).unwrap_or_else(|| "skipped".into()));
                    let _ = w.flush();
                }
                let Some((fresh, acq, t_sub)) = in_flight.remove(&id) else { continue };
                if let (Some((st, t_pick)), Some(t)) = (fresh, presented) {
                    meter.add(&st, t_pick, Some(t_sub), Some(t));
                }
                if let Some(w) = present_csv.as_mut() {
                    use std::io::Write;
                    let ms = |x: Instant| x.saturating_duration_since(t_origin)
                        .as_secs_f64() * 1000.0;
                    let stages = fresh.map(|(st, tp)| format!(
                        "{:.3},{:.3},{:.3},{:.3},{:.3}",
                        ms(st.first), ms(st.last), ms(st.trigger),
                        ms(st.published), ms(tp)))
                        .unwrap_or_else(|| ",,,,".into());
                    // drained: presented handler の結果をこちらで受け取った時刻。
                    // 帯のときはこれを待って次を出すので、ハンドラの遅れがそのまま効く
                    let _ = writeln!(w, "{id},{},{:.3},{:.3},{},{:.3},{stages}",
                        fresh.is_some() as u8,
                        acq.as_secs_f64() * 1000.0, ms(t_sub),
                        presented.map(|t| format!("{:.3}", ms(t)))
                            .unwrap_or_else(|| "skipped".into()),
                        ms(Instant::now()));
                }
            }
            // 届かないまま溜まり続けないように(画面が隠れている等)
            // 1秒たっても届かないものは捨てる
            in_flight.retain(|_, v| v.2.elapsed() < Duration::from_secs(1));
        }

        if let Some(w) = photo_csv.as_mut() {
            let st = shared.config_state.lock().unwrap();
            let count = st.get(&crate::protocol::CFG_KEY_PLAT_COUNT).map(|c| c & 0xFFFF);
            let last = st.get(&crate::protocol::CFG_KEY_PLAT_LAST).copied();
            drop(st);
            if let (Some(c), Some(l)) = (count, last) {
                if photo_count.is_some_and(|p| p != c) {
                    use std::io::Write;
                    let ms = Instant::now().saturating_duration_since(t_origin)
                        .as_secs_f64() * 1000.0;
                    let _ = writeln!(w, "{ms:.3},{c},{l}");
                    // 全画面は exit で抜けるので BufWriter は捨てられる。毎回書き出す
                    let _ = w.flush();
                }
                photo_count = Some(c);
            }
            if photo_polled.elapsed() >= Duration::from_millis(50) {
                photo_polled = Instant::now();
                shared.config_get_queue.lock().unwrap().extend([
                    crate::protocol::CFG_KEY_PLAT_LAST,
                    crate::protocol::CFG_KEY_PLAT_COUNT,
                ]);
            }
        }

        // ★**帯を描くときは、前に出した1枚が画面に出るまで次を出さない。**
        //   macOS は Immediate でも実際にはリフレッシュごとにしか受け取らず、
        //   出しきれない present は drawable の列(最大3枚)に溜まる。16分割で
        //   毎秒 880 回出したら列が常に詰まり、1枚ごとに3リフレッシュ待って
        //   1フレームずつより遅くなった(平均 65 → 125ms、実測)。出さない間に
        //   届いた帯はテクスチャへ書くだけにしておけば、次のリフレッシュには
        //   その時点でいちばん新しい行まで入った1枚が渡る
        //   整数倍同期では待たない。帯の間隔がモニタの最短間隔とほぼ同じかそれより
        //   長く、溜まらない(溜まるほど大きい N は選ばない)
        #[cfg(target_os = "macos")]
        if n_slices > 0 && !geom.sync_multiple && presenter.is_some()
            && in_flight.values().any(|v| v.2.elapsed() < Duration::from_millis(50))
        {
            if picked.is_some() {
                carry_pick = picked;
            }
            owed = true;
            continue;
        }
        if picked.is_none() {
            picked = carry_pick.take();
        }
        owed = false;
        // 整数倍同期: 新しい行が無ければ出さない。信号が途切れたときや黒画面のために、
        // 間が空いたら出し直す
        if geom.sync_multiple && !wrote && last_present.elapsed() < Duration::from_millis(200) {
            carry_pick = picked;
            continue;
        }
        last_present = Instant::now();

        let Some((_, bind, _, _)) = texture.as_ref() else { continue };

        // 描画先。macOS は自前で drawable を取る(presentedTime を読むため)
        let t_acq = Instant::now();
        #[cfg(target_os = "macos")]
        let mut acquired = match presenter.as_ref() {
            Some(p) => match p.acquire(&gpu.device, gpu.config.format) {
                Some(a) => Some(a),
                None => {
                    fail_count += 1;
                    if fail_count <= 5 || fail_count % 256 == 0 {
                        eprintln!("nextDrawable #{fail_count}: 取れなかった");
                    }
                    continue;
                }
            },
            None => None,
        };
        #[cfg(not(target_os = "macos"))]
        let acquired: Option<()> = None;
        let mut wgpu_frame = None;
        if acquired.is_none() {
            let f = match gpu.surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(f)
                | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
                other => {
                    fail_count += 1;
                    if fail_count <= 5 || fail_count % 256 == 0 {
                        eprintln!("get_current_texture #{fail_count}: {}",
                                  match other {
                                      wgpu::CurrentSurfaceTexture::Timeout => "Timeout",
                                      wgpu::CurrentSurfaceTexture::Occluded => "Occluded",
                                      wgpu::CurrentSurfaceTexture::Outdated => "Outdated",
                                      wgpu::CurrentSurfaceTexture::Lost => "Lost",
                                      _ => "other",
                                  });
                    }
                    gpu.surface.configure(&gpu.device, &gpu.config);
                    continue;
                }
            };
            wgpu_frame = Some(f);
        }
        #[cfg(target_os = "macos")]
        let view = match (&acquired, &wgpu_frame) {
            (Some(a), _) => a.texture.create_view(&Default::default()),
            (None, Some(f)) => f.texture.create_view(&Default::default()),
            (None, None) => continue,
        };
        #[cfg(not(target_os = "macos"))]
        let view = match &wgpu_frame {
            Some(f) => f.texture.create_view(&Default::default()),
            None => continue,
        };
        let t_acq_end = Instant::now();
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        {
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            // レターボックス(可能なら整数拡大)
            // 管面の矩形(geometry.rs で比を保って画面いっぱいに置いたもの)。
            // シェーダへ渡した dst と同じ大きさにする
            let (x, y, vw, vh) = tube_rect.unwrap_or((0.0, 0.0,
                gpu.config.width as f32, gpu.config.height as f32));
            // モードの切り替わりの間は黒のまま(クリアだけ)
            if !live.lock().unwrap().blank {
                rp.set_viewport(x, y, vw, vh, 0.0, 1.0);
                rp.set_pipeline(&gpu.blit.pipeline);
                rp.set_bind_group(0, bind, &[]);
                rp.draw(0..3, 0..1);
            }
        }
        gpu.queue.submit([enc.finish()]);
        #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
        let t_acq_dur = t_acq_end.saturating_duration_since(t_acq);
        #[cfg(target_os = "macos")]
        if let (Some(a), Some(p)) = (acquired.take(), presenter.as_mut()) {
            let id = p.present(a);
            in_flight.insert(id, (picked, t_acq_dur, Instant::now()));
            bands.presented(id);
            if let Some(wp) = white_pending.take() {
                white_inflight.insert(id, wp);
            }
        }
        if let Some(f) = wgpu_frame {
            f.present();
            // 画面に出た時刻は測れないので present まで
            if let Some((st, t_pick)) = picked {
                meter.add(&st, t_pick, Some(Instant::now()), None);
            }
        }

        // 帯で出すときは、出した回数ぶん数える。フレーム全体が閉じた回だけだと、
        // 出ているのに「no presents」や 0.1Hz と書いてしまう
        if fresh || n_slices > 0 {
            let now = Instant::now();
            if let Some(prev) = last_paint {
                intervals.push((now - prev).as_secs_f64() * 1000.0);
            }
            last_paint = Some(now);
        }
    }
}

#[cfg(test)]
mod monitor_tests {
    use super::*;

    /// 左に Retina(倍率2、論理 1512x982)、右に等倍の外部モニタ(1920x1080)。
    /// macOS の winit の位置は「論理 × その画面の倍率」なので、右のモニタの x は 1512。
    /// ★**Windows は位置も大きさも物理ピクセル**で、右のモニタの x は 3024。
    ///   macOS の並びのまま試すと、左のモニタ(幅 3024)が右の窓の中心まで覆って
    ///   CI の Windows だけ落ちた(v0.27.0)
    #[test]
    fn picks_monitor_under_window_center() {
        let mac = cfg!(target_os = "macos");
        let right_x = if mac { 1512 } else { 3024 };
        let mons = [((0, 0), (3024, 1964), 2.0), ((right_x, 0), (1920, 1080), 1.0)];
        // Retina の上の窓(中心 論理 700,400)
        let r = eframe::egui::Rect::from_center_size(
            eframe::egui::pos2(700.0, 400.0), eframe::egui::vec2(800.0, 600.0));
        let pt = desktop_point(r, 2.0, 2.0);
        if mac {
            assert_eq!(pt, (700, 400));
            assert_eq!(monitor_containing(pt, &mons), Some(0));
        }
        // 外部モニタの上の窓(egui のポイント = 物理 / 1.0)
        let cx = right_x as f32 + 900.0;
        let r = eframe::egui::Rect::from_center_size(
            eframe::egui::pos2(cx, 500.0), eframe::egui::vec2(800.0, 600.0));
        let pt = desktop_point(r, 1.0, 1.0);
        assert_eq!(pt, (cx as i32, 500));
        assert_eq!(monitor_containing(pt, &mons), Some(1));
        // どのモニタにも無い点
        assert_eq!(monitor_containing((-50, -50), &mons), None);
    }

    /// Windows の並びはメインが原点で、左のモニタは負の座標になる
    #[test]
    fn negative_coordinates() {
        let mons = [((0, 0), (1920, 1080), 1.0), ((-2560, 0), (2560, 1440), 1.0)];
        assert_eq!(monitor_containing((-960, 540), &mons), Some(1));
        assert_eq!(monitor_containing((960, 540), &mons), Some(0));
    }
}

#[cfg(test)]
mod band_meter_tests {
    use super::*;

    /// 捨てられた present に載っていた帯は、次に出た present の時刻で数える
    #[test]
    fn auto_multiple_stays_under_monitor_limit() {
        assert_eq!(auto_multiple(55.46, Some(240.0)), 4); // X68000 31kHz
        assert_eq!(auto_multiple(61.46, Some(240.0)), 3); // X68000 15kHz。4倍は 246Hz
        assert_eq!(auto_multiple(60.0, Some(240.0)), 3); // 4倍はちょうど上限
        assert_eq!(auto_multiple(55.46, Some(120.0)), 2); // ProMotion
        assert_eq!(auto_multiple(61.46, Some(60.0)), 1); // 足りなくても1は出す
        assert_eq!(auto_multiple(0.0, Some(240.0)), 1); // 信号がまだ分からない
        assert_eq!(auto_multiple(55.46, None), 1);
    }

    #[test]
    fn dropped_present_moves_band_to_next() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut b = BandMeter { t_origin: t0, waiting: Vec::new(), ms: Vec::new(),
                                shown_at: Vec::new(), dropped: 0, csv: None };
        b.arrived(at(0), 0);
        b.presented(1);
        b.arrived(at(4), 128);
        b.presented(2);
        b.arrived(at(8), 256); // まだ present していない
        b.shown(1, None);
        assert!(b.ms.is_empty());
        b.shown(2, Some(at(10)));
        assert_eq!(b.ms, vec![10.0, 6.0]);
        assert_eq!((b.dropped, b.waiting.len()), (1, 1));
    }
}
