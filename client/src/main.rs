//! RetroCastX viewer (scaffold).
//!
//! egui/eframe(wgpuバックエンド)でフレームを表示する。v0.1はegui標準の
//! テクスチャAPIで毎フレーム全面アップロード(512x512なら余裕)。
//! パレット吸着・CRTシェーダ・VRR present制御は、後段でwgpuの
//! paint callback(egui_wgpu::Callback)へ移行して実装する。
//!
//! Usage:
//!   cargo run --release -- [--board IP] [--mac AA:BB:..] [--port 34600] [--no-subscribe]
//!
//! --mimicx-probe は MimicX へのキー転送経路(CoreMIDI)だけを確かめて終了する。
//!
//! --mac は購読対象ボードのMACを指名する(複数ボードLANで必須。省略時は
//! ワイルドカード=全ボード、単一ボードLAN専用)。
//!
//! 既定ではSUBSCRIBEを**各NICのサブネット宛**にブロードキャストし、ボードの
//! ストリームを自分に向ける。限定ブロードキャスト(255.255.255.255)は使わない:
//! あれは既定経路に載るので、VPN接続中は送信自体が失敗する
//! (receiver.rs の broadcast_targets 参照)。sender_sim相手なら --no-subscribe
//! でよい(sender_simはSUBSCRIBEを無視して--dest宛に送るため)。

// Windows: コンソール窓を出さずに起動する。これが無いと、Explorerから起動しても
// 先に真っ黒なコンソールが開いてからUIが出る(通常のGUIアプリの見た目にならない)。
// 代わりにコンソールから起動したときは main の先頭で親のコンソールへ繋ぎ直すので、
// --headless の出力はこれまでどおり見える。
#![windows_subsystem = "windows"]

#[cfg(target_os = "android")]
mod android_log;
mod about;
mod appicon;
mod assembler;
mod auto_skip;
mod dot_scan;
mod dots;
mod dots512;
mod tail;
mod decode_worker;
mod discovery;
mod awake;
mod audio;
mod audio_dump;
mod bezel;
mod claim;
mod cleanout;
mod fullscreen;
mod geometry;
mod gain_calib;
mod white_gain;
mod gain_hist;
mod loupe;
#[cfg(target_os = "ios")]
mod ios_scene;
mod keytap;
mod latency;
mod leds;
mod letterbox;
mod launcher;
mod lifecycle;
mod link;
#[cfg(target_os = "macos")]
mod metal_present;
mod netcheck;
mod firewall;
#[cfg(target_os = "windows")]
mod winreg;
mod nic;
mod ntsc;
mod palette;
mod perf_hint;
mod photo_lat;
mod rtt;
mod profiles;
mod remote_input;
mod render;
mod protocol;
// 録画の色の変換。使うのは Windows だけだが、試験はどこでも通す
#[cfg(any(windows, test))]
mod nv12;
mod receiver;
#[cfg(any(target_os = "macos", windows))]
mod record;
#[cfg(any(target_os = "macos", windows))]
mod record_audio;
#[cfg(any(target_os = "macos", windows))]
#[cfg_attr(target_os = "macos", path = "record_mac.rs")]
#[cfg_attr(windows, path = "record_win.rs")]
mod record_os;
#[cfg(any(target_os = "macos", windows))]
mod record_ui;
mod settings;
mod soft_keyboard;
mod theme;
mod timing;
mod toast;
mod userprof;
mod panel;
mod modeswitch;
mod meter;
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
mod touch;
mod tube_adjust;
#[cfg(target_os = "macos")]
mod vrr;

use std::sync::atomic::Ordering;
use std::sync::Arc;

use eframe::egui;

/// iPhone/iPad/Android。窓が1枚で全画面、キーボードもマウスも無い前提の
/// 切り替え(別プロセスの低遅延全画面・複数ウィンドウ・Tab 等のキー操作を出さない)
pub(crate) const MOBILE: bool = cfg!(any(target_os = "ios", target_os = "android"));

/// コンソールから起動されたときだけ、その親コンソールへ標準出力を戻す。
/// Explorer から起動したときは親が無いので何も起きない(コンソールは出ない)。
/// **最初の出力より前に呼ぶこと** — 標準ハンドルは初回使用時に決まるため。
///
/// ★**出力がファイルなどへ振り向けてあるなら繋ぎ直さない。** `viewer.exe > log 2>&1`
///   と起動しても、親のコンソールへ繋ぎ直すと出力がそちらへ行き、ファイルは空のまま
///   になっていた(Windows でログを取ろうとして気づいた、2026-12-12)
#[cfg(windows)]
fn attach_parent_console() {
    use windows_sys::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_UNKNOWN};
    use windows_sys::Win32::System::Console::{
        AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE,
    };
    unsafe {
        let h = GetStdHandle(STD_ERROR_HANDLE);
        if !h.is_null() && h as isize != -1 && GetFileType(h) != FILE_TYPE_UNKNOWN {
            return;
        }
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

#[cfg(not(windows))]
fn attach_parent_console() {}

/// 伝送形式の表示名。数値のままだと 0=888 / 1=555 が直感に反するので名前で出す
fn pixfmt_name(f: u8) -> &'static str {
    match f {
        protocol::PIXFMT_RGB888 => "RGB888 (3B/px)",
        protocol::PIXFMT_RGB555 => "RGB555 (2B/px)",
        protocol::PIXFMT_RGB565 => "RGB565 (2B/px)",
        protocol::PIXFMT_YC8 => "YC8 (2B/px)",
        protocol::PIXFMT_YCC422 => "YCC422 (2B/px)",
        protocol::PIXFMT_CVBS8 => "CVBS8 (1B/px)",
        protocol::PIXFMT_RGBI4 => "RGBI4 (4bit/px)",
        _ => "unknown",
    }
}

fn main() -> eframe::Result {
    attach_parent_console();
    let mut port = protocol::DEFAULT_PORT;
    let mut subscribe_to = Some("255.255.255.255".to_string());
    let mut headless_secs: Option<u64> = None;
    let (mut headless_jumbo, mut headless_bundle) = (false, false);
    // --headless のときに完成フレームをPPMへ落とす。絵を目で見られない環境で
    // 「組立・復調までは合っているのか」を切り分けるため
    let mut dump_frame: Option<String> = None;
    // 連続Nフレームを番号付きで落とす(フレーム間で変わる現象の追跡用)
    let mut dump_seq: Option<usize> = None;
    // 管面の録画(record.rs): ファイル、大きさ、形式。macOS と Windows
    let mut record: Option<String> = None;
    let mut record_size = "1440x1080".to_string();
    let mut record_codec: Option<String> = None;
    let mut no_vsync = false;
    let mut fullscreen_mode = false;
    let mut fullscreen_vsync = false;
    let mut sync_multiple: Option<u32> = None;
    let mut return_window = false;
    let mut photo_lat_high = false;
    let mut monitor_at: Option<(i32, i32)> = None;
    let mut target_mac: Option<[u8; 6]> = None;
    let mut decay = 0.8f32;
    // インターレース時の減衰率。既定1.0=減衰しない。
    // インターレースは「毎フレーム半分の行が来ない」のが正常なので、パケットロス用の
    // 減衰をそのまま掛けると面全体がフィールドレートでちらつく。CRTの残光を模すなら
    // 少し減衰させたい人もいるので設定にしてある。
    let mut interlace_decay = 1.0f32;
    // ★**ウィンドウ番号はアプリが配る。** 1プロセスで複数のウィンドウを開く
    //   ので、プロセスごとにロックを取る必要はもう無い。`--slot` は低遅延全画面が
    //   どの番号の設定(管面・音量)で映すかを受け取るためのもの
    let slot_id: u32 = slot_arg(std::env::args().skip(1));

    // 保存済み設定を読み、CLI引数があればそれで上書きする(その回だけ有効)。
    // 上書きは ov に集めておき、あとで開く Viewer の窓にも同じものを当てる
    let mut cfg = settings::Settings::load_slot(slot_id);
    eprintln!("settings: {}", settings::Settings::path_for_slot(slot_id).display());
    let mut ov = CliOverrides::default();
    let mut bind = String::from("0.0.0.0");
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--board" => subscribe_to = Some(args.next().expect("--board needs an IP")),
            "--mac" => target_mac = Some(parse_mac(&args.next().expect("--mac needs AA:BB:.."))),
            // slot_arg が先に読んでいる
            "--slot" => { args.next(); }
            "--port" => port = args.next().expect("--port needs a value").parse().unwrap(),
            "--no-subscribe" => subscribe_to = None,
            // 受信/送信ソケットを1つのNICに縛る。**VPN下でも通常は不要**
            // (宛先がNICごとのサブネット宛なので既定経路を参照しない。
            //  receiver.rs の broadcast_targets 参照)。NICを1つに絞りたいときだけ。
            "--bind" => bind = args.next().expect("--bind needs an IP (e.g. 192.168.11.24)"),
            // ドット復元(1タップ逆フィルタ)の係数 a を 0.0..0.9 で指定。
            // 0 で無効。設定ファイルの値を一時的に上書きする(A/B検証用)。
            "--dot-restore" => {
                let a: f32 = args.next().expect("--dot-restore needs a (e.g. 0.36)")
                    .parse().expect("--dot-restore は 0.0〜0.9 の数値");
                ov.dot_a_milli = Some((a.clamp(0.0, 0.9) * 1000.0).round() as u32);
            }
            "--dump-seq" => {
                dump_seq = Some(args.next().expect("--dump-seq needs a count")
                                .parse().unwrap())
            }
            "--dump-frame" => {
                dump_frame = Some(args.next().expect("--dump-frame needs a path"))
            }
            // UI を出さずに管面を動画に書く。長さは --headless の秒数(無ければ10秒)
            "--record" => record = Some(args.next().expect("--record needs a path (.mov / .mp4)")),
            "--record-size" => record_size = args.next().expect("--record-size needs WxH"),
            "--record-codec" => record_codec = Some(args.next().expect("--record-codec needs a name")),
            "--headless" => {
                headless_secs = Some(args.next().expect("--headless needs seconds").parse().unwrap())
            }
            // --headless で、ジャンボフレーム / まとめ送りを頼む(GUI では設定から)
            "--jumbo" => headless_jumbo = true,
            "--bundle" => headless_bundle = true,
            // VRR実験用: presentをvsyncから切り離す(wgpu AutoNoVsync)。
            // VRR対応パネルなら「フレームが来たときに出す」に近づく第一歩
            "--no-vsync" => no_vsync = true,
            // 低遅延フルスクリーン(専用presentスレッド+Immediate、ソース駆動present)
            "--fullscreen" => fullscreen_mode = true,
            // 全画面で present をモニタのリフレッシュに合わせる。画面の途中の継ぎ目
            // (ティアリング)が消える代わりに遅れる(60Hz で +約22ms、120Hz 以上なら小さい)
            "--vsync" => fullscreen_vsync = true,
            // 実験: 全画面を信号の垂直周波数の N 倍で可変リフレッシュのモニタに同期させる
            // (fullscreen.rs。X68000 の 55.45Hz × 4 = 221.8Hz)。元の引数として
            // 引き継がれるので、ウィンドウ表示に付けて起動すれば ⌘F の全画面にも効く
            "--sync-multiple" => {
                sync_multiple = args.next().and_then(|v| v.parse().ok())
                    .filter(|v| (1..=8).contains(v));
                if sync_multiple.is_none() {
                    eprintln!("--sync-multiple は 1〜8 の整数(例: 4)");
                    std::process::exit(2);
                }
            }
            // 全画面を ESC で抜けたらウィンドウ表示で起動し直す(パネルから入ったとき)
            "--return-window" => return_window = true,
            // 表示遅延のセンサーが光ると High(パネルの設定を全画面へ渡す)
            "--photo-lat-high" => photo_lat_high = true,
            // 全画面を開くモニタ: この点(fullscreen::desktop_point の単位)を含むもの
            "--monitor-at" => {
                let v = args.next().expect("--monitor-at needs X,Y");
                monitor_at = v.split_once(',')
                    .and_then(|(x, y)| Some((x.trim().parse().ok()?, y.trim().parse().ok()?)));
            }
            // 画面回転(縦画面のゲーム用)。0/90/180/270 度、時計回り
            "--rotate" => {
                let v: u32 = args.next().expect("--rotate needs 0|90|180|270").parse().unwrap();
                ov.rotate = Some(match v {
                    0 => 0, 90 => 1, 180 => 2, 270 => 3,
                    _ => panic!("--rotate は 0/90/180/270 のいずれか"),
                });
            }
            // 欠損ライン減衰率(1.0=前フレーム保持のまま, 0.8=毎フレーム80%へ暗転して消える)
            "--interlace-decay" => {
                interlace_decay = args.next()
                    .expect("--interlace-decay needs a value (e.g. 1.0)").parse().unwrap()
            }
            "--decay" => {
                decay = args.next().expect("--decay needs a value (e.g. 0.8)").parse().unwrap()
            }
            // 音声: 再生するsource(0=RGB端子音声, 1=MSX(ミニDIN8), 2=S/PDIF, 3=コンポジット)
            "--audio" => {
                ov.audio_source =
                    Some(Some(args.next().expect("--audio needs 0|1|2|3").parse().unwrap()));
            }
            // MimicX への経路だけを確かめて終了する(GUIは起動しない)。
            // 「キーが効かない」ときに、宛先が無いのか送れているのかを切り分ける
            "--mimicx-probe" => std::process::exit(!remote_input::probe() as i32),
            // 受け取った物理キーを stderr へ出す。「そのキーがアプリに届いて
            // いないのか、届いているが転送していないのか」の切り分け用
            // NIC受信バッファーの確認だけして終了する(GUIは起動しない)。
            // 実機での切り分け用。IPはボードのアドレス(経路の判定に使う)
            "--netcheck" => {
                let ip = args.next().expect("--netcheck needs the board IP");
                let b = netcheck::probe(&ip);
                println!("board {ip} への経路の NIC: {b:?}");
                match &b {
                    netcheck::Buffers::Known { adapter, value, max } => {
                        println!("  アダプタ      : {adapter}");
                        println!("  ReceiveBuffers: {value} (推奨 {}、この NIC の上限 {})",
                                 netcheck::RECOMMENDED,
                                 max.map_or("不明".to_string(), |m| m.to_string()));
                        if b.should_warn() {
                            println!("  → {}", b.headline());
                            if b.can_fix() {
                                println!("     {}", b.fix_command());
                            }
                            if b.nic_limited() {
                                println!("     {}", netcheck::NIC_ADVICE.replace('\n', ""));
                            }
                        } else {
                            println!("  → 足りています");
                        }
                    }
                    netcheck::Buffers::Unsupported => {
                        println!("  このドライバは *ReceiveBuffers を公開していません(判定不能)");
                    }
                    netcheck::Buffers::Unknown => {
                        println!("  調べられませんでした(経路が引けない/レジストリが読めない)");
                    }
                }
                std::process::exit(0);
            }
            // ランチャーと同じ発見(ANNOUNCE_ONLY)だけをして一覧を出し、終了する。
            // 映像の送り先は動かないので、他の Viewer が見ているボードにも使える
            "--list-boards" => {
                let d = discovery::spawn(bind.clone(), port, || {});
                std::thread::sleep(std::time::Duration::from_secs(5));
                println!("探索 → {}", d.sub_dest.lock().unwrap());
                if let Some(e) = d.net_error.lock().unwrap().as_ref() {
                    println!("{e}");
                }
                let list = d.list();
                for b in &list {
                    println!("{}  {:<16}  {}", claim::mac_string(&b.mac), b.name, b.addr);
                }
                // 見つからないときは、ファイアウォールが返事を遮っていないかも出す
                // (直結では許可が無くても通るので、LAN でだけ見つからない。firewall.rs)
                if list.is_empty() {
                    if let Some(m) = firewall::check().message() {
                        println!("{m}");
                    }
                }
                std::process::exit(0);
            }
            "--log-keys" => {
                remote_input::LOG_KEYS.store(true, Ordering::Relaxed);
            }
            "--no-audio" => ov.audio_source = Some(None),
            // 音量[%]。保存値より優先(その回だけ)
            "--volume" => {
                let pct: f32 = args.next().expect("--volume needs 0..150").parse().unwrap();
                ov.volume = Some((pct / 100.0).clamp(0.0, 1.5));
            }
            // 音声バッファ[ms]。小さいほど低遅延だが枯渇(音切れ)しやすい
            "--audio-buffer" => {
                ov.audio_buffer_ms =
                    Some(args.next().expect("--audio-buffer needs ms").parse().unwrap());
            }
            other => {
                eprintln!("unknown arg: {other}");
                std::process::exit(2);
            }
        }
    }

    ov.apply(&mut cfg);
    let audio = audio_opts(&cfg, &ov);
    if let Some(path) = record {
        #[cfg(any(target_os = "macos", windows))]
        {
            let opts = record::Opts {
                path: path.into(),
                size: record::parse_size(&record_size)
                    .expect("--record-size は 1440x1080 の形で、偶数だけ"),
                codec: match &record_codec {
                    None => record_os::Codec::DEFAULT,
                    Some(c) => record_os::Codec::parse(c).expect(record_os::Codec::USAGE),
                },
            };
            let ctx = egui::Context::default();
            let session = Session::new(slot_id, &ctx, None, port, subscribe_to, target_mac, bind,
                                       false, decay, interlace_decay, audio, cfg, None);
            return run_record(session, &ctx, opts, headless_secs.unwrap_or(10));
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            let _ = (path, record_size, record_codec);
            eprintln!("この OS では録画できません");
            std::process::exit(2);
        }
    }
    if let Some(secs) = headless_secs {
        return run_headless(port, bind, subscribe_to, target_mac, secs, decay, interlace_decay,
                            audio, dump_frame, dump_seq, cfg.dot_a_milli,
                            headless_jumbo, headless_bundle);
    }
    if fullscreen_mode {
        let p = fullscreen::FsGeom {
            slices: sync_multiple.unwrap_or(cfg.fullscreen_slices),
            sync_multiple: sync_multiple.is_some() || cfg.fullscreen_vrr,
            // 引数で倍率を指定したらそれに従う。設定(パネルのチェック)からは自動
            auto_multiple: sync_multiple.is_none() && cfg.fullscreen_vrr,
            max_hz: None,
            monitor_at,
        };
        fullscreen::run(port, bind, subscribe_to, target_mac, decay, interlace_decay, audio, p,
                        fullscreen_vsync, return_window, photo_lat_high, cfg, slot_id); // 戻らない
    }

    audio::prepare_session();
    #[cfg(target_os = "ios")]
    ios_scene::register();
    run_gui(
        GuiLaunch {
            port, subscribe_to, target_mac, bind, no_vsync, decay, interlace_decay, cfg, slot_id,
            ov,
        },
        |_| {},
    )
}

/// 起動時の引数による設定の上書き。**その回に開く窓すべてに当てる。**
///
/// ★**主ウィンドウの設定だけに当てていた頃は、ランチャーにしたら効かなくなった。**
///   Viewer の窓は番号ごとの設定をあとから読むので、上書きを持ち回して、窓を
///   開くたびに当て直す(App::add_session)。
#[derive(Clone, Debug, Default)]
struct CliOverrides {
    dot_a_milli: Option<u32>,
    /// `--audio N` は Some(Some(N))、`--no-audio` は Some(None)
    audio_source: Option<Option<u8>>,
    volume: Option<f32>,
    audio_buffer_ms: Option<u32>,
    rotate: Option<u32>,
}

impl CliOverrides {
    fn apply(&self, cfg: &mut settings::Settings) {
        if let Some(v) = self.dot_a_milli {
            cfg.dot_a_milli = v;
        }
        // `--audio N` はその系統だけを鳴らす(headless / 低遅延全画面向け。
        // 窓では端子ごとの割り当てから決め直す)
        if let Some(Some(n)) = self.audio_source {
            if (n as usize) < audio::N_SOURCES {
                cfg.audio_mask = 1 << n;
            }
        }
        if let Some(v) = self.volume {
            cfg.volume = v;
        }
        if let Some(v) = self.audio_buffer_ms {
            cfg.audio_buffer_ms = v;
        }
        if let Some(v) = self.rotate {
            cfg.rotate = v;
            let key = cfg.source_profile().to_owned();
            if cfg.rotations.contains_key(&key)
                || profiles::by_key(&key).and_then(|p| p.default_rotation()).is_some()
            {
                cfg.rotations.insert(key, v);
            }
        }
    }
}

/// 保存済み設定から音声の開き方を作る
fn audio_opts(cfg: &settings::Settings, ov: &CliOverrides) -> receiver::AudioOpts {
    let mut audio = receiver::AudioOpts::default();
    audio.enabled = ov.audio_source != Some(None);
    audio.mask = cfg.audio_mask;
    audio.gains = cfg.audio_gains;
    // 起動時から設定のデバイスで開く(既定デバイスで鳴り始めるのを防ぐ)
    audio.device = cfg.audio_device.clone();
    audio.prebuffer_ms = cfg.audio_buffer_ms;
    audio.max_ms = receiver::audio_max_ms(cfg.audio_buffer_ms);
    audio
}

/// ウィンドウ版(eframe)の起動に要るもの。デスクトップと iOS は main が引数から、
/// Android は android_main が既定値から作る
struct GuiLaunch {
    port: u16,
    subscribe_to: Option<String>,
    target_mac: Option<[u8; 6]>,
    bind: String,
    no_vsync: bool,
    decay: f32,
    interlace_decay: f32,
    /// 0番(`--slot` なら その番号)の設定。ランチャーの「ボードのIP」に使う
    cfg: settings::Settings,
    /// `--no-subscribe` で開く窓の番号
    slot_id: u32,
    /// 起動時の引数による上書き(開く窓すべてに当てる)
    ov: CliOverrides,
}

/// eframe を起動する。`tweak` は起動直前の NativeOptions に手を入れる口
/// (Android は AndroidApp をここで渡す)
fn run_gui(l: GuiLaunch, tweak: impl FnOnce(&mut eframe::NativeOptions)) -> eframe::Result {
    let GuiLaunch {
        port, subscribe_to, target_mac, bind, no_vsync, decay, interlace_decay, cfg, slot_id,
        ov,
    } = l;
    let mut wgpu_options = eframe::egui_wgpu::WgpuConfiguration::default();
    // ★**モバイルでは GPU が申告する上限をそのまま要求する。** eframe の既定は
    //   デスクトップ向けの `wgpu::Limits::default()` を決め打ちで要求するので、
    //   1項目でも足りない GPU では起動直後に落ちる(iOS シミュレータは
    //   max_inter_stage_shader_variables が 15 で、既定の 16 に届かない)。
    //   Android の GPU も機種ごとにまちまち。
    if MOBILE {
        if let eframe::egui_wgpu::WgpuSetup::CreateNew(new) = &mut wgpu_options.wgpu_setup {
            // ★**Android は GLES で描く。** Vulkan はエミュレータ(gfxstream)で
            //   スワップチェーンを作れず起動時に panic した。実機でも Vulkan
            //   ドライバの当たり外れは大きく、映像を板に貼るだけの描画なので
            //   GLES で足りる
            if cfg!(target_os = "android") {
                new.instance_descriptor.backends = eframe::wgpu::Backends::GL;
            }
            new.device_descriptor = Arc::new(|adapter| eframe::wgpu::DeviceDescriptor {
                label: Some("egui wgpu device"),
                required_limits: adapter.limits(),
                ..Default::default()
            });
        }
    }
    // 描画 API を選ぶ(render::preferred_backends。Windows は DX12、RCX_BACKEND で上書き。
    // 低遅延全画面と同じ)
    if let Some(backends) = render::preferred_backends() {
        if let eframe::egui_wgpu::WgpuSetup::CreateNew(new) = &mut wgpu_options.wgpu_setup {
            new.instance_descriptor.backends = backends;
        }
    }
    if no_vsync {
        wgpu_options.surface.present_mode = eframe::wgpu::PresentMode::AutoNoVsync;
        wgpu_options.surface.desired_maximum_frame_latency = Some(1); // 低遅延優先
    }

    let mut options = eframe::NativeOptions {
        viewport: {
            // アイコンは実行時に設定しないとタスクバー/タイトルバーに出ない
            // (exeへの埋め込みはExplorerのファイル用。appicon.rs 参照)
            // 主ウィンドウはランチャー。Viewer の窓は App が開く(位置と大きさは
            // それぞれの番号の設定から戻す)
            let mut vp = egui::ViewportBuilder::default().with_title("RetroCast X");
            // ★**モバイルでは大きさも位置も指定しない。** 窓は画面そのもので、
            //   前回の内寸(safe area を除いた大きさ)を指定すると、iOS では
            //   2回目以降の起動で画面が真っ黒になった(UI も映像も出ない)。
            if !MOBILE {
                let g = launcher::Geom::load();
                vp = vp.with_inner_size(g.size).with_min_inner_size([320.0, 280.0]);
                if let Some(p) = g.pos {
                    vp = vp.with_position(p);
                }
            }
            if let Some(icon) = appicon::egui_icon() {
                vp = vp.with_icon(icon);
            }
            vp
        },
        wgpu_options,
        ..Default::default()
    };
    tweak(&mut options);
    eframe::run_native(
        "RetroCast X",
        options,
        Box::new(move |cc| {
            #[cfg(target_os = "ios")]
            ios_scene::set_window(cc);
            lifecycle::set_ctx(&cc.egui_ctx);
            // アイコン由来の配色を先に当てる(ウィジェットが作られる前)
            theme::apply(&cc.egui_ctx);
            install_cjk_font(&cc.egui_ctx);
            // ★**映像テクスチャの置き場はアプリに1つ。** セッションごとに
            //   insert すると型で索く辞書なので上書きになり、**先に開いた
            //   ウィンドウの映像が消える**。中身はウィンドウ番号で分ける。
            if let Some(rs) = cc.wgpu_render_state.as_ref() {
                // 描画先の色空間を出す。映像テクスチャはこれに合わせて選ぶ
                // (render::video_tex_format が sRGB 性を揃える)。
                eprintln!("render target format: {:?}", rs.target_format);
                eprintln!("adapter: {}", render::describe_adapter(&rs.adapter.get_info()));
                rs.renderer
                    .write()
                    .callback_resources
                    .insert(render::Blits::default());
            }
            // 一覧のための発見(映像は受けない)。`--board` で宛先を指定されていれば、
            // ブロードキャストに加えてそこへも問いかける
            let ctx = cc.egui_ctx.clone();
            let disc = discovery::spawn(bind.clone(), port, move || ctx.request_repaint());
            let pinned = subscribe_to.as_deref().filter(|d| *d != "255.255.255.255");
            *disc.extra_dest.lock().unwrap() =
                pinned.map(str::to_string).or_else(|| valid_ipv4(&cfg.board_ip));
            let no_subscribe = subscribe_to.is_none();
            let mut app = App {
                sessions: Vec::new(),
                port,
                bind: bind.clone(),
                subscribe_to,
                no_vsync,
                decay,
                interlace_decay,
                render_state: cc.wgpu_render_state.clone(),
                ov,
                launcher: launcher::Launcher::new(disc, cfg.board_ip.clone()),
                launcher_geom: launcher::GeomTracker::new(launcher::Geom::load()),
                awake: awake::KeepAwake::new(),
                touch: touch::TouchGesture::default(),
                demo: None,
                demo_at_start: std::env::var("RCX_DEMO").is_ok_and(|v| v == "1"),
            };
            if no_subscribe {
                // `--no-subscribe`(sender_sim 相手)はボードを選べないので、すぐ開く
                app.add_session(&cc.egui_ctx, slot_id, None);
            } else if let Some(m) = target_mac {
                // `--mac`(低遅延全画面から戻ったときを含む)はそのボードを開く
                app.open_board(&cc.egui_ctx, m, None);
            } else if !MOBILE {
                // ★**モバイルは起動したら必ず一覧から。** 窓が1枚なので、復元すると
                //   一覧を飛ばして前のボードに繋がってしまう
                app.restore_windows(&cc.egui_ctx);
            }
            Ok(Box::new(app))
        }),
    )
}


/// Android の入口。NativeActivity が共有ライブラリ(android/Cargo.toml)を
/// 読み込んでこれを呼ぶ。引数は渡ってこないので、すべて保存済み設定と既定値で起動する
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: winit::platform::android::activity::AndroidApp) {
    android_log::redirect_stdio();
    if let Some(dir) = app.internal_data_path() {
        settings::set_base_dir(dir);
    }
    awake::keep_screen_on(&app);
    let _ = ANDROID_APP.set(app.clone());
    let slot_id = 0;
    let cfg = settings::Settings::load_slot(slot_id);
    eprintln!("settings: {}", settings::Settings::path_for_slot(slot_id).display());
    let l = GuiLaunch {
        port: protocol::DEFAULT_PORT,
        subscribe_to: Some("255.255.255.255".to_string()),
        target_mac: None,
        bind: "0.0.0.0".to_string(),
        no_vsync: false,
        decay: 0.8,
        interlace_decay: 1.0,
        cfg,
        slot_id,
        ov: CliOverrides::default(),
    };
    if let Err(e) = run_gui(l, |o| o.android_app = Some(app)) {
        eprintln!("eframe: {e}");
    }
}

/// CJKを含むシステムフォントをeguiへ追加する。
/// 出力デバイス名はOS由来で日本語を含むことがあり、egui既定フォントにはCJKの
/// グリフが無いため豆腐(□)になる。フォントは同梱せず、実行環境のものを使う。
fn install_cjk_font(ctx: &egui::Context) {
    // 単一フォント(.ttf/.otf)のみ。.ttc はコレクションでab_glyphが扱えない
    // 2つ目は字を下へずらす量(字の大きさに対する比)。
    // ★**ヒラギノは行間(line gap)が 0.5em あり、egui は後ろに足したフォントを
    //   行間込みの高さで既定フォントの行に中央寄せするので、日本語が 0.22em 上に浮く**
    //   (iOS のボタンの字が上に寄っていた)。ベースラインが既定フォントと揃う分だけ下げる:
    //   Ubuntu-Light 0.932 − (0.88 + (1.149 − 1.5)/2) = 0.228、Hack は 0.216
    //   (各フォントの hhea の ascent / descent / lineGap、em 比)。
    //   行間が 0 のフォント(Arial Unicode、Noto Sans CJK)はほぼ揃うので 0 のまま
    const CANDIDATES: &[(&str, f32)] = &[
        // iOS(41MB あるが、日本語の入った単体フォントがこれしか無い)
        ("/System/Library/Fonts/Core/HiraginoKakuGothic.ttc", 0.22),
        // Android(コレクションの0番が日本語)
        ("/system/fonts/NotoSansCJK-Regular.ttc", 0.0),
        // macOS
        ("/System/Library/Fonts/Supplemental/Arial Unicode.ttf", 0.0),
        ("/Library/Fonts/Arial Unicode.ttf", 0.0),
        // Linux (Noto/VLGothic)
        ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 0.0),
        ("/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttf", 0.0),
        ("/usr/share/fonts/truetype/vlgothic/VL-Gothic-Regular.ttf", 0.0),
        // Windows
        ("C:/Windows/Fonts/meiryo.ttc", 0.0),
        ("C:/Windows/Fonts/msgothic.ttc", 0.0),
        ("C:/Windows/Fonts/YuGothR.ttc", 0.0),
    ];
    for &(path, y_offset_factor) in CANDIDATES {
        let Ok(bytes) = std::fs::read(path) else { continue };
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert(
            "cjk".to_owned(),
            std::sync::Arc::new(egui::FontData::from_owned(bytes).tweak(egui::FontTweak {
                y_offset_factor,
                ..Default::default()
            })),
        );
        // 既定フォントの後ろに足す(ASCIIは既定の見た目を保ち、CJKだけ補完)
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            fonts.families.entry(family).or_default().push("cjk".to_owned());
        }
        ctx.set_fonts(fonts);
        return;
    }
    eprintln!("font: CJK対応フォントが見つからないため日本語が豆腐になります");
}

/// "AA:BB:CC:DD:EE:FF" → [u8; 6](区切りは ':' or '-')。
/// 起動し直すときの引数。全画面の切り替えに関わるものを除いて `extra` を足す
fn relaunch_args(orig: impl Iterator<Item = String>, extra: &[String]) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    let mut it = orig;
    while let Some(a) = it.next() {
        match a.as_str() {
            "--fullscreen" | "--vsync" | "--return-window" | "--photo-lat-high" => {}
            "--mac" | "--slot" | "--monitor-at" => { it.next(); }
            _ => args.push(a),
        }
    }
    args.extend(extra.iter().cloned());
    args
}

/// `--slot N`(設定ファイルの番号)。設定を読む前に要るので、引数の解釈より先に見る
fn slot_arg(mut args: impl Iterator<Item = String>) -> u32 {
    while let Some(a) = args.next() {
        if a == "--slot" {
            return args.next().and_then(|v| v.parse().ok())
                .filter(|v| *v < claim::MAX_SLOTS).unwrap_or(0);
        }
    }
    0
}

/// MAC を `--mac` に渡せる形にする(parse_mac の逆)
fn format_mac(m: &[u8; 6]) -> String {
    m.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

/// このアプリを起動し直す。元の引数から全画面の切り替えに関わるもの
/// (`--fullscreen` / `--vsync` / `--return-window` / `--mac 値`)を除き、`extra` を足す。
///
/// ★**元の引数は引き継ぐ。** `--board` などで起動していたら、戻った先でも同じ
///   相手に繋がっていないといけない。
pub fn relaunch(extra: &[String]) -> bool {
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("relaunch: 実行ファイルが分からない: {e}");
            return false;
        }
    };
    let args = relaunch_args(std::env::args().skip(1), extra);
    match std::process::Command::new(&exe).args(&args).spawn() {
        Ok(_) => true,
        Err(e) => {
            eprintln!("relaunch: 起動できない {}: {e}", exe.display());
            false
        }
    }
}

/// ノッチ・Dynamic Island・ホームインジケータの分だけ周囲を空ける(iOS)。
///
/// eframe は画面の端から端までを使わせるので、そのままだと操作パネルの
/// 1行目が Dynamic Island の下に潜る。先に置いたパネルほど外側に付くので、
/// **ほかのパネルより前に呼ぶ。** 余白は黒(管面の外側と同じ)。
fn safe_area_spacers(root: &mut egui::Ui) {
    let ctx = root.ctx().clone();
    let (full, safe) = (ctx.viewport_rect(), ctx.content_rect());
    let [top, bottom, left, right] = android_insets(&ctx).unwrap_or([
        safe.min.y - full.min.y,
        full.max.y - safe.max.y,
        safe.min.x - full.min.x,
        full.max.x - safe.max.x,
    ]);
    let sides = [
        (egui::Panel::top("safe-top"), top),
        (egui::Panel::bottom("safe-bottom"), bottom),
        (egui::Panel::left("safe-left"), left),
        (egui::Panel::right("safe-right"), right),
    ];
    for (panel, size) in sides {
        if size > 0.5 {
            panel
                .exact_size(size)
                .resizable(false)
                .show_separator_line(false)
                .frame(egui::Frame::NONE.fill(egui::Color32::BLACK))
                .show(root, |_| {});
        }
    }
}

/// Android の余白 [上, 下, 左, 右](pt)。
///
/// ★**egui-winit は Android の余白を egui に渡さない**(iOS だけ)。targetSdk 35
///   からはウィンドウがナビゲーションバーの下まで広がるので、何もしないと
///   操作パネルの下端がバーに潜る(Pixel 10 で確認)。
/// ★**NativeActivity の content rect は使えない。** 窓全体が返ってくる(余白 0)。
///   JNI で View の WindowInsets を読む。読むだけなら UI スレッド以外からでよい。
///   毎フレーム JNI を呼ぶのは無駄なので、0.5秒ごとに読み直す。
#[cfg(target_os = "android")]
fn android_insets(ctx: &egui::Context) -> Option<[f32; 4]> {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static CACHE: Mutex<Option<(Instant, [i32; 4])>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap();
    let px = match *cache {
        Some((at, px)) if at.elapsed() < Duration::from_millis(500) => px,
        _ => {
            let px = read_window_insets()?;
            *cache = Some((Instant::now(), px));
            px
        }
    };
    let ppp = ctx.pixels_per_point();
    Some(px.map(|v| v.max(0) as f32 / ppp))
}

/// `getWindow().getDecorView().getRootWindowInsets()` の各辺 [上, 下, 左, 右](px)
#[cfg(target_os = "android")]
fn read_window_insets() -> Option<[i32; 4]> {
    use jni::objects::JObject;
    let app = ANDROID_APP.get()?;
    let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr().cast()) }.ok()?;
    // android_main のスレッドは android-activity が接続済みなので、外されない
    let mut env = vm.attach_current_thread().ok()?;
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
    env.with_local_frame(8, |env| -> jni::errors::Result<Option<[i32; 4]>> {
        let window = env.call_method(&activity, "getWindow", "()Landroid/view/Window;", &[])?.l()?;
        let decor = env.call_method(&window, "getDecorView", "()Landroid/view/View;", &[])?.l()?;
        let insets = env
            .call_method(&decor, "getRootWindowInsets", "()Landroid/view/WindowInsets;", &[])?
            .l()?;
        if insets.is_null() {
            return Ok(None); // まだ窓に付いていない
        }
        let mut side = |name: &str| env.call_method(&insets, name, "()I", &[]).and_then(|v| v.i());
        Ok(Some([
            side("getSystemWindowInsetTop")?,
            side("getSystemWindowInsetBottom")?,
            side("getSystemWindowInsetLeft")?,
            side("getSystemWindowInsetRight")?,
        ]))
    })
    .ok()
    .flatten()
}

#[cfg(not(target_os = "android"))]
fn android_insets(_ctx: &egui::Context) -> Option<[f32; 4]> {
    None
}

/// 余白(content rect)を引くために持っておく。android_main が入れる
#[cfg(target_os = "android")]
static ANDROID_APP: std::sync::OnceLock<winit::platform::android::activity::AndroidApp> =
    std::sync::OnceLock::new();

/// 手入力のボードIP。前後の空白を落とし、IPv4 として読めるときだけ返す
fn valid_ipv4(s: &str) -> Option<String> {
    let s = s.trim();
    s.parse::<std::net::Ipv4Addr>().ok().map(|_| s.to_string())
}

fn parse_mac(s: &str) -> [u8; 6] {
    let parts: Vec<&str> = s.split([':', '-']).collect();
    assert_eq!(parts.len(), 6, "MAC must have 6 octets: {s}");
    let mut mac = [0u8; 6];
    for (i, p) in parts.iter().enumerate() {
        mac[i] = u8::from_str_radix(p, 16).expect("bad MAC octet");
    }
    mac
}

/// `Session::base_profile` の本体。低遅延全画面は Session を作らないので、
/// 保存設定から同じ判定ができるよう切り出してある
fn base_profile_of(port: profiles::Port, key: &str, users: &[userprof::UserProfile])
    -> Option<&'static profiles::Profile>
{
    if let Some(u) = users.iter().find(|u| u.key == key) {
        return u.base_profile();
    }
    profiles::by_key(key).filter(|p| p.on_port(port))
}

/// デジタルRGB の色の方式。Viewer で選び直したもの(`palettes`、機種のキーごと)→
/// 自作のプロファイルに書いたもの → 組み込みの機種の既定 → 8色 の順
fn palette_of(port: profiles::Port, key: &str, users: &[userprof::UserProfile],
              chosen: &std::collections::BTreeMap<String, palette::Palette>) -> palette::Palette {
    let geo = profiles::geo_key(port, key);
    if let Some(p) = chosen.get(&geo) {
        return *p;
    }
    if let Some(p) = users.iter().find(|u| u.key == key).and_then(|u| u.palette) {
        return p;
    }
    base_profile_of(port, key, users).map_or_else(Default::default, |p| p.palette)
}

/// 音声の系統の呼び名(添字 = source)。映像の端子の呼び名に合わせる
const AUDIO_SRC_NAMES: [&str; audio::N_SOURCES] = ["15ピン", "21ピン", "S/PDIF", "RCA"];
/// 画面に並べる順。映像の端子の順(ビデオ=RCA / 21ピン / 15ピン)のあとに S/PDIF。
/// 端子ごとの表で既定のチェックが斜めに並ぶ
const AUDIO_SRC_ORDER: [u8; audio::N_SOURCES] = [3, 1, 0, 2];

/// `Session::regs_profile` の本体(同上)
fn regs_profile_of(port: profiles::Port, key: &str, users: &[userprof::UserProfile])
    -> Option<&'static profiles::Profile>
{
    profiles::regs_profile(port, base_profile_of(port, key, users))
}

/// UI を出さずに管面を `secs` 秒録画する(record.rs)。モードの追従と管面の決め方は、
/// 低遅延全画面と同じく Session に任せる
#[cfg(any(target_os = "macos", windows))]
fn run_record(mut session: Session, ctx: &egui::Context, opts: record::Opts, secs: u64)
    -> eframe::Result
{
    let fail = |e: String| -> ! {
        eprintln!("録画: {e}");
        std::process::exit(1)
    };
    if let Some(e) = &session.rx_error {
        fail(e.clone());
    }
    let path = opts.path.display().to_string();
    session.tick(ctx);
    let rec = record::Recorder::start(session.shared.clone(), opts).unwrap_or_else(|e| fail(e));
    let c = rec.counters.clone();
    session.recording = Some(rec);
    let t0 = std::time::Instant::now();
    let mut shown = 0;
    while t0.elapsed().as_secs() < secs && session.recording.is_some() {
        // 周回は低遅延全画面と同じ間隔(fullscreen.rs の TICK)。描き方は tick が渡す
        std::thread::sleep(std::time::Duration::from_millis(16));
        session.tick(ctx);
        if t0.elapsed().as_secs() > shown {
            shown = t0.elapsed().as_secs();
            println!("録画 {shown:4}s  {} 枚(黒 {})  捨てた {}  届かなかった {}  1枚の最長 {:.1}ms  音の最大 {}",
                c.written.load(Ordering::Relaxed), c.black.load(Ordering::Relaxed),
                c.dropped.load(Ordering::Relaxed), c.missing.load(Ordering::Relaxed),
                c.worst_us.swap(0, Ordering::Relaxed) as f32 / 1000.0,
                c.peak.swap(0, Ordering::Relaxed));
        }
    }
    // 途中で失敗していれば tick が片付けて、理由も出している
    let Some(rec) = session.recording.take() else { std::process::exit(1) };
    let len = rec.finish().unwrap_or_else(|e| fail(e));
    session.on_close();
    println!("OK: {path}  {len:.3} 秒  {} 枚(黒 {})  捨てた {}  届かなかった {}",
        c.written.load(Ordering::Relaxed), c.black.load(Ordering::Relaxed),
        c.dropped.load(Ordering::Relaxed), c.missing.load(Ordering::Relaxed));
    Ok(())
}

/// GUIなしで受信パイプラインだけ動かし、毎秒統計を出力する(検証・CI用)。
fn run_headless(
    port: u16,
    bind: String,
    subscribe_to: Option<String>,
    target_mac: Option<[u8; 6]>,
    secs: u64,
    decay: f32,
    interlace_decay: f32,
    audio: receiver::AudioOpts,
    dump_frame: Option<String>,
    dump_seq: Option<usize>,
    dot_a_milli: u32,
    jumbo: bool,
    bundle: bool,
) -> eframe::Result {
    let shared = Arc::new(receiver::Shared::default());
    shared.jumbo_want.store(jumbo, std::sync::atomic::Ordering::Relaxed);
    shared.bundle_want.store(bundle, std::sync::atomic::Ordering::Relaxed);
    shared.native_correction.store(dot_a_milli, std::sync::atomic::Ordering::Relaxed);
    receiver::spawn(
        receiver::Config { port, bind: bind.clone(), subscribe_to, target_mac, decay, interlace_decay, audio },
        shared.clone(),
        || {},
    )
    .expect("UDP bind failed");
    for _ in 0..secs {
        std::thread::sleep(std::time::Duration::from_secs(1));
        let s = shared.stats.lock().unwrap().clone();
        let mode = shared.mode.lock().unwrap().clone();
        let dims = mode
            .map(|m| format!("{}x{}", m.hactive, m.vactive))
            .unwrap_or_else(|| "no mode".into());
        println!(
            "{dims}  {:.1} fps  {:.1} Mbps  frames={} pkts={} lost={} qdrop={} orphan={} skipped={} udp/s={:.0} lines/s={:.0}",
            s.fps, s.mbps, s.frames, s.packets, s.lost_packets, s.queue_drops,
            s.orphan_lines, s.decode_skipped, s.dps, s.pps
        );
        // 音声。**枯渇の切り分け表示を GUI を開かずに読めるように。**
        if let Some(a) = shared.audio.lock().unwrap().clone() {
            let ms = |us: u64| us as f64 / 1000.0;
            let rate = a.device_rate.load(Ordering::Relaxed).max(1);
            let last = a.last_underrun_us.load(Ordering::Relaxed);
            println!(
                "   audio: buffered {} ms  out {:.1} ms  dev buf {}  pkts {}  underruns {}  gap max {:.1} ms  cb max {} f{}",
                a.buffered.load(Ordering::Relaxed) * 1000 / rate,
                ms(a.out_latency_us.load(Ordering::Relaxed)),
                a.dev_buffer_frames.load(Ordering::Relaxed),
                a.packets.load(Ordering::Relaxed),
                a.underruns.load(Ordering::Relaxed),
                ms(a.arrival_gap_max_us.load(Ordering::Relaxed)),
                a.cb_frames_max.load(Ordering::Relaxed),
                if last > 0 {
                    format!("  last {:.0}s前 無着 {:.0} ms",
                            ms(a.now_us() - last) / 1000.0,
                            ms(a.last_underrun_gap_us.load(Ordering::Relaxed)))
                } else { String::new() });
        }
        // 連続フレームを番号付きで落とす。**フレームごとに入れ替わる縞**のような
        // 「1枚では分からない」現象を追うのに要る(実際に必要になった)。
        if let (Some(path), Some(n)) = (dump_frame.as_ref(), dump_seq) {
            let mut last = 0u64;
            let mut got = 0usize;
            let t0 = std::time::Instant::now();
            while got < n && t0.elapsed() < std::time::Duration::from_secs(10) {
                let g = shared.frame_gen.load(Ordering::Acquire);
                if g == last {
                    std::thread::sleep(std::time::Duration::from_micros(500));
                    continue;
                }
                last = g;
                if let Some(f) = shared.latest_frame() {
                    let mut out = format!("P6\n{} {}\n255\n", f.width, f.height)
                        .into_bytes();
                    for px in f.rgba.chunks_exact(4) {
                        out.extend_from_slice(&px[..3]);
                    }
                    let _ = std::fs::write(format!("{path}.{got:04}.ppm"), &out);
                    got += 1;
                }
            }
            println!("   dump: {path}.0000..{:04}.ppm ({}枚)", got.saturating_sub(1), got);
            return Ok(());
        }
        // 完成フレームをそのままPPMへ落とす。**GUIを開かずに絵を確かめる唯一の手段。**
        // 「絵が出ない」を追うとき、組立・復調までは正しいのか、描画側なのかを
        // ここで切り分けられる(実際にこれで切り分けた)。
        if let Some(path) = dump_frame.as_ref() {
            if let Some(f) = shared.latest_frame() {
                let mut out = format!("P6\n{} {}\n255\n", f.width, f.height).into_bytes();
                for px in f.rgba.chunks_exact(4) {
                    out.extend_from_slice(&px[..3]);
                }
                if std::fs::write(path, &out).is_ok() {
                    let n = f.rgba.chunks_exact(4).filter(|p| p[0] | p[1] | p[2] != 0).count();
                    println!("   dump: {path} ({}x{}) 非黒画素 {}/{} = {:.1}%",
                             f.width, f.height, n, f.width * f.height,
                             n as f32 * 100.0 / (f.width * f.height) as f32);
                }
            }
        }
        // NTSC復調の状態。**GUIを開かずに確認できるようにしておく。**
        // この環境は画面収録の権限が無く、絵で確かめられないので数値で出す
        if s.ntsc_comb_step > 0 {
            println!("   NTSC復調: {}行ロック  コム間隔{}  位相差{:.0}°(180°が正常)",
                     s.ntsc_locked, s.ntsc_comb_step, s.ntsc_phase_deg);
            if s.ntsc_svideo {
                println!("   S端子(赤chのバーストで判定): コムは使わない/輝度は素通し");
            } else {
                println!("   3次元コム: {}行  動きと判定 {:.1}%  1フレーム前との位相ズレ {:.1}°  \
                          TBC {:.3}サンプル",
                         s.ntsc_lines_3d, 100.0 * s.ntsc_motion_frac,
                         s.ntsc_phase_drift_deg, s.ntsc_tbc_rms);
            }
        } else if s.ntsc_mono {
            println!("   NTSC: 白黒(バーストなし) 黒レベルのみ校正");
        }
        // 生産側がUIを待った時間。**GUIのときだけパケットが落ちる**を切り分ける
        if s.publish_wait_max_ms > 0.05 {
            println!("   フレーム差し替えのUI待ち: 合計{:.1}ms 最大{:.1}ms /区間",
                     s.publish_wait_ms, s.publish_wait_max_ms);
        }
        println!("   インタレース判定(測定): {}  未充填の行 {}",
                 if s.interlace_measured { "1フィールドずつ来ている(太らせ停止・減衰なし)" }
                 else { "プログレッシブ扱い(太らせ有効)" },
                 s.unfilled_rows);
        // 何も来ないときに、どの種別が届いていないかを出す。
        // ブロードキャストだけ届いてユニキャストが届かない、などが分かる
        if s.frames == 0 {
            let k: Vec<String> = ["LINE", "AUDIO", "MODE", "INFO", "CONFIG", "other"]
                .iter()
                .zip(shared.kind_counts.iter())
                .map(|(n, c)| format!("{n}={}", c.load(Ordering::Relaxed)))
                .collect();
            println!("   受信種別: {}", k.join(" "));
        }
    }
    let s = shared.stats.lock().unwrap().clone();
    shared.stop.store(true, Ordering::Relaxed);
    if s.frames == 0 {
        eprintln!("FAIL: no frames received");
        std::process::exit(1);
    }
    println!("OK: {} frames, {} lost packets", s.frames, s.lost_packets);
    Ok(())
}

/// **新しいフレームが画面に出る間隔**の計測(vsync量子化の検出用)。
///
/// ★**描画にかかった時間ではない。** `refresh_texture` は新フレームが無ければ
///   即 return するので、ここに来るのは「中身が変わったpaint」だけ。だから
///   ボードが59.8fps送っているのにここが54.9Hzなら、**8%のフレームが表示されずに
///   置き換わっている**という意味になる。以前は "paint" と表示していて
///   「描画に18msかかっている」と読めてしまった。
///
/// present完了時刻そのものはwgpu経由では取れないため、この間隔を代理指標にする
/// (FIFOではスワップチェーンのバックプレッシャでvsync周期に量子化される)。
/// CPU側で実際にかかった時間は `cpu_summary` に別に出す。
struct PaceMeter {
    last_paint: Option<std::time::Instant>,
    intervals_ms: std::collections::VecDeque<f32>,
    last_log: std::time::Instant,
    summary: String,
    /// ★**間隔と処理時間は別物。** 上の intervals_ms は「新フレームが画面に出る
    ///   間隔」で、FIFOのvsync待ちを含む。こちらはCPU側で実際にかかった時間で、
    ///   間隔が伸びたときに「我々が遅いのか、待たされているのか」を分ける。
    ui_ms: std::collections::VecDeque<f32>,
    upload_ms: std::collections::VecDeque<f32>,
    cpu_summary: String,
    /// ★**描画そのものの回数。** 新フレームの有無に関わらず数える。
    ///   これが60Hz出ているのに新フレーム間隔が54Hzなら「描画は回っているが
    ///   フレームが置き換わっている」、こちらも54Hzなら「描画が回っていない」。
    ui_calls: u32,
    ui_rate_hz: f32,
    ui_since: std::time::Instant,
    /// 表示できた新フレームのレート[Hz]。受信レートと並べて出す
    pub new_frame_hz: f32,
    /// ボードとの往復時間の1行(rtt.rs)。毎秒のログに並べる
    pub rtt_line: Option<String>,
}

impl PaceMeter {
    fn new() -> Self {
        Self {
            last_paint: None,
            intervals_ms: std::collections::VecDeque::with_capacity(256),
            last_log: std::time::Instant::now(),
            summary: String::new(),
            ui_ms: std::collections::VecDeque::with_capacity(256),
            upload_ms: std::collections::VecDeque::with_capacity(256),
            cpu_summary: String::new(),
            ui_calls: 0,
            ui_rate_hz: 0.0,
            ui_since: std::time::Instant::now(),
            new_frame_hz: 0.0,
            rtt_line: None,
        }
    }

    fn note_upload(&mut self, d: std::time::Duration) {
        if self.upload_ms.len() >= 256 { self.upload_ms.pop_front(); }
        self.upload_ms.push_back(d.as_secs_f32() * 1000.0);
    }

    fn note_ui(&mut self, d: std::time::Duration) {
        if self.ui_ms.len() >= 256 { self.ui_ms.pop_front(); }
        self.ui_ms.push_back(d.as_secs_f32() * 1000.0);
        self.ui_calls += 1;
        let el = self.ui_since.elapsed().as_secs_f32();
        if el >= 1.0 {
            self.ui_rate_hz = self.ui_calls as f32 / el;
            self.ui_calls = 0;
            self.ui_since = std::time::Instant::now();
        }
        let f = |v: &std::collections::VecDeque<f32>| -> (f32, f32) {
            if v.is_empty() { return (0.0, 0.0); }
            let n = v.len() as f32;
            let mean = v.iter().sum::<f32>() / n;
            let max = v.iter().cloned().fold(0.0f32, f32::max);
            (mean, max)
        };
        let (um, ux) = f(&self.ui_ms);
        let (tm, tx) = f(&self.upload_ms);
        self.cpu_summary = format!(
            "描画 {:.1}Hz / CPU: UI {um:.2}ms(最大{ux:.2}) 転送 {tm:.2}ms(最大{tx:.2})",
            self.ui_rate_hz);
    }

    /// 直近の窓を空にする(診断の「リセット」)。最大値が古い引っかかりを
    /// 引きずらないように
    fn clear(&mut self) {
        self.intervals_ms.clear();
        self.ui_ms.clear();
        self.upload_ms.clear();
    }

    /// 新フレームを受け取った(= 中身が変わるpaint)
    fn on_new_frame(&mut self) {
        let now = std::time::Instant::now();
        if let Some(prev) = self.last_paint {
            let ms = prev.elapsed().as_secs_f32() * 1000.0;
            if self.intervals_ms.len() >= 256 {
                self.intervals_ms.pop_front();
            }
            self.intervals_ms.push_back(ms);
        }
        self.last_paint = Some(now);
        if self.last_log.elapsed().as_secs_f32() >= 1.0 && !self.intervals_ms.is_empty() {
            let n = self.intervals_ms.len() as f32;
            let mean = self.intervals_ms.iter().sum::<f32>() / n;
            let var = self.intervals_ms.iter().map(|x| (x - mean) * (x - mean)).sum::<f32>() / n;
            self.new_frame_hz = 1000.0 / mean;
            self.summary = format!(
                "新フレーム間隔 {:.2}ms σ{:.2} → {:.2}Hz",
                mean,
                var.sqrt(),
                self.new_frame_hz
            );
            // ★CPU側の内訳も一緒に出す。パネルはマウスを止めないと読めないので、
            //   「マウスを動かしている最中」の数字はログでしか取れない
            //   (実機で「ウィンドウ上でマウスを動かすとレートが下がる」を追うのに要った)
            eprintln!("pace: {} | {}", self.summary, self.cpu_summary);
            if let Some(l) = &self.rtt_line {
                eprintln!("{l}");
            }
            self.last_log = std::time::Instant::now();
        }
    }
}

/// pll_divide と位相を自動で決める処理の進行状態。
///
/// 原理は host/python/retrocastx/pll_tune.py の autotune と同じ。要点だけ:
/// 「近傍で鋭さが最大の点」を探す方法は有理倍に騙される(1.5倍は位相ロックする
/// 有理比なので本物の局所ピークに見える)。そこで、まず上限まで意図的に過剰
/// サンプルしてスペクトル占有率から倍率を割り出し、そこから8の倍数で±7%だけ
/// 局所探索して詰める。最後に位相を振る。
///
/// ## 簡易(Quick)とフル(Full)
///
/// 上のフルスキャンは**探索範囲が広すぎる**。プロファイルを選んでいるなら
/// pll_divide は「水晶÷分周 ÷ fH が整数」を満たす数点しか取り得ないので、
/// その数点だけを見ればよい(例: X68000の31.5kHzなら htotal 1104/736/552/368)。
///
/// **機種固有の分岐は一切書かない。** 候補は `profiles::scan_candidates` が
/// プロファイルの水晶/分周表と fH から作るので、機種を足すときは
/// `profiles.rs` の表を書けばここは触らなくてよい。
///
/// ### 何で1:1を判定するか — 位相感度
///
/// 使うのは**位相感度**。1ドット=1サンプルなら、位相を半ドット動かせば全サンプルが
/// ドットの中央から境目へ移るので鮮鋭度が大きく落ちる。過剰サンプルだと、位相を
/// 動かしても「一部のサンプルが境目に来る」状態が入れ替わるだけなので変化が小さい。
/// **同じ pll_divide での比**なので、絵の内容にも入力の帯域にも依存しない。
///
/// ★**スペクトル占有率で1:1を判定してはいけない。** 一度これで実装して外した。
///   占有率は「1:1ならスペクトルがNyquistまで埋まる」を前提にするが、入力の
///   アナログ帯域がドットレートに対して足りていない機種ではその前提が崩れる。
///   X68000の768x512(34.776MHz)がまさにそれで、1ドットが白の64%までしか
///   立たない。正解の1104で測っても占有率は0.7程度しか出ないので、
///   `1104 × 0.7 = 773` から「736だ」と誤って1段降りた(実機で発生)。
///   1.0倍と1.5倍を占有率で見分けるのは、この機種では原理的に無理。
///
///   占有率にも使い道はあって、`est = 設定値 × 占有率 = 真のhtotal × 帯域率`
///   なので **真の htotal の下限**になる(帯域率 ≤ 1 だから)。下限としてなら
///   信用できるので、枝刈りと最後のフォールバックにだけ使う。
///
/// ### 選び方
///
/// **全候補の位相感度を測ってから、いちばん感度が強い(最悪÷最良がいちばん小さい)
/// 点を採る。** どれもしきい値を下回らなければ判別できていないので、いちばん
/// 大きい候補に倒す。大きい側は整数倍の過剰サンプルで眠くなるだけだが、小さい側は
/// ドットを飛ばして絵が壊れる。非対称なので迷ったら上。この経路に来るのはたいてい、
/// そのモードが1:1にできない(TVPの下限12MHzで整数倍を強いられている)場合。
///
/// ★**「感度が立った最初の候補で止まり、降りる先を占有率で枝刈りする」形は
///   実機で外した**(2026-09-04、31.5kHz の 512x512 で 1104 のまま動かなかった。
///   降下が一度も起きていなかった)。枝刈りの根拠は「est = 設定値 × 占有率 は
///   真の htotal の下限」だったが成り立っていなかった。真値 736 を 1104 で測った
///   ときの占有率の理論上の上限は 736/1104 = 0.667 なのに実測は 0.716 出た
///   (99%エネルギーの裾がノイズを拾う)。下限として使えない量で枝刈りしていた
///   ので、正解が候補から消えていた。
///
///   判定材料の側は十分な差が出ていた。実測(31.5kHz 512x512、真値736):
///
/// ```text
///     pll 1104  最良 160.25  最悪 156.58  → 98%   1.5倍オーバーサンプル
///     pll  736  最良 377.11  最悪 200.92  → 53%   ★1:1
///     pll  552  最良 406.15  最悪 351.23  → 87%
/// ```
///
///   **鮮鋭度の絶対値では選べない**ことにも注意(552 の最良 406 は 736 の 377 より
///   大きい)。見るのは同じ設定内での比。`quick_pick` の試験でこの値を固定してある。
///
/// ### 結果には内訳を出す
///
/// 「pll_div 1104 / 位相 0 で完了(要確認: 最悪の位相は 98%)」だけでは、候補を1つ
/// しか測っていないのか、全部測って選べなかったのかが分からない。上の不具合の
/// 切り分けに手間をかけたので、候補ごとの位相感度を必ず並べる。
enum AutoPhase {
    Dots(dots::Scan),
    /// 上限まで過剰サンプルして占有率を測る
    Oversample,
    /// 8の倍数で局所探索(pll候補, 結果)
    Sweep { cands: Vec<u32>, i: usize, best: (u32, f32), med: Vec<f32> },
    /// 簡易: 候補を htotal の**大きい順**に、位相を8点振って「1:1かどうか」を見る。
    /// `k` は位相の点番号(位相 = k*4)
    QuickProbe { i: usize, k: u8, best: (u8, f32), worst: f32 },
    /// 位相を粗く振る
    PhaseCoarse { i: u8, best: (u8, f32), all: Vec<f32> },
    /// 位相を1刻みで詰める
    PhaseFine { list: Vec<u8>, i: usize, best: (u8, f32) },
}

/// スキャンの種類。**探索空間の広さだけが違う**。測り方(占有率と鮮鋭度)も
/// 位相の詰め方も同じ。
enum AutoMode {
    /// 簡易: プロファイルの水晶/分周が許すモードだけを見る。
    Quick {
        /// 網羅的に測るか。1 回目は「サクッと」(位相 4 点、はっきり 1:1 の候補で
        /// 止める、位相の詰めは 2 刻み)。同じモードで続けて押されたら網羅
        /// (全候補を位相 8 点、詰めは 1 刻み)。`THOROUGH_WITHIN`
        thorough: bool,
        /// 測る順番。htotal の**降順**で、設定値(pll_divide)の重複は除いてある。
        /// 設定値が同じ点は測っても区別できないので1回で済ませる
        ladder: Vec<profiles::ScanPoint>,
        /// 候補ごとの (最良位相, その鮮鋭度, 最悪の鮮鋭度)。測った順に積む。
        /// 全候補を測り終えたら、位相感度(最悪÷最良)がいちばん小さい点を採る
        probes: Vec<(u8, f32, f32)>,
    },
    /// フル: プロファイルを使わず、絵のスペクトルだけから範囲を割り出して
    /// 8刻みで舐める。プロファイルに無いモードや、未知の機種で使う
    Full,
    /// 位相だけ: pll_divide が規格で決まっているコンポーネント用。
    ///
    /// ★**pll_divide は動かせないが、位相は効く。** BT.601 の 13.5MHz で取ると、
    ///   横 640 ドットの PS2 は1ドット=1サンプルになる。位相がドットの境目に
    ///   来ると全部の縦線が隣と半々に混ざる。実測(2026-11-23、PS2 の文字画面、
    ///   輪郭の段差の上位0.1%): 位相 16(それまでの既定)で 108、7〜9 で 175。
    ///   既定がちょうど最悪の点だった
    PhaseOnly,
}

struct AutoTune {
    mode: AutoMode,
    phase: AutoPhase,
    /// この時刻まではボードの反映待ち
    wait_until: std::time::Instant,
    /// 待ち開始時点の測定回数。これより進んだ測定だけを採用する
    base_n: u64,
    /// 経過表示
    note: String,
    /// 最悪の位相(参考表示用)
    worst: f32,
    /// 半分にして測り直した回数
    attempt: u8,
    /// 簡易スキャンで選んだ点のオーバーサンプル倍率。
    /// **1より大きいなら位相感度が弱いのが正常**なので、最後の判定に使う
    over: u32,
    /// 簡易スキャンの判定の内訳(例 "1104→98% 736→53% 552→87%")。
    /// **結果だけだと外したときに切り分けられない。** 実機で1度そうなった
    report: String,
}

/// 位相を振っても鮮鋭度が変わらない(最悪÷最良がこれより大きい)なら、まだ
/// 1ドットが複数サンプルに広がっている = 過剰サンプル、と判定する。
///
/// 0.85 はフルスキャン側で実機から決めた値(15kHz帯で 0.95 = ほぼ変わらない、が
/// 過剰サンプルの実測)。簡易スキャンが1段降りるかどうかもこの1つの数字で決まる。
const PHASE_SENSITIVE: f32 = 0.85;

/// 設定を送ってから、何回目の測定から採るか。
///
/// ★**実測(2026-12-08、X68000 31kHz、測定は約 70ms ごと):** 位相も PLL も、
///   送ってから 2〜3 回目の測定で新しい値に変わり、その後は ±1% で動かない。
///   1 回目は前の絵、2 回目は前の絵か混ざった絵のことがある(位相 20 を送った
///   あと 2 回目まで位相 16 の値だった)。4 回目なら必ず新しい絵。以前は時間で
///   0.6 秒待っていたが、実際に効くのは 0.15〜0.2 秒だった
const AUTO_SKIP_MEAS: u64 = 4;

/// 簡易スキャンで、ここまで位相が効けば 1:1 とみなして下の候補を測らずに止める
/// (最悪の位相 ÷ 最良の位相)。
///
/// 候補は htotal の大きい順に測るので、それより上の候補は過剰サンプル(位相が
/// 効かない)と確かめてある。下の候補はドットを飛ばす側なので、測らなくてよい。
/// 判定(`PHASE_SENSITIVE` 0.85)より厳しくして、はっきり効いたときだけ止める。
/// 実測(31.5kHz 512x512): 1104→87% / 736→51% / 552→84%
const QUICK_STOP: f32 = 0.65;

/// 同じモードで続けてスキャンを押したら、網羅的に測る(前回の結果が
/// 気に入らなかったとみなす)。前回の簡易スキャンが終わってからこの時間内なら
/// 「続けて」。長いと、しばらく後に別の画面で合わせ直したいだけのときも網羅に
/// なってしまう
const THOROUGH_WITHIN: std::time::Duration = std::time::Duration::from_secs(10);

/// 信号の有無を測る間隔。ボードは fH を1秒ごとに測り直すので、それより長くして
/// 2回の読みが必ず別の測定窓になるようにする(`watch_signal`)
const SIGNAL_POLL: std::time::Duration = std::time::Duration::from_millis(2200);

/// 2回の fH の差がこれ以内なら「収束している」= 信号あり[Hz]。
/// 本物は ±1Hz で動かず、未接続は数百Hz単位で漂う(docs/design-notes.md の実測)
const SIGNAL_FH_TOL_HZ: u32 = 4;

/// 端子を替えてから TVP の fH が落ち着くまで(docs/composite-video-plan.md の実測で
/// 約3秒)。その間に届く MODE は前の端子のものなので、帯域を追わない。
/// fH を1秒窓で測る古いゲートウェアのときだけ使う(`select_input`)
const PORT_SETTLE: std::time::Duration = std::time::Duration::from_millis(3500);

/// 端子に信号が来ているか
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sig {
    Yes,
    No,
    /// いまは測れないが、最後に選んでいたときは信号があった
    Seen,
    /// 測れない(選んでいないアナログ端子、ボードの応答待ち)
    Unknown,
}

impl Sig {
    /// 塗りつぶすか(測れた)、輪だけか(測れない)
    fn filled(self) -> bool {
        matches!(self, Sig::Yes | Sig::No)
    }

    fn color(self) -> egui::Color32 {
        match self {
            Sig::Yes | Sig::Seen => theme::OK,
            Sig::No | Sig::Unknown => egui::Color32::from_gray(90),
        }
    }

    fn hint(self, port: profiles::Port) -> String {
        let s = match self {
            Sig::Yes => "信号あり",
            Sig::No => "信号なし",
            Sig::Seen => "最後に選んでいたときは信号がありました。\n\
                          いまは測れません(この端子の同期は TVP を通してしか見えず、\n\
                          TVP は1系統ずつしか見られない)",
            Sig::Unknown if port == profiles::Port::Digital => "確認中",
            Sig::Unknown => "選んでいない端子は測れません(この端子の同期は TVP を通してしか\n\
                             見えず、TVP は1系統ずつしか見られない)。一度選ぶと覚えます",
        };
        format!("入力{} {}: {s}", port.number(), port.jack())
    }
}

/// MHz の入力欄1つ。(確定した値が変わったか, Enter で確定したか)。
/// 打っている途中の値は `v` に入れない
fn mhz_field(ui: &mut egui::Ui, v: &mut f64) -> (bool, bool) {
    let r = ui.add(egui::DragValue::new(v)
        .range(0.0..=400.0).speed(0.001).min_decimals(3).max_decimals(5)
        .suffix(" MHz").update_while_editing(false));
    (r.changed(), r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
}

/// 「同期の調整」のドットクロックの欄(`dot_clock_ui`)の状態
#[derive(Default)]
struct DotClkUi {
    /// どの機種・端子で入力した値か。替わったら捨てる
    owner: String,
    /// 入力したドットクロック[MHz]。None なら、いまの PLL から逆算した値を出す
    draft: Option<f64>,
    /// 分周(水晶 = ドットクロック × 分周)
    div: u32,
    /// `draft` を適用したときの PLL。ほかの操作で PLL が動いたら `draft` を捨てる
    applied: Option<i32>,
}

/// 大きさの一覧(cleanout::PRESET_GROUPS)から選ぶ欄。配信窓と録画で使う
fn size_combo(ui: &mut egui::Ui, id: &str, size: &mut [f32; 2]) -> egui::Response {
    egui::ComboBox::from_id_salt(id)
        .width(110.0)
        // 見出し込みで全部が一度に見える高さにする(既定だと縦長が切れる)
        .height(f32::INFINITY)
        .selected_text(format!("{:.0}x{:.0}", size[0], size[1]))
        .show_ui(ui, |ui| {
            for (group, items) in cleanout::PRESET_GROUPS {
                // 「── 4:3 横長 ──────」の形の見出し
                ui.horizontal(|ui| {
                    let stroke = ui.visuals().widgets.noninteractive.bg_stroke;
                    let (r, _) = ui.allocate_exact_size(
                        egui::vec2(8.0, ui.text_style_height(&egui::TextStyle::Small)),
                        egui::Sense::hover());
                    ui.painter().hline(r.x_range(), r.center().y, stroke);
                    ui.label(egui::RichText::new(*group).small().weak());
                    ui.add(egui::Separator::default().horizontal());
                });
                for (label, s) in *items {
                    ui.selectable_value(size, *s, *label);
                }
            }
        })
        .response
}

/// 映像と `size` の縦横の向きが逆のとき、黒い帯が出ることと、揃えるボタンを出す。
/// 「回転」は映像の向きだけを変え、窓と動画の大きさは変えないので気付きにくい。
/// 勝手には変えない(OBS に置いたソースの大きさが動く)
fn direction_hint(ui: &mut egui::Ui, aspect: egui::Vec2, what: &str, size: &mut [f32; 2]) {
    let Some(to) = cleanout::matching_size(aspect, *size) else { return };
    let (video, now, bars) = if to[1] > to[0] { ("縦長", "横長", "左右") } else { ("横長", "縦長", "上下") };
    ui.label(egui::RichText::new(format!("映像は{video}、{what}は{now}なので、{bars}に黒い帯が出ます"))
        .size(11.5).color(theme::AMBER));
    if ui.button(format!("{video}の {:.0}x{:.0} にする", to[0], to[1])).clicked() {
        *size = to;
    }
}

/// 開いているダイアログで場所が決まったら、すること
enum FileJob {
    /// タイミングチャートの保存。`size` は SVG の大きさ
    SaveTiming { svg: String, png: bool, size: egui::Vec2 },
    /// 機種のプロファイルの書き出し(押したときの値)
    ExportProfile(userprof::UserProfile),
    /// 機種のプロファイルの取り込み
    ImportProfile,
    /// 録画の保存先のフォルダ
    #[cfg(any(target_os = "macos", windows))]
    RecordDir,
}

/// タイミングチャートの変換と書き込み。フォントの読み込みや保存先の速さしだいで
/// 時間がかかるので、画面を止めないよう別スレッドでする
struct TimingSave {
    path: std::path::PathBuf,
    thread: Option<std::thread::JoinHandle<Result<(), String>>>,
}

impl TimingSave {
    fn start(ctx: &egui::Context, path: std::path::PathBuf, svg: String, png: bool, size: egui::Vec2) -> Self {
        let (ctx, to) = (ctx.clone(), path.clone());
        let thread = std::thread::spawn(move || {
            let t0 = std::time::Instant::now();
            let bytes = if png { timing::svg_to_png(&svg, size.x, size.y, 2.0) } else { Some(svg.into_bytes()) };
            let t1 = std::time::Instant::now();
            let res = match bytes {
                Some(b) => std::fs::write(&to, b).map_err(|e| e.to_string()),
                None => Err("PNG に変換できませんでした".to_string()),
            };
            eprintln!("タイミングチャートの保存: 変換 {:.0}ms / 書き込み {:.0}ms",
                      (t1 - t0).as_secs_f64() * 1000.0, t1.elapsed().as_secs_f64() * 1000.0);
            ctx.request_repaint();
            res
        });
        Self { path, thread: Some(thread) }
    }

    /// 終わっていたら結果を返す
    fn poll(&mut self) -> Option<Result<(), String>> {
        let t = self.thread.take_if(|t| t.is_finished())?;
        Some(t.join().unwrap_or_else(|_| Err("保存の処理が途中で止まりました".into())))
    }
}

/// 保存の途中で窓を閉じても、書きかけのファイルを残さない
impl Drop for TimingSave {
    fn drop(&mut self) {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// 自分用の機種の欄(`profile_files_ui`)の状態
#[derive(Default)]
struct ProfUi {
    /// 新しい機種の名前の入力中(欄を開いているとき Some)
    new_name: Option<String>,
    /// 名前の欄を開いた直後(1回だけ、見える所まで送って入力できるようにする)
    new_name_show: bool,
    /// 機種の削除の確認中
    confirm_delete: bool,
    /// 取り込もうとして、同じ名前の機種があったもの
    import_pending: Option<userprof::UserProfile>,
    /// 名前の変更中(入力中の名前)
    renaming: Option<String>,
    /// 機種一覧の「＋ 追加」を開いている
    add_open: bool,
}

/// 機種のページの画面モード1行
#[derive(Clone, Debug)]
pub(crate) struct ModeRow {
    /// 管面のキー(帯域 × 垂直周波数、NTSC は `MON_KEY_NTSC`)
    pub(crate) mon_key: u32,
    /// PLL のキー(帯域 × 垂直周波数)
    pub(crate) pll_key: u32,
    /// このキーにまとまる既知のモードの名前(一覧に無いモードは空)
    pub(crate) names: Vec<&'static str>,
    /// まとまったモードがどれも確かめてあるか
    pub(crate) verified: bool,
    /// 機種のモード表にあるか
    pub(crate) known: bool,
    /// いま映っているモードか
    pub(crate) current: bool,
    /// 自分用の機種のファイルに値があるか
    pub(crate) in_file: bool,
    pub(crate) state: RowState,
}

/// 画面モードの状態(機種のページ)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowState {
    /// 合わせていない。この機種の既定(組み込みの初期値、自分用の機種ならファイルの値)で映る
    Default,
    /// このモードで合わせた値がある
    Custom,
    /// このモードの値は無いが、以前の版で帯域ごとに合わせた値で映る
    CustomBand,
}

impl RowState {
    pub(crate) fn text(self) -> &'static str {
        match self {
            RowState::Default => "既定",
            RowState::Custom => "カスタム(合わせた値)",
            RowState::CustomBand => "カスタム(以前の版で帯域ごとに合わせた値)",
        }
    }

    pub(crate) fn badge(self) -> &'static str {
        match self {
            RowState::Default => "既定",
            RowState::Custom => "カスタム",
            RowState::CustomBand => "カスタム(帯域)",
        }
    }

    pub(crate) fn color(self) -> egui::Color32 {
        match self {
            RowState::Default => egui::Color32::from_rgb(0x8A, 0x9A, 0x99),
            RowState::Custom => theme::ACCENT,
            RowState::CustomBand => theme::AMBER,
        }
    }

    pub(crate) fn reset_hint(self) -> &'static str {
        match self {
            RowState::CustomBand =>
                "以前の版で帯域ごとに合わせた値を消して、既定に戻します。\n\
                 同じ帯域の、合わせていない他のモードも既定に戻ります",
            _ => "このモードで合わせた管面と PLL を消して、既定に戻します。\n\
                  帯域ごとの以前の値があればそれも消すので、同じ帯域の、\n\
                  合わせていない他のモードも既定に戻ります",
        }
    }
}

/// `watch_signal` の状態
#[derive(Default)]
struct SignalWatch {
    /// どの端子を測っているか。替わったら履歴を捨てる
    port: Option<profiles::Port>,
    next_at: Option<std::time::Instant>,
    /// 問い合わせを出したか(最初の1回は拾う答えが無い)
    asked: bool,
    /// 直近2回の TVP の fH[Hz]。古い順
    fh: [Option<u32>; 2],
    /// デジタルRGB の fH[Hz]
    drgb_fh: Option<u32>,
    /// D-SUB15 の生HSYNC の周波数[Hz]、直近2回。TVP を通らない経路を FPGA が
    /// 数えている(key 0x2A)ので、どの端子を選んでいても入力3を測れる
    raw_fh: [Option<u32>; 2],
    /// 端子ごとの、最後に選んでいたときの判定(測れない端子の表示に使う)
    last: std::collections::BTreeMap<profiles::Port, Sig>,
}

/// 2回の fH の読みから信号の有無を決める。未接続は漂い(SOG)、または 0(生HSYNC)
/// 機種 × キーの値をしまう(そのキーだけ)。
///
/// ★**帯域の既定へ写すのはやめた。** 写していたころは、合わせていないモードにも
///   同じ帯域の別のモードの値が効き、機種のページで「既定」と出ているのに実際は
///   別の値で映る、という食い違いが出た。行ごとに「既定 / カスタム」を出すには、
///   合わせた行だけが値を持つ必要がある
fn store_with_band<V: Copy>(map: &mut std::collections::BTreeMap<(String, u32), V>,
                            geo: &str, key: u32, v: V) {
    map.insert((geo.to_string(), key), v);
}

/// 機種の推定と、それを出したときの信号(端子, fH[Hz], ライン数)
type HeldEstimate = (profiles::Port, f64, u32, &'static profiles::Profile);

/// 機種を推定する。同じ信号の間は、最初に出した答えを変えない。
///
/// ★**毎回推定し直すと、fH が 1Hz 揺れるだけで答えが入れ替わる。** 24.39kHz
///   (SYSTEM24)は PC-9801 と FM TOWNS の水晶でほぼ同じ誤差で説明でき、少しずれると
///   どちらでも説明できない。「〜のようです」がころころ変わっていた(2026-12-24)
fn hold_estimate(held: &mut Option<HeldEstimate>, port: profiles::Port, fh: f64, vt: u32)
                 -> Option<&'static profiles::Profile> {
    // 1フレームのライン数を1本数え違えると fH は 1/424 = 0.24% ずれる(SYSTEM24 の
    // 録画では 24.33kHz と出ていた)。それより広く取る。近い別の信号(MSX と NTSC は
    // 0.22%)に替えたときは、信号が途切れたところで忘れる(`estimate_ui`)
    const SAME_FH: f64 = 3e-3;
    if let Some((p0, fh0, vt0, guess)) = *held {
        if p0 == port && vt0.abs_diff(vt) <= 2 && (fh / fh0 - 1.0).abs() <= SAME_FH {
            return Some(guess);
        }
    }
    let guess = profiles::estimate_vt(port, fh, vt).map(|(p, _)| p);
    *held = guess.map(|g| (port, fh, vt, g));
    guess
}

/// モード中の最大 `held` を更新する。`held` を超える値は `hold` の間続いてから、その間の
/// 最小だけ採る。まだ最大が無い(0)うちは、いまの値をそのまま返して覚える
fn grow_max(held: u32, cur: u32, pend: &mut Option<(u32, std::time::Instant)>,
            now: std::time::Instant, hold: std::time::Duration) -> u32 {
    if held == 0 || cur <= held {
        *pend = None;
        return held.max(cur);
    }
    let (low, since) = pend.map_or((cur, now), |(v, t)| (v.min(cur), t));
    if now.duration_since(since) >= hold {
        *pend = None;
        return low;
    }
    *pend = Some((low, since));
    held
}

/// `Session::watch_dot_width` の状態
#[derive(Default)]
struct DotWidth {
    /// 測っているモード(帯域, ライン数, 分周)。変わったら測り直す
    key: Option<(u32, u16, u16)>,
    /// 次に測るまでのフレーム数
    wait: u8,
    tracker: dots::Tracker,
    step: Option<u32>,
}

/// 機種 × キーの値を引く。帯域 × 垂直周波数の値が無ければ帯域だけの値。
/// 帯域だけの値は、垂直周波数で分ける前の版で合わせたもの(と、組が無い古い
/// ゲートウェアで合わせたもの)。それまでの設定を失わないために引く
fn lookup_with_band<V: Copy>(map: &std::collections::BTreeMap<(String, u32), V>,
                             geo: &str, key: u32) -> Option<V> {
    map.get(&(geo.to_string(), key))
        .or_else(|| map.get(&(geo.to_string(), geometry::key_band(key))))
        .copied()
}

#[cfg(test)]
mod band_fv_store_tests {
    use super::{lookup_with_band, store_with_band};
    use crate::geometry::band_fv_key;

    /// 55Hz と 60Hz を別に持つ。しまうのはそのキーだけで、帯域の値は作らない。
    /// 帯域だけの値(以前の版で合わせたもの)があれば、合わせていないモードで使う
    #[test]
    fn fv_keys_are_separate_and_band_values_are_legacy() {
        let mut map = std::collections::BTreeMap::new();
        let (k55, k60, k70) = (band_fv_key(31, 55), band_fv_key(31, 60), band_fv_key(31, 70));
        store_with_band(&mut map, "x68000", k55, 1);
        store_with_band(&mut map, "x68000", k60, 2);
        assert_eq!(lookup_with_band(&map, "x68000", k55), Some(1));
        assert_eq!(lookup_with_band(&map, "x68000", k60), Some(2));
        assert_eq!(lookup_with_band(&map, "x68000", k70), None, "帯域の値は作らない");
        map.insert(("x68000".to_string(), 31), 9);
        assert_eq!(lookup_with_band(&map, "x68000", k70), Some(9));
        assert_eq!(lookup_with_band(&map, "x68000", k55), Some(1));
        // 別の機種・別の帯域には漏れない
        assert_eq!(lookup_with_band(&map, "pc98", k55), None);
        assert_eq!(lookup_with_band(&map, "x68000", band_fv_key(24, 55)), None);
    }
}

fn sig_from_pair(fh: [Option<u32>; 2]) -> Sig {
    match fh {
        [Some(a), Some(b)] => {
            let in_range = |f: u32| (10_000..=80_000).contains(&f);
            if in_range(a) && in_range(b) && a.abs_diff(b) <= SIGNAL_FH_TOL_HZ {
                Sig::Yes
            } else {
                Sig::No
            }
        }
        _ => Sig::Unknown,
    }
}

/// コンポジット/S端子(YC8)の管面を `mon_bands` に置くキー。実在しない帯域番号
/// (帯域は kHz の値なので重ならない)。設定ファイルには `mon.1000` で残る。
use geometry::MON_KEY_NTSC;

/// コンポジット/S端子(YC8)の管面の初期値。ビデオデッキと同じ範囲(geometry.rs)
use geometry::MON_NTSC;

/// 全候補を測り終えたあと、どれを採るかを決める。返り値は (添字, その位相感度)。
///
/// 位相感度(最悪÷最良)がいちばん小さい = 1ドットが1サンプルに載っている点を採る。
/// どれも `PHASE_SENSITIVE` を下回らなければ判別できていないので、**いちばん
/// 大きい候補(添字0)** に倒す。大きい側は整数倍の過剰サンプルで眠くなるだけだが、
/// 小さい側はドットを飛ばして絵が壊れる。非対称なので迷ったら上。
///
/// `probes` は (最良位相, 最良の鮮鋭度, 最悪の鮮鋭度) を候補の順(htotal降順)に。
fn quick_pick(probes: &[(u8, f32, f32)]) -> (usize, f32) {
    let rel_of = |p: &(u8, f32, f32)| if p.1 > 0.0 { p.2 / p.1 } else { 1.0 };
    let (mut j, mut min_rel) = (0usize, f32::MAX);
    for (idx, p) in probes.iter().enumerate() {
        let r = rel_of(p);
        if r < min_rel {
            (j, min_rel) = (idx, r);
        }
    }
    if min_rel > PHASE_SENSITIVE {
        j = 0;
    }
    (j, min_rel)
}

/// 操作パネル(管面の上に重ねるサイドメニュー)の幅[point]
const PANEL_WIDTH: f32 = 360.0;
/// 操作パネルの地の不透明度。文字が読める範囲で、裏の映像がうっすら見える程度
const PANEL_OPACITY: f32 = 0.85;

const AUTO_PLL_MIN: u32 = 200;
const AUTO_PLL_MAX: u32 = 2304;

struct Session {
    shared: Arc<receiver::Shared>,
    /// 映像の端子ごとに鳴らす系統(bit n = source n)。無い端子は既定(斜め)
    audio_routes: std::collections::BTreeMap<profiles::Port, u8>,
    /// 系統ごとの音量(添字 = source)
    audio_gains: [f32; audio::N_SOURCES],
    /// いま鳴らしている系統(bit n = source n)。設定にも控える(低遅延全画面が使う)
    audio_mask: u8,
    /// 出力デバイス一覧(起動時に列挙。再列挙ボタンで更新)
    audio_devices: Vec<String>,
    /// UIで選択中のデバイス。None は「システム既定」
    audio_device_sel: Option<String>,
    /// 音声の溜め[ms]。小さいほど低遅延だが途切れやすい
    audio_buffer_ms: u32,
    /// 音量(0.0..1.5、1.0=原音)。ミュート時も値は保持してトグルで戻せるようにする
    audio_volume: f32,
    audio_muted: bool,
    /// 設定の保存(スライダー操作中に毎フレーム書かないよう、変更後に少し待って書く)
    settings_dirty: Option<std::time::Instant>,
    /// 画枠パラメータ(ボードへCONFIGで送る値)。モードごとに最適値が違うので、
    /// ビルドし直さずにここで追い込む。
    tune_vbp: i32,
    tune_hs_offset: i32,
    tune_pll_divide: i32,
    /// TVPのアナログ映像帯域。0=最大 / 15=最小(約95MHz)
    tune_video_bw: u8,
    /// 1ラインまるごと送る(非黒範囲の最適化を切る)。
    /// 全黒行の直後の数行で範囲判定が壊れて行が欠ける不具合の回避策。
    tune_full_line: bool,
    /// フレーム間引き。0=毎フレーム / 1=2フレームに1回 …
    /// 受信が追いつかない機械での保険。音声は間引かない
    tune_frame_skip: u8,
    /// 1行おきに送る(擬似インターレース、CONFIG 0x6B)。間引きと同じく、この
    /// Viewer の都合で決める値なので、ボードを掴むたびに書く。設定には保存しない
    tune_line_alt: bool,
    /// 間引きをフィールド単位にする(settings::Settings::frame_skip_fields)
    frame_skip_fields: bool,
    /// ジャンボフレームで受ける(settings::Settings::jumbo)。受信スレッドへは
    /// `Shared::jumbo_want` で渡す
    jumbo: bool,
    /// 複数のラインを1つの UDP にまとめて受ける(`Shared::bundle_want`)
    bundle: bool,
    /// ジャンボが届いていないことを、もう通知したか(`jumbo_notice`)
    jumbo_warned: bool,
    /// この PC の NIC のジャンボパケットの設定(Windows のみ。調べるまで None)
    jumbo_nic: Option<netcheck::Jumbo>,
    /// 「直す」を押したあとに調べ直す時刻(アダプタのリセットが終わるのを待つ)
    jumbo_nic_recheck_at: Option<std::time::Instant>,
    /// 「直す」の結果の知らせ
    jumbo_nic_msg: Option<String>,
    /// 最後に NIC を調べた時刻(調べられなかったときに2秒ごとに調べ直すため)
    jumbo_nic_tried_at: Option<std::time::Instant>,
    /// 「直す」を走らせているスレッドの結果(終わるまで None)
    jumbo_fix_done: Option<std::sync::Arc<std::sync::Mutex<Option<Result<(), String>>>>>,
    /// 走らせている(走らせた)のが有効にする方か(false = 元に戻す方)
    jumbo_fix_enable: bool,
    /// 受信か復調が間に合わないので間引きを自動で 1/2 にしている(auto_skip.rs)。
    /// 自動では戻さない。手で間引きを変えると外れる。設定には保存しない
    auto_skipped: Option<auto_skip::Reason>,
    auto_skip: auto_skip::Detector,
    /// コンポジットの3次元コム(settings::Settings::ntsc_comb3d)
    ntsc_comb3d: bool,
    /// 512 ドットの見分けと復元(settings::Settings::dots512)
    dots512: bool,
    /// いま描いているフレームの復元の格子
    frame_dots512: Option<dots512::Grid>,
    /// 1ドットが2サンプルか4サンプルか、画素から見分けた結果(`watch_dot_width`)
    dot_width: DotWidth,
    /// インターレースの出し方(settings::Settings::deint_mode)
    deint_mode: assembler::Deint,
    /// 補間の状況を計測帯にラインごとに出す / 映像の画素に色を重ねる(調査用)。
    /// ★**保存しない。** 映像に色が乗るので、入れたまま忘れて次に起動したとき
    /// 故障に見えないように
    deint_show_rows: bool,
    deint_tint: bool,
    /// 間引きを書いた相手のボード。**掴んだボードが変わったら書き直す**
    /// (apply_frame_skip)。ボードが落ちたら外す(電源で 0 に戻るため)
    skip_applied_to: Option<[u8; 6]>,
    /// 送出範囲の固定を書いた相手と値(apply_send_window)
    win_applied: Option<([u8; 6], (u32, u32))>,
    /// 映像の出どころ(0x3A、TVP / デジタルRGB)を書いた相手と値(apply_video_src)
    vsrc_applied: Option<([u8; 6], u32)>,
    /// ボードから読み戻した間引きの値(CONFIG 0x35 の生値)。対モード(bit4)に
    /// 対応していないゲートウェアは bit4 を返さないので、その判別に使う
    board_frame_skip: Option<u32>,
    /// 復調を止めて生のYを見る(切り分け用。設定には保存しない)
    raw_view: bool,
    /// 表示するフィールド 0=織り込み / 1=偶数 / 2=奇数(同上)
    field_view: u8,
    /// 見た目の調整(彩度・明るさ・コントラスト・色相)。設定に保存する
    adjust: ntsc::Adjust,
    /// 管面の幾何に使う vtotal(スロット数)を平滑した値。**整数のまま使わない。**
    ///
    /// ★インターレースは 262.5 ライン/フィールドなので、ボードが測る vtotal は
    ///   262 と 263 を交互に返すのが正常。瞬間値を幾何に使うと縦のスケールが
    ///   フレームごとに 0.38% 変わり、絵が上下に震える(実機で「横線の縦位置が
    ///   フレームごとに動いて二重線に見える」形で出た。片フィールド表示でも
    ///   残ったので、織り込みではなく幾何側だと切り分けられた)。
    /// (描画中に更新するので Cell。paint_tube を &mut self にすると波及が大きい)
    vtotal_smooth: std::cell::Cell<f32>,
    /// 前回 vtotal_smooth を更新した時刻。平滑の時定数を**時間で**決めるのに使う。
    /// フレーム数で決めると、MODEが1秒に1〜2回しか来ないのに60Hzで回るせいで
    /// 収束しきってしまい、平均されずに追従する(実機で縦が数ピクセル伸び縮みした)
    vtotal_last_t: std::cell::Cell<Option<std::time::Instant>>,
    /// 平滑をリセットする判定用。モードが変わったら追従を待たずに飛ばす
    vtotal_mode_id: std::cell::Cell<u16>,
    /// 直近で入力設定を書き込んだソース(ラベル, 件数, 自動か)。パネルの確認表示用。
    /// 一時通知(スナックバー)
    toasts: toast::Toasts,
    /// 開いている保存・読み込みのダイアログ(`poll_file_dialog`)。一度に1つだけ
    file_dialog: Option<(userprof::PathPick, FileJob)>,
    /// 別スレッドで書いているタイミングチャート
    timing_saves: Vec<TimingSave>,
    /// 入力設定を送り済みのボード(MAC)。ボードが消えたら None に戻すので、
    /// 掴み直すたび・電源を入れ直すたびに1回送る(`apply_input_regs_on_connect`)
    input_regs_applied: Option<[u8; 6]>,
    /// 機種ごとに、ユーザーが Viewer で変えた入力設定(settings.rs の reg_overrides)
    reg_overrides: std::collections::BTreeMap<(String, u16), u32>,
    /// いまの端子で選んでいる機種のキー(組み込みは profiles::PROFILES の key、
    /// ユーザーの機種は `u:…`)。空文字は「汎用」。
    /// pll_divide を絵の内容ではなく fH とドットクロック候補から決めるのに使う。
    /// **`port_profiles[input_port]` の写し**で、書き換えは `select_input` だけが行う
    loupe: loupe::Loupe,
    gain_options: gain_calib::Options,
    gain_sweep: gain_hist::Sweep,
    gain_run: Option<gain_calib::Run>,
    gain_message: String,
    source_profile: String,
    /// 選んでいる入力端子
    input_port: profiles::Port,
    /// 端子ごとに選んでいる機種。端子を切り替えて戻ると前の機種に戻る
    port_profiles: std::collections::BTreeMap<profiles::Port, String>,
    /// ボードごとの端子と機種(settings.rs の board_inputs)。いま掴んでいるボードの
    /// 分は `input_port` / `port_profiles` が正で、ボードを替えるときと保存時に写す
    board_inputs: std::collections::BTreeMap<[u8; 6], settings::BoardInput>,
    /// `input_port` / `port_profiles` がどのボードの値か(`follow_board_input`)
    input_owner: Option<[u8; 6]>,
    /// `userprof` のフォルダから読んだ機種
    user_profiles: Vec<userprof::UserProfile>,
    /// 自分用の機種の欄の状態
    prof_ui: ProfUi,
    dotclk_ui: DotClkUi,
    /// いまの端子に信号が来ているかの判定(`watch_signal`)
    signal: SignalWatch,
    tune_phase: u8,
    /// 送信したがまだボードの応答で確認できていない値(key → (値, 送信時刻))。
    /// 応答が返るまでは自分の値を優先し、押した瞬間に元へ戻って見えるのを防ぐ。
    tune_pending: std::collections::HashMap<u16, (u32, std::time::Instant)>,
    /// 次に現在値を問い合わせる時刻。全キーが揃うまで繰り返す
    tune_get_at: Option<std::time::Instant>,
    /// 「ボード」欄の編集中テキスト。**ボードの値を直接いじらない** ─
    /// 1文字打つたびにCONFIGが飛ぶと、打ちかけの名前が基板に載る。
    /// None は「まだ編集を始めていない(ボードの値をそのまま出す)」。
    ident_name_edit: Option<String>,
    ident_ip_edit: Option<String>,
    /// 個体設定を最後に問い合わせた時刻。ボードを選び直したら取り直す
    ident_get_at: Option<std::time::Instant>,
    /// いま個体設定を読み込んであるボードのMAC。切り替えを検知する
    ident_for: Option<[u8; 6]>,
    /// 最後に見たボード側の値。**これが変わったら編集欄を捨てる。**
    /// SETの応答が返るとボードの値が変わるので、編集欄に古いテキストが
    /// 残っていると「適用/戻す」が出たままになり、押すと古い名前が飛ぶ。
    ident_name_seen: Option<String>,
    ident_ip_seen: Option<u32>,
    /// ボードの現在値を取り込み済みか。起動時に1回だけ合わせる
    tune_synced: bool,
    /// TVPの細ゲイン(レジスタ08h/09h/0Ah)。ゲイン = 1 + N/256。
    /// **基板ごとに違う**ので手で詰められるようにする。値はボードから読み戻す。
    tune_gain_r: i32,
    /// SOGスライス閾値(レジスタ10h bit[7:3]、5bit)。**同期をどの高さで切るか。**
    /// 低すぎると暗い映像を同期と誤認して垂直検出が壊れる。映像源ごとに違うので
    /// 絵を見ながら振れるようにする。値はボードから読み戻す。
    tune_sog_thresh: i32,
    /// 同期処理制御(レジスタ22h)。bit0=VS Bypass / bit1=VS Select。
    /// 既定 0x08 は VSOUT をハーフライン積算器に作らせる(525ライン前提)。
    tune_sync_ctl2: i32,
    /// SOGOUTのLow期間を「垂直ブロードパルス」とみなす閾値[pixクロック]。
    /// 捕捉側はこれで垂直区間を見つけ、その瞬間のライン内位相からフィールド極性を出す。
    tune_sog_vth: i32,
    /// フィールド極性の向き(0/1)。経路によって符号が変わる。
    tune_field_invert: i32,
    /// 生同期(TTL)の位相をフィールド極性に使わないか。0=使う / 1=使わない。
    /// 生同期を繋がない方式では 1(浮いた同期入力の自己発振で raw_ok が誤って立つ)。
    tune_no_raw_phase: i32,
    /// 1 = 生HSYNC の複合同期から V を分離する(CONFIG 0x6F)
    tune_raw_csync: i32,
    /// lines/frame などの読み出し専用ステータスを次に問い合わせる時刻。
    /// これらは**変化する値**なので、tune 値と違って繰り返し取り直す。
    stat_get_at: Option<std::time::Instant>,
    /// 伝送形式(0x36)。0=RGB888 / 1=RGB555 / 3=YC8。
    /// ゲートウェアは実行時に切り替えるので、他の tune 値と同じ扱いにする
    tune_pixfmt: i32,
    tune_gain_g: i32,
    tune_gain_b: i32,
    /// TVPの粗ゲイン(レジスタ1Bh/1Ch)の N。ゲイン = 0.5 + N/10(0.5〜2.0倍)。
    /// 細ゲインは1倍より下げられないので、**信号が強すぎる映像源(一部の
    /// アーケード基板など)で白が飽和するときはこちらを下げる。**
    /// G と B は同じキー(1Bh の上下4bit)に載っている。値はボードから読み戻す
    tune_coarse_r: i32,
    tune_coarse_g: i32,
    tune_coarse_b: i32,
    /// 現在のウィンドウ内寸(保存用)
    window_size: egui::Vec2,
    /// ウィンドウ位置(復元用)。並びを戻すのに要る
    window_pos: Option<egui::Pos2>,
    /// このセッションのビューポートを一度でも出したか。
    ///
    /// ★**位置と大きさは最初の1回しか指定しない。** 毎フレーム
    ///   `ViewportBuilder` に載せると、eframe が差分を見て毎回
    ///   「ここへ動かせ」を送る。ユーザがドラッグしても次のフレームで
    ///   引き戻され、**掴んでも動かせないウィンドウ**になる。
    viewport_shown: bool,
    /// 最後に心拍(=設定の保存)を打った時刻
    settings_beat: Option<std::time::Instant>,
    /// アプリへの要求: この窓を閉じて一覧へ戻りたい(モバイルの「一覧へ」)。
    /// 次のフレームで App が拾う
    want_close: bool,
    /// アプリへの要求: ランチャーを前に出したい(デスクトップの「ボード一覧」/ ⌘N)
    want_launcher: bool,
    /// このウィンドウの番号。設定ファイル・GPUテクスチャ・ビューポートIDの鍵。
    ///
    /// ★**空いているうち最小を割り当てる。** 0,1,2 を開いて1を閉じ、また開けば
    ///   1が返るので、そのウィンドウの設定(画枠・音量・接続先・位置)が
    ///   そのまま復元される。
    slot_id: u32,
    /// 接続先の指定(自動 / 特定の基板 / つながない)
    board_sel: settings::BoardSel,
    /// 切り替わりかけているモードと、それを最初に見た時刻。
    ///
    /// ★**すぐには追従しない。** モードは fh/vtotal/htotal の**測定値**から
    ///   作るので、同期が一瞬乱れるだけで別のモードに見える。そのたびに
    ///   切り出しと回転をリセットしていたため、**絵が飛んでいた**
    ///   (2026-09-10。ボード側で vactive が 568→372 に飛ぶ現象を実測)。
    pending_mode: Option<(String, std::time::Instant)>,
    /// 受信中フレームの寸法(GPUテクスチャは callback_resources 側が持つ)
    frame_size: (u32, u32),
    render_state: Option<eframe::egui_wgpu::RenderState>,
    seen_gen: u64,
    trace_pickup: bool,
    /// 最後に拾ったフレームのデインターレースの行ごとの内訳(調査表示のときだけ)
    deint_rows: Option<Vec<u8>>,
    /// 低遅延全画面で vsync を使うか(設定に保存)
    fs_vsync: bool,
    /// 低遅延全画面で、1フレームを何本の帯に分けて出すか(0 = 分けない。設定に保存)
    fs_slices: u32,
    /// 低遅延全画面を可変リフレッシュに同期させるか(実験。設定に保存)
    fs_vrr: bool,
    /// いまのモニタで同期できない理由(調べた時刻, 理由。None は使えそう)
    vrr_seen: Option<(std::time::Instant, Option<&'static str>)>,
    /// 低遅延全画面への切り替えが押された(App が起動し直す)
    want_lowlat_fs: bool,
    /// 窓の中心(fullscreen::desktop_point)。低遅延全画面を同じモニタに開く
    monitor_at: Option<(i32, i32)>,
    /// ウィンドウがこれ1枚か(低遅延全画面は全部を閉じて起動し直すので、1枚のときだけ)
    only_window: bool,
    /// 描画遅延の集計(ウィンドウ表示では UI が拾うまで。latency.rs)
    latency_meter: latency::LatencyMeter,
    latency_last: std::time::Instant,
    /// 端末へ遅延を出した回数(5秒に1回に間引く)
    latency_logs: u32,
    /// 画面回転 0/1/2/3 = 時計回りに 0/90/180/270 度
    rotate: u32,
    rotations: std::collections::BTreeMap<String, u32>,
    /// 表示する切り出し範囲[画素]。w か h が 0 なら全体を表示
    crop: [u32; 4],
    /// 管面の縦横比(幅/高さ)。0 なら有効映像の比のまま
    tube_aspect: f32,
    /// 右の操作パネルを表示するか。隠すと映像(と枠)だけになる。
    /// 隠すと戻すUIが無くなるので、Tabキーで必ず戻せるようにしてある。
    show_panel: bool,
    /// モニタの枠(ベゼル)の名前。空文字は枠なし
    bezel: String,
    /// 枠を一時的に隠す。プルダウンの選択(bezel)は保ったまま切り替えたいので、
    /// 「なし」を選ぶのとは別に持つ。B キーで切り替える。
    bezel_off: bool,
    /// 管面の外(余白)の描き方
    letterbox: letterbox::Style,
    /// 配信用クリーン出力ウィンドウ(OBS のウィンドウキャプチャ用)
    clean_open: bool,
    clean_size: [f32; 2],
    clean_undecorated: bool,
    /// 録画(record_ui.rs)。大きさと保存先は設定に残る
    record_size: [f32; 2],
    record_dir: String,
    #[cfg(any(target_os = "macos", windows))]
    recording: Option<record::Recorder>,
    /// 最後に録り終えたファイル
    #[cfg(any(target_os = "macos", windows))]
    recorded: Option<std::path::PathBuf>,
    /// タイミングチャートの別ウインドウ(診断ページから開く。timing.rs)
    timing_open: bool,
    /// 管面の調整ウインドウ(tube_adjust.rs)
    tube_adjust: tube_adjust::State,
    /// タイミングチャートを白地で描く(資料に貼る用)
    timing_light: bool,
    /// 次に同期パルスの測定値を問い合わせる時刻
    timing_poll_at: Option<std::time::Instant>,
    /// タイミングチャートで 1 dot を何サンプルとみなすか(オーバーサンプリングの倍率)
    timing_dot_div: u32,
    /// 調査用の数値と細かい設定を出すか
    show_advanced: bool,
    /// ボードのLEDを Viewer から設定するか(false ならボードの既定のまま)
    led_control: bool,
    leds: leds::LedSettings,
    /// LED の送信スレッドへの要求。書き換えると送り直す
    led_req: Arc<std::sync::Mutex<leds::LedRequest>>,
    /// 実際にウィンドウへ適用済みの値。設定変更を1回だけ送るために持つ
    clean_size_applied: [f32; 2],
    clean_undecorated_applied: bool,
    /// 枠のテクスチャ。ラスタライズした幅と一緒に持ち、幅が変わったら作り直す
    bezel_tex: Option<(egui::TextureHandle, u32)>,
    /// 補間 0=ニアレスト 1=バイリニア 2=sharp-bilinear
    filter: u32,
    /// ドット復元の係数 a ×1000。0=無効。詳細は assembler の dot_a_milli
    dot_a_milli: u32,
    /// Local overrides by machine, physical input and actual samples per line.
    dots: std::collections::BTreeMap<(String, profiles::Port, u32), settings::DotSettings>,
    tail_trial: panel::Trial,
    /// インターレース時の残光(1.0=減衰しない)。設定に保存する
    interlace_decay: f32,
    /// 管面が映す時間窓 [h0,h1,v0,v1]。CRTのH位置/H幅・V位置/V幅に相当
    window: [f32; 4],
    tube_time_based: bool,
    /// いまの帯域のモニタプロファイル [H幅, H位置, V幅, V位置]。
    /// 1周期のうち管面に出る割合と、周期の中心からのずれ
    mon: [f32; 4],
    /// 機種 × 帯域ごとのモニタプロファイル(CZ-612Dのような3モードディスプレイに相当)。
    /// キーは (`profiles::geo_key`, 帯域)
    mon_bands: std::collections::BTreeMap<(String, u32), [f32; 4]>,
    /// 機種 × 帯域ごとの [pll_divide, 位相]
    band_pll: std::collections::BTreeMap<(String, u32), [u32; 2]>,
    /// 機種ごとに選び直したデジタルRGB の色の方式(`settings::Config::palettes`)
    palettes: std::collections::BTreeMap<String, palette::Palette>,
    /// `mon` / `tune_pll_divide` / `tune_phase` がどの機種の値か(`profiles::geo_key`)。
    /// 機種を切り替えたら、いまの値をこの機種の側へしまってから新しい機種の値を出す。
    /// 空は未確定(起動直後)
    geo_prof: String,
    /// 端子を替えた直後は、この時刻まで帯域を追わない(`PORT_SETTLE`)
    band_hold_until: Option<std::time::Instant>,
    /// パネルのいまのページ(ホーム / 詳細)
    page: panel::Page,
    /// モードの切り替わりの間は管面を黒にする(modeswitch.rs)
    mode_switch: modeswitch::ModeSwitch,
    /// 最後に取り込んだ MODE の通し番号(`ModeBand::seq`)
    mode_band_seq: u64,
    /// 出している機種の推定(`hold_estimate`)
    estimate_held: Option<HeldEstimate>,
    /// 調査用ログで最後に出したライン数(変わったときだけ出す)
    mode_log_lines: u32,
    /// 調査用ログで最後に出した(黒か, 帯域)
    mode_log_prev: (bool, Option<u32>),
    /// いまの周波数帯[kHz]。0 は未確定
    band_khz: u32,
    /// パネルの見出しのレベルメーター(振れとピークホールド)
    level_meter: meter::LevelMeter,
    /// `band_pll` を引くキー。帯域 × 垂直周波数(`geometry::band_fv_key`)、垂直周波数が
    /// 取れなければ帯域だけ。0 は未確定
    pll_key: u32,
    /// モードを読み込んだときの管面と [PLL, 位相]。これと違ってきたら「合わせた」とみなし、
    /// そのモードの値としてしまう(映しただけのモードは覚えない)
    mon_loaded: [f32; 4],
    pll_loaded: [u32; 2],
    /// `mon_bands` を引くキー。普段は `band_khz` と同じで、コンポジット/S端子
    /// (YC8)のときだけ `MON_KEY_NTSC` になる。0 は未確定
    mon_key: u32,
    /// 自動で管面を合わせる予定(この時刻以降、絵が測れたら一度だけ)。
    /// 合わせた値も初期値も無いモードに入ったときに立つ(`autofit_tick`)
    mon_autofit: Option<std::time::Instant>,
    /// 次の F で管面いっぱいにする。モードを替えたら 90% から。
    fit_full_next: bool,
    /// パネルに出す有効画素の、いまのモードでの最大(モードのキー, 幅, 高さ,
    /// そのキーになった時刻)。`shown_size` が描画のたびに更新する
    shown_max: std::cell::Cell<(u64, u32, u32, std::time::Instant)>,
    /// `shown_max` より大きい値が続いている間の、(最小の値, 始まり)。幅と高さ
    shown_grow: std::cell::Cell<[Option<(u32, std::time::Instant)>; 2]>,
    auto: Option<AutoTune>,
    /// 最後に「サクッと」の簡易スキャンを終えたモード(`scan_key`)と時刻。
    /// 同じモードでもう一度押されたら網羅的に測る
    quick_last: Option<(u64, std::time::Instant)>,
    /// 機種を選び直した時刻。信号が落ち着いたらスキャンを1回かける(`scan_after_switch`)
    scan_after_pick: Option<std::time::Instant>,
    /// 自動調整の結果表示(完了後に残す)
    auto_done: Option<String>,
    /// モードごとの切り出し・回転。キーは fH_vtotal_htotal
    modes: std::collections::BTreeMap<String, [u32; 6]>,
    /// いま適用しているモードのキー(変化したら保存・復元する)
    mode_key: String,
    rx_error: Option<String>,
    subscribe_to: Option<String>,
    no_vsync: bool,
    pace: PaceMeter,
    /// MimicX へのキー転送。起動時は常にOFF(保存しない)。ONのまま起動すると
    /// キーが黙って実機へ流れるので、毎回明示的に入るようにしている
    remote: remote_input::RemoteInput,
    /// 表示遅延の計測(フォトトランジスタ)。⌘L でも開始/停止する
    photo_lat: photo_lat::PhotoLat,
    /// 転送ON/OFF操作(⌘+Shift+ESC / F12)の検出。押下の瞬間だけを拾う
    remote_toggle: remote_input::ToggleDetect,
    /// 物理キーの取り出し口。egui の Key では JIS の ¥/_/かな が落ちるので、
    /// AppKit のイベントを直接見る(keytap.rs)
    keytap: Option<keytap::KeyTap>,
    /// NIC受信バッファーの確認結果。ボードが見つかってから1回だけ調べる
    /// (レジストリを読むだけなので同期でよい)
    netcheck: Option<netcheck::Buffers>,
    /// 起動時のダイアログを出すか。**確度の高い設定チェックのときだけ**立てる
    /// (ロス率は推定なうえセッション中に発火するので、割り込ませない)
    netcheck_modal: bool,
    /// バッファーが小さいので、映像が流れてからダイアログを出すか決める
    netcheck_modal_due: bool,
    /// 「今後表示しない」。設定に保存する
    netcheck_muted: bool,
    /// 手入力のボードIP(モバイル)。入力中の文字列で、正しい IPv4 のときだけ
    /// 受信スレッドへ渡す(settings::Settings::board_ip)
    board_ip: String,
    /// 直ったことを確認したので、再起動を勧めるダイアログを出す。
    ///
    /// ★**直った直後が勧めどき。** 受信バッファーはNICドライバのリングなので、
    ///   広げても**すでに開いているソケットの取りこぼしの記録は消えない**し、
    ///   アダプタのリセットで購読も切れている。ここで再起動を促さないと
    ///   「直したのに lost が増えたまま」で直っていないように見える。
    netcheck_restart_ask: bool,
    /// 「直す」を押した結果。**押しただけで終わりにしない** ─ UACを拒否したり
    /// ドライバが受け付けなかったりするので、確かめ直して結果を出す。
    netcheck_fix: Option<String>,
    /// 直したあとに調べ直す時刻(アダプタのリセットが終わるのを待つ)
    netcheck_recheck_at: Option<std::time::Instant>,
    /// 診断の統計を最後にリセットした時刻(「リセットから何分」を出すため)
    stats_reset_at: Option<std::time::Instant>,
}

impl Session {
    /// 映像のフレームが来ているか。受信が途絶えると統計は 200ms の待ちで
    /// 更新されて fps が 0 に戻るので、ボードを外せば1秒以内に偽になる。
    /// 音声だけ来ている状態は数えない(スリープ抑止の条件に使うため)
    fn receiving_video(&self) -> bool {
        self.shared.stats.lock().unwrap().fps > 1.0
    }

    /// ★**`CreationContext` を受け取らない。** 起動時にしか手に入らないので、
    ///   受け取っていると**実行中にウィンドウを増やせない**。必要なのは
    ///   `egui::Context` と wgpu の描画状態だけで、どちらも後からでも取れる。
    #[allow(clippy::too_many_arguments)]
    fn new(
        slot_id: u32,
        egui_ctx: &egui::Context,
        render_state: Option<eframe::egui_wgpu::RenderState>,
        port: u16,
        subscribe_to: Option<String>,
        target_mac: Option<[u8; 6]>,
        bind: String,
        no_vsync: bool,
        decay: f32,
    interlace_decay: f32,
        audio: receiver::AudioOpts,
        cfg: settings::Settings,
        on_frame: Option<Box<dyn Fn() + Send>>,
    ) -> Self {
        let audio_mask = audio.mask;
        let shared = Arc::new(receiver::Shared::default());
        // 受信(=再生器を開く)より前に保存した音量を入れる(開いた直後に 100% で鳴らさない)
        *shared.gain.lock().unwrap() = Some(if cfg.muted { 0.0 } else { cfg.volume });
        *shared.extra_dest.lock().unwrap() = valid_ipv4(&cfg.board_ip);
        // 最初の SUBSCRIBE から頼めるように、受信スレッドを起こす前に入れる
        // モバイルは頼まない(Wi-Fi はジャンボを通さない。設定に残っていても)
        shared.jumbo_want.store(cfg.jumbo && !MOBILE, Ordering::Relaxed);
        shared.bundle_want.store(cfg.bundle, Ordering::Relaxed);
        let ctx = egui_ctx.clone();
        let rx_error = receiver::spawn(
            receiver::Config { port, bind: bind.clone(), subscribe_to: subscribe_to.clone(), target_mac, decay, interlace_decay, audio },
            shared.clone(),
            // 低遅延全画面は描画スレッドを起こす(`on_frame`)。ウィンドウは再描画を頼む
            move || {
                ctx.request_repaint();
                if let Some(f) = &on_frame {
                    f();
                }
            },
        )
        .err()
        .map(|e| format!("UDP {port} bind failed: {e}"));
        let mut app = Self {
            shared,
            audio_routes: cfg.audio_routes.clone(),
            audio_gains: cfg.audio_gains,
            audio_mask,
            audio_devices: audio::output_devices(),
            audio_device_sel: cfg.audio_device.clone(),
            audio_buffer_ms: cfg.audio_buffer_ms,
            audio_volume: cfg.volume,
            audio_muted: cfg.muted,
            settings_dirty: None,
            tune_vbp: cfg.tune_vbp,
            tune_hs_offset: cfg.tune_hs_offset,
            tune_pll_divide: cfg.tune_pll_divide,
            tune_video_bw: cfg.tune_video_bw,
            tune_full_line: cfg.tune_full_line,
            tune_frame_skip: cfg.tune_frame_skip,
            tune_line_alt: false,
            frame_skip_fields: cfg.frame_skip_fields,
            jumbo: cfg.jumbo,
            bundle: cfg.bundle,
            jumbo_warned: false,
            jumbo_nic: None,
            jumbo_nic_recheck_at: None,
            jumbo_nic_msg: None,
            jumbo_nic_tried_at: None,
            jumbo_fix_done: None,
            jumbo_fix_enable: true,
            auto_skipped: None,
            auto_skip: auto_skip::Detector::default(),
            ntsc_comb3d: cfg.ntsc_comb3d,
            dots512: cfg.dots512,
            frame_dots512: None,
            dot_width: Default::default(),
            deint_mode: cfg.deint_mode,
            deint_show_rows: false,
            deint_tint: false,
            skip_applied_to: None,
            win_applied: None,
            vsrc_applied: None,
            board_frame_skip: None,
            tune_phase: cfg.tune_phase,
            raw_view: false,
            field_view: 0,
            adjust: ntsc::Adjust {
                hue_deg: cfg.adj_hue_deg,
                saturation: cfg.adj_saturation,
                brightness: cfg.adj_brightness,
                contrast: cfg.adj_contrast,
                gamma: if cfg.adj_gamma > 0.0 { cfg.adj_gamma } else { 1.0 },
            },
            vtotal_smooth: std::cell::Cell::new(0.0),
            vtotal_last_t: std::cell::Cell::new(None),
            vtotal_mode_id: std::cell::Cell::new(u16::MAX),
            toasts: toast::Toasts::default(),
            file_dialog: None,
            timing_saves: Vec::new(),
            input_regs_applied: None,
            reg_overrides: cfg.reg_overrides.clone(),
            loupe: Default::default(),
            gain_options: Default::default(),
            // RCX_GAIN=1 で起動時にゲイン調整の窓を開く(マニュアルのスクリーンショット用。
            // RCX_PAGE と同じ用途)
            gain_sweep: {
                let mut g = gain_hist::Sweep::default();
                g.open = std::env::var("RCX_GAIN").is_ok_and(|v| v == "1");
                g
            },
            gain_run: None,
            gain_message: String::new(),
            source_profile: cfg.source_profile().to_string(),
            input_port: cfg.input_port,
            port_profiles: cfg.port_profiles.clone(),
            board_inputs: cfg.board_inputs.clone(),
            input_owner: None,
            user_profiles: userprof::load_all(),
            prof_ui: ProfUi::default(),
            dotclk_ui: DotClkUi::default(),
            signal: SignalWatch::default(),
            tune_pending: Default::default(),
            tune_get_at: None,
            ident_name_edit: None,
            ident_ip_edit: None,
            ident_get_at: None,
            ident_for: None,
            ident_name_seen: None,
            ident_ip_seen: None,
            tune_synced: false,
            // 初期値は電源投入時のゲインと同じ。
            // 実際の値はボードから読み戻して上書きされる
            tune_gain_r: 64,
            // 初期値はゲートウェアの既定。起動時にボードから読み戻して合わせる
            tune_sog_thresh: 0x0B,
            tune_sync_ctl2: 0x08,
            tune_sog_vth: 400,
            tune_field_invert: 0,
            tune_no_raw_phase: 0,
            tune_raw_csync: 0,
            stat_get_at: None,
            tune_pixfmt: protocol::PIXFMT_RGB555 as i32,
            tune_gain_g: 61,
            tune_gain_b: 57,
            // TVP の既定(1.2倍)。ボードから読み戻して上書きされる
            tune_coarse_r: 7,
            tune_coarse_g: 7,
            tune_coarse_b: 7,
            window_size: egui::vec2(cfg.window_w, cfg.window_h),
            window_pos: cfg.window_x.zip(cfg.window_y).map(|(x, y)| egui::pos2(x, y)),
            viewport_shown: false,
            settings_beat: None,
            want_close: false,
            want_launcher: false,
            slot_id,
            board_sel: cfg.board_sel,
            pending_mode: None,
            frame_size: (0, 0),
            render_state,
            seen_gen: 0,
            trace_pickup: std::env::var_os("RCX_TRACE_PICKUP").is_some(),
            deint_rows: None,
            fs_vsync: cfg.fullscreen_vsync,
            fs_slices: cfg.fullscreen_slices,
            fs_vrr: cfg.fullscreen_vrr,
            vrr_seen: None,
            want_lowlat_fs: false,
            monitor_at: None,
            only_window: true,
            latency_meter: Default::default(),
            latency_last: std::time::Instant::now(),
            latency_logs: 0,
            rotate: cfg.rotate,
            rotations: cfg.rotations.clone(),
            crop: [cfg.crop_x, cfg.crop_y, cfg.crop_w, cfg.crop_h],
            tube_aspect: cfg.tube_aspect,
            show_panel: cfg.show_panel,
            bezel: cfg.bezel.clone(),
            bezel_off: cfg.bezel_off,
            letterbox: letterbox::Style::from_key(&cfg.letterbox)
                .unwrap_or(letterbox::Style::Ruler),
            clean_open: cfg.clean_open,
            clean_size: cfg.clean_size,
            record_size: cfg.record_size,
            record_dir: cfg.record_dir.clone(),
            #[cfg(any(target_os = "macos", windows))]
            recording: None,
            #[cfg(any(target_os = "macos", windows))]
            recorded: None,
            clean_undecorated: cfg.clean_undecorated,
            timing_open: false,
            tube_adjust: Default::default(),
            timing_light: false,
            timing_poll_at: None,
            timing_dot_div: 1,
            show_advanced: cfg.show_advanced,
            led_control: cfg.led_control,
            leds: cfg.leds.clone(),
            led_req: Default::default(),
            clean_size_applied: cfg.clean_size,
            clean_undecorated_applied: cfg.clean_undecorated,
            bezel_tex: None,
            filter: cfg.filter,
            dot_a_milli: cfg.dot_a_milli,
            dots: cfg.dots.clone(),
            tail_trial: Default::default(),
            interlace_decay: cfg.interlace_decay,
            window: cfg.window,
            tube_time_based: cfg.tube_time_based,
            mon: cfg.mon,
            mon_bands: cfg.mon_bands.clone(),
            band_pll: cfg.band_pll.clone(),
            palettes: cfg.palettes.clone(),
            band_khz: 0,
            level_meter: Default::default(),
            pll_key: 0,
            mon_loaded: [1.0, 0.0, 1.0, 0.0],
            mon_autofit: None,
            fit_full_next: false,
            shown_max: std::cell::Cell::new((0, 0, 0, std::time::Instant::now())),
            shown_grow: Default::default(),
            pll_loaded: [0, 0],
            mon_key: 0,
            geo_prof: String::new(),
            band_hold_until: None,
            page: panel::Page::from_env(),
            mode_switch: modeswitch::ModeSwitch::default(),
            mode_band_seq: 0,
            estimate_held: None,
            mode_log_lines: 0,
            mode_log_prev: (false, None),
            auto: None,
            quick_last: None,
            scan_after_pick: None,
            auto_done: None,
            modes: cfg.modes.clone(),
            mode_key: String::new(),
            rx_error,
            subscribe_to,
            no_vsync,
            pace: PaceMeter::new(),
            remote: remote_input::RemoteInput::default(),
            photo_lat: Default::default(),
            remote_toggle: Default::default(),
            // キー横取りは App が1つの窓にだけ渡す(add_session)
            keytap: None,
            netcheck: None,
            netcheck_modal: false,
            netcheck_modal_due: false,
            netcheck_muted: cfg.netcheck_muted,
            board_ip: cfg.board_ip.clone(),
            netcheck_restart_ask: false,
            netcheck_fix: None,
            netcheck_recheck_at: None,
            stats_reset_at: None,
        };
        // ★起動時にも一度合わせる。設定に前回の系統が残っていても、
        //   復元した映像ソースと食い違ったままにしない。パネルを一度も開かなくても
        //   効くように、UI の描画には依存させない(毎フレームの `update_auto_audio` も同じ)
        app.rotate = app.profile_rotation().unwrap_or(app.rotate);
        app.update_auto_audio();
        // ボードのLED。送り先は受信スレッドが掴んだボード(claimed)
        app.push_led_request();
        leds::spawn(app.shared.clone(), port, app.led_req.clone());
        app
    }

    fn refresh_texture(&mut self, ctx: &egui::Context) {
        // 遅延の集計を1秒ごとに Shared へ。フレームが来ない間も回す
        if self.latency_last.elapsed() >= std::time::Duration::from_secs(1) {
            self.latency_last = std::time::Instant::now();
            let snap = self.latency_meter.take();
            self.latency_logs += 1;
            if snap.frames > 0 && self.latency_logs % 5 == 0 {
                eprintln!("{}", snap.describe(self.frame_ms()));
            }
            *self.shared.latency.lock().unwrap() = snap;
        }
        let generation = self.shared.frame_gen.load(Ordering::Acquire);
        if generation == self.seen_gen {
            return;
        }
        self.pace.rtt_line = self.shared.rtt.lock().unwrap().describe();
        self.pace.on_new_frame();
        if let Some(rs) = self.render_state.as_ref() {
            let mut w = rs.renderer.write();
            let (generation, frame) = self.shared.frame_snapshot();
            self.seen_gen = generation;
            let Some(frame) = frame else { return };
            let picked = std::time::Instant::now();
            self.loupe.accept(&frame);
            if self.tube_adjust.open { self.tube_adjust.frame = Some(frame.clone()); }
            self.frame_size = (frame.width as u32, frame.height as u32);
            self.frame_dots512 = frame.dots512;
            self.mode_switch.on_frame(frame.lines, picked);
            self.deint_rows = frame.deint_rows.clone();
            // ★ウィンドウ表示は eframe が present するので、測れるのは拾うまで。
            //   この先にコンポジタと液晶の遅延が乗る(パネルにそう書く)
            if let Some(st) = frame.stamps.as_ref() {
                self.latency_meter.add(st, picked, None, None);
                if self.trace_pickup {
                    eprintln!("pickup slot={} gen={} us={}", self.slot_id, generation,
                        picked.saturating_duration_since(st.published).as_micros());
                }
            }
            if let Some(m) = w.callback_resources.get_mut::<render::Blits>() {
                m.entry(self.slot_id, &rs.device, rs.target_format).upload(
                    &rs.device, &rs.queue, &frame.rgba,
                    frame.width as u32, frame.height as u32);
            }
            drop(w);
            self.watch_dot_width(&frame);
        } else {
            let (generation, frame) = self.shared.frame_snapshot();
            self.seen_gen = generation;
            let Some(frame) = frame else { return };
            self.loupe.accept(&frame);
            if self.tube_adjust.open { self.tube_adjust.frame = Some(frame.clone()); }
            self.frame_size = (frame.width as u32, frame.height as u32);
            self.frame_dots512 = frame.dots512;
            self.watch_dot_width(&frame);
            self.mode_switch.on_frame(frame.lines, std::time::Instant::now());
            self.deint_rows = frame.deint_rows.clone();
        }
        let _ = ctx;
    }
}

impl Session {
    /// 1フレームの長さ[ms](遅延をフレーム換算するため)。モード未確定なら None
    fn frame_ms(&self) -> Option<f32> {
        self.shared.mode.lock().unwrap().as_ref()
            .filter(|m| m.vfreq_mhz_x1000 > 0)
            .map(|m| 1.0e6 / m.vfreq_mhz_x1000 as f32)
    }

    /// いま使う枠。bezel_off なら枠なしとして扱う(選択は保つ)。
    fn active_bezel(&self) -> Option<&'static bezel::Bezel> {
        if self.bezel_off {
            None
        } else {
            bezel::by_key(&self.bezel)
        }
    }

    /// 余白の計測帯に出す情報。
    ///
    /// ★**目盛りは絵の座標(0..最終ドット)に打つ。** 管面のどこにどの座標が
    ///   来るかはシェーダと同じ `render::shown_range` から求めるので、
    ///   H幅/H位置/V幅/V位置で目盛りが絵と一緒に動く。以前は管面の辺を等分して
    ///   バッファの画素数を振っていたので、つまみを回しても動かなかった。
    fn letterbox_info(&self, area: egui::Rect, tube: egui::Rect,
                      has_video: bool, ppp: f32) -> letterbox::Info {
        let win = format!("窓 {:.0}×{:.0}pt", area.width(), area.height());
        let mode = self.shared.mode.lock().unwrap().as_ref().map(|m| {
            let i = if m.mflags & 1 != 0 { "i" } else { "" };
            format!("{}×{}{i}  {:.2} kHz  {:.2} Hz",
                    m.hactive, m.vactive,
                    m.hfreq_mhz_x1000 as f32 / 1.0e6, m.vfreq_mhz_x1000 as f32 / 1.0e3)
        });
        if !has_video || mode.is_none() {
            return letterbox::Info { ruler: None, mode: None, lines: vec![win], deint: None };
        }
        let range = render::shown_range(&self.render_params(),
                                        self.frame_size.0, self.frame_size.1);
        // ★**縦はライン番号で数える。** バッファの行は半ラインのスロットで、
        //   プログレッシブは1ラインが2行を占める(geometry::slot_k)。行のまま
        //   振ると X68000 の31kHz(568ライン)が 0〜1136 になって紛らわしい
        let k = geometry::slot_k(self.shared.mode.lock().unwrap().as_ref()) as f32;
        let range = [range[0], range[1], range[2] / k, range[3] / k];
        let ends = render::screen_axes(range, self.rotate);
        // 絵の長さ(最終ドット)。横は1ライン(htotal)、縦は取り込んだライン数
        let (fw, fh) = (self.frame_size.0 as f32, self.frame_size.1 as f32 / k);
        let lens = if self.rotate % 2 == 1 { [fh, fw] } else { [fw, fh] };
        let ruler = [0, 1].map(|i| letterbox::Axis { a: ends[i].0, b: ends[i].1, len: lens[i] });
        // 画面上の横・縦に並ぶ画素数(回転済み)
        let d = egui::vec2((ends[0].1 - ends[0].0).abs(), (ends[1].1 - ends[1].0).abs());
        let px = tube.size() * ppp;
        let mut lines = vec![
            format!("管面 {:.0}×{:.0} → {:.0}×{:.0}px", d.x, d.y, px.x, px.y),
            format!("倍率 横 {:.2}  縦 {:.2}", px.x / d.x.max(1.0), px.y / d.y.max(1.0)),
            win,
        ];
        // デインターレースの内訳。縦の目盛りが行に沿っているとき(回転なし・180°)だけ
        let deint = self.deint_rows.clone()
            .filter(|r| self.deint_show_rows && self.rotate % 2 == 0
                    && r.len() == self.frame_size.1 as usize)
            .map(|rows| letterbox::DeintRows { rows, k });
        if deint.is_some() {
            lines.push(format!("左の帯: 青=織り込み 橙=補間({})", self.deint_mode.label()));
        }
        letterbox::Info { ruler: Some(ruler), mode, lines, deint }
    }

    /// 管面(GPUで描く映像)を指定した矩形へ描く。
    ///
    /// Retina では論理座標と実画素が違う。sharp-bilinear は出力画素数を基準に
    /// 境目の幅を決めるので、実画素で渡す。
    fn paint_tube(&self, ui: &mut egui::Ui, rect: egui::Rect) {
        // ★**モードの切り替わりの間は黒。** 実機のマルチスキャンモニタも偏向を
        //   切り替える間は絵を出さない。前のモードの PLL で取り込んだ崩れた絵を
        //   見せない(modeswitch.rs)
        if self.mode_switch.blanking() {
            ui.painter().rect_filled(rect, 0.0, egui::Color32::BLACK);
            return;
        }
        let ppp = ui.ctx().pixels_per_point();
        ui.painter().add(eframe::egui_wgpu::Callback::new_paint_callback(
            rect,
            render::Callback {
                session: self.slot_id,
                params: self.render_params(),
                dst: (rect.width() * ppp, rect.height() * ppp),
            },
        ));
    }

    /// 配信用クリーン出力ウィンドウを1フレーム描く。
    ///
    /// 本体と同じ `paint_tube`(同じシェーダ)を、UIもベゼルも無い別ウィンドウへ
    /// 出すだけ。OBS の「ウィンドウキャプチャ」でこれを掴めば、調整UIを写り込ませずに
    /// 配信ソースにできる。
    fn clean_output(&mut self, ctx: &egui::Context) {
        if !self.clean_open {
            return;
        }
        let opts = cleanout::Opts {
            session: self.slot_id,
            size: self.clean_size,
            resize: self.clean_size != self.clean_size_applied,
            undecorated: self.clean_undecorated,
            redecorate: self.clean_undecorated != self.clean_undecorated_applied,
            aspect: cleanout::display_aspect(self.shown_tube_aspect(), self.rotate),
            // 配信出力にも無信号の絵を流さない(`no_signal`)
            has_video: self.frame_size.0 > 0 && !self.no_signal(),
        };
        let keep = cleanout::show(ctx, &opts, |ui, rect| {
            self.fit_shortcut(ui.ctx());
            self.paint_tube(ui, rect);
        });
        self.clean_size_applied = self.clean_size;
        self.clean_undecorated_applied = self.clean_undecorated;
        if !keep {
            self.clean_open = false;
            self.mark_settings_dirty();
        }
    }

    /// 窓が全部隠れている周に、配信窓を捨てられないよう出しておく
    /// (App::keep_session_windows)。映像は描かず、大きさや枠の変更も送らない
    /// (見えている周の `clean_output` が送る)。
    fn keep_clean_output(&mut self, ctx: &egui::Context) {
        if !self.clean_open {
            return;
        }
        let opts = cleanout::Opts {
            session: self.slot_id,
            size: self.clean_size_applied,
            resize: false,
            undecorated: self.clean_undecorated_applied,
            redecorate: false,
            aspect: cleanout::display_aspect(self.shown_tube_aspect(), self.rotate),
            has_video: false,
        };
        if !cleanout::show(ctx, &opts, |_, _| {}) {
            self.clean_open = false;
            self.mark_settings_dirty();
        }
    }

    /// いまの映像のタイミング(チャートと表の元)。モード未受信なら None
    fn timing_now(&self) -> Option<timing::Timing> {
        let m = self.shared.mode.lock().unwrap().clone()?;
        let il = m.mflags & 0x0001 != 0 || self.shared.stats.lock().unwrap().interlace_measured;
        let mut t = timing::Timing::new(&self.render_params(), &m, il, String::new())?;
        // ★**見出しの大きさは、図と表と同じ有効映像の範囲から出す。** 以前はパネルの
        //   解像度表示(shown_size_est、モード中の最大)を使っていて、前のモードの値が
        //   残ると図は 640×400 なのに見出しだけ 1057×512 と出た(PC-9801、2026-12-08)。
        //   幅は選んだ分周で割ったドット数にする(H の値と揃える)
        t.dot_div = self.timing_dot_div.max(1) as f32;
        if self.frame_dots512.is_some() { t.use_dots512(); }
        let div = t.dot_div;
        t.title = match t.act {
            Some([x0, x1, ..]) => {
                let i = if il { "i" } else { "" };
                let wd = (x1 - x0) / div;
                let ws = if wd.fract() == 0.0 { format!("{wd:.0}") } else { format!("{wd:.1}") };
                // 縦はパネルの解像度表示と同じ数え方にする: フレームバッファの行数で、
                // プログレッシブは2行で1ライン、インターレースは両フィールドの行数
                let rows = self.render_params().act_h;
                let h = if il { rows } else { rows / 2 };
                // 機種のドット数の推定は、割った幅と食い違うときだけ添える
                let est = self.shown_size_est().and_then(|(.., e)| e);
                match est {
                    Some(e) if (e as f32 - wd).abs() >= 1.0 => format!("{ws}×{h}{i} ({})", self.dots_note(e)),
                    _ => format!("{ws}×{h}{i}"),
                }
            }
            None => "測定中".into(),
        };
        {
            let st = self.shared.config_state.lock().unwrap();
            t.sync = timing::decode_sync(self.timing_sync_src(), |k| st.get(&k).copied(), t.htotal);
        }
        // コンポジット/S端子(生8bit)ならバーストを描く。復調器が信号から測った場所が
        // あればそれを、無ければ復調器の窓を同期の始まりに置く
        if protocol::is_raw8(m.pixfmt) {
            let (bx, brows) = {
                let st = self.shared.stats.lock().unwrap();
                (st.ntsc_burst_x, st.ntsc_burst_rows)
            };
            let sps_us = (t.htotal as f64 * t.fh_hz / 1e6) as f32;
            let mut b = match bx {
                Some(x) => timing::Burst { x, x_measured: true, lines: None },
                // 復調器はラインの頭(サンプル 0)から窓を数えている
                None => timing::Burst::window(ntsc::BURST_US, 0.0, sps_us),
            };
            // 行(フレームバッファ)→ ライン。有効映像と同じ対応(vbp を足して slot_k で割る)
            let p = self.render_params();
            let k = geometry::slot_k(Some(&m)) as f32;
            b.lines = brows.map(|(r0, r1)| ((p.vbp + r0) as f32 / k, (p.vbp + r1 + 1) as f32 / k));
            t.burst = Some(b);
        }
        Some(t)
    }

    /// 同期パルスをどこで測っているか。入力1・2 は SOG(複合同期)、入力3 は生の
    /// HSYNC/VSYNC(HSYNC に複合同期を受ける設定なら V は測れない)、入力4 はデジタルRGB
    fn timing_sync_src(&self) -> timing::SyncSrc {
        match self.input_port {
            profiles::Port::Video | profiles::Port::Rgb21 => timing::SyncSrc::Sog,
            profiles::Port::Rgb15 if self.tune_raw_csync != 0 => timing::SyncSrc::RawCsync,
            profiles::Port::Rgb15 => timing::SyncSrc::Raw,
            profiles::Port::Digital => timing::SyncSrc::Digital,
        }
    }

    /// 同期パルスの測定値をボードに問い合わせる(チャートを開いている間、1秒おき)。
    /// 答えは config_state に入り、`timing_now` が読む
    fn poll_timing_sync(&mut self) {
        let now = std::time::Instant::now();
        if self.timing_poll_at.is_some_and(|t| now < t) {
            return;
        }
        self.timing_poll_at = Some(now + std::time::Duration::from_secs(1));
        self.shared.config_get_queue.lock().unwrap()
            .extend(timing::sync_keys(self.timing_sync_src()).iter().copied());
    }

    /// タイミングチャートの別ウインドウを1フレーム描く(診断ページのボタンで開く)。
    ///
    /// ★**大きさは自由。** 絵はウインドウの大きさに合わせて描き直し、保存する
    ///   SVG/PNG もいま見えている大きさで作る(見たままが保存される)。
    /// デスクトップだけ。モバイルは別ウインドウを持てず、egui の小窓では画面に収まらない
    fn timing_window(&mut self, ctx: &egui::Context) {
        // モバイルでは開かない(診断ページにボタンを出していない。panel.rs の diag_page)
        if MOBILE || !self.timing_open {
            return;
        }
        self.poll_timing_sync();
        let t = self.timing_now();
        let mut light = self.timing_light;
        let mut div = self.timing_dot_div;
        let dots512 = self.frame_dots512.is_some();
        let mut close = false;
        let mut save: Option<&'static str> = None;
        let builder = egui::ViewportBuilder::default()
            .with_title("タイミングチャート")
            .with_inner_size([1240.0, 700.0])
            .with_min_inner_size([640.0, 420.0]);
        let id = egui::ViewportId::from_hash_of(("retrocastx-timing", self.slot_id));
        let mut size = egui::Vec2::ZERO;
        ctx.show_viewport_immediate(id, builder, |ui, _class| {
            if ui.ctx().input(|i| i.viewport().close_requested()) {
                close = true;
            }
            egui::Panel::top("timing_bar").show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.checkbox(&mut light, "白地(資料に貼る用)");
                    ui.separator();
                    // ★**ボードは機種のドットクロックの 2〜4 倍で取っていることがある**
                    //   (pll_divide が機種のドット数の整数倍)。H の値を機種のドットで
                    //   読みたいときに、1ドットを何サンプルとみなすかを選ぶ
                    ui.label("ドット");
                    // 512 ドットに復元しているときは 1.5 に決まっているので選ばせない
                    ui.add_enabled_ui(!dots512, |ui| egui::ComboBox::from_id_salt("timing_dot_div")
                        .width(64.0)
                        .selected_text(if dots512 { "1/1.5".into() } else { format!("1/{div}") })
                        .show_ui(ui, |ui| {
                            for n in [1u32, 2, 3, 4, 5, 6, 8] {
                                ui.selectable_value(&mut div, n, format!("1/{n}"));
                            }
                        })
                        .response
                        .on_hover_text("1ドットを何サンプルとみなすか。ボードが機種のドットクロックの\n\
                                        2〜4 倍で取っているときに、H の値とドットクロックを\n\
                                        機種のドットに直して読めます(時間は変わりません)。\n\
                                        割り切れずに小数が出るなら、その倍率ではありません"));
                    if !MOBILE {
                        ui.separator();
                        ui.add_enabled_ui(t.is_some(), |ui| {
                            if ui.button("SVG で保存…").clicked() {
                                save = Some("svg");
                            }
                            if ui.button("PNG で保存…")
                                .on_hover_text("いまの大きさの2倍の画素で保存します")
                                .clicked()
                            {
                                save = Some("png");
                            }
                        });
                    }
                });
            });
            let pal = if light { &timing::LIGHT } else { &timing::DARK };
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.fill(egui::Color32::from_rgb(pal.bg[0], pal.bg[1], pal.bg[2])))
                .show(ui, |ui| {
                    let r = ui.available_rect_before_wrap();
                    size = r.size();
                    match &t {
                        Some(t) => {
                            let prims = timing::layout(t, r.width(), r.height(), pal);
                            timing::paint(ui.painter(), r.min, &prims);
                        }
                        None => {
                            ui.centered_and_justified(|ui| ui.weak("映像のモードをまだ受けていません"));
                        }
                    }
                });
        });
        self.timing_light = light;
        self.timing_dot_div = div;
        if close {
            self.timing_open = false;
        }
        if let (Some(ext), Some(t)) = (save, t.as_ref()) {
            self.save_timing(ctx, t, ext, size);
        }
    }

    /// タイミングチャートを SVG / PNG で保存する。いま見えている大きさで作る
    fn save_timing(&mut self, ctx: &egui::Context, t: &timing::Timing, ext: &str, size: egui::Vec2) {
        let pal = if self.timing_light { &timing::LIGHT } else { &timing::DARK };
        let (w, h) = (size.x.max(640.0), size.y.max(380.0));
        let svg = timing::to_svg(&timing::layout(t, w, h, pal), w, h);
        let name = format!("timing-{}", t.title.replace(['/', ' ', '(', ')', '~'], ""));
        let filter = if ext == "svg" { "SVG 画像" } else { "PNG 画像" };
        if self.file_dialog.is_none() {
            let pick = userprof::pick_save_path_as(ctx, "タイミングチャートを保存", &name, filter, ext);
            let job = FileJob::SaveTiming { svg, png: ext != "svg", size: egui::vec2(w, h) };
            self.file_dialog = Some((pick, job));
        }
    }

    /// ダイアログで場所が決まっていたら、続きをする。毎フレーム呼ぶ
    fn poll_file_dialog(&mut self, ctx: &egui::Context) {
        let toasts = &mut self.toasts;
        self.timing_saves.retain_mut(|save| match save.poll() {
            None => true,
            Some(Ok(())) => {
                toasts.info(format!("保存しました: {}", save.path.display()));
                false
            }
            Some(Err(e)) => {
                toasts.notice(format!("保存できませんでした: {e}"));
                false
            }
        });
        let Some(answer) = self.file_dialog.as_ref().and_then(|(pick, _)| pick.poll()) else { return };
        let Some((_, job)) = self.file_dialog.take() else { return };
        let Some(path) = answer else { return }; // 取り消し
        match job {
            FileJob::SaveTiming { svg, png, size } =>
                self.timing_saves.push(TimingSave::start(ctx, path, svg, png, size)),
            FileJob::ExportProfile(u) => match userprof::write_file(&u, &path) {
                Ok(()) => self.toasts.info(format!("書き出しました: {}", path.display())),
                Err(e) => self.toasts.notice(format!("書き出せませんでした: {e}")),
            },
            FileJob::ImportProfile => self.import_profile_from(&path),
            #[cfg(any(target_os = "macos", windows))]
            FileJob::RecordDir => {
                self.record_dir = path.display().to_string();
                self.mark_settings_dirty();
            }
        }
    }

    /// 現在のUI状態を設定として書き出す。スライダー操作中に毎フレーム書くのを
    /// 避けるため、変更を記録して少し待ってから1回だけ保存する。
    fn mark_settings_dirty(&mut self) {
        self.settings_dirty = Some(std::time::Instant::now());
    }

    fn flush_settings(&mut self) {
        self.stash_geometry();
        if !self.mode_key.is_empty() {
            let k = self.mode_key.clone();
            self.store_mode(k);
        }
        let due = self
            .settings_dirty
            .map_or(false, |t| t.elapsed() >= std::time::Duration::from_millis(700));
        if !due {
            return;
        }
        self.settings_dirty = None;
        if let Some(m) = self.input_owner {
            self.board_inputs.insert(m, self.board_input_now());
        }
        settings::Settings {
            volume: self.audio_volume,
            muted: self.audio_muted,
            audio_routes: self.audio_routes.clone(),
            audio_gains: self.audio_gains,
            audio_mask: self.audio_mask,
            audio_device: self.audio_device_sel.clone(),
            audio_buffer_ms: self.audio_buffer_ms,
            fullscreen_vsync: self.fs_vsync,
            fullscreen_slices: self.fs_slices,
            fullscreen_vrr: self.fs_vrr,
            rotate: self.rotate,
            tube_aspect: self.tube_aspect,
            dot_a_milli: self.dot_a_milli,
            dots: self.dots.clone(),
            show_panel: self.show_panel,
            netcheck_muted: self.netcheck_muted,
            board_ip: self.board_ip.clone(),
            bezel: self.bezel.clone(),
            bezel_off: self.bezel_off,
            letterbox: self.letterbox.key().into(),
            clean_open: self.clean_open,
            clean_size: self.clean_size,
            clean_undecorated: self.clean_undecorated,
            record_size: self.record_size,
            record_dir: self.record_dir.clone(),
            show_advanced: self.show_advanced,
            led_control: self.led_control,
            leds: self.leds.clone(),
            filter: self.filter,
            interlace_decay: self.interlace_decay,
            adj_hue_deg: self.adjust.hue_deg,
            adj_saturation: self.adjust.saturation,
            adj_brightness: self.adjust.brightness,
            adj_contrast: self.adjust.contrast,
            adj_gamma: self.adjust.gamma,
            window: self.window,
            tube_time_based: self.tube_time_based,
            mon: self.mon,
            mon_bands: self.mon_bands.clone(),
            band_pll: self.band_pll.clone(),
            palettes: self.palettes.clone(),
            rotations: self.rotations.clone(),
            reg_overrides: self.reg_overrides.clone(),
            modes: self.modes.clone(),
            crop_x: self.crop[0],
            crop_y: self.crop[1],
            crop_w: self.crop[2],
            crop_h: self.crop[3],
            board_sel: self.board_sel,
            // 生きている間は心拍を打つ。落ちても最後の時刻が残るので復元できる
            last_used: settings::Settings::now_unix(),
            window_x: self.window_pos.map(|p| p.x),
            window_y: self.window_pos.map(|p| p.y),
            window_w: self.window_size.x,
            window_h: self.window_size.y,
            tune_vbp: self.tune_vbp,
            tune_hs_offset: self.tune_hs_offset,
            tune_pll_divide: self.tune_pll_divide,
            tune_video_bw: self.tune_video_bw,
            tune_full_line: self.tune_full_line,
            tune_frame_skip: self.tune_frame_skip,
            frame_skip_fields: self.frame_skip_fields,
            jumbo: self.jumbo,
            bundle: self.bundle,
            ntsc_comb3d: self.ntsc_comb3d,
            dots512: self.dots512,
            deint_mode: self.deint_mode,
            tune_phase: self.tune_phase,
            input_port: self.input_port,
            port_profiles: self.port_profiles.clone(),
            board_inputs: self.board_inputs.clone(),
        }
        .save_slot(self.slot_id);
    }

    /// 音声の状態表示 + 出力デバイス/source の選択UI。
    /// cpalのStreamは生成スレッドから動かせないので、選択は「要求」として置き、
    /// 受信スレッドが再生器を作り直す。
    /// 映像入力の選択。**もっともよく使う操作なのでパネル上部に置く。**
    ///
    /// ★以前は Tune の中にあったが、Tune は問題を追うときの場所なので
    ///   常用の操作がそこにあるのは筋が悪かった。送信は自前で完結させて
    ///   いるので、Tune が畳まれていても入力は切り替えられる。
    fn source_ui(&mut self, ui: &mut egui::Ui) {
        let mut send: Vec<(u16, u32)> = Vec::new();
        // ★**端子を選んでから、その端子の機種を選ぶ。** 端子は「どの穴に挿したか」、
        //   機種は「その先に何が繋がっているか」。テレビの入力切り替えに機器名を
        //   付けるのと同じで、ボタンには機種名を大きく、端子名を小さく出す
        //   (人は「X68000 を見たい」と考え、どの穴に挿したかは覚えていない)。
        //
        // ★**信号が無い端子も押せる。** 電源を入れる前に切り替えておいて待つ、
        //   という使い方がある。
        let mut pick: Option<(profiles::Port, String)> = None;
        let gap = 6.0;
        let w = ((ui.available_width() - gap) / 2.0).max(80.0);
        egui::Grid::new("input_ports")
            .num_columns(2)
            .spacing([gap, gap])
            .show(ui, |ui| {
                for (i, port) in profiles::Port::ALL.into_iter().enumerate() {
                    let key = self.port_profile(port);
                    let label = self.profile_label(&key);
                    let on = port == self.input_port;
                    let sig = self.signal_of(port);
                    // カードでは同じ基板の別モードを見分けられるように作品名を残す。
                    let short = match key.as_str() {
                        "arcade_m62" => "M62 スパルタンX",
                        "arcade_m62_ldrun" => "M62 ロードランナー",
                        "arcade_m72" => "M72 R-TYPE",
                        "arcade_naomi" => "SEGA NAOMI",
                        "arcade_fx1b" => "FX-1B Gダライアス",
                        "arcade_truxton2" => "東亜プラン 達人王",
                        "arcade_mahoudai" => "ライジング 魔法大作戦",
                        _ => label.as_str(),
                    };
                    let r = Self::port_button(ui, w, on, sig, port, short)
                        .on_hover_text(format!("{label}\n{}", sig.hint(port)));
                    if r.clicked() && !on {
                        pick = Some((port, key));
                    }
                    if i % 2 == 1 {
                        ui.end_row();
                    }
                }
            });

        // いまの端子の機種。汎用・組み込み・ユーザーの機種の順
        let port = self.input_port;
        ui.add_space(4.0);
        ui.label(egui::RichText::new(format!("入力{} の機種", port.number()))
            .size(11.0).color(egui::Color32::from_rgb(0x7F, 0x90, 0x8F)));
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
            let cur = self.source_profile.clone();
            let mut opts: Vec<(String, String, String)> = Vec::new(); // (key, 表示, ホバー)
            if port.has_generic() {
                opts.push((String::new(), "汎用".into(), if port.uses_tvp() {
                    "機種を決めずに、知っている全部の機種の水晶で探す。\n\
                     一覧に無い機種を繋いだときに。スキャンは遅くなる"
                } else {
                    "機種を決めずに、デジタルRGB の機種の水晶で探す。一覧に無い機種は、\n\
                     「同期の調整」のドットクロックに水晶の周波数を入れて合わせる"
                }.into()));
            }
            for p in port.profiles() {
                // 基板別の機種は「アーケード」の一覧にまとめる。入力4 にはその一覧が無い
                if port.uses_tvp() && profiles::is_arcade(p.key) && p.key != profiles::ARCADE { continue; }
                // ★ボタンに「未検証」の印は付けない。機種が増えて多くのボタンに付き、
                //   見栄えが悪く場所も食った。選んだ機種が実機で未確認なら、一覧の下に
                //   一行で出す(下の unverified_note)
                opts.push((p.key.into(), p.label.to_string(),
                           p.oscillators.iter().map(|c| c.name).collect::<Vec<_>>().join(" / ")));
            }
            for u in self.user_profiles.iter().filter(|u| u.on_port(port)) {
                let mut tip = format!("自作のプロファイル\n{}", u.key);
                if !u.author.is_empty() { tip.push_str(&format!("\n作成: {}", u.author)); }
                if !u.note.is_empty() { tip.push_str(&format!("\n{}", u.note)); }
                opts.push((u.key.clone(), format!("{} ★", u.label), tip));
            }
            for (key, text, tip) in opts {
                if key == profiles::ARCADE {
                    let selected = profiles::by_key(&cur).filter(|p| profiles::is_arcade(p.key));
                    let label = selected.map_or("アーケード", |p| p.label);
                    // ★**ComboBox は horizontal_wrapped の中でも折り返さない。** 右端に
                    //   掛かるとパネルの幅そのものを押し広げ、下の音量やボタンまで画面の
                    //   外へ出る(iPhone の縦持ち)。入り切らないときは先に改行する
                    let text_w = ui.fonts_mut(|f| f.layout_no_wrap(
                        label.to_owned(), egui::TextStyle::Button.resolve(ui.style()),
                        egui::Color32::WHITE).size().x);
                    let sp = ui.spacing();
                    let need = (text_w + sp.icon_spacing + sp.icon_width)
                        .max(sp.combo_width) + 2.0 * sp.button_padding.x;
                    if ui.available_size_before_wrap().x < need {
                        ui.end_row();
                    }
                    egui::ComboBox::from_id_salt(("arcade_board", port.key()))
                        .selected_text(label)
                        .show_ui(ui, |ui| {
                            for board in port.profiles().filter(|p| profiles::is_arcade(p.key)) {
                                let label = if board.key == profiles::ARCADE {
                                    "汎用（複合同期）".to_owned()
                                } else {
                                    let frequencies = board.modes.iter()
                                        .map(|m| format!("{:.2}", m.fh_khz))
                                        .collect::<Vec<_>>().join(" / ");
                                    format!("{}  {} kHz", board.label, frequencies)
                                };
                                if ui.selectable_label(cur == board.key, label).clicked() && cur != board.key {
                                    pick = Some((port, board.key.into()));
                                }
                            }
                        });
                    continue;
                }
                // "\u{1}" の後ろは注記(未検証)。小さく琥珀で添える
                let on = cur == key;
                let (main, note) = text.split_once('\u{1}').unwrap_or((&text, ""));
                if panel::seg_button(ui, main, note, on).on_hover_text(tip).clicked() && !on {
                    pick = Some((port, key));
                }
            }
            // 機種を増やす入口は、機種を選ぶ所に置く
            if panel::seg_button(ui, "＋ 追加", "", self.prof_ui.add_open)
                .on_hover_text("自分用の機種を作る・ファイルから読み込む").clicked()
            {
                self.prof_ui.add_open = !self.prof_ui.add_open;
            }
        });
        // 選んでいる機種が実機で確かめていないものなら、一覧の下に一行で出す。
        // ビデオ端子はクロックが規格で決まる(8fsc / BT.601)ので出さない
        let unverified_note = profiles::by_key(&self.source_profile)
            .filter(|p| p.on_port(port) && !p.verified && port != profiles::Port::Video);
        if unverified_note.is_some() {
            ui.label(egui::RichText::new(
                "実機では未確認の機種です")
                .size(11.0).color(theme::AMBER))
                .on_hover_text("ドットクロックや画面モードの値は、資料や OUTLAW などの信号\n\
                                発生器で確かめたもので、元の機種の実機では確かめていません。\n\
                                合わない場合はスキャンで合わせてください");
        }
        // デジタルRGB は4本目の線の意味が機種で違うので、色の方式を選べるようにする。
        // 選んだものは機種ごとに覚え、プロファイルの既定より優先する
        if port == profiles::Port::Digital {
            ui.add_space(4.0);
            ui.label(egui::RichText::new("色の方式")
                .size(11.0).color(egui::Color32::from_rgb(0x7F, 0x90, 0x8F)));
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                let cur = self.palette();
                for p in palette::Palette::ALL {
                    if panel::seg_button(ui, p.label(), "", cur == p).on_hover_text(p.hint()).clicked()
                        && cur != p
                    {
                        self.palettes.insert(self.geo(), p);
                        self.mark_settings_dirty();
                    }
                }
            });
        }
        if self.prof_ui.add_open {
            ui.horizontal_wrapped(|ui| {
                if ui.button("いまの機種を元に作る").clicked() {
                    self.prof_ui.add_open = false;
                    self.open_new_machine();
                    self.page = panel::Page::Machine;
                }
                if userprof::HAS_FILE_DIALOG && ui.button("ファイルから読み込む…").clicked() {
                    self.prof_ui.add_open = false;
                    self.import_profile_file(ui.ctx());
                }
                if ui.button("やめる").clicked() {
                    self.prof_ui.add_open = false;
                }
            });
        }
        self.import_pending_ui(ui);
        if let Some((port, key)) = pick {
            send.extend(self.select_input(port, key));
            self.scan_after_pick = Some(std::time::Instant::now());
        }

        self.estimate_ui(ui, &mut send);
        if !port.uses_tvp() && self.board_lacks_drgb() {
            let fh = self.signal.drgb_fh.filter(|f| *f > 0)
                .map_or(String::new(), |f| format!("(fH {:.2}kHz を検出)", f as f32 / 1000.0));
            ui.colored_label(
                theme::AMBER,
                format!("このボードのゲートウェアはデジタルRGBの映像の取り込みに\
                         対応していません。信号の有無だけを見ています{fh}"),
            );
        }
        // ボードの伝送形式が**このソースで成立しない**ときだけ言う。
        //
        // ★「プロファイルの値と一致するか」で見てはいけない。伝送形式は
        //   実行時に選べる(上の「伝送形式」コンボ)ので、X68000 RGB を
        //   RGB888 で受けるのは**正当な選択**であって異常ではない。
        //   一致で判定すると、そこで「設定が消えた」と嘘の警告が出る
        //   (2026-09-03 に実際に出た)。
        //
        // 成立するかどうかは形式の**種類**で決まる:
        //   YC8 … コンポジット/S端子の復調には生の8bitが要る。必須
        //   RGB … RGB555 も RGB888 も絵になる。どちらでもよい
        // 電源断でTVPのレジスタが消えた状態は、この「種類が違う」側に出る
        // (コンポジットなのに RGB555 になっていて復調できない)。
        //
        // ★**切り替えの黒の間は言わない。** 端子を替えた直後は、伝送形式を書いても
        //   届く MODE はまだ前の端子のもの(X68000 → コンポジットで RGB555)なので、
        //   一瞬だけ警告が出ていた。黒は新しい信号の MODE が届くまで解けない
        if let Some(p) = self.regs_profile().filter(|_| !self.mode_switch.blanking()) {
            if let (Some(want), Some(have)) = (
                p.pixfmt(),
                self.shared.mode.lock().unwrap().as_ref().map(|m| m.pixfmt),
            ) {
                if !p.pixfmt_ok(have) {
                    ui.colored_label(
                        theme::AMBER,
                        format!(
                            "ボードの伝送形式が {} で、このソース({})では絵になりません。\
                             電源を入れ直して設定が消えた可能性 → 「入力設定を書き込む」",
                            pixfmt_name(have), pixfmt_name(want)
                        ),
                    );
                }
            }
        }
        self.queue_config(send);
    }

    /// 「入力設定を書き込む」(映像ページ)
    fn input_write_ui(&mut self, ui: &mut egui::Ui) {
        let mut send: Vec<(u16, u32)> = Vec::new();
        // 選び直しても反応しないので、書き直しのボタンも要る
        // ★**TVPのレジスタは電源で消える。** ビットストリームをSPIフラッシュに
        //   焼いても、pixfmt・入力MUX・同期の取り方・クランプ・ゲインは
        //   CONFIG で入れ直す必要がある。以前は毎回
        //   `python3 -m retrocastx.videoin apply composite` を叩いていた。
        ui.horizontal_wrapped(|ui| {
            theme::label_col(ui, "");
            let write = ui
                .add_enabled(self.regs_profile().is_some(), egui::Button::new("入力設定を書き込む"))
                .on_hover_text(
                    "TVPの入力MUX・同期の取り方・クランプ・ゲイン・伝送形式を書く。\n\
                     ボードの電源を入れ直すと消えるので、そのときはここを押す\n\
                     (焼き直しは不要。全部CONFIGで済む)",
                )
                .clicked();
            if write {
                send.extend(self.input_regs_to_write());
            }
        });
        self.queue_config(send);
    }

    /// 端子 `port` で選んでいる機種のキー(初めてなら端子の既定)
    fn port_profile(&self, port: profiles::Port) -> String {
        self.port_profiles
            .get(&port)
            .cloned()
            .unwrap_or_else(|| port.default_profile().to_string())
    }

    /// 機種の表示名。空は汎用
    fn profile_label(&self, key: &str) -> String {
        if key.is_empty() {
            return "汎用".into();
        }
        if let Some(u) = self.user_profiles.iter().find(|u| u.key == key) {
            return u.label.clone();
        }
        profiles::by_key(key).map_or_else(|| key.to_string(), |p| p.label.to_string())
    }

    /// 管面と PLL を覚える単位(機種 × 帯域 の「機種」)
    fn geo(&self) -> String {
        profiles::geo_key(self.input_port, &self.source_profile)
    }

    /// いまの機種の水晶の候補を持つ組み込みの機種。汎用なら None(全機種から探す)。
    /// ユーザーの機種は借りている機種(`base`)
    fn base_profile(&self) -> Option<&'static profiles::Profile> {
        base_profile_of(self.input_port, &self.source_profile, &self.user_profiles)
    }

    /// いまの機種のデジタルRGB の色の方式
    fn palette(&self) -> palette::Palette {
        palette_of(self.input_port, &self.source_profile, &self.user_profiles, &self.palettes)
    }

    /// 入力設定(と、それに付いてくる伝送形式・音声・色空間)を決める機種。
    ///
    /// 入力設定を持たない機種(VGA / PC-9801 / 汎用)は端子の代表のものを借りる。
    /// ★**借りないと、前の端子の入力MUXが残る。** 以前の「自動」と VGA / PC-9801 は
    ///   何も書かなかったので、MSX から切り替えると 2番系統を見続けていた。
    /// TVP を通らない端子(デジタルRGB)は None。
    fn regs_profile(&self) -> Option<&'static profiles::Profile> {
        regs_profile_of(self.input_port, &self.source_profile, &self.user_profiles)
    }

    /// 端子と機種を選ぶ。書くべき入力設定を返す(呼び側が queue_config する)
    /// 端子のボタン1つ(docs の案どおり: 暗い面に、選んだら teal の枠と地)。
    ///
    /// ★egui の `Button` に LayoutJob を入れると、選択時の地が既定の青のまま、
    ///   文字の段組みもボタンの余白に引っ張られて、案と見た目が揃わなかった。
    ///   面・点・2行の文字を自分で描く
    fn port_button(ui: &mut egui::Ui, w: f32, on: bool, sig: Sig, port: profiles::Port,
                   label: &str) -> egui::Response {
        let (rect, r) = ui.allocate_exact_size(egui::vec2(w, 44.0), egui::Sense::click());
        if !ui.is_rect_visible(rect) {
            return r;
        }
        let p = ui.painter();
        let (fill, edge, ink, sub) = if on {
            (theme::ACCENT_BG, theme::ACCENT, egui::Color32::WHITE, theme::ACCENT)
        } else if r.hovered() {
            (egui::Color32::from_rgb(0x18, 0x20, 0x23), egui::Color32::from_rgb(0x3E, 0x52, 0x54),
             egui::Color32::from_rgb(0xD5, 0xDE, 0xDD), egui::Color32::from_rgb(0x7F, 0x90, 0x8F))
        } else {
            (egui::Color32::from_rgb(0x18, 0x20, 0x23), egui::Color32::from_rgb(0x2B, 0x37, 0x39),
             egui::Color32::from_rgb(0xD5, 0xDE, 0xDD), egui::Color32::from_rgb(0x7F, 0x90, 0x8F))
        };
        p.rect(rect, 6.0, fill, egui::Stroke::new(if on { 1.5 } else { 1.0 }, edge),
               egui::StrokeKind::Inside);
        let x = rect.left() + 9.0;
        let y1 = rect.top() + 12.0;
        let c = egui::pos2(x + 3.0, y1);
        if sig.filled() {
            p.circle_filled(c, 3.5, sig.color());
        } else {
            p.circle_stroke(c, 3.0, egui::Stroke::new(1.2, sig.color()));
        }
        p.text(egui::pos2(x + 11.0, y1), egui::Align2::LEFT_CENTER,
               format!("入力{} · {}", port.number(), port.jack()),
               egui::FontId::proportional(10.5), sub);
        // 自作プロファイルも左右の余白を確保し、収まらない場合だけ末尾を省略する。
        let name = ui.fonts_mut(|f| {
            let mut job = egui::text::LayoutJob::simple_singleline(
                label.to_owned(), egui::FontId::proportional(14.0), ink);
            job.wrap = egui::text::TextWrapping::truncate_at_width(w - 18.0);
            f.layout_job(job)
        });
        let y = rect.bottom() - 13.0 - name.size().y / 2.0;
        p.galley(egui::pos2(x, y), name, ink);
        r.on_hover_cursor(egui::CursorIcon::PointingHand)
    }

    fn select_input(&mut self, port: profiles::Port, key: String) -> Vec<(u16, u32)> {
        self.switch_input(port, key);
        self.input_regs_to_write()
    }

    /// いまの端子と機種(ボードごとに覚える形)
    fn board_input_now(&self) -> settings::BoardInput {
        settings::BoardInput { port: self.input_port, profiles: self.port_profiles.clone() }
    }

    /// 掴んでいるボードが替わったら、そのボードで選んでいた端子と機種に替える。
    ///
    /// ★**ボードへは書かない。** 書くのは `apply_input_regs_on_connect` に任せる
    ///   (MODE が来てから、掴んだボードへ1回)。ここで書くと、まだ前のボードの
    ///   購読が残っているうちに飛ぶことがある。
    /// ★**初めて掴んだボードは、いまの値を引き継ぐ。** 1枚しか持っていない人が
    ///   この版に上げたとき、選んであった入力が消えないように。
    fn follow_board_input(&mut self) {
        let Some(mac) = self.claimed() else { return };
        if self.input_owner == Some(mac) {
            return;
        }
        if let Some(prev) = self.input_owner {
            self.board_inputs.insert(prev, self.board_input_now());
        }
        self.loupe = Default::default();
        self.input_owner = Some(mac);
        let Some(bi) = self.board_inputs.get(&mac).cloned() else {
            self.board_inputs.insert(mac, self.board_input_now());
            self.mark_settings_dirty();
            return;
        };
        if bi == self.board_input_now() {
            return;
        }
        self.port_profiles = bi.profiles;
        let key = self.port_profile(bi.port);
        self.switch_input(bi.port, key);
        let name = self.shared.boards.lock().unwrap().get(&mac).map(|b| b.name.clone());
        self.toasts.info(format!(
            "{} で前に選んでいた 入力{} {} に切り替えました",
            name.unwrap_or_else(|| claim::mac_string(&mac)),
            self.input_port.number(), self.profile_label(&self.source_profile)));
    }

    /// 端子と機種を切り替える(Viewer の側の状態だけ。ボードへ書くものは作らない)
    fn switch_input(&mut self, port: profiles::Port, key: String) {
        if self.dot_scanning() { self.cancel_scan(); }
        // ★**いまの管面と PLL は、入力設定を書く前に前の機種へしまう。** 書くと
        //   Tune の表示(tune_phase 等)が新しい端子の値に替わるので、follow_band
        //   に任せると新しい端子の位相を前の機種の値としてしまう(実機で発生:
        //   コンポジットの位相 10 が X68000 31kHz に入り、ドットが崩れた)。
        if self.gain_run.is_some() { self.cancel_gain(); }
        self.loupe = Default::default();
        self.gain_message.clear();
        self.gain_sweep = Default::default();
        self.stash_geometry();
        let was_profile_rotation = self.profile_rotation().is_some();
        if !was_profile_rotation && !self.mode_key.is_empty() {
            self.store_mode(self.mode_key.clone());
        }
        let port_changed = port != self.input_port;
        self.input_port = port;
        self.port_profiles.insert(port, key.clone());
        self.source_profile = key;
        if let Some(r) = self.profile_rotation() {
            self.rotate = r;
        } else if was_profile_rotation {
            self.rotate = self.modes.get(&self.mode_key).map_or(0, |v| v[4].min(3));
        }
        self.geo_prof = self.geo();
        self.mon_key = 0;
        self.band_khz = 0;
        self.pll_key = 0;
        // 端子を替えたら信号の判定はやり直し
        if port_changed {
            self.signal.port = Some(port);
            self.signal.fh = [None, None];
            self.signal.asked = false;
            // ★**端子を替えたら黒にする。** X68000 15kHz → コンポジットは帯域もライン数も
            //   ほぼ同じなので、ライン数の変化では黒にならない。黒にしないと、前の
            //   機種の管面のままコンポジットの絵が映り、follow_band が新しい管面に
            //   替えるまで小さく出ていた(2026-11-10 実機)
            let now = std::time::Instant::now();
            if port.uses_tvp() || self.board_drgb() {
                self.mode_switch.restart(now);
            }
            // 1秒窓のゲートウェアでは、替えてからしばらく届く MODE は前の端子のもの
            // (fH が落ち着くまで約3秒)なので、帯域の追従を待たせる。1フレームごとの
            // 組を送るゲートウェアは新しい信号の MODE がすぐ来るので待たない
            if !self.board_fresh() {
                self.band_hold_until = Some(now + PORT_SETTLE);
            }
        }
        self.mark_settings_dirty();
        // ★入力を切り替えたら音声も付いてくる(端子ごとの割り当て)
        self.update_auto_audio();
    }

    /// いまの機種の入力設定を、ボードへ書く形で返す(Tune の表示も合わせる)
    fn input_regs_to_write(&mut self) -> Vec<(u16, u32)> {
        let Some(p) = self.regs_profile() else { return Vec::new() };
        // ★伝送形式などユーザーが選んだ値は、**ボードではなく Viewer が覚えている**
        //   (reg_overrides)。X68000 RGB を RGB888 で見ているなら、それごと書く
        let wrote = self.input_regs_with_overrides(p);
        // ★書いた値で Tune欄の表示も更新する。ここを忘れると
        //   表示が古いまま残り、次に触ったときに古い値が飛ぶ。
        for (k, v) in &wrote {
            self.set_tune_mirror(*k, *v);
        }
        // 掴んでいるボードへは送り済み(apply_input_regs_on_connect が重ねて送らない)
        self.input_regs_applied = self.claimed();
        self.toasts.info(format!(
            "入力{} {} の入力設定をボードへ書き込みました ({}件)",
            self.input_port.number(), self.profile_label(&self.source_profile), wrote.len()));
        wrote
    }

    /// 機種の推定。**勝手には切り替えない**(提案してボタンで選ばせる)。
    ///
    /// 出すのは2つの場合だけ:
    ///   - 汎用で受けていて、端子の機種のどれかで fH が説明できる
    ///   - 機種を選んでいるのにその水晶では説明できず、端子の別の機種なら説明できる
    /// 信号が安定していない(未接続で漂っている)ときは何も言わない。
    ///
    /// ★**自分用の機種を選んでいるときも言わない。** 一覧に無い機種のために作ったもの
    ///   なので、組み込みの機種の中から当てても外れる(SYSTEM24 用に作った機種で
    ///   「PC-9801 のようです」と出ていた)
    fn estimate_ui(&mut self, ui: &mut egui::Ui, send: &mut Vec<(u16, u32)>) {
        let port = self.input_port;
        if self.signal_of(port) != Sig::Yes {
            self.estimate_held = None;
            return;
        }
        if self.user_profiles.iter().any(|u| u.key == self.source_profile) {
            return;
        }
        let Some(fh) = self.shared.mode.lock().unwrap().as_ref()
            .map(|m| m.hfreq_mhz_x1000 as f64 / 1000.0) else { return };
        let vt = self.mode_vtotal();
        let Some(guess) = hold_estimate(&mut self.estimate_held, port, fh, vt) else { return };
        let base = self.base_profile();
        let msg = match base {
            None => format!("{} のようです", guess.label),
            Some(p) if p.key != guess.key && profiles::best_vt(p, fh, vt).is_none() => format!(
                "この信号({:.2}kHz)は {} の水晶では説明できません。{} のようです",
                fh / 1000.0, self.profile_label(&self.source_profile), guess.label),
            _ => return,
        };
        // ★**左の見出しの欄(label_col)を置かない。** 空の見出しの幅だけ1行目が
        //   右へずれ、折り返した2行目以降は左端から始まるので、文章がガタガタに
        //   見えた。文は左端から折り返し、ボタンはその下に置く
        ui.add(egui::Label::new(egui::RichText::new(msg).color(theme::OK)).wrap());
        if ui.small_button(format!("{} にする", guess.label)).clicked() {
            send.extend(self.select_input(port, guess.key.to_string()));
            self.scan_after_pick = Some(std::time::Instant::now());
        }
    }

    /// 端子 `port` に信号が来ているか(`watch_signal` の結果)
    fn signal_of(&self, port: profiles::Port) -> Sig {
        if port == profiles::Port::Digital {
            return match self.signal.drgb_fh {
                Some(f) if (10_000..=80_000).contains(&f) => Sig::Yes,
                Some(_) => Sig::No,
                None => Sig::Unknown,
            };
        }
        // ★**選んでいる端子は、MODE に1フレームの組が付いていれば信号あり。**
        //   組は VSYNC と HSYNC が3フレーム続いたときだけ付く(VSYNC が約1.5秒
        //   来なければ 0)。下の1秒窓の fH は、モードを切り替えた直後に前後が
        //   混ざって2回続けて合わず、数秒「信号なし」になる。その間 follow_band が
        //   止まり、31kHz に切り替えたのに PLL が 15kHz のまま7.5秒残った
        //   (2026-11-10 実機)
        if port == self.input_port && !self.standby() {
            let framed = self.shared.mode.lock().unwrap().as_ref().is_some_and(|m| {
                m.frame_clocks > 0 && (10_000_000..=80_000_000).contains(&m.hfreq_mhz_x1000)
            });
            if framed {
                return Sig::Yes;
            }
        }
        if port == self.input_port {
            let s = sig_from_pair(self.signal.fh);
            if s != Sig::Unknown {
                return s;
            }
        }
        // ★**入力3(D-SUB15)は選んでいなくても測れる。** X68000・PC-98・VGA は
        //   HSYNC を別線で出すので、FPGA が生のまま数えている(key 0x2A)。
        //   CSYNC しか出さない機種(MSX)・映像に同期が乗るビデオは TVP の SOG
        //   を通すしかなく、TVP は1系統ずつしか見られないので測れない
        if port == profiles::Port::Rgb15 {
            let s = sig_from_pair(self.signal.raw_fh);
            if s != Sig::Unknown {
                return s;
            }
        }
        // 測れない端子は、最後に選んでいたときの結果を薄く出す
        match self.signal.last.get(&port) {
            Some(Sig::Yes) => Sig::Seen,
            _ => Sig::Unknown,
        }
    }

    /// 信号の有無を測る。毎フレーム呼ぶ(パネルの外。隠していても端子の判定を続ける)。
    ///
    /// ★**TVP の同期検出(reg 14h)は使えない。** 何も繋がっていない SOG 入力でも
    ///   「検出」を返す(docs/design-notes.md)。使えるのは fH の安定性で、
    ///   未接続は範囲外の値をゆっくり漂い、本物は規定値に収束して動かない。
    ///   だから TVP の fH(0x58)を間を空けて2回読み、一致するかを見る。
    ///   ボードは fH を1秒ごとに測り直すので、間隔は1秒より長くする(同じ測定窓を
    ///   2回読むと、漂っていても一致してしまう)。
    ///
    /// デジタルRGB は TVP を通らず、FPGA が別に測っている(0x70)ので、どの端子を
    /// 選んでいても読める。デジタルRGB に対応していないゲートウェアは 0 を返すので
    /// 「信号なし」になる。
    fn watch_signal(&mut self) {
        let now = std::time::Instant::now();
        if self.signal.next_at.is_some_and(|t| now < t) {
            return;
        }
        self.signal.next_at = Some(now + SIGNAL_POLL);
        // 前回の問い合わせの答えを拾う。拾ったら消すので、次に残っているのは
        // 必ず今回の問い合わせへの答え(来なければ None)
        let (fh, dfh, raw) = {
            let mut st = self.shared.config_state.lock().unwrap();
            (st.remove(&protocol::CFG_KEY_FH_TVP), st.remove(&protocol::CFG_KEY_DRGB_FH),
             st.remove(&protocol::CFG_KEY_FH_RAW))
        };
        if self.signal.asked {
            self.signal.fh = [self.signal.fh[1], fh];
            self.signal.drgb_fh = dfh;
            self.signal.raw_fh = [self.signal.raw_fh[1], raw];
            let s = sig_from_pair(self.signal.fh);
            if s != Sig::Unknown {
                self.signal.last.insert(self.input_port, s);
            }
        }
        self.signal.port = Some(self.input_port);
        self.signal.asked = true;
        self.shared.config_get_queue.lock().unwrap().extend([
            protocol::CFG_KEY_FH_TVP,
            protocol::CFG_KEY_DRGB_FH,
            protocol::CFG_KEY_FH_RAW,
        ]);
    }

    /// 届いた MODE を切り替わりの判定へ渡し、黒を解く条件を見る。毎フレーム呼ぶ
    fn track_mode_switch(&mut self) {
        let now = std::time::Instant::now();
        let fresh = self.board_fresh();
        self.mode_switch.set_fresh(fresh);
        let mb = *self.shared.mode_band.lock().unwrap();
        let before = self.mode_log_prev;
        if mb.seq != self.mode_band_seq {
            self.mode_band_seq = mb.seq;
            self.mode_switch.on_mode(mb.band, mb.repeats, mb.vactive, mb.frame_clocks, now);
        }
        // 黒を解くのは、確定した帯域の PLL・位相を follow_band が書き終え、MODE の
        // htotal がその PLL と合ってから(modeswitch.rs)。フレームの幅と横位置は
        // htotal で決まる。★**書き終えたことも見る。** htotal だけを見ていると、
        // follow_band が止まって PLL を書いていないとき(前の帯域の PLL と htotal が
        // 合ってしまう)に、31kHz の信号を 15kHz の PLL のまま映した
        //   ★**PLL が形式で決まる端子(コンポジット)でも、follow_band を待つ。** 管面
        //   (mon_key)を新しい端子の値にするのも follow_band なので、待たずに解くと
        //   前の機種の管面のまま映る(2026-11-10 実機: X68000 → コンポジットで
        //   小さく出て、端子替えの待ち 3.5 秒後に正しい大きさになった)
        let applied = self.mon_key != 0
            && self.mode_switch.band().is_some_and(|b| b == self.band_khz);
        let htotal_ok = applied && (self.pll_locked_by_format() || self.tune_pll_divide <= 0
            || self.shared.mode.lock().unwrap().as_ref()
                .is_some_and(|m| m.htotal as i32 == self.tune_pll_divide));
        self.mode_switch.tick(now, htotal_ok);
        // 調査用: 黒にした・帯域を決めた・黒を解いた、と届いたライン数の変化
        let after = (self.mode_switch.blanking(), self.mode_switch.band());
        let cand = self.mode_switch.cand();
        if before != after || cand.0 != self.mode_log_lines {
            let ev = match (before.0, after.0) {
                (false, true) => "黒にする",
                (true, false) => "黒を解く",
                _ if before.1 != after.1 => "帯域を決める",
                _ => "ライン数",
            };
            eprintln!("[{:7}] SWITCH {ev}  band {:?}  applied {}  lines {} x{}  htotal_ok {}  pll {}",
                      crate::receiver::log_ms(), after.1, self.band_khz, cand.0, cand.1,
                      htotal_ok, self.tune_pll_divide);
            self.mode_log_lines = cand.0;
            self.mode_log_prev = after;
        }
    }

    /// 掴んでいるボードが fH を1フレームごとの組で送るか(CAP_FRAME_CLOCKS)。
    /// 送るなら MODE は信号が変わってすぐ新しくなる
    fn board_fresh(&self) -> bool {
        self.claimed().is_some_and(|mac| {
            self.shared.boards.lock().unwrap().get(&mac)
                .is_some_and(|b| b.caps & protocol::CAP_FRAME_CLOCKS != 0)
        })
    }

    /// 映像を出さずに待つか(取り込みの無い端子を選んでいる)。
    /// デジタルRGB は、取り込めるボード(CAP_DRGB)なら待たない。
    /// ★**ボードが見えないときは待機にしない。** devsim を閉じたりボードの電源を
    ///   切ったりしただけで「未対応」と出ていた。未対応と言えるのは、掴んでいる
    ///   ボードが見えていて CAP_DRGB を持たないときだけ
    fn standby(&self) -> bool {
        !self.input_port.uses_tvp() && self.board_lacks_drgb()
    }

    /// 掴んでいるボードが見えていて、デジタルRGB を取り込めない(CAP_DRGB 無し)か。
    /// ボードが見えないときは分からないので false
    fn board_lacks_drgb(&self) -> bool {
        self.claimed().is_some_and(|mac| {
            self.shared.boards.lock().unwrap().get(&mac)
                .is_some_and(|b| b.caps & protocol::CAP_DRGB == 0)
        })
    }

    /// 選んでいる端子に信号が無いと分かっているか。届いたフレームを描かない。
    ///
    /// ★**無信号でもボードはフレームを送ってくることがある。** TVP は入力が
    ///   無いと H-PLL が外れたまま HSOUT を低い周波数(実測 837Hz)で出し続け、
    ///   ゲートウェアは前の信号で覚えた vtotal 行ごとにフレームを区切る
    ///   (VSOUT 無しの自走)。中身は浮いた入力を ADC で読んだ値なので、緑がかった
    ///   絵が 1〜3 枚/秒で届く。信号のある端子から切り替えたときに出て、電源投入
    ///   直後から無信号ならフレームが来ないので出ない(2026-11-25 入力3で実機)。
    ///   以前はモードの実測値で NO SIGNAL にしていたが、管面の描画を作り直した
    ///   ときに判定が抜けていた。
    fn no_signal(&self) -> bool {
        !self.standby() && self.signal_of(self.input_port) == Sig::No
    }

    /// 掴んでいるボードがデジタルRGB の映像を取り込めるか(CAP_DRGB)
    fn board_drgb(&self) -> bool {
        self.claimed().is_some_and(|mac| {
            self.shared.boards.lock().unwrap().get(&mac)
                .is_some_and(|b| b.caps & protocol::CAP_DRGB != 0)
        })
    }

    /// モードのキーの表示名(31kHz・55Hz / 31kHz 帯 / NTSC)。「帯」は垂直周波数で
    /// 分けていない値(組の無い古いゲートウェアか、以前の版で合わせたもの)
    fn mode_key_label(k: u32) -> String {
        if k == MON_KEY_NTSC {
            return "NTSC".into();
        }
        match geometry::key_fv(k) {
            Some(f) => format!("{}kHz・{f}Hz", geometry::key_band(k)),
            None => format!("{k}kHz 帯"),
        }
    }

    /// いまの機種で合わせた値(しまってから集める)
    fn current_profile_values(&mut self)
        -> (std::collections::BTreeMap<u32, [f32; 4]>, std::collections::BTreeMap<u32, [u32; 2]>) {
        self.stash_geometry();
        let geo = self.geo();
        let mon = self.mon_bands.iter().filter(|((g, _), _)| *g == geo)
            .map(|((_, k), v)| (*k, *v)).collect();
        let pll = self.band_pll.iter().filter(|((g, _), _)| *g == geo)
            .map(|((_, k), v)| (*k, *v)).collect();
        (mon, pll)
    }

    /// いま選んでいる自分用の機種(組み込みなら None)
    fn current_user_machine(&self) -> Option<userprof::UserProfile> {
        self.user_profiles.iter().find(|u| u.key == self.source_profile).cloned()
    }

    fn dot_pll(&self) -> u32 {
        self.shared.mode.lock().unwrap().as_ref().map(|m| u32::from(m.htotal))
            .filter(|&n| n > 0).unwrap_or(self.tune_pll_divide.max(0) as u32)
    }

    fn dot_settings(&self, pll: u32) -> settings::DotSettings {
        let port = self.input_port;
        self.dots.get(&(self.source_profile.clone(), port, pll)).copied()
            .or_else(|| self.user_profiles.iter().find(|u| u.key == self.source_profile)
                .and_then(|u| u.dots.get(&(port, pll))).copied())
            .unwrap_or(settings::DotSettings {
                mode: dots::Mode::Off, phase: 2, inverse: self.dot_a_milli, native_enabled: self.dot_a_milli != 0, native_right: 0,
                tail_enabled: false, tail: Default::default(),
            })
    }

    fn profile_dots(&self) -> std::collections::BTreeMap<(profiles::Port, u32), settings::DotSettings> {
        let mut dots = self.current_user_machine().map(|u| u.dots).unwrap_or_default();
        for ((key, port, pll), d) in &self.dots {
            if *key == self.source_profile {
                dots.insert((*port, *pll), *d);
            }
        }
        let pll = self.dot_pll();
        if pll > 0 && matches!(self.input_port, profiles::Port::Rgb21 | profiles::Port::Rgb15) {
            dots.insert((self.input_port, pll), self.dot_settings(pll));
        }
        dots
    }

    /// 書き出し・複製の際は両端子の手動調整もプロファイルへ取り込む。
    fn arcade_profile_gains(&self) -> std::collections::BTreeMap<(profiles::Port, u16), u32> {
        let mut gains = std::collections::BTreeMap::new();
        if self.base_profile().is_some_and(|p| profiles::is_arcade(p.key)) {
            if let Some(u) = self.current_user_machine() {
                gains = u.gains;
            }
            for port in [profiles::Port::Rgb21, profiles::Port::Rgb15] {
                let owner = profiles::arcade_gain_owner(port, &self.source_profile);
                for key in profiles::GAIN_KEYS {
                    if let Some(&value) = self.reg_overrides.get(&(owner.clone(), key)) {
                        gains.insert((port, key), value);
                    }
                }
            }
        }
        gains
    }

    fn forget_user_gains(&mut self, key: &str) {
        for port in [profiles::Port::Rgb21, profiles::Port::Rgb15] {
            let owner = profiles::arcade_gain_owner(port, key);
            self.reg_overrides.retain(|(g, _), _| g != &owner);
        }
    }

    /// 書き出す内容。自分用の機種ならファイルの値に、合わせた値を重ねる
    fn profile_for_export(&mut self) -> userprof::UserProfile {
        let (mon, pll) = self.current_profile_values();
        let mut u = self.current_user_machine().unwrap_or_else(|| userprof::UserProfile {
            key: String::new(),
            label: format!("{} (調整)", self.profile_label(&self.source_profile)),
            port: self.input_port,
            base: self.source_profile.clone(),
            rotation: None,
            author: String::new(),
            note: String::new(),
            mon: Default::default(),
            pll: Default::default(),
            dots: Default::default(),
            gains: Default::default(),
            palette: None,
        });
        u.rotation = self.profile_rotation();
        u.dots = self.profile_dots();
        u.gains = self.arcade_profile_gains();
        u.mon.extend(mon);
        u.pll.extend(pll);
        if self.input_port == profiles::Port::Digital {
            u.palette = Some(self.palette());
        }
        u
    }

    /// 人に渡すファイルとして書き出す(保存のダイアログ)
    fn export_profile_file(&mut self, ctx: &egui::Context) {
        let u = self.profile_for_export();
        if u.mon.is_empty() && u.pll.is_empty() && u.gains.is_empty() && u.dots.is_empty() {
            self.toasts.notice("この機種はまだ一度も合わせていないので、書き出す値がありません");
            return;
        }
        if self.file_dialog.is_none() {
            let pick = userprof::pick_save_path(ctx, &u.label);
            self.file_dialog = Some((pick, FileJob::ExportProfile(u)));
        }
    }

    /// もらったファイルを自分用の機種として取り込む(開くダイアログ)
    fn import_profile_file(&mut self, ctx: &egui::Context) {
        if self.file_dialog.is_none() {
            self.file_dialog = Some((userprof::pick_open_path(ctx), FileJob::ImportProfile));
        }
    }

    fn import_profile_from(&mut self, path: &std::path::Path) {
        let Some(u) = userprof::read_file(path) else {
            self.toasts.notice("RetroCastX のプロファイルとして読めませんでした(port の行がありません)");
            return;
        };
        if self.user_profiles.iter().any(|x| x.key == u.key) {
            // 同じ名前の機種がある。上書きか別名かを聞く(import_pending_ui)
            self.prof_ui.import_pending = Some(u);
            return;
        }
        self.store_imported(u);
    }

    fn store_imported(&mut self, u: userprof::UserProfile) {
        // 取り込んだ値が効くよう、同じ機種で前に合わせた値は捨てる(上書きのとき)
        match userprof::save(&u) {
            Ok(_) => {
                self.forget_geometry_of(&u.key);
                self.forget_user_gains(&u.key);
                self.user_profiles = userprof::load_all();
                self.toasts.info(format!("{} を取り込みました。入力{} の機種一覧に ★ 付きで出ます",
                                         u.label, u.port.number()));
            }
            Err(e) => self.toasts.notice(format!("取り込めませんでした: {e}")),
        }
    }

    /// 取り込みで名前が重なったときの確認
    fn import_pending_ui(&mut self, ui: &mut egui::Ui) {
        let Some(u) = self.prof_ui.import_pending.clone() else { return };
        ui.label(format!("「{}」と同じ名前の自分用の機種があります。", u.label));
        ui.horizontal_wrapped(|ui| {
            if ui.button("上書きする").clicked() {
                self.prof_ui.import_pending = None;
                self.store_imported(u.clone());
            }
            if ui.button("別の名前で取り込む").clicked() {
                self.prof_ui.import_pending = None;
                let stem = userprof::unique_stem(u.stem(), &self.user_profiles);
                let mut v = u.clone();
                v.key = format!("{}{stem}", userprof::KEY_PREFIX);
                v.label = format!("{} ({stem})", u.label);
                self.store_imported(v);
            }
            if ui.button("やめる").clicked() {
                self.prof_ui.import_pending = None;
            }
        });
    }

    /// 機種の管面と PLL の覚えを消す(設定ファイル側)。消すとファイルの値(初期値)が効く
    fn forget_geometry_of(&mut self, geo: &str) {
        self.dots.retain(|(key, _, _), _| key != geo);
        self.mon_bands.retain(|(g, _), _| g != geo);
        self.band_pll.retain(|(g, _), _| g != geo);
        if self.geo_prof == geo {
            // 次の follow_band で引き直させる(いまの値をしまわずに)
            self.mon_key = 0;
            self.pll_key = 0;
            self.band_khz = 0;
        }
        self.mark_settings_dirty();
    }

    fn create_user_machine(&mut self, label: String) {
        let (mon, pll) = self.current_profile_values();
        let base = match self.current_user_machine() {
            Some(u) => u.base,
            None => self.source_profile.clone(),
        };
        let stem = userprof::unique_stem(&label, &self.user_profiles);
        let u = userprof::UserProfile {
            key: format!("{}{stem}", userprof::KEY_PREFIX),
            label: label.clone(),
            port: self.input_port,
            base,
            rotation: self.profile_rotation(),
            author: String::new(),
            note: String::new(),
            mon,
            pll,
            dots: self.profile_dots(),
            gains: self.arcade_profile_gains(),
            palette: (self.input_port == profiles::Port::Digital).then(|| self.palette()),
        };
        if let Err(e) = userprof::save(&u) {
            self.toasts.notice(format!("作れませんでした: {e}"));
            return;
        }
        self.user_profiles = userprof::load_all();
        let sends = self.select_input(self.input_port, u.key.clone());
        for (k, v) in sends {
            self.send_cfg(k, v);
        }
        self.toasts.info(format!("{label} を作って切り替えました"));
    }

    /// 機種のページの画面モードの行。機種のモード表の行(同じキーはまとめる)に、
    /// 表に無いが値のあるモードと、いま映っているモードを足す
    fn mode_rows(&self) -> Vec<ModeRow> {
        let geo = self.geo();
        let user = self.current_user_machine();
        let prof = match &user {
            Some(u) => u.base_profile(),
            None => profiles::by_key(&self.source_profile),
        };
        let mut rows: Vec<ModeRow> = Vec::new();
        if let Some(p) = prof {
            for km in p.modes {
                let (mk, pk) = (km.mon_key(p), km.pll_key());
                if let Some(r) = rows.iter_mut().find(|r| r.mon_key == mk) {
                    r.names.push(km.name);
                    r.verified &= km.verified;
                    continue;
                }
                rows.push(ModeRow { mon_key: mk, pll_key: pk, names: vec![km.name],
                                    verified: km.verified, known: true, current: false,
                                    in_file: false, state: RowState::Default });
            }
        }
        // 帯域、垂直周波数の昇順に並べる(PLL のキーは 帯域 × 1000 + Hz なので、その順)
        rows.sort_by_key(|r| r.pll_key);
        // 表に無いが、合わせた値かファイルの値があるモード。帯域だけの値(以前の版)は、
        // その帯域の行があればその行の「カスタム(帯域)」として出すので、行にしない
        let mut extra: std::collections::BTreeSet<u32> = std::collections::BTreeSet::new();
        extra.extend(self.mon_bands.keys().filter(|(g, _)| *g == geo).map(|(_, k)| *k));
        extra.extend(self.band_pll.keys().filter(|(g, _)| *g == geo).map(|(_, k)| *k));
        if let Some(u) = &user {
            extra.extend(u.mon.keys().copied());
            extra.extend(u.pll.keys().copied());
        }
        if self.mon_key > 0 {
            extra.insert(self.mon_key);
        }
        for k in extra {
            if rows.iter().any(|r| r.mon_key == k || r.pll_key == k) {
                continue;
            }
            let band_only = geometry::key_fv(k).is_none() && k != MON_KEY_NTSC;
            if band_only && k != self.mon_key
                && rows.iter().any(|r| geometry::key_band(r.pll_key) == k) {
                continue;
            }
            rows.push(ModeRow { mon_key: k, pll_key: k, names: Vec::new(), verified: true,
                                known: false, current: false, in_file: false,
                                state: RowState::Default });
        }
        for r in rows.iter_mut() {
            r.current = self.mon_key > 0 && r.mon_key == self.mon_key;
            r.in_file = user.as_ref().is_some_and(|u| u.mon.contains_key(&r.mon_key)
                                                      || u.pll.contains_key(&r.pll_key));
            r.state = self.row_state(&geo, r.mon_key, r.pll_key);
        }
        rows
    }

    /// 行の状態。このモードの値が設定ファイルにあればカスタム
    fn row_state(&self, geo: &str, mk: u32, pk: u32) -> RowState {
        let has = |k: u32| self.mon_bands.contains_key(&(geo.to_string(), k))
            || self.band_pll.contains_key(&(geo.to_string(), k));
        if has(mk) || (pk != mk && self.band_pll.contains_key(&(geo.to_string(), pk))) {
            return RowState::Custom;
        }
        let (bm, bp) = (geometry::key_band(mk), geometry::key_band(pk));
        let legacy = (bm != mk && self.mon_bands.contains_key(&(geo.to_string(), bm)))
            || (bp != pk && self.band_pll.contains_key(&(geo.to_string(), bp)));
        if legacy { RowState::CustomBand } else { RowState::Default }
    }

    /// 行を既定に戻す(このモードで合わせた値と、帯域ごとの以前の値を消す)
    fn reset_mode(&mut self, mk: u32, pk: u32) {
        let geo = self.geo();
        self.mon_bands.remove(&(geo.clone(), mk));
        self.band_pll.remove(&(geo.clone(), pk));
        // ★**帯域ごとの値も一緒に消す。** 残すと、このモードの値を消した下から帯域の値が
        //   出てきて、押しても「カスタム」から「カスタム(帯域)」になるだけだった
        self.mon_bands.remove(&(geo.clone(), geometry::key_band(mk)));
        self.band_pll.remove(&(geo.clone(), geometry::key_band(pk)));
        if mk == self.mon_key || pk == self.pll_key {
            // 次の follow_band で既定を読み直させる(いまの値はしまわない)
            self.mon_key = 0;
            self.pll_key = 0;
            self.band_khz = 0;
        }
        self.mark_settings_dirty();
        self.toasts.info(format!("{} を既定に戻しました", Self::mode_key_label(mk)));
    }

    /// 合わせた値を自分用の機種のファイルへ移す。移した値がその機種の既定になる
    fn save_mode_to_user_machine(&mut self, mk: u32, pk: u32) {
        let Some(mut u) = self.current_user_machine() else { return };
        let geo = u.key.clone();
        let current = mk == self.mon_key;
        let mon = self.mon_bands.get(&(geo.clone(), mk)).copied()
            .or_else(|| current.then_some(self.mon));
        let pll = self.band_pll.get(&(geo.clone(), pk)).copied()
            .or_else(|| (pk == self.pll_key)
                .then(|| [self.tune_pll_divide.max(0) as u32, self.tune_phase as u32]));
        if let Some(v) = mon {
            u.mon.insert(mk, v);
        }
        if let Some(v) = pll {
            u.pll.insert(pk, v);
            let pll = if current { self.dot_pll() } else { v[0] };
            if pll > 0 {
                u.dots.insert((self.input_port, pll), self.dot_settings(pll));
            }
        }
        self.mon_bands.remove(&(geo.clone(), mk));
        self.band_pll.remove(&(geo.clone(), pk));
        if current {
            // いまの値がそのまま既定になった。しまい直さないよう、読み込んだ値として控える
            self.mon_loaded = self.mon;
            self.pll_loaded = [self.tune_pll_divide.max(0) as u32, self.tune_phase as u32];
        }
        self.mark_settings_dirty();
        self.replace_user_machine(u);
        self.toasts.info(format!("{} をこの機種に保存しました", Self::mode_key_label(mk)));
    }

    /// 自分用の機種のファイルからモードを消す(表に無いモードの片付け)
    fn remove_mode_from_user_machine(&mut self, mk: u32, pk: u32) {
        let Some(mut u) = self.current_user_machine() else { return };
        u.mon.remove(&mk);
        u.pll.remove(&pk);
        let geo = u.key.clone();
        self.mon_bands.remove(&(geo.clone(), mk));
        self.band_pll.remove(&(geo, pk));
        if mk == self.mon_key {
            self.mon_key = 0;
            self.pll_key = 0;
            self.band_khz = 0;
        }
        self.mark_settings_dirty();
        self.replace_user_machine(u);
    }

    /// 名前だけ変える(キー = ファイル名は変えない。合わせた値の持ち主なので)
    fn rename_user_machine(&mut self, u: &userprof::UserProfile, label: String) {
        let mut u = u.clone();
        u.label = label;
        self.replace_user_machine(u);
    }

    /// 元にした機種を `base` に替えた写し。いまの端子で選べなくなるものは None。
    ///
    /// 管面・PLL はそのまま持つ。元の機種から借りていた回転と、アーケードだけが機種
    /// ごとに持つゲインは、替えた後も絵が変わらないように、いまの値を書き込む
    fn with_base(&self, u: &userprof::UserProfile, base: &str) -> Option<userprof::UserProfile> {
        let mut new = u.clone();
        new.base = base.to_string();
        let to = new.base_profile();
        if (to.is_none() && !(base.is_empty() && u.port.has_generic()))
            || !new.on_port(self.input_port)
        {
            return None;
        }
        // 自分の回転を持たなければ、元の機種の既定か、映像モードごとの回転を使っている
        let default_rotation = |p: Option<&profiles::Profile>| p.and_then(|p| p.default_rotation());
        if u.rotation.is_none() && !self.rotations.contains_key(&u.key)
            && default_rotation(u.base_profile()) != default_rotation(to)
        {
            new.rotation = Some(self.rotate);
        }
        if to.is_some_and(|p| profiles::is_arcade(p.key)) {
            let port = self.input_port;
            let owner = profiles::arcade_gain_owner(port, &u.key);
            // 前にアーケードを元にしていたときの値があれば、それを使う
            let known = profiles::GAIN_KEYS.iter().any(|&k| u.gains.contains_key(&(port, k))
                || self.reg_overrides.contains_key(&(owner.clone(), k)));
            if let Some(p) = self.regs_profile().filter(|_| !known) {
                new.gains.extend(self.input_regs_with_overrides(p).into_iter()
                    .filter(|(k, _)| profiles::GAIN_KEYS.contains(k))
                    .map(|(k, v)| ((port, k), v)));
            }
        }
        Some(new)
    }

    /// 自分用の機種の、元にした機種(水晶の候補と、同期の受け方などの入力設定)を替える。
    ///
    /// ★**スキャンはかけない。** 合わせてある PLL を、新しい元の機種の水晶で上書きして
    ///   しまう。同期の受け方だけを替えたいときに、合わせ直しになる
    fn change_user_base(&mut self, u: &userprof::UserProfile, base: &str) {
        let Some(new) = self.with_base(u, base) else { return };
        if let Err(e) = userprof::save(&new) {
            self.toasts.notice(format!("保存できませんでした: {e}"));
            return;
        }
        if let Some(slot) = self.user_profiles.iter_mut().find(|x| x.key == new.key) {
            *slot = new;
        }
        let sends = self.select_input(self.input_port, u.key.clone());
        for (k, v) in sends {
            self.send_cfg(k, v);
        }
    }

    /// 自分用の機種を差し替えて、すぐファイルへ書く
    fn replace_user_machine(&mut self, u: userprof::UserProfile) {
        if let Err(e) = userprof::save(&u) {
            self.toasts.notice(format!("保存できませんでした: {e}"));
        }
        if let Some(slot) = self.user_profiles.iter_mut().find(|x| x.key == u.key) {
            *slot = u;
        }
    }

    fn delete_user_machine(&mut self, u: &userprof::UserProfile) {
        if let Err(e) = userprof::delete(u) {
            self.toasts.notice(format!("削除できませんでした: {e}"));
            return;
        }
        self.forget_geometry_of(&u.key);
        self.forget_user_gains(&u.key);
        self.user_profiles = userprof::load_all();
        if self.source_profile == u.key {
            let port = self.input_port;
            let sends = self.select_input(port, port.default_profile().to_string());
            for (k, v) in sends {
                self.send_cfg(k, v);
            }
        }
        self.toasts.info(format!("{} を削除しました", u.label));
    }

    /// 配信用クリーン出力の操作。**配信中いちばん触るものなので上に出す。**
    /// 低遅延全画面への切り替え。
    ///
    /// ★**ウィンドウを全画面にしても低遅延にはならない。** ウィンドウは eframe の
    ///   再描画(60Hz 刻み)と macOS の合成を通る。低遅延全画面(`--fullscreen`)は
    ///   専用スレッドがフレーム到着で present し、全画面なので合成を素通りする
    ///   (client/README.md の検証)。eframe と同じプロセスで作り直せないので、
    ///   **このアプリを全画面モードで起動し直す。** ESC で抜けるとウィンドウに戻る。
    fn lowlat_fs_ui(&mut self, ui: &mut egui::Ui) {
        let vrr_ng = self.vrr_unavailable();
        // 同期が働くときは、描き方も vsync もそちらが決める
        let vrr_on = self.fs_vrr && vrr_ng.is_none();
        ui.horizontal(|ui| {
            let r = ui.add_enabled(self.only_window, egui::Button::new("低遅延全画面"));
            let r = if self.only_window {
                r.on_hover_text(
                    "映像だけを全画面に出し、遅延を最小にする(画面中央で約1フレーム)。\n\
                     切り替え時に一瞬途切れる。⌘F で入り、ESC か ⌘F でこのウィンドウに戻る。\n\
                     全画面の中の ⌘I で Metal の性能表示(HUD)を出し入れできる。\n\
                     ウィンドウの全画面(緑ボタン)は macOS の合成を通るので遅い")
            } else {
                r.on_disabled_hover_text(
                    "Viewer のウィンドウが複数開いているので使えません。\n\
                     1枚にすると押せます(低遅延全画面は全部の窓を閉じて起動し直すため)")
            };
            if r.clicked() {
                self.want_lowlat_fs = true;
            }
            if ui.add_enabled(!vrr_on, egui::Checkbox::new(&mut self.fs_vsync, "vsync"))
                .on_disabled_hover_text("可変リフレッシュに同期するときは、いつも vsync で出します")
                .on_hover_text(
                    "モニタのリフレッシュに合わせて出す。画面の途中の継ぎ目\n\
                     (ティアリング)が消える代わりに遅れる。\n\
                     60Hz で +約22ms。120Hz 以上のモニタなら差は小さい")
                .changed()
            {
                self.mark_settings_dirty();
            }
        });
        ui.add_enabled_ui(!vrr_on, |ui| ui.horizontal(|ui| {
            theme::label_col(ui, "描き方");
            let label = |n: u32| if n == 0 { "1フレームずつ".to_string() }
                                 else { format!("{n} 分割") };
            let before = self.fs_slices;
            egui::ComboBox::from_id_salt("fs_slices")
                .selected_text(label(self.fs_slices))
                .show_ui(ui, |ui| {
                    for n in [0, 2, 4, 8, 16] {
                        ui.selectable_value(&mut self.fs_slices, n, label(n));
                    }
                })
                .response
                .on_hover_text(
                    "低遅延全画面で、届いたラインから順に画面へ出す。\n\
                     「1フレームずつ」はフレームが全部届いてから出すので、画面の上端でも\n\
                     1フレーム(55Hz なら 18ms)待つ。分割するとその待ちが 1/分割数 になる。\n\
                     まだ届いていない行は前のフレームのまま残るので、動きの速い場面では\n\
                     帯の境目に継ぎ目が出る(vsync なしのティアリングと同じ種類)");
            if self.fs_slices != before {
                self.mark_settings_dirty();
            }
        }));
        // 使えないモニタでも、入っているチェックは外せるようにしておく
        let r = ui.add_enabled(vrr_ng.is_none() || self.fs_vrr,
            egui::Checkbox::new(&mut self.fs_vrr, "可変リフレッシュに同期(実験)"));
        let about = "FreeSync などのモニタを、映像の垂直周波数の整数倍で動かします\n\
                     (X68000 の 55.46Hz なら4倍の約222Hz)。倍率は自動で選びます。\n\
                     遅延がほぼ一定になり、ティアリングも出ません。\n\
                     ただし平均の遅延は、8分割・vsync なしより大きくなります\n\
                     (240Hz のモニタの実測で 0.7〜3.8ms)。";
        let r = if cfg!(target_os = "macos") {
            r.on_hover_text(format!("{about}\n全画面のあいだだけ、モニタを可変リフレッシュに切り替えます"))
        } else {
            r.on_hover_text(format!("{about}\n先に OS とモニタの設定で、可変リフレッシュを有効にしてください"))
        };
        let r = r.on_disabled_hover_text(vrr_ng.unwrap_or_default());
        if r.changed() {
            self.mark_settings_dirty();
        }
        if let Some(why) = vrr_ng.filter(|_| self.fs_vrr) {
            ui.colored_label(theme::AMBER, why);
        }
    }

    /// このウィンドウのモニタで、可変リフレッシュに同期できない理由。macOS 以外は
    /// 調べる手段が無いので、できるものとして扱う
    fn vrr_unavailable(&mut self) -> Option<&'static str> {
        #[cfg(target_os = "macos")]
        {
            // モードの一覧を取り直すので、描くたびには調べない
            const EVERY: std::time::Duration = std::time::Duration::from_secs(2);
            if let Some((_, ng)) = self.vrr_seen.filter(|(t, _)| t.elapsed() < EVERY) {
                return ng;
            }
            let ng = vrr::unavailable(self.monitor_at);
            self.vrr_seen = Some((std::time::Instant::now(), ng));
            ng
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = &self.vrr_seen;
            None
        }
    }

    fn clean_out_ui(&mut self, ui: &mut egui::Ui) {
        let before = self.clean_size;
        ui.horizontal(|ui| {
            // 配信用のクリーン出力。UIもベゼルも無い別ウィンドウを出す。
            // 行のラベルはセクション名と重複するので置かない。
            let mut on = self.clean_open;
            if ui.checkbox(&mut on, "別窓")
                .on_hover_text(
                    "映像だけを描く別ウィンドウを開きます。\n\
                     OBS の「ウィンドウキャプチャ」でこれを掴むと、\n\
                     調整UIやベゼルを写さずに配信ソースにできます。\n\
                     Windows ではキャプチャ方法を「新方式 (WGC)」にしてください\n\
                     (「自動」は BitBlt になり、絵が止まります)。\n\
                     「ゲームキャプチャ」では本体の画面が映ります。")
                .changed()
            {
                self.clean_open = on;
                self.mark_settings_dirty();
            }
            let mut nodec = self.clean_undecorated;
            if ui.checkbox(&mut nodec, "枠なし")
                .on_hover_text(
                    "タイトルバーを消します。OBS のウィンドウキャプチャは\n\
                     タイトルバーごと取り込むので、既定で消しています。\n\
                     枠なしのときは映像のどこを掴んでもウィンドウを動かせます。")
                .changed()
            {
                self.clean_undecorated = nodec;
                self.mark_settings_dirty();
            }
            size_combo(ui, "clean_size", &mut self.clean_size)
                .on_hover_text(
                    "ウィンドウの内寸。**映像の解像度が変わっても変えません**。\n\
                     変えると OBS 側のソースサイズが動いて配信が崩れるためです。\n\
                     中の映像はアスペクトを保って収め、余りは黒で埋めます。\n\
                     縦画面のゲームを回転して映すときは「3:4 縦長」から選んでください。");
        });
        // 別窓を開く前に大きさを直せるよう、開いていなくても出す
        if self.receiving_video() {
            let aspect = cleanout::display_aspect(self.shown_tube_aspect(), self.rotate);
            direction_hint(ui, aspect, "配信窓", &mut self.clean_size);
        }
        if self.clean_size != before {
            self.mark_settings_dirty();
        }
    }

    /// CONFIG をボードへ送る。未確認の送信として記録し、設定も保存する。
    fn queue_config(&mut self, send: Vec<(u16, u32)>) {
        if send.is_empty() {
            return;
        }
        if self.gain_run.is_some() && send.iter().any(|(k, _)| profiles::GAIN_KEYS.contains(k)) {
            self.cancel_gain();
        }
        self.remember_user_regs(&send);
        let now = std::time::Instant::now();
        for (k, v) in &send {
            self.tune_pending.insert(*k, (*v, now));
        }
        self.shared.config_queue.lock().unwrap().extend(send);
        self.mark_settings_dirty();
    }

    /// 鳴らしている系統を「RGB + S/PDIF」の形で
    fn audio_mask_names(mask: u8) -> String {
        let v: Vec<&str> = AUDIO_SRC_ORDER.iter()
            .filter(|&&s| mask & (1 << s) != 0)
            .map(|&s| AUDIO_SRC_NAMES[s as usize])
            .collect();
        if v.is_empty() { "off".into() } else { v.join(" + ") }
    }

    /// 端子 `port` で鳴らす系統(決めていなければ既定 = 配線で組になっている系統)
    fn audio_route(&self, port: profiles::Port) -> u8 {
        self.audio_routes.get(&port).copied().unwrap_or_else(|| settings::default_route(port))
    }

    /// いまの端子の割り当てから鳴らす系統を決め、再生器へ渡す。**毎フレーム呼ぶ。**
    ///
    /// ★**入力を切り替えたら音声も付いてくるべき。** v1.0 基板はアナログ音声の
    ///   ADC を映像の系統ごとに持っている(15ピン / 21ピン / 小亀基板の RCA)ので、
    ///   どれと組になるかは配線で決まっている(`Port::audio_src`)。それが既定。
    ///
    /// ★**それで済まない組み合わせは端子ごとに決める。** X68000 を S/PDIF で
    ///   つなぐ、PC-9801 の音を RCA から入れる、など。以前は音声を1つ選ぶ欄と
    ///   「S/PDIF を混ぜる」だけで、端子を替えるたびに音声のページを開いて
    ///   選び直す必要があった。
    ///
    /// 再生器はどの系統も常に受けているので、ここを変えてもデバイスは開き直さない。
    fn update_auto_audio(&mut self) {
        let mask = self.audio_route(self.input_port);
        if mask != self.audio_mask {
            self.audio_mask = mask;
            self.mark_settings_dirty();
        }
        self.shared.mix.set(mask, self.audio_gains);
    }

    /// 映像の端子ごとに、どの音声を鳴らすか。行が映像の端子、列が音声の系統。
    ///
    /// 既定は配線で組になっている系統で、列を映像の端子と同じ順に並べてあるので
    /// チェックが斜めに並ぶ。複数入れれば混ぜて鳴らす。
    fn audio_routes_ui(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        egui::Grid::new("audio_routes")
            .num_columns(1 + AUDIO_SRC_ORDER.len())
            .spacing([6.0, 4.0])
            .show(ui, |ui| {
                ui.label("");
                for &s in &AUDIO_SRC_ORDER {
                    ui.label(egui::RichText::new(AUDIO_SRC_NAMES[s as usize]).size(11.0));
                }
                ui.end_row();
                for port in profiles::Port::ALL {
                    let now = port == self.input_port;
                    let name = format!("入力{} {}", port.number(), port.jack());
                    let text = egui::RichText::new(name).size(11.5);
                    ui.label(if now { text.color(theme::ACCENT) } else { text });
                    let mut m = self.audio_route(port);
                    let def = settings::default_route(port);
                    for &s in &AUDIO_SRC_ORDER {
                        let bit = 1u8 << s;
                        let mut on = m & bit != 0;
                        let r = ui.checkbox(&mut on, "");
                        let r = if def & bit != 0 {
                            r.on_hover_text("この端子と組になっている音声(既定)")
                        } else {
                            r
                        };
                        if r.changed() {
                            m ^= bit;
                            changed = true;
                        }
                    }
                    if m == def {
                        self.audio_routes.remove(&port);
                    } else {
                        self.audio_routes.insert(port, m);
                    }
                    ui.end_row();
                }
            });
        ui.horizontal(|ui| {
            let names = Self::audio_mask_names(self.audio_mask);
            ui.label(egui::RichText::new(format!("いま鳴っている音声: {names}"))
                .size(11.5).color(panel::MUTED));
            if !self.audio_routes.is_empty() && ui.small_button("既定に戻す").clicked() {
                self.audio_routes.clear();
                changed = true;
            }
        });
        if changed {
            self.mark_settings_dirty();
            self.update_auto_audio();
        }
    }

    /// 系統ごとの音量。全体の音量(`volume_ui`)の手前で掛かる。
    ///
    /// ★**系統ごとにレベルが揃っている保証は無い。** S/PDIF は別機材の音、RCA は
    ///   機種によって出力レベルが違う。混ぜるときに片方だけ大きい、を直す所。
    ///   届いているかも並べる(選んでいない系統も数えている)。
    fn audio_gains_ui(&mut self, ui: &mut egui::Ui) {
        use std::sync::atomic::Ordering::Relaxed;
        let astats = self.shared.audio.lock().unwrap().clone();
        let before = self.audio_gains;
        theme::align_sliders(ui);
        for &s in &AUDIO_SRC_ORDER {
            let i = s as usize;
            ui.horizontal(|ui| {
                theme::label_col(ui, AUDIO_SRC_NAMES[i]);
                ui.add(egui::Slider::new(&mut self.audio_gains[i], 0.0..=2.0).show_value(false));
                ui.monospace(format!("{:3.0}%", self.audio_gains[i] * 100.0));
                if let Some(a) = &astats {
                    let st = &a.src[i];
                    let note = if st.packets.load(Relaxed) == 0 {
                        "来ていません".to_string()
                    } else {
                        audio::describe_rate(st.rate.load(Relaxed) as u32)
                    };
                    ui.label(egui::RichText::new(note).size(10.5).color(panel::MUTED));
                }
            });
        }
        if self.audio_gains != before {
            self.mark_settings_dirty();
            self.shared.mix.set(self.audio_mask, self.audio_gains);
        }
    }

    /// LED の送信スレッドへいまの設定を渡す(同じなら何も起きない)。
    fn push_led_request(&mut self) {
        let want = self.led_control.then(|| self.leds.clone());
        self.led_req.lock().unwrap().want = want;
    }

    /// ボードのLED(小亀基板のLED列と、メイン基板の状態LED)。
    ///
    /// ★**状態LEDの色はボードが決める**(赤=Viewer無し / 橙=見つけているが
    ///   受信していない / 青=送信中)。Viewer から変えるのは明るさだけ。
    ///   Viewer が居ないときにこそ意味のある表示なので、Viewer に握らせない。
    fn led_ui(&mut self, ui: &mut egui::Ui) {
        let before = (self.led_control, self.leds.clone());
        let caps = self.claimed()
            .and_then(|mac| self.shared.boards.lock().unwrap().get(&mac).map(|b| b.caps))
            .unwrap_or(0);
        ui.checkbox(&mut self.led_control, "Viewer から設定する")
            .on_hover_text(
                "外すと、ボードの既定(ゆっくりしたレインボー)のままにします。\n\
                 設定はボードに残らないので、電源を入れ直すたびに送り直します\n\
                 (「切断中」だけはボードに保存します)");
        ui.add_enabled_ui(self.led_control, |ui| {
            let l = &mut self.leds;
            ui.horizontal(|ui| {
                theme::label_col(ui, "効果");
                egui::ComboBox::from_id_salt("led_effect")
                    .selected_text(l.effect.label())
                    .width(120.0)
                    .show_ui(ui, |ui| {
                        for e in leds::Effect::ALL {
                            ui.selectable_value(&mut l.effect, e, e.label());
                        }
                    });
                if l.effect.uses_color() {
                    ui.color_edit_button_srgb(&mut l.color);
                }
            });
            if l.effect.uses_period() {
                ui.horizontal(|ui| {
                    theme::label_col(ui, "周期");
                    ui.add(egui::Slider::new(&mut l.period_ms, 200..=20_000)
                        .logarithmic(true).suffix(" ms"));
                });
            }
            if l.effect == leds::Effect::Rainbow {
                ui.horizontal(|ui| {
                    theme::label_col(ui, "色のずれ");
                    ui.add(egui::Slider::new(&mut l.spread_pct, 0..=100).suffix(" %"))
                        .on_hover_text("0% で全部同じ色、100% で並び全体に虹が1周");
                });
            }
            ui.horizontal(|ui| {
                theme::label_col(ui, "明るさ");
                ui.add(egui::Slider::new(&mut l.bright, 0..=255));
            });
            ui.horizontal(|ui| {
                theme::label_col(ui, "LEDの数");
                ui.add(egui::Slider::new(&mut l.count, 1..=leds::MAX_LEDS))
                    .on_hover_text("小亀基板に載っている LED の個数");
            });
            // Viewer が居ないあいだの動作。ボードが自分でやり、EEPROM に焼く
            // (古いゲートウェアは知らないキーなので選べなくする)
            let idle_ok = caps & protocol::CAP_LED_IDLE != 0;
            ui.horizontal(|ui| {
                theme::label_col(ui, "切断中");
                ui.add_enabled_ui(idle_ok, |ui| {
                    egui::ComboBox::from_id_salt("led_idle")
                        .selected_text(l.idle.label())
                        .width(120.0)
                        .show_ui(ui, |ui| {
                            for e in leds::Idle::ALL {
                                ui.selectable_value(&mut l.idle, e, e.label());
                            }
                        });
                })
                .response
                .on_hover_text(
                    "Viewer が繋がっていない(映像を送っていない)ときの小亀基板のLED。\n\
                     呼吸は弱い明るさでゆっくり明滅し、色は上の効果のまま。\n\
                     ボードの EEPROM に保存するので、電源を入れた直後から効きます");
                if !idle_ok {
                    ui.weak("gw-v1.4.0 以降");
                }
            });
            ui.horizontal(|ui| {
                theme::label_col(ui, "状態LED");
                ui.add(egui::Slider::new(&mut l.status_bright, 0..=255))
                    .on_hover_text(
                        "メイン基板の状態LEDの明るさ。色はボードが決めます\n\
                         (赤=Viewer無し / 橙=見つけているが受信していない / 青=送信中)");
            });
        });
        let status = self.led_req.lock().unwrap().status.clone();
        if self.led_control && !status.is_empty() {
            ui.weak(status);
        }
        if (self.led_control, self.leds.clone()) != before {
            self.mark_settings_dirty();
            self.push_led_request();
        }
    }

    /// 音量。よく触るのでパネル上部に置く。
    fn volume_ui(&mut self, ui: &mut egui::Ui) {
        let astats = self.shared.audio.lock().unwrap().clone();
        // 音量。ミュートは値を保持したままゲインだけ0にする
        let (vol0, mute0) = (self.audio_volume, self.audio_muted);
        ui.horizontal(|ui| {
            theme::label_col(ui, "音量");
            let icon = if self.audio_muted { "🔇" } else { "🔊" };
            if ui.button(icon).on_hover_text("mute").clicked() {
                self.audio_muted = !self.audio_muted;
            }
            ui.spacing_mut().slider_width = 150.0;
            ui.add(
                egui::Slider::new(&mut self.audio_volume, 0.0..=1.5)
                    .show_value(false),
            );
            ui.monospace(format!("{:3.0}%", self.audio_volume * 100.0));
        });
        if self.audio_volume != vol0 || self.audio_muted != mute0 {
            self.mark_settings_dirty();
        }
        let _ = astats;
        self.apply_gain();
    }

    /// 音量とミュートを再生側へ渡す(ホームの音量と音声ページの音量で共用)
    fn apply_gain(&mut self) {
        let g = if self.audio_muted { 0.0 } else { self.audio_volume };
        *self.shared.gain.lock().unwrap() = Some(g);
        if let Some(a) = self.shared.audio.lock().unwrap().as_ref() {
            audio::AudioPlayer::set_gain(a, g);
        }
    }

    fn audio_ui(&mut self, ui: &mut egui::Ui) {
        use std::sync::atomic::Ordering::Relaxed;
        let now = self.shared.audio_now.lock().unwrap().clone();
        let astats = self.shared.audio.lock().unwrap().clone();

        let mut request: Option<receiver::AudioRequest> = None;


        // 出力デバイス
        let mut dev = self.audio_device_sel.clone();
        ui.horizontal(|ui| {
            ui.label("out");
            let sel_text = dev.clone().unwrap_or_else(|| "(system default)".to_string());
            egui::ComboBox::from_id_salt("audio_dev")
                .selected_text(sel_text)
                .width(180.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut dev, None, "(system default)");
                    for d in &self.audio_devices {
                        ui.selectable_value(&mut dev, Some(d.clone()), d);
                    }
                });
            if ui.small_button("⟳").on_hover_text("rescan devices").clicked() {
                self.audio_devices = audio::output_devices();
            }
        });
        if dev != self.audio_device_sel {
            self.audio_device_sel = dev.clone();
            self.mark_settings_dirty();
            request = Some(receiver::AudioRequest { device: dev });
        }

        // 溜め(遅延)。★**選んだ瞬間に再生器を開き直す。** デバイスのバッファも
        //   溜めに合わせて変えるので、開き直さないと効かない。開き直しで一瞬
        //   (溜めの分だけ)無音になるが、ユーザーが選んだときだけなので許す。
        let mut buf_ms = self.audio_buffer_ms;
        ui.horizontal(|ui| {
            ui.label("buffer");
            egui::ComboBox::from_id_salt("audio_buf")
                .selected_text(format!("{buf_ms} ms"))
                .width(80.0)
                .show_ui(ui, |ui| {
                    for ms in [10u32, 15, 20, 30, 40, 60, 80, 120] {
                        ui.selectable_value(&mut buf_ms, ms, format!("{ms} ms"));
                    }
                })
                .response
                .on_hover_text("小さいほど音の遅れが減るが、途切れやすくなる。\n\
                                途切れる(underruns が増える)なら1段上げる");
        });
        if buf_ms != self.audio_buffer_ms {
            self.audio_buffer_ms = buf_ms;
            self.shared.audio_buffer_ms.store(buf_ms, Relaxed);
            self.mark_settings_dirty();
            request.get_or_insert(receiver::AudioRequest {
                device: self.audio_device_sel.clone(),
            });
        }

        if let Some(req) = request {
            *self.shared.audio_request.lock().unwrap() = Some(req);
        }

        match astats {
            Some(a) => {
                let rate = a.device_rate.load(Relaxed).max(1);
                ui.monospace(format!(
                    "{}  {} Hz",
                    if a.playing.load(Relaxed) { "playing" } else { "buffering" },
                    rate
                ));
                if !now.device.is_empty() {
                    if self.show_advanced {
                        ui.monospace(format!("dev {}", now.device));
                    }
                    // ★**選んだデバイスと実際に開いたデバイスが違うことを黙らない。**
                    //   見つからないと既定デバイスへ落ちる仕様なので、ユーザーからは
                    //   「音が鳴らない」としか見えない。実機で起きた(2026-09-06)。
                    //   2秒ごとに開き直しを試みているので、繋ぎ直せば自然に直る。
                    if let Some(w) = now.wanted.as_ref() {
                        if !w.is_empty() && *w != now.device {
                            ui.colored_label(theme::AMBER, format!(
                                "「{w}」を開けないので「{}」で鳴っています。\n\
                                 接続を確認してください(開けるようになれば自動で切り替わります)",
                                now.device));
                        }
                    }
                }
                ui.monospace(format!(
                    "buffered {:.0} ms  pkts {}",
                    a.buffered.load(Relaxed) as f64 * 1000.0 / rate as f64,
                    a.packets.load(Relaxed)
                ));
                // ★**体感の遅延は溜めだけではない。** 出力側(デバイス+OS)の分を
                //   足して見せないと、溜めを削っても縮まない理由が分からない。
                //   複数出力装置や Bluetooth はここが大きい。
                let out_ms = a.out_latency_us.load(Relaxed) as f64 / 1000.0;
                let dev_buf = a.dev_buffer_frames.load(Relaxed);
                ui.monospace(format!(
                    "遅延 ≈ {:.0} ms (溜め {:.0} + 出力 {:.0})  dev buf {}",
                    a.buffered.load(Relaxed) as f64 * 1000.0 / rate as f64 + out_ms,
                    a.buffered.load(Relaxed) as f64 * 1000.0 / rate as f64,
                    out_ms,
                    if dev_buf == 0 { "既定".to_string() } else { format!("{dev_buf} f") }));
                ui.monospace(format!(
                    "underruns {}  dropped {}",
                    a.underruns.load(Relaxed),
                    a.dropped.load(Relaxed)
                ));
                // ★**枯渇の原因を分けるための表示。** 「無着」は枯渇した瞬間に
                //   最後の到着から何ms経っていたか。溜め(約80ms)以上なら音声が
                //   届いていない(ネットワーク/受信の停止)、短ければ出力側が一度に
                //   大きく読んだ(cb がそれを示す)。gap max は枯渇に至らなかった
                //   分も含めた到着間隔の最大で、どこまで余裕が削られていたかが分かる。
                let ms = |us: u64| us as f64 / 1000.0;
                let last = a.last_underrun_us.load(Relaxed);
                let mut line = format!(
                    "gap max {:.0} ms  cb max {} f",
                    ms(a.arrival_gap_max_us.load(Relaxed)),
                    a.cb_frames_max.load(Relaxed));
                if last > 0 {
                    let ago = a.now_us().saturating_sub(last) / 1_000_000;
                    line += &format!(
                        "\nlast underrun {}分{}秒前  無着 {:.0} ms",
                        ago / 60, ago % 60,
                        ms(a.last_underrun_gap_us.load(Relaxed)));
                }
                ui.monospace(line);
            }
            None => {
                ui.monospace("stopped");
            }
        }
    }
}

impl Session {
    /// 枠なしの管面の比(回転前)。シェーダが絵を描く比と同じもの(render::tube_aspect)
    fn shown_tube_aspect(&self) -> f32 {
        render::tube_aspect(&self.render_params(), self.frame_size.0, self.frame_size.1)
    }

    fn render_params(&self) -> render::Params {
        let m = self.shared.mode.lock().unwrap().clone();
        // 実測した有効映像の外接矩形。MODEの hactive はラインバッファの幅(定数 2048)で
        // 有効映像の幅ではないため、管面の中心と縦の連動にはこの実測値を使う
        // 1ラインが何スロットを占めるか(MODEの mflags bit0 = インターレース)
        let slot_k: u32 = match m.as_ref() {
            Some(m) if m.mflags & 0x0001 != 0 => 1,
            _ => 2,
        };
        // vtotal を平滑する。**262/263 の交互は正常なので、その平均(262.5)を使う。**
        // モードが変わったときだけ即座に飛ばす(追従を待つと一瞬絵が伸びる)。
        // 時定数は**経過時間**で効かせる。ここは描画のたびに呼ばれるが、raw の
        // 出どころ(MODE)は1秒に1〜2回しか更新されないので、フレーム数で減衰させると
        // 同じ値へ収束しきって平均にならない(render.rs の smooth_vtotal 参照)。
        {
            let now = std::time::Instant::now();
            let dt = self
                .vtotal_last_t
                .get()
                .map_or(1.0 / 60.0, |t| now.duration_since(t).as_secs_f32());
            self.vtotal_last_t.set(Some(now));
            let raw = m.as_ref().map_or(0.0, |m| (m.vtotal as u32 * slot_k) as f32);
            let id = m.as_ref().map_or(u16::MAX, |m| m.mode_id as u16);
            let reset = id != self.vtotal_mode_id.get();
            self.vtotal_smooth
                .set(render::smooth_vtotal(self.vtotal_smooth.get(), raw, reset, dt));
            if raw > 0.0 {
                self.vtotal_mode_id.set(id);
            }
        }
        let act = {
            let st = self.shared.stats.lock().unwrap();
            // span_* は「明るい画素が1つでもある行/列」の外接矩形。active_* は
            // 「20%以上の行が明るい列」なので、細い線ばかりの画面ではベタ塗りの
            // ブロックだけに縮む(実機で幅125になった)。
            //
            // ★**2つの矩形を合わせた範囲(和集合)を使う。** span_* は明るさの
            //   しきい値が高く、暗い部分を落とす。Mac の壁紙(下ほど暗い青の
            //   グラデーション)の XGA で span_* の高さが 768 ではなく 634 になり、
            //   「画に合わせる」が縦を小さく取って下が切れた(2026-12-05)。
            //   どちらも内容から測る下限で外れ方が違うので、広い方を採る
            let span = (st.span_x as u32, st.span_y as u32, st.span_w as u32, st.span_h as u32);
            let act = (st.active_x as u32, st.active_y as u32,
                       st.active_w as u32, st.active_h as u32);
            geometry::union_rect(span, act)
        };
        let p = geometry::params(m.as_ref(), self.vtotal_smooth.get(), act, &geometry::Inputs {
            rotate: self.rotate,
            tube: self.tube_aspect_eff(),
            filter: self.filter,
            window: self.window,
            time_based: self.tube_time_based,
            mon: self.mon,
            vbp: self.tune_vbp.max(0) as u32,
        });
        render::Params { dots512: self.frame_dots512.map(|g| g.uniform()), ..p }
    }

    /// 実行時に調整できるキーの一覧。読み戻しと表示の同期に使う
    const TUNE_KEYS: [u16; 19] = [
        protocol::CFG_KEY_VBP,
        protocol::CFG_KEY_HS_OFFSET,
        protocol::CFG_KEY_PLL_DIVIDE,
        protocol::CFG_KEY_VIDEO_BW,
        protocol::CFG_KEY_PHASE,
        protocol::CFG_KEY_FULL_LINE,
        protocol::CFG_KEY_FRAME_SKIP,
        protocol::CFG_KEY_GAIN_R,
        protocol::CFG_KEY_GAIN_G,
        protocol::CFG_KEY_GAIN_B,
        protocol::CFG_KEY_COARSE_GAIN_GB,
        protocol::CFG_KEY_COARSE_GAIN_R,
        protocol::CFG_KEY_PIXFMT,
        protocol::CFG_KEY_SOG_THRESH,
        protocol::CFG_KEY_SYNC_CTL2,
        protocol::CFG_KEY_SOG_VTH,
        protocol::CFG_KEY_FIELD_INVERT,
        protocol::CFG_KEY_NO_RAW_PHASE,
        protocol::CFG_KEY_RAW_CSYNC,
    ];

    /// ボードの現在値を表示へ反映する。
    ///
    /// 読み戻さないと表示と実体が食い違う。設定はボードの電源で
    /// 消え、Viewerの保存値とは別々に動くため)。送信パケットが落ちたときも
    /// ずれるので、応答で確認できた値を正としてUIを合わせる。
    /// いまの入力モードのキー。同じ31kHzでも 768x512 と 256x256 は同期信号が
    /// 同一なので、htotal(= pll_divide)まで含めないと区別できない。
    fn current_mode_key(&self) -> Option<String> {
        let m = self.shared.mode.lock().unwrap().clone()?;
        if m.htotal == 0 || m.vtotal == 0 || m.hfreq_mhz_x1000 == 0 {
            return None;
        }
        let fh = (m.hfreq_mhz_x1000 as f64 / 1000.0 / 100.0).round() as u32;
        Some(format!("{fh}_{}_{}", m.vtotal, m.htotal))
    }

    // 基板の向きは同じ同期周波数・解像度でも作品によって異なる。
    fn profile_rotation(&self) -> Option<u32> {
        self.rotations.get(&self.source_profile).copied()
            .or_else(|| self.user_profiles.iter().find(|u| u.key == self.source_profile).and_then(|u| u.rotation))
            .or_else(|| self.base_profile()?.default_rotation())
    }

    fn set_rotation(&mut self, r: u32) {
        if self.profile_rotation().is_some() {
            self.rotations.insert(self.source_profile.clone(), r);
        }
        self.rotate = r;
        self.mark_settings_dirty();
    }

    /// いまの切り出し・回転をモード `key` へしまう。6つ目(位相)は前の値のまま
    /// (位相は `band_pll` が持つ。`follow_mode` のコメント)
    fn store_mode(&mut self, key: String) {
        let ph = self.modes.get(&key).map_or(16, |v| v[5]);
        let rotation = if self.profile_rotation().is_some() {
            self.modes.get(&key).map_or(0, |v| v[4])
        } else { self.rotate };
        self.modes.insert(key, [self.crop[0], self.crop[1], self.crop[2],
                                self.crop[3], rotation, ph]);
    }

    /// モードが変わったら、いまの切り出し・回転を旧モードへ保存し、
    /// 新モードの値を復元する。未知のモードでは切り出しを解除する
    /// (別モードの座標で切り出すと絵が切れるため)。
    fn follow_mode(&mut self) {
        let Some(key) = self.current_mode_key() else { return };
        if key == self.mode_key {
            self.pending_mode = None;
            return;
        }
        // ★**新しいモードが続いていることを確かめてから追従する。**
        //
        //   モードキーは測定値(fh / vtotal / htotal)から作るので、入力の同期が
        //   一瞬乱れるだけで別のモードに見える。そのまま追従すると
        //   「未知のモード → 切り出しと回転をリセット」で**絵が飛ぶ**。
        //   実測では乱れは1秒ほど続いたので、それより長く待つ。
        //
        //   ★**遅れても実害は小さい。** 映像そのものは MODE パケットに即座に
        //     追従する。ここで遅れるのは切り出し・回転の復元だけ。
        //
        // ★**位相はここでは戻さない(機種 × 帯域の `band_pll` だけが持つ)。**
        //   以前はここでも位相をモードごとに覚えて戻していたので、位相の置き場が
        //   2つあった。機種を替えると `follow_band` がすぐ新しい機種の位相を出すが、
        //   モードのキーは測った htotal から作るので2秒遅れて替わる。その間に
        //   新しい機種の位相を古いモードへしまい、2秒後にはそれを戻して
        //   `band_pll` の値を上書きしていた。読み込んだ値と違うので「合わせた値」
        //   として保存され、X68000 ↔ VGA互換を往復するだけで SVGA が「カスタム」に
        //   なった(位相 16 と 17 が交互に入れ替わっていた、2026-12-06 実機)。
        //   設定ファイルの6つ目(位相)の欄は古い版のために残し、触らない
        const SETTLE: std::time::Duration = std::time::Duration::from_secs(2);
        match &self.pending_mode {
            Some((k, since)) if *k == key => {
                if since.elapsed() < SETTLE {
                    return;
                }
            }
            _ => {
                self.pending_mode = Some((key, std::time::Instant::now()));
                return;
            }
        }
        self.pending_mode = None;
        if !self.mode_key.is_empty() {
            let old = self.mode_key.clone();
            self.store_mode(old);
        }
        match self.modes.get(&key) {
            Some(v) => {
                self.crop = [v[0], v[1], v[2], v[3]];
                self.rotate = self.profile_rotation().unwrap_or(v[4].min(3));
            }
            None => {
                self.crop = [0; 4];
                self.rotate = self.profile_rotation().unwrap_or(0);
            }
        }
        self.mode_key = key;
        self.mark_settings_dirty();
    }

    /// pll_divide を変える。hs_offset を同じ比で追従させて絵が動かないようにする。
    ///
    /// サンプル k の水平位置は (hs_offset + k)/htotal で htotal = pll_divide。
    /// k は pll_divide に比例して増えるので式としては時間ベースだが、hs_offset は
    /// サンプル単位なので固定のままだと取り込み開始「時刻」が変わり、絵が横へ跳ぶ。
    /// pll_divide はドットクロック再生のためのもので描画位置とは無関係でなければ
    /// ならない。いまは hs_offset を常に0で運用しているので実質的な効果は無いが、
    /// 0以外にしたときに壊れないようにしておく。
    /// pll_divide を Viewer 側が動かしてよいか。
    ///
    /// **YC8(生8bit)のときは動かしてはいけない。** コンポジット/S端子の
    /// サンプルレートは規格で決まっていて(NTSC 8fsc = 227.5×8 = 1820
    /// サンプル/ライン)、実測で探すものではない。8サンプル/周期という
    /// 前提が崩れると副搬送波の直交復調が成立しなくなる。
    ///
    /// 実際に踏んだ: コンポジットで 1820 を入れた直後に Viewer が
    /// **帯域ごとの保存値と自動調整の初期値(2304)で上書き**し、
    /// 10.13サンプル/周期になっていた(絵は出るので気づきにくい)。
    ///
    /// 入力方式ごとの値は `retrocastx.videoin` が入れる。Viewer は触らない。
    /// 本体と配信窓は別々のイベントを受け取る。長押しと修飾付きは除く。
    fn fit_shortcut(&mut self, ctx: &egui::Context) {
        if ctx.text_edit_focused() || self.remote.active() {
            return;
        }
        let presses = ctx.input(|i| i.events.iter().filter(|event| matches!(event,
            egui::Event::Key { key: egui::Key::F, pressed: true, repeat: false,
                               modifiers, .. } if modifiers.is_none()
        )).count());
        for _ in 0..presses {
            self.toggle_fit();
        }
    }

    fn toggle_fit(&mut self) {
        self.fit_geometry(self.fit_full_next);
    }

    /// 「画に合わせる」。H幅/H位置/V幅/V位置を一度だけ決める。
    fn fit_geometry(&mut self, full: bool) {
        let fill = if full { 1.0 } else { geometry::FIT_FILL };
        self.mon = if self.mon_key == MON_KEY_NTSC {
            // 番組の黒縁で窓が縮まないよう、規格の窓を100%として中心を保つ。
            let [w, x, h, y] = MON_NTSC;
            [w / fill, x, h / fill, y]
        } else if !self.tube_time_based {
            self.toasts.notice("管面が時間基準でないので合わせられません");
            return;
        } else if let Some(m) = geometry::fit_mon_fill(&self.render_params(), fill) {
            m
        } else {
            self.toasts.notice(
                "絵の範囲が測れていません(信号が来ていないか、画面が暗すぎます)");
            return;
        };
        self.fit_full_next = !full;
        self.tube_adjust.follow(fill, self.mon_key);
        self.toasts.info(format!("管面の {:.0}% に合わせました", fill * 100.0));
        self.mon_autofit = None;
        self.mark_settings_dirty();
    }

    /// 合わせた値も初期値も無いモードで、絵が測れたら一度だけ管面を合わせる。
    /// 合わせた値はそのモードの既定として扱い、保存しない(モードに入るたびに合わせ直す)。
    ///
    /// 「画に合わせる」と同じ計算(90%・中央)。取りやめるのは、利用者がつまみを
    /// 動かしたとき(その値を尊重する)と、管面が時間基準でないとき。
    /// ★**絵の一部だけに合わせない。** 暗い場面の明るい塊に合わせると管面が
    ///   縮むので、絵の範囲がライン・フレームの半分以上を占めるまで待つ
    ///   (実際の有効期間はどの機種も 7〜9 割ある)。簡易スキャン中も待つ
    fn autofit_tick(&mut self) {
        let Some(at) = self.mon_autofit else { return };
        if self.mon != self.mon_loaded || !self.tube_time_based {
            self.mon_autofit = None;
            return;
        }
        if std::time::Instant::now() < at || self.auto.is_some() {
            return;
        }
        // 絵の一部やフレーム全体(切り替えの途中)には合わせず、落ち着くまで待つ
        let p = self.render_params();
        if !geometry::autofit_ready(&p) {
            return;
        }
        if let Some(m) = geometry::fit_mon_fill(&p, geometry::FIT_FILL) {
            self.mon = m;
            // ★**自動で合わせた値は、そのモードの「既定」として扱う(保存しない)。**
            //   読み込んだ値として控えるので「カスタム」にならず、しまわれもしない。
            //   以前は利用者が合わせた値として保存していたので、「既定に戻す」を押すと
            //   既定を読み直した直後にまた自動で合わせ、すぐ「カスタム」に戻っていた
            //   (2026-12-05)。モードに入るたびに合わせ直す
            self.mon_loaded = m;
            self.mon_autofit = None;
            // 自動で合わせた値は保存しないので、機種の初期値へ写すときに拾えるよう
            // ログに残す(profiles.rs の presets と同じ書き方)
            eprintln!("[{:7}] 自動で合わせた管面 {}.{} = [{:.4}, {:.4}, {:.4}, {:.4}]",
                      receiver::log_ms(), self.geo_prof,
                      geometry::key_to_str(self.mon_key), m[0], m[1], m[2], m[3]);
            self.toasts.info("初期値の無いモードなので、映っている絵に管面を合わせました");
        }
    }

    /// いまのモードの管面の既定(機種の初期値・自分用の機種の値・NTSC の窓)。無ければ None
    fn mon_default(&self) -> Option<[f32; 4]> {
        if self.mon_key == 0 {
            return None;
        }
        if self.mon_key == MON_KEY_NTSC {
            return Some(MON_NTSC);
        }
        self.preset_for(&self.geo(), self.mon_key).0
    }

    /// 管面だけをいまのモードの既定に戻す(合わせた値を消す)。PLL と位相は触らない
    fn reset_mon_to_default(&mut self) {
        let Some(def) = self.mon_default() else { return };
        let geo = self.geo();
        self.mon_bands.remove(&(geo.clone(), self.mon_key));
        // 帯域ごとの以前の値も消す(残すと次に読み直したときに下から出てくる)
        self.mon_bands.remove(&(geo, geometry::key_band(self.mon_key)));
        self.fit_full_next = false;
        self.mon = def;
        self.mon_loaded = def;
        self.tube_adjust.forget_fill();
        self.mon_autofit = None;
        self.mark_settings_dirty();
        self.toasts.info("管面を既定に戻しました");
    }

    fn pll_locked_by_format(&self) -> bool {
        // ★**ボードが返す pixfmt だけで判定してはいけない。** 見た瞬間のボードは、
        //   こちらが書いたばかりの形式をまだ反映していないことがある。
        //
        //   実機で踏んだ(2026-09-06、コンポジット)。電源投入直後のボードは
        //   RGB555 を流していて、同じフレームの中で
        //     1. apply_input_regs_on_connect が pll_divide=1820 と pixfmt=YC8 を送る
        //     2. follow_band が「15kHz帯の保存値」を復元する。**15kHz帯は MSX と
        //        共有**なので 1368 が入る。MODE はまだ RGB555 なのでここが素通しで、
        //        1820 を上書きしてしまう
        //     3. MODE が YC8 になった頃には誰も 1820 に戻さない
        //   結果、副搬送波が 8サンプル/周期にならず**復調が未ロックで白黒**になった。
        //   「一度モードを切り替えて戻すと直る」のは、そのときは既に YC8 だから。
        //
        //   なので**選んでいる映像ソースが YC8 を要求するか**も見る。こちらは
        //   ボードの応答を待たずに決まるので、書き込みと復元の順序に依存しない。
        if self.regs_profile().is_some_and(|p| p.pll_fixed()) {
            return true;
        }
        matches!(self.shared.mode.lock().unwrap().as_ref(),
                 Some(m) if protocol::is_raw8(m.pixfmt))
    }

    fn set_pll(&mut self, new: u32) {
        // 自動でここへ来る経路(帯域切替の復元など)を1か所で止める。
        // 手動の pll_div 欄は別経路なので、逃げ道としては残る。
        if self.pll_locked_by_format() {
            return;
        }
        let old = self.tune_pll_divide.max(1) as f32;
        let hs = ((self.tune_hs_offset as f32 * (new as f32 / old)).round() as i32)
            .clamp(0, (new / 2) as i32);
        self.tune_pll_divide = new as i32;
        self.send_cfg(protocol::CFG_KEY_PLL_DIVIDE, new);
        if hs != self.tune_hs_offset {
            self.tune_hs_offset = hs;
            self.send_cfg(protocol::CFG_KEY_HS_OFFSET, hs as u32);
        }
    }

    /// CONFIGを1つ送る。UIの外(モード追従など)から使う
    /// ボードへ書く間引きの値(CONFIG 0x35)。bit3:0 = 間引き数、bit4 = 対モード。
    ///
    /// 対モードはインターレースで2フィールドずつ間引く指定で、ボードは
    /// プログレッシブでは無視するので、フィールド単位を選んでいない限り常に立てる
    fn frame_skip_cfg(&self) -> u32 {
        let pair = if self.frame_skip_fields { 0 } else { 0x10 };
        self.frame_skip() as u32 | pair
    }

    /// 実際に使う間引き数。自動で落としているときは 1/2(auto_skip.rs)
    fn frame_skip(&self) -> u8 {
        if self.auto_skipped.is_some() && self.tune_frame_skip == 0 { 1 } else { self.tune_frame_skip }
    }

    /// 受信か復調が間に合わない状態が続いたら間引きを 1/2 にする(auto_skip.rs)。
    ///
    /// 手で間引きを入れているとき、ボードを掴んでいないとき、映像が来ていない
    /// ときは見ない
    fn watch_auto_skip(&mut self) {
        let up = self.shared.mode.lock().unwrap().is_some();
        if self.auto_skipped.is_some() || self.tune_frame_skip > 0 || !up || self.claimed().is_none() {
            self.auto_skip.reset();
            return;
        }
        let c = {
            let s = self.shared.stats.lock().unwrap();
            auto_skip::Counts {
                packets: s.packets,
                lost: s.lost_packets,
                fields: s.frames,
                skipped: s.decode_skipped,
            }
        };
        if let Some(why) = self.auto_skip.feed(std::time::Instant::now(), c) {
            self.auto_skipped = Some(why);
            eprintln!("auto-skip: {}、間引きを 1/2 にします(lost {} / 飛ばしたフィールド {} / {})",
                      why.text(), c.lost, c.skipped, c.fields);
            self.toasts.notice(format!("{}、映像の間引きを自動で 1/2 にしました", why.text()));
            self.send_cfg(protocol::CFG_KEY_FRAME_SKIP, self.frame_skip_cfg());
        }
    }

    /// いま受けている映像がインターレースか(MODE の mflags bit0)
    fn interlaced(&self) -> bool {
        self.shared.mode.lock().unwrap().as_ref().is_some_and(|m| m.mflags & 1 != 0)
    }

    /// 対モードを頼んだのにボードが bit4 を返してこない(古いゲートウェア)
    fn frame_skip_pair_unsupported(&self) -> bool {
        let want = self.frame_skip_cfg();
        want & 0x10 != 0
            && self.board_frame_skip.is_some_and(|v| v & 0xF == want & 0xF && v & 0x10 == 0)
    }

    /// 間引きの表示。インターレースの対モードでは、届くのが「2フィールドの組」で
    /// あることが分かるようにする
    fn frame_skip_label(&self) -> String {
        let n = self.frame_skip() as u32;
        if n == 0 {
            return "毎フレーム".to_string();
        }
        let hz = self.shared.mode.lock().unwrap().as_ref()
            .map(|m| m.vfreq_mhz_x1000 as f32 / 1000.0)
            .filter(|hz| *hz > 1.0)
            .unwrap_or(60.0);
        if self.interlaced() && !self.frame_skip_fields {
            format!("1/{} (2フィールドずつ、{:.0}組/秒)", n + 1, hz / 2.0 / (n + 1) as f32)
        } else {
            format!("1/{} ({:.0}fps相当)", n + 1, hz / (n + 1) as f32)
        }
    }

    /// 間引きを掴んだボードへ書く。
    ///
    /// ★**間引きは受信する側の都合で決める値。** Pixel は毎秒 約27,000 パケットで
    ///   頭打ちになるので 1/2 が要るが、PC は毎フレーム受けられる。ボードの設定は
    ///   持ち主が替わっても残るので、掴むたびに自分の値を書かないと、前の持ち主の
    ///   間引きのまま映る。ボードが落ちたら(MODE が消えたら)書き直す — 電源で
    ///   0 に戻っているため。
    fn apply_frame_skip(&mut self) {
        let up = self.shared.mode.lock().unwrap().is_some();
        let own = if up { self.claimed() } else { None };
        if own.is_none() {
            self.skip_applied_to = None;
            return;
        }
        if self.skip_applied_to != own {
            self.skip_applied_to = own;
            self.send_cfg(protocol::CFG_KEY_FRAME_SKIP, self.frame_skip_cfg());
            self.send_cfg(protocol::CFG_KEY_LINE_ALT, self.tune_line_alt as u32);
        }
    }

    fn send_cfg(&mut self, key: u16, val: u32) {
        self.tune_pending.insert(key, (val, std::time::Instant::now()));
        self.shared.config_queue.lock().unwrap().push((key, val));
        self.mark_settings_dirty();
    }

    /// Tune欄の表示値(ボードの値のミラー)を1キーぶん更新する。
    ///
    /// ★**表示と実体がずれると、次に触ったときに古い値がボードへ飛ぶ。**
    ///   映像ソースを選ぶと `input_regs` が伝送形式や細ゲインを書き換えるのに、
    ///   ここを更新していなかったので Tune欄は起動時の値のままだった
    ///   (`sync_tune_from_board` は同期が済むと二度と反映しない)。実機で
    ///   S端子プロファイルを書いた直後に「伝送形式 RGB555 / 細ゲイン 64,61,57」
    ///   = X68000 の値が表示されたままになっていた(2026-09-05)。この状態で
    ///   伝送形式のコンボや gain の send を押すと、画面に見えている古い値が
    ///   そのまま送られて**絵が消える**。書いた側が必ずここを呼ぶこと。
    fn set_tune_mirror(&mut self, key: u16, val: u32) {
        match key {
            protocol::CFG_KEY_VBP => self.tune_vbp = val as i32,
            protocol::CFG_KEY_HS_OFFSET => self.tune_hs_offset = val as i32,
            protocol::CFG_KEY_PLL_DIVIDE => self.tune_pll_divide = val as i32,
            protocol::CFG_KEY_VIDEO_BW => self.tune_video_bw = val as u8,
            protocol::CFG_KEY_FULL_LINE => self.tune_full_line = val != 0,
            // ★**間引きは取り込まない。** 他の Tune 値と違い、受信する側の都合で
            //   決める値(Pixel は 1/2、PC は毎フレーム)なので、ボードに残っている
            //   前の持ち主の値を引き継いではいけない。自分の値は掴んだときに書く
            protocol::CFG_KEY_FRAME_SKIP => self.board_frame_skip = Some(val),
            protocol::CFG_KEY_PHASE => self.tune_phase = (val as u8).min(31),
            protocol::CFG_KEY_PIXFMT => self.tune_pixfmt = val as i32,
            protocol::CFG_KEY_GAIN_R => self.tune_gain_r = val as i32,
            protocol::CFG_KEY_GAIN_G => self.tune_gain_g = val as i32,
            protocol::CFG_KEY_GAIN_B => self.tune_gain_b = val as i32,
            protocol::CFG_KEY_COARSE_GAIN_GB => {
                self.tune_coarse_g = ((val >> 4) & 0xF) as i32;
                self.tune_coarse_b = (val & 0xF) as i32;
            }
            protocol::CFG_KEY_COARSE_GAIN_R => self.tune_coarse_r = (val & 0xF) as i32,
            protocol::CFG_KEY_SOG_THRESH => self.tune_sog_thresh = (val as i32).min(31),
            protocol::CFG_KEY_SYNC_CTL2 => self.tune_sync_ctl2 = (val as i32).min(255),
            protocol::CFG_KEY_SOG_VTH => self.tune_sog_vth = (val as i32).min(65535),
            protocol::CFG_KEY_FIELD_INVERT => self.tune_field_invert = (val != 0) as i32,
            protocol::CFG_KEY_NO_RAW_PHASE => self.tune_no_raw_phase = (val != 0) as i32,
            protocol::CFG_KEY_RAW_CSYNC => self.tune_raw_csync = (val != 0) as i32,
            _ => {}
        }
    }

    /// ボードを掴んだら(起動時・ボードの電源を入れ直したあと)、いまの機種の
    /// 入力設定を1回送る。ユーザーが Viewer で変えた値(reg_overrides)も含める。
    ///
    /// ★**TVPのレジスタはボードの電源や FPGA の書き直しで既定値に戻る。** 以前は
    ///   伝送形式の**種類**が食い違ったとき(RGB の機種なのに YC8 が流れている等)
    ///   だけ書き直していた。X68000 は既定値と同じ RGB555 なので書き直されず、
    ///   VSOUT がフィールドごとにならない・フィールド極性が反転しないまま映し、
    ///   15kHz のインターレースの偶奇が入れ替わった(2026-11-10 実機)。起動時は
    ///   ボードの値を読み込んで受け入れていたので、Viewer を起動し直しても直らない。
    ///
    /// 入力設定の持ち主は Viewer にする。ボードに覚えさせると、スマホのような
    /// 機種で開いたときにも引き継げる利点はあるが、その値が何だったかを
    /// Viewer が知らないまま上書き・受け入れを繰り返すことになる。
    ///
    /// 送るとTVPが同期を取り直すので、掴んだ直後に一瞬ノイズが入る。
    fn apply_input_regs_on_connect(&mut self) {
        // MODE が来ていないうちは送らない。ボードが消えたら送り済みも外す
        // (次に上がってきたときが「新しい電源投入」かもしれないので、また送る)
        let up = self.shared.mode.lock().unwrap().is_some();
        let Some(mac) = (if up { self.claimed() } else { None }) else {
            self.input_regs_applied = None;
            return;
        };
        if self.input_regs_applied == Some(mac) {
            return;
        }
        self.input_regs_applied = Some(mac);
        let Some(p) = self.regs_profile() else { return };
        let wrote = self.input_regs_with_overrides(p);
        for (k, v) in &wrote {
            self.send_cfg(*k, *v);
            self.set_tune_mirror(*k, *v);
        }
        // PLL・位相・VCOレンジは follow_band が帯域ごとに送る。ボードは既定値に
        // 戻っているかもしれないので、帯域を未確定に戻して送り直させる
        self.band_khz = 0;
        self.pll_key = 0;
        eprintln!("[{:7}] 入力設定を送りました: {} ({}件)",
                  receiver::log_ms(), p.label, wrote.len());
    }

    fn register_owner(&self, p: &profiles::Profile, key: u16) -> String {
        if profiles::GAIN_KEYS.contains(&key)
            && self.base_profile().is_some_and(|base| profiles::is_arcade(base.key)) {
            profiles::arcade_gain_owner(self.input_port, &self.source_profile)
        } else {
            p.key.to_string()
        }
    }

    /// いまの機種の入力設定に、ユーザーが Viewer で変えた値を重ねたもの
    fn input_regs_with_overrides(&self, p: &profiles::Profile) -> Vec<(u16, u32)> {
        self.input_regs_for_board(p)
            .into_iter()
            .map(|(k, v)| {
                let o = self.reg_overrides.get(&(self.register_owner(p, k), k)).copied();
                // 伝送形式は、このソースで絵になるものだけ採る(ボードが
                // CAP_COMPACT を持たなくなった等で成立しない値は捨てる)
                match o {
                    Some(o) if k == protocol::CFG_KEY_PIXFMT && !p.pixfmt_ok(o as u8) => (k, v),
                    Some(o) => (k, o),
                    None => (k, v),
                }
            })
            .collect()
    }

    /// ユーザーが Viewer から送った値のうち、いまの機種の入力設定にあるキーを覚える。
    /// プロファイルの値と同じなら忘れる(設定ファイルに残さない)
    fn remember_user_regs(&mut self, send: &[(u16, u32)]) {
        let Some(p) = self.regs_profile() else { return };
        let base = self.input_regs_for_board(p);
        for (k, v) in send {
            // PLL と VCOレンジは帯域ごとに follow_band が持つ(band_pll)。機種ごとに
            // 覚えると、15kHz で合わせた値が 31kHz で掴み直したときにも送られる
            if matches!(*k, protocol::CFG_KEY_PLL_DIVIDE | protocol::CFG_KEY_PLL_CTL) {
                continue;
            }
            let Some((_, def)) = base.iter().find(|(bk, _)| bk == k) else { continue };
            let key = (self.register_owner(p, *k), *k);
            if v == def {
                self.reg_overrides.remove(&key);
            } else {
                self.reg_overrides.insert(key, *v);
            }
        }
    }

    /// 掴んでいるボードが帯域を減らす形式(CAP_COMPACT)に対応しているか
    fn board_compact(&self) -> bool {
        let Some(mac) = self.claimed() else { return false };
        self.shared.boards.lock().unwrap().get(&mac)
            .is_some_and(|b| b.caps & protocol::CAP_COMPACT != 0)
    }

    /// 映像ソースの入力設定を、掴んでいるボードに合わせて返す。
    ///
    /// ★**新しい形式は CAP_COMPACT を持つボードにだけ書く。** 古いゲートウェアに
    ///   YCC422 や CVBS8 を書くと、知らない形式として RGB555 の詰め方で送られて
    ///   絵が壊れる。プロファイルの値(YC8 / RGB888)は古いボード向けに残してある
    fn input_regs_for_board(&self, p: &profiles::Profile) -> Vec<(u16, u32)> {
        let fmt = p.pixfmt_for(self.board_compact());
        let user = self.user_profiles.iter().find(|u| u.key == self.source_profile
            && profiles::is_arcade(&u.base) && u.on_port(self.input_port));
        profiles::input_defaults(p, self.base_profile())
            .map(|(k, v)| match (k, fmt) {
                (protocol::CFG_KEY_PIXFMT, Some(f)) => (k, f as u32),
                _ => (k, user.and_then(|u| u.gains.get(&(self.input_port, k))).copied().unwrap_or(v)),
            })
            .collect()
    }

    /// 映像の出どころ(0x3A)を掴んだボードへ書く。デジタルRGB を選んでいれば 1、
    /// TVP の端子なら 0。
    ///
    /// ★**TVP の端子に戻したら必ず 0 に戻す。** ボードの設定は持ち主や端子が
    ///   替わっても残るので、送出範囲と同じく掴むたび・端子を替えるたびに書く。
    ///   CAP_DRGB の無いボードには書かない(知らないキー)
    fn apply_video_src(&mut self) {
        let up = self.shared.mode.lock().unwrap().is_some();
        let own = if up { self.claimed() } else { None };
        let Some(mac) = own.filter(|_| self.board_drgb()) else {
            self.vsrc_applied = None;
            return;
        };
        let want = (self.input_port == profiles::Port::Digital) as u32;
        if self.vsrc_applied != Some((mac, want)) {
            self.vsrc_applied = Some((mac, want));
            self.send_cfg(protocol::CFG_KEY_VIDEO_SRC, want);
        }
    }

    /// 送出範囲の固定(0x38/0x39)を掴んだボードへ書く。
    ///
    /// コンポーネントのときだけ範囲を固定し、それ以外では必ず解除する。
    /// ★**解除し忘れると RGB の絵が切り取られる。** ボードの設定は持ち主や映像
    ///   ソースが替わっても残るので、間引きと同じく掴むたび・ソースを替えるたびに
    ///   書く。古いゲートウェア(CAP_COMPACT なし)には書かない(知らないキー)
    fn apply_send_window(&mut self) {
        let up = self.shared.mode.lock().unwrap().is_some();
        let own = if up { self.claimed() } else { None };
        let Some(mac) = own.filter(|_| self.board_compact()) else {
            self.win_applied = None;
            return;
        };
        let want = self.regs_profile()
            .and_then(|p| p.send_window())
            .unwrap_or((0, 0));
        if self.win_applied != Some((mac, want)) {
            self.win_applied = Some((mac, want));
            self.send_cfg(protocol::CFG_KEY_WIN_START, want.0);
            self.send_cfg(protocol::CFG_KEY_WIN_LEN, want.1);
        }
    }

    /// 表示に出す有効画素数(幅, 高さ)と、インターレースか。
    ///
    /// ★**MODE の hactive × vactive はボードの枠の大きさで、絵の解像度ではない。**
    ///   幅はラインバッファの幅(2048)、高さは取り込み窓の行数(vtotal - vbp)なので、
    ///   1024x768 の信号が「2048×807」と出ていた(2026-12-05)。ここは絵の外接矩形
    ///   から出す。内容から測るので、黒い縁のある絵では縁のぶん小さく出る。
    ///
    /// ★**span_* と active_* の縦横それぞれ大きい方を採る。** どちらも内容から測る
    ///   下限で、外れ方が違う。span_* は明るさのしきい値が高く、Mac の壁紙の下の
    ///   暗い青を数えずに 1024x768 の高さが 634 になった。active_* は「20%以上の行が
    ///   明るい列」なので、細い線ばかりの画面では幅が縮む(実機で 125)。
    ///
    /// 高さはスロット(半ライン)単位で届くので、プログレッシブでは半分にする
    /// (診断の active 表示と同じ扱い)。測れていなければ None
    ///
    /// ★**同じモードの間に測れた最大を出す。** 内容から測るので、左右が黒い画面
    ///   (macOS のアップデート画面で 1024x768 が 790x768)では小さく出る。一度でも
    ///   画面いっぱいの絵が映れば、その後に黒い縁の画面になっても小さくしない。
    ///   モード(MODE の id・htotal・vtotal・インターレース)が変わったら忘れる。
    ///   htotal を含めるのは、幅がサンプル数なので pll_divide を変えると(簡易
    ///   スキャンの途中など)同じ絵でも値が変わるから
    /// パネルに出す解像度の文字列。「1024×240 (推定512)」、画素からモードを
    /// 見分けている機種では「1140×243 (256ドットモード)」の形。
    ///
    /// ★**主は実際に送っているサンプル数。** 機種のドット数で出すと、過剰サンプルの
    ///   機種(X68000 の 15kHz は 608×2)と 1:1 の機種とで数字の意味が変わり、
    ///   転送サイズとずれる。機種のドット数は推定として括弧で添える(倍率が 1 か、
    ///   どのモードか信号から決まらないときは添えない)。`il` はインターレースの印
    fn shown_size_label(&self) -> Option<String> {
        let (w, h, il, est) = self.shown_size_est()?;
        let i = if il { "i" } else { "" };
        Some(match est {
            Some(e) if e != w => format!("{w}×{h}{i} ({})", self.dots_note(e)),
            _ => format!("{w}×{h}{i}"),
        })
    }

    /// 解像度に添えるドット数の書き方。測った幅を割った値は「推定」。画素からモードを
    /// 見分けたときは「256ドットモード」と書く。主の数字は周辺色を含み、モードのドット数は
    /// 含まないので、「1140×243 (推定256)」では 1140 が 256 に当たると読めた(2026-12-23)
    fn dots_note(&self, dots: u32) -> String {
        if self.oversamples_now() == [2, 4] {
            format!("{dots}ドットモード")
        } else {
            format!("推定{dots}")
        }
    }

    /// (送っている幅[サンプル]。512 ドットに復元中はドット, 高さ[ライン], インターレースか, 機種のドット数の推定)
    fn shown_size_est(&self) -> Option<(u32, u32, bool, Option<u32>)> {
        let (il, key) = {
            let m = self.shared.mode.lock().unwrap();
            match m.as_ref() {
                Some(m) => (m.mflags & 0x0001 != 0,
                            (m.mode_id as u64) << 48 | (m.htotal as u64) << 24
                                | m.vtotal as u64),
                None => (false, 0),
            }
        };
        let (il, w, h) = {
            let st = self.shared.stats.lock().unwrap();
            let il = il || st.interlace_measured;
            // フレームより大きい値は前のモードの残り。測り直すまで採らない
            // (TuneMeter/ActiveBox の forget_if_resized と二重の守り)
            let (fw, fh) = self.frame_size;
            let fit = |v: u16, lim: u32| if lim > 0 && v as u32 > lim { 0 } else { v as u32 };
            (il, fit(st.span_w, fw).max(fit(st.active_w, fw)),
             fit(st.span_h, fh).max(fit(st.active_h, fh)))
        };
        // 768 と 512 は MODE が同じなので、判定の結果も鍵に入れる(512 で測った 770 が
        // 768 に戻った後も最大として残る)
        let key = key | (il as u64) << 63 | (self.frame_dots512.is_some() as u64) << 62;
        // ★**モードが変わってしばらくは、最大に採らない。** 測定と統計は少し遅れて
        //   追いつくので、変わった直後の値は前のモードのものが混じる。分周だけ
        //   変わる(簡易スキャン)とフレームの大きさが同じで、測定器の捨てる処理
        //   (forget_if_resized)もすり抜ける。X68000 の 384x512 で、スキャン前の
        //   分周 736 で測った 512 が最大に残った(2026-12-08)。統計は 0.5 秒ごと
        //   なので、待つのはその3倍。待つ間は、いまの値をそのまま出す
        const SETTLE: std::time::Duration = std::time::Duration::from_millis(1500);
        let (k0, w0, h0, t0) = self.shown_max.get();
        let t0 = if k0 == key { t0 } else { std::time::Instant::now() };
        let (w, h) = if t0.elapsed() < SETTLE {
            self.shown_max.set((key, 0, 0, t0));
            self.shown_grow.set([None; 2]);
            (w, h)
        } else {
            // 一瞬だけの大きな値(1ライン全部が明るいフレームなど)は最大に採らない
            let now = std::time::Instant::now();
            let mut g = self.shown_grow.get();
            let (w, h) = (grow_max(w0, w, &mut g[0], now, SETTLE),
                          grow_max(h0, h, &mut g[1], now, SETTLE));
            self.shown_grow.set(g);
            self.shown_max.set((key, w, h, t0));
            (w, h)
        };
        if w == 0 || h == 0 {
            return None;
        }
        // 幅はサンプル数。TVP の下限 12MHz を割るドットクロックの機種は整数倍で
        // 取っているので、機種のドット数は倍率で割った推定として添える
        // (`shown_size_label`)
        let over = self.oversample_now().max(1);
        // 切り捨てる。絵の端はアナログの立ち上がりでなまって、外接矩形は本来より
        // 1〜3 サンプル広く測れる(1:1 の XGA でも 1025)。四捨五入だとファミコンの
        // 256 ドット(×4)が 1027 → 257 と出た。広がりは倍率未満なので切り捨てで消える
        // ★**画素から 256 か 512 を見分ける機種(X68000 の 15kHz と MSX)は、そのモードの
        //   ドット数を出す。** 測った範囲を割ると、周辺色が明るければ広く、黒地に文字だけなら
        //   狭く出る(MSX2 の WIDTH 80 で 684 や 570、2026-12-23)
        let est = (over > 1).then(|| match self.oversamples_now()[..] {
            [2, 4] => 1024 / over,
            _ => w / over,
        });
        // 512 ドットに復元しているときは、描いているのもドットの方なので主もドット数で出す
        let (w, est) = if self.frame_dots512.is_some() {
            let d = dots512::dots_wide(w);
            (d, Some(d))
        } else { (w, est) };
        Some((w, if il { h } else { h / 2 }, il, est))
    }

    /// 分周だけでは1ドットが2サンプルか4サンプルか決まらない信号(X68000 の 15kHz と
    /// MSX の 512 と 256)で、画素から見分けておく。解像度の表示にだけ使う。
    /// 1回 1ms ほどかかるので 15 フレームに1回だけ測る
    fn watch_dot_width(&mut self, frame: &assembler::CompletedFrame) {
        self.dot_width.wait = self.dot_width.wait.saturating_sub(1);
        if self.dot_width.wait > 0 {
            return;
        }
        self.dot_width.wait = 15;
        let key = self.shared.mode.lock().unwrap().as_ref().map(|m| (
            geometry::band_of(m.hfreq_mhz_x1000 as f32 / 1_000_000.0), m.vtotal, m.htotal));
        if key != self.dot_width.key {
            self.dot_width = DotWidth { key, wait: 15, ..Default::default() };
        }
        if self.oversamples_now() != [2, 4] {
            self.dot_width.step = None;
            return;
        }
        // ドット復元が掛かった絵は、その倍率にそろえた後なので測らない
        let step = match frame.grid {
            Some(g) => Some(g.step),
            None => self.dot_width.tracker
                .update(dots::Scores::measure(&frame.rgba, frame.width), frame.width).map(|g| g.step),
        };
        // 絵が少なくて決まらない間は、前の答えを保つ
        if let Some(s) = step {
            if self.dot_width.step != Some(s as u32) {
                eprintln!("[{:7}] 1ドット = {s} サンプル(画素から)", receiver::log_ms());
            }
            self.dot_width.step = Some(s as u32);
        }
    }

    /// いまの分周で、1ドットが何サンプルになりうるか(機種の水晶から)
    fn oversamples_now(&self) -> Vec<u32> {
        let fh = self.shared.mode.lock().unwrap().as_ref()
            .map_or(0.0, |m| m.hfreq_mhz_x1000 as f64 / 1000.0);
        self.base_profile()
            .map_or(Vec::new(), |p| profiles::oversamples_for_pll(p, fh, self.tune_pll_divide))
    }

    /// いまの pll_divide が、選んでいる機種の答え(htotal の何倍か)と一致していれば
    /// その倍率。一致しない・機種が無いときは 1(サンプル数をそのまま出す)。
    ///
    /// ★**どのモードか信号から決まらないときも 1。** X1 や FP-1100 の 40桁と 80桁は fH も
    ///   ライン数も pll も同じで、どちらの倍率で割っても片方は間違う。間違った解像度を
    ///   出すより、実際に送っているサンプル数をそのまま出す。
    ///   MSX と X68000 の 15kHz(256×4 と 512×2)は画素から見分ける(`watch_dot_width`)
    fn oversample_now(&self) -> u32 {
        let (fh, vt) = {
            let m = self.shared.mode.lock().unwrap();
            match m.as_ref() {
                Some(m) => (m.hfreq_mhz_x1000 as f64 / 1000.0, m.vtotal as u32),
                None => return 1,
            }
        };
        let Some(p) = self.base_profile() else { return 1 };
        if profiles::table_twins(p, fh, vt) {
            return 1;
        }
        // 分周からは決まらないとき。画素からも決まらなければ推定は出さない
        if self.oversamples_now() == [2, 4] {
            return self.dot_width.step.unwrap_or(1);
        }
        profiles::best_vt(p, fh, vt)
            .filter(|c| c.pll_divide == self.tune_pll_divide)
            .map_or(1, |c| c.oversample.max(1) as u32)
    }

    /// いまの有効映像が何µsか。管面の掃引時間を決める基準になる
    fn active_us(&self) -> Option<f32> {
        let aw = {
            let st = self.shared.stats.lock().unwrap();
            if st.span_w > 64 { st.span_w as f32 } else { st.active_w as f32 }
        };
        let m = self.shared.mode.lock().unwrap().clone()?;
        let fh_khz = m.hfreq_mhz_x1000 as f32 / 1_000_000.0;
        if aw <= 0.0 || fh_khz <= 1.0 || m.htotal == 0 {
            return None;
        }
        Some(aw / m.htotal as f32 * (1000.0 / fh_khz))
    }

    /// H-PLL制御(TVPレジスタ03h)の値をモードから計算する。
    ///
    /// データシート 03h の定義:
    ///   VCO 00 = Ultra low (KVCO  75)  PCLK < 36 MHz
    ///       01 = Low       (KVCO  85)  36 ≤ PCLK < 70
    ///       10 = Medium    (KVCO 150)  70 ≤ PCLK < 135   ← 既定(A8h)
    ///       11 = High      (KVCO 200)  135 ≤ PCLK ≤ 165
    ///   ICP = 40 × KVCO / (pixels per line)
    ///
    /// データシートは「VCOレンジ制御の目的はノイズ性能の改善」と書いている。
    /// レンジ外で動かすと位相ノイズが増え、ラインごとにサンプリング位相が揺れて
    /// 行単位の横ずれになる(既定のA8h=Mediumを全モードに使っていて実機で発生)。
    /// X68000は全モード PCLK < 36MHz なので Ultra low が正しい。
    ///
    /// 計算式が Table 4 と一致することは確認済み(720×480p: 27MHz/858 → ICP 3.50
    /// → 18h)。
    /// 想定される最大のライン周波数。VCOレンジを決めるときの最悪ケースに使う。
    /// レトロ機の水平周波数は 15〜32kHz の範囲なので、上端を取れば
    /// 「PLLが作る必要のある最大周波数」を fH の測定値に依存せず見積もれる。
    const FH_MAX_HZ: f64 = 32_000.0;

    fn pll_ctl_for(pclk_hz: f64, pix_per_line: u32) -> u8 {
        let (vco, kvco) = if pclk_hz < 36.0e6 {
            (0u8, 75.0)
        } else if pclk_hz < 70.0e6 {
            (1, 85.0)
        } else if pclk_hz < 135.0e6 {
            (2, 150.0)
        } else {
            (3, 200.0)
        };
        let icp = (40.0 * kvco / pix_per_line.max(1) as f64).round().clamp(0.0, 7.0) as u8;
        (vco << 6) | (icp << 3)
    }

    /// fH[kHz] を呼称の帯域へ分類する。
    ///
    /// 丸めると 24.698kHz が 25 になって呼称とずれる。マルチスキャンモニタの
    /// インジケータと同じ 15 / 24 / 31 に寄せる。範囲外は丸めた値をそのまま使う。
    fn band_of(fh_khz: f32) -> u32 {
        geometry::band_of(fh_khz)
    }

    /// 描画に使う管面の縦横比。
    ///
    /// コンポジット/S端子(YC8)は**規格で画素の形が決まっている**ので、管面の
    /// 設定(4:3 など)ではなく規格の形にする。基準は 720サンプル(BT.601、53.33µs)
    /// × 480ライン = 4:3。ビデオデッキの HDMI 出力もこの比で、50.9µs × 480ライン を
    /// 1.274 で出していた(実測)。形は初期の窓で固定し、H幅/V幅では変えない
    /// (つまみは実機の振幅と同じく絵の大きさに効く。geometry::NTSC_TUBE_ASPECT)。
    fn tube_aspect_eff(&self) -> f32 {
        geometry::tube_aspect_eff(self.tube_aspect, self.mon_key == MON_KEY_NTSC,
                                  self.tube_time_based)
    }

    /// 周波数帯が変わったら、いまの管面設定を旧帯域へ保存し、新帯域の値を復元する。
    ///
    /// 実機のマルチスキャンモニタは周波数帯ごとに走査速度を切り替えて管面いっぱいに
    /// 走らせる。掃引時間を絶対時間で共通にすると、15kHz(有効52.7µs)に合わせた
    /// 管面では31kHz(同22.1µs)が42%の大きさになってしまう。帯域ごとに持てば、
    /// 同じ帯域内のモードは同じ大きさで表示される(31kHzの512x512と768x512は
    /// 有効時間がどちらも22.1µsで実際に一致する)。
    /// いまの管面と PLL を、いまの機種 × 帯域の側へしまう
    fn stash_geometry(&mut self) {
        if self.geo_prof.is_empty() {
            return;
        }
        let geo = self.geo_prof.clone();
        self.stash_mon(&geo);
        self.stash_pll(&geo);
    }

    /// いまの管面を、いまのモードのキーへ。読み込んだときから変わっていなければしまわない
    fn stash_mon(&mut self, geo: &str) {
        if self.mon_key > 0 && self.mon != self.mon_loaded {
            store_with_band(&mut self.mon_bands, geo, self.mon_key, self.mon);
        }
    }

    /// いまの PLL と位相を、いまのモードのキーへ。変わっていなければしまわない
    fn stash_pll(&mut self, geo: &str) {
        let v = [self.tune_pll_divide.max(0) as u32, self.tune_phase as u32];
        if self.pll_key > 0 && v != self.pll_loaded {
            store_with_band(&mut self.band_pll, geo, self.pll_key, v);
        }
    }

    /// 機種 × 帯域の初期値(ユーザーが一度も合わせていないとき)。
    /// ユーザーの機種ならそのファイルの値、組み込みなら `Profile::presets`
    ///
    /// `key` は帯域、または帯域 × 垂直周波数(`geometry::band_fv_key`)。そのキーの
    /// 値が無ければ帯域だけの値を返す(管面と PLL は別々に探す)
    fn preset_for(&self, geo: &str, key: u32) -> (Option<[f32; 4]>, Option<[u32; 2]>) {
        let band = geometry::key_band(key);
        let fv = geometry::key_fv(key);
        if let Some(u) = self.user_profiles.iter().find(|u| u.key == geo) {
            return (u.mon.get(&key).or(u.mon.get(&band)).copied(),
                    u.pll.get(&key).or(u.pll.get(&band)).copied());
        }
        let Some(p) = profiles::by_geo_key(geo) else { return (None, None) };
        let find = |fv: Option<u32>| p.presets.iter().find(|s| s.band == band && s.fv == fv);
        let (exact, whole) = (fv.and_then(|f| find(Some(f))), find(None));
        (exact.and_then(|s| s.mon).or(whole.and_then(|s| s.mon)),
         exact.and_then(|s| s.pll).or(whole.and_then(|s| s.pll)))
    }

    /// 選んでいる機種が X68000 か。「汎用」なら、信号から X68000 と推定できるか
    fn maybe_x68000(&self) -> bool {
        let p = self.base_profile().or_else(|| {
            let fh = self.shared.mode.lock().unwrap().as_ref()
                .map_or(0.0, |m| m.hfreq_mhz_x1000 as f64 / 1000.0);
            profiles::best_generic_vt(self.input_port, fh, self.mode_vtotal()).map(|(p, _)| p)
        });
        p.is_some_and(|p| p.key == "x68000")
    }

    /// いまの信号が、分周 1104 のまま 512 ドットを見分ける対象か(dots512.rs)。
    /// X68000 の 31.5kHz / 568 ライン(768x512 と 512x512 が同じ同期で出るモード)だけ
    fn dots512_applies(&self) -> bool {
        self.dots512 && !self.standby() && self.input_port.uses_tvp()
            && !self.pll_locked_by_format()
            && self.maybe_x68000()
            && self.shared.mode.lock().unwrap().as_ref().is_some_and(|m|
                m.mflags & 0x0001 == 0 && m.vtotal.abs_diff(568) <= 2
                    && m.hfreq_mhz_x1000.abs_diff(31_500_000) < 100_000)
    }

    /// 見分ける対象なら、分周を 1104 に保つ。736 で待つと 768 へ戻ったことに気づけない。
    /// スキャンの最中は触らない
    fn hold_dots512_pll(&mut self) {
        let pll = dots512::PLL;
        if self.auto.is_some() || self.mode_switch.blanking() || self.pll_key == 0
            || self.tune_pll_divide <= 0 || self.tune_pll_divide == pll as i32
            || !self.dots512_applies()
        {
            return;
        }
        self.set_pll(pll);
        // 位相は分周ごとに違うので、736 で合わせた値は持ち込まない
        self.tune_phase = 16;
        self.send_cfg(protocol::CFG_KEY_PHASE, 16);
        let v = Self::pll_ctl_for(pll as f64 * Self::FH_MAX_HZ, pll);
        self.send_cfg(protocol::CFG_KEY_PLL_CTL, v as u32);
        self.mark_settings_dirty();
    }

    fn follow_band(&mut self) {
        // 取り込みの無い端子では、届いている MODE は前の端子(TVP)のもの。
        // 追うと前の端子の帯域を待機中の機種の値としてしまう
        if self.standby() {
            return;
        }
        // 端子を替えた直後の MODE は前の端子のもの(PORT_SETTLE)
        if let Some(t) = self.band_hold_until {
            if std::time::Instant::now() < t {
                return;
            }
            self.band_hold_until = None;
        }
        // 信号が無いと分かっている端子では追わない。未接続の fH は漂うので、
        // 追うと 40kHz・57kHz といった実在しない帯域の管面を作ってしまう
        if self.signal_of(self.input_port) == Sig::No {
            return;
        }
        // ★**帯域は確定したものだけを使う**(同じ帯域の MODE が2回続いたもの)。
        //   ボードの fH は1秒窓なので、切り替えの途中に1回だけ混ざった値が来る。
        //   それをそのまま使うと、15→31kHz の途中で一瞬 24kHz の管面と PLL に
        //   なっていた(modeswitch.rs)
        let up = self.shared.mode.lock().unwrap().as_ref()
            .is_some_and(|m| m.hfreq_mhz_x1000 > 1_000_000);
        let khz = match self.mode_switch.band() {
            Some(b) if up => b,
            _ => return,
        };
        // ★**機種が変わったら、帯域が同じでも値を出し直す。** 管面と PLL は
        //   機種 × 帯域で持つ(31kHz の X68000 と FM-TOWNS は別の値)。いまの値を
        //   前の機種へしまい、帯域を未確定に戻せば、下の処理が新しい機種の値を出す。
        let geo = self.geo();
        if geo != self.geo_prof {
            self.stash_geometry();
            self.geo_prof = geo;
            self.mon_key = 0;
            self.band_khz = 0;
            self.pll_key = 0;
        }
        let geo = self.geo_prof.clone();
        // ★**帯域 × 垂直周波数で引く。** 同じ 31kHz でも X68000 の 768x512(55Hz)と
        //   VGA 互換の 640x480(60Hz)は別の管面と PLL が要る。垂直周波数が取れない
        //   (1フレームの組が無い古いゲートウェア)ときは帯域だけ(geometry::fv_hz)
        //   fV は帯域を決めた MODE と同じものから取る(receiver の ModeBand::fv)。
        //   その MODE がまだ確定した帯域のものでなければ(切り替わりの途中)次を待つ
        let mb = *self.shared.mode_band.lock().unwrap();
        if mb.band != khz {
            return;
        }
        // ★**`shared.mode` が追いつくまで待つ。** 帯域(mode_band)は MODE が届いた時点で
        //   変わるが、shared.mode はフレームと一緒に出るので最大1フレーム古い。
        //   下はライン数と fH を shared.mode から読むので、X68000 を 31 → 15kHz に
        //   替えると、前の 568 ラインを見て覚えてある 1216 を 1104 に置き換えた
        //   (2026-12-23 実機)。31kHz どうし(768x512 と VGA)もあるので fV まで見る
        let caught_up = self.shared.mode.lock().unwrap().as_ref().is_some_and(|m|
            geometry::band_of(m.hfreq_mhz_x1000 as f32 / 1_000_000.0) == mb.band
                && geometry::fv_hz(m) == mb.fv);
        if !caught_up {
            return;
        }
        let key = mb.fv.map_or(khz, |f| geometry::band_fv_key(khz, f));
        // ★コンポジット/S端子は管面を帯域と別に持つ。同じ15kHz帯でも、RGB(MSX・
        //   X68000)の管面はモニタに合わせて回すつまみで、NTSCの窓は規格と
        //   ビデオデッキで決まる。共用すると片方を合わせるともう片方がずれる。
        //   ★**NTSC の管面はビデオ端子のときだけ。** コンポジットから RGB の機種へ
        //   切り替えた直後は、ボードがまだ YC8 で送ってくるので、届いた MODE だけで
        //   決めると RGB の機種(PC-9801)で NTSC の管面を引き、その機種の値として
        //   残っていた(機種のページに「NTSC」の行が出た)
        let ntsc = self.input_port == profiles::Port::Video && self.pll_locked_by_format();
        let mk = if ntsc { MON_KEY_NTSC } else { key };
        if mk != self.mon_key {
            self.stash_mon(&geo);
            let default = if mk == MON_KEY_NTSC { MON_NTSC } else { [1.0, 0.0, 1.0, 0.0] };
            // 合わせた値(帯域 × fV → 帯域)、無ければ初期値(同じ順)
            let known = lookup_with_band(&self.mon_bands, &geo, mk)
                .or(self.preset_for(&geo, mk).0);
            self.fit_full_next = false;
            self.mon = known.unwrap_or(default);
            // ★**合わせた値も初期値も無いモードは、絵が測れたら一度だけ自動で合わせる。**
            //   既定の [1,0,1,0] は帰線期間まで全部映すので、同期+バックポーチの長い
            //   左上の分だけ絵が右下に寄る(未調整の機種・汎用で毎回そうなっていた)。
            //   切り替え直後は PLL や絵が落ち着いていないので少し待つ(`autofit_tick`)
            self.mon_autofit = (known.is_none() && mk != MON_KEY_NTSC)
                .then(|| std::time::Instant::now() + std::time::Duration::from_millis(1500));
            self.mon_key = mk;
            self.mon_loaded = self.mon;
            self.mark_settings_dirty();
        }
        if key == self.pll_key {
            return;
        }
        self.stash_pll(&geo);
        // 機種 × 帯域(× 垂直周波数)ごとの pll_divide / 位相を復元してボードへ送る。
        // pll_divide はモードごとに正解が違い、位相も帯域ごとに最適値が変わるので、
        // 1つだけ持つと帯域を切り替えるたびに合わせ直しになる。
        // ★**合わせた値も初期値も無いモードは、機種の水晶から出した値にする。**
        //   以前は PLL を書き換えず、前のモード(別の機種のこともある)の値を持ち越して
        //   いた。X68000 の 15kHz で、PC-98 の試験で残った 2304 のまま取り込み、
        //   ラインバッファ(2048)に入らない右の 11% が切れた
        let estimated = || {
            let fh = self.shared.mode.lock().unwrap().as_ref()
                .map_or(0.0, |m| m.hfreq_mhz_x1000 as f64 / 1000.0);
            let vt = self.mode_vtotal();
            match self.base_profile() {
                Some(p) => profiles::best_vt(p, fh, vt),
                // デジタルRGB の汎用は、前の機種の PLL を持ち越すと倍率が大きく
                // 外れる(320 と 912 など)ので、水晶から出せるならそこから始める
                None if !self.input_port.uses_tvp() =>
                    profiles::best_generic_vt(self.input_port, fh, vt).map(|(_, c)| c),
                None => None,
            }.map(|c| [c.pll_divide as u32, 16])
        };
        let saved = lookup_with_band(&self.band_pll, &geo, key)
            .or(self.preset_for(&geo, key).1)
            .or_else(estimated)
            // 以前に 736 で覚えた値は使わない(`hold_dots512_pll`)
            .map(|v| if v[0] != dots512::PLL && self.dots512_applies() {
                [dots512::PLL, 16]
            } else { v });
        if let Some(v) = saved {
            // ★**ラインバッファに入らない PLL は使わない。** 2048 を超えると、1ラインの
            //   右の端が取り込まれない(TVP の上限 2304 ではなくこちらが実用の上限)
            let pll = (v[0] as i32).clamp(profiles::PLL_MIN, profiles::LINE_BUFFER_W);
            if pll != self.tune_pll_divide {
                self.set_pll(pll as u32);
            }
            let ph = (v[1].min(31)) as u8;
            if ph != self.tune_phase {
                self.tune_phase = ph;
                self.send_cfg(protocol::CFG_KEY_PHASE, ph as u32);
            }
        }
        // 未知の帯域の管面は「1周期まるごとが管面に出る」から始める(上で復元済み)。
        // 管面の横幅は 1/fH そのものなので、これで必ず全体が収まる。あとは実機の
        // モニタに合わせて H幅/V幅を1未満へ詰めていけばよい(帰線の間ビームは
        // 戻っているので、実際のCRTは 0.85〜0.95 あたりが近い)。
        self.band_khz = khz;
        self.pll_key = key;
        self.pll_loaded = [self.tune_pll_divide.max(0) as u32, self.tune_phase as u32];
        // H-PLLのVCOレンジ/チャージポンプはピクセルクロックとpixels per lineで
        // 決まるので、モードが変わったら計算して送り直す
        // VCOレンジは「報告されたドットクロック」ではなく pll_divide から決める。
        //
        // 報告値は誤ったロックの結果でもあり得るので、それを根拠にすると誤りが
        // 固定される。実機で発生: pll_div 1182 に対しレンジを Ultra low(<36MHz)に
        // 設定したため、必要な 37.2MHz を出せずPLLが半分のライン周期にロックし、
        // その状態が自己維持した。pll_divide × 想定最大fH で見積もれば、レンジが
        // 足りなくなることはない(少し高めのレンジになりノイズ性能を僅かに譲るが、
        // 誤ロックより害が小さい)。
        let ht = self.tune_pll_divide.max(1) as u32;
        let v = Self::pll_ctl_for(ht as f64 * Self::FH_MAX_HZ, ht);
        self.send_cfg(protocol::CFG_KEY_PLL_CTL, v as u32);
        self.mark_settings_dirty();
    }

    fn sync_tune_from_board(&mut self) {
        // 取り込みは起動時の1回だけにする。毎フレーム反映すると、手で入力した値が
        // send を押す前にボードの値へ戻されてしまう(未送信の変更は pending に
        // 入らないため)。ずれ直したときは「読む」で取り直せる。
        if self.tune_synced {
            return;
        }
        let now = std::time::Instant::now();
        let state = self.shared.config_state.lock().unwrap().clone();
        // 未取得のキーがあるうちは定期的に問い合わせる
        if Self::TUNE_KEYS.iter().any(|k| !state.contains_key(k))
            && self.tune_get_at.map_or(true, |t| now >= t)
        {
            self.tune_get_at = Some(now + std::time::Duration::from_secs(2));
            self.shared
                .config_get_queue
                .lock()
                .unwrap()
                .extend(Self::TUNE_KEYS);
        }
        for (key, val) in &state {
            let (key, val) = (*key, *val);
            // 送信直後は応答が返るまで自分の値を優先する。応答が一致したら解除、
            // 一定時間返らなければ諦めてボードの値に合わせる(送信が落ちた場合)
            if let Some((want, at)) = self.tune_pending.get(&key) {
                if *want == val {
                    self.tune_pending.remove(&key);
                } else if at.elapsed() < std::time::Duration::from_millis(1500) {
                    continue;
                } else {
                    self.tune_pending.remove(&key);
                }
            }
            self.set_tune_mirror(key, val);
        }
        // 完了判定は「いま適用したのと同じスナップショット」で行う。config_state を
        // 取り直すと、スナップショット後に届いた応答を適用しないまま完了扱いになり、
        // 以後この関数が早期returnして二度と読まれない(hs_offset だけ古い値のまま
        // 残る、という形で実機で発覚した)。
        if Self::TUNE_KEYS.iter().all(|k| state.contains_key(k)) {
            self.tune_synced = true;
        }
    }

    /// TVPが許す pll_divide の下限(8の倍数に切り上げ)。
    ///
    /// TVP7002のピクセルクロックは 12MHz 未満だと動作が保証されない(データシート)。
    /// 実測でも 11.25MHz から崩れ始め、9.72MHz では白の青/赤比が上下で0.43違った。
    /// X68000の15kHzモードは本来の htotal が 608(9.72MHz)なので、**1:1で
    /// サンプリングできない**。下限を満たす最小の整数倍(2倍=1216)を使う。
    /// 整数倍なら位相ロックするのでドット間の混ざりは起きず、各ドットが2サンプルに
    /// なるだけで済む。
    ///
    /// デジタルRGB は TVP を通らないので、この下限は掛からない。
    fn pll_min_hw(&self) -> u32 {
        if !self.input_port.uses_tvp() {
            return AUTO_PLL_MIN;
        }
        match self.shared.mode.lock().unwrap().as_ref() {
            Some(m) if m.hfreq_mhz_x1000 > 0 => {
                let fh = m.hfreq_mhz_x1000 as f64 / 1000.0;
                let v = (12.0e6 / fh).ceil() as u32;
                ((v + 7) / 8 * 8).clamp(AUTO_PLL_MIN, AUTO_PLL_MAX)
            }
            _ => AUTO_PLL_MIN,
        }
    }

    /// フルスキャンを開始する。上限まで過剰サンプルするところから始める
    fn auto_start(&mut self) {
        if self.phase_only_scan() {
            self.auto_start_phase();
            return;
        }
        // YC8 は pll_divide が規格で決まっているので探索してはいけない
        if self.pll_locked_by_format() {
            self.auto_done = Some("YC8では pll_divide は規格値。自動調整しません".into());
            return;
        }
        self.send_cfg(protocol::CFG_KEY_PLL_DIVIDE, AUTO_PLL_MAX);
        self.tune_pll_divide = AUTO_PLL_MAX as i32;
        self.auto = Some(AutoTune {
            mode: AutoMode::Full,
            phase: AutoPhase::Oversample,
            wait_until: std::time::Instant::now() + std::time::Duration::from_millis(1800),
            base_n: self.tune_live().0,
            note: "過剰サンプル中...".into(),
            worst: 0.0,
            attempt: 0,
            over: 1,
            report: String::new(),
        });
    }

    /// いま選んでいるプロファイル(「自動」なら fH から推定したもの)で、
    /// この fH に対して実在しうるモードの一覧。簡易スキャンの探索空間。
    ///
    /// **機種固有の分岐はここにも無い。** プロファイルの表と fH だけで決まる。
    fn scan_candidates(&self) -> Vec<profiles::ScanPoint> {
        // 待機中の MODE は前の端子のもの。それで TVP の PLL を動かさない
        if self.standby() {
            return Vec::new();
        }
        let fh_hz = self
            .shared
            .mode
            .lock()
            .unwrap()
            .as_ref()
            .map(|m| m.hfreq_mhz_x1000 as f64 / 1000.0)
            .unwrap_or(0.0);
        if !(fh_hz > 0.0) {
            return Vec::new();
        }
        // 汎用なら全機種から(広く探す)、機種を選んでいればその水晶だけ
        // ライン数も渡す。VESA のようにタイミング表のあるモードは、ドットクロックが
        // 公称からずれていても表で htotal が決まる(`profiles::table_match`)
        let vt = self.mode_vtotal();
        let p = self.base_profile()
            .or_else(|| profiles::best_generic_vt(self.input_port, fh_hz, vt).map(|(p, _)| p));
        p.map(|p| profiles::scan_candidates_vt(p, fh_hz, vt))
            .unwrap_or_default()
    }

    /// MODE のライン数(vtotal)。届いていなければ 0
    fn mode_vtotal(&self) -> u32 {
        self.shared.mode.lock().unwrap().as_ref().map_or(0, |m| m.vtotal as u32)
    }

    /// 「同じモードで続けて押した」かを見るためのキー。分周はスキャンで変わるので
    /// 含めない(fH を 0.1kHz 単位に丸めたものとライン数)
    fn scan_key(&self) -> u64 {
        self.shared.mode.lock().unwrap().as_ref().map_or(0, |m| {
            ((m.hfreq_mhz_x1000 as u64 + 50_000) / 100_000) << 32 | m.vtotal as u64
        })
    }

    /// いまスキャンを押すと追加スキャン(全部測る)になるか。ボタンの名前に使う
    fn thorough_armed(&self) -> bool {
        self.quick_last
            .is_some_and(|(k, t)| t.elapsed() < THOROUGH_WITHIN && k == self.scan_key())
    }

    /// 機種を選び直したら、信号が落ち着くのを待ってスキャンを1回かける。
    ///
    /// ★**機種を変えると PLL の候補が変わるので、選んだだけでは合っていない。**
    ///   スキャンが数秒で終わるようになったので、毎回かける(2026-12-08)。
    ///   入力設定を書いてから MODE と帯域の追従が落ち着くまで 2 秒待つ。
    ///   15 秒たっても始められなければ(無信号など)やめる
    fn scan_after_switch(&mut self) {
        let Some(t) = self.scan_after_pick else { return };
        let el = t.elapsed();
        if el > std::time::Duration::from_secs(15) {
            self.scan_after_pick = None;
            return;
        }
        let now = std::time::Instant::now();
        if el < std::time::Duration::from_secs(2)
            || self.auto.is_some()
            || self.band_hold_until.is_some_and(|u| now < u)
            || self.standby()
            || self.no_signal()
            || self.shared.mode.lock().unwrap().is_none()
        {
            return;
        }
        self.scan_after_pick = None;
        // PLL を動かせない入力(デジタルRGB、コンポジット/S端子)はかけない
        if !self.input_port.uses_tvp() || self.pll_locked_by_format() {
            return;
        }
        if !self.phase_only_scan() && self.scan_candidates().is_empty() {
            return;
        }
        self.auto_done = None;
        self.auto_start_quick();
    }

    /// 簡易スキャンを開始する。
    ///
    /// **htotal のいちばん大きい候補から始めて、下へしか動かない。** これが安全側:
    /// 真値より大きい pll_divide は整数倍の過剰サンプルなので情報は落ちない
    /// (絵が眠くなるだけ)が、小さい値はドットを飛ばすので絵が壊れる。
    /// 降りるには「位相を振っても鮮鋭度が変わらない」= 過剰サンプルという
    /// 積極的な証拠を要求する。証拠が無ければその場に留まる。
    fn auto_start_quick(&mut self) {
        if self.phase_only_scan() {
            self.auto_start_phase();
            return;
        }
        if self.pll_locked_by_format() {
            self.auto_done = Some("YC8では pll_divide は規格値。自動調整しません".into());
            return;
        }
        let mut cands = self.scan_candidates();
        if cands.is_empty() {
            // デジタルRGB のフルスキャンは確かめていないので勧めない(2304 から始めるので、
            // 24kHz 以上では1ドットに1回も読めない)
            self.auto_done = Some(if self.input_port.uses_tvp() {
                "この fH を説明できる候補がありません。フルスキャンを使ってください"
            } else {
                "知っている機種の水晶では説明できない信号です。\
                 「同期の調整」のドットクロックに、水晶の周波数を入れて合わせてください"
            }.into());
            return;
        }
        // 分周を 1104 に保つ信号では、合わせるのは位相だけ。512 ドットの絵では
        // 1ドットが 1.5 サンプルで位相がほとんど効かず、768 に合う位相を選べない
        if self.dots512_applies() {
            if self.frame_dots512.is_some() {
                self.auto_done = Some("512ドットの画面として復元中です。\
                    位相は 768×512 の画面で合わせてください".into());
                return;
            }
            cands.retain(|c| c.pll_divide == dots512::PLL);
        }
        // htotal の降順に並べ替える。これが測る順番(=降りる順番)
        cands.sort_by(|a, b| b.htotal.cmp(&a.htotal));
        // 設定値が同じ点は測っても区別できない(31.5kHzの htotal 736 と 368 は
        // どちらも pll 736)。htotal 降順なので、残るのは大きい htotal の解釈
        let mut ladder: Vec<profiles::ScanPoint> = Vec::new();
        for c in &cands {
            if !ladder.iter().any(|l| l.pll_divide == c.pll_divide) {
                ladder.push(c.clone());
            }
        }
        let first = ladder[0].clone();
        let n = ladder.len();
        // 同じモードで続けて押されたら、前回が気に入らなかったとみなして網羅的に測る
        let key = self.scan_key();
        let thorough = self.quick_last.take()
            .is_some_and(|(k, t)| k == key && t.elapsed() < THOROUGH_WITHIN);
        self.send_cfg(protocol::CFG_KEY_PLL_DIVIDE, first.pll_divide);
        self.tune_pll_divide = first.pll_divide as i32;
        self.send_cfg(protocol::CFG_KEY_PHASE, 0);
        self.tune_phase = 0;
        self.auto = Some(AutoTune {
            mode: AutoMode::Quick { thorough, ladder, probes: Vec::new() },
            phase: AutoPhase::QuickProbe { i: 0, k: 0, best: (0, 0.0), worst: f32::MAX },
            // 待つのは主に測定の回数(AUTO_SKIP_MEAS)。時間は PLL の掛け替えの分だけ
            wait_until: std::time::Instant::now() + std::time::Duration::from_millis(300),
            base_n: self.tune_live().0,
            note: if thorough {
                format!("追加スキャン: 候補 {n}通りを全部測ります。pll {} から...", first.pll_divide)
            } else if n > 1 {
                format!("候補 {n}通り。pll {} から位相を振ります...", first.pll_divide)
            } else {
                format!("候補は pll {} だけ。位相を振ります...", first.pll_divide)
            },
            worst: 0.0,
            attempt: 0,
            over: first.oversample,
            report: String::new(),
        });
    }

    /// 位相だけを合わせるソースか(コンポーネント)。
    ///
    /// pll_divide は規格値(BT.601 の 858)で動かせないが、1ドット=1サンプルに
    /// なりうるので位相は効く。コンポジット/S端子(YC8)は 8fsc で過剰サンプルして
    /// 復調するので位相は関係なく、こちらには入らない
    fn phase_only_scan(&self) -> bool {
        !self.standby() && self.regs_profile().is_some_and(|p| p.ycbcr)
    }

    /// 位相だけのスキャンを開始する(`AutoMode::PhaseOnly`)。
    /// 0〜30 を2刻みで振り、最良点の±2を1刻みで詰める(15秒ほど)
    fn auto_start_phase(&mut self) {
        self.send_cfg(protocol::CFG_KEY_PHASE, 0);
        self.tune_phase = 0;
        self.auto = Some(AutoTune {
            mode: AutoMode::PhaseOnly,
            phase: AutoPhase::PhaseCoarse { i: 0, best: (0, 0.0), all: Vec::new() },
            wait_until: std::time::Instant::now() + std::time::Duration::from_millis(300),
            base_n: self.tune_live().0,
            note: "pll_divide は規格値。位相 1/16".into(),
            worst: 0.0,
            attempt: 0,
            over: 1,
            report: String::new(),
        });
    }

    /// 位相を詰める段へ入る。`ph`(測ってある最良点)から `offs` だけずらした点を測る
    fn auto_enter_phase_fine(&mut self, ph: u8, sharp: f32, offs: &[i32], note: String) {
        let list: Vec<u8> = offs.iter()
            .map(|d| ((ph as i32 + d).rem_euclid(32)) as u8)
            .collect();
        let head = list[0];
        if let Some(a) = self.auto.as_mut() {
            a.phase = AutoPhase::PhaseFine { list, i: 0, best: (ph, sharp) };
        }
        self.auto_next(protocol::CFG_KEY_PHASE, head as u32, note, 0);
    }

    /// 最新の測定 (測定回数, 鋭さ, 占有率)
    fn tune_live(&self) -> (u64, f32, f32) {
        *self.shared.tune_live.lock().unwrap()
    }

    /// 新しい測定が来ていれば (鋭さ, 占有率) を返す。まだなら None
    fn auto_measure(&self) -> Option<(f32, f32)> {
        let a = self.auto.as_ref()?;
        if std::time::Instant::now() < a.wait_until {
            return None;
        }
        let (n, sharp, occ) = self.tune_live();
        if n < a.base_n + AUTO_SKIP_MEAS || sharp <= 0.0 {
            return None;
        }
        Some((sharp, occ))
    }

    /// 次の測定点へ進む
    fn auto_next(&mut self, key: u16, val: u32, note: String, settle_ms: u64) {
        self.send_cfg(key, val);
        match key {
            protocol::CFG_KEY_PLL_DIVIDE => self.tune_pll_divide = val as i32,
            protocol::CFG_KEY_PHASE => self.tune_phase = val as u8,
            _ => {}
        }
        let base = self.tune_live().0;
        if let Some(a) = self.auto.as_mut() {
            a.wait_until = std::time::Instant::now()
                + std::time::Duration::from_millis(settle_ms);
            a.base_n = base;
            a.note = note;
        }
    }

    /// 推定値の周りを8の倍数で局所探索する段へ入る
    fn auto_enter_sweep(&mut self, est: u32, note: String) {
        let lo = ((est as f32 * 0.93 / 8.0) as u32 * 8).max(self.pll_min_hw());
        let hi = ((est as f32 * 1.07 / 8.0) as u32 * 8).min(AUTO_PLL_MAX);
        let cands: Vec<u32> = (lo..=hi).step_by(8).collect();
        if cands.is_empty() {
            self.auto = None;
            return;
        }
        let first = cands[0];
        let n = cands.len();
        if let Some(a) = self.auto.as_mut() {
            a.phase = AutoPhase::Sweep { cands, i: 0, best: (first, 0.0), med: Vec::new() };
        }
        self.auto_next(protocol::CFG_KEY_PLL_DIVIDE, first,
                       format!("{note} 局所探索 1/{n}"), 250);
    }

    fn auto_step(&mut self) {
        if self.dot_scanning() { return self.step_dot_scan(); }
        let Some((sharp, occ)) = self.auto_measure() else { return };
        let phase = match self.auto.as_mut() {
            Some(a) => std::mem::replace(&mut a.phase, AutoPhase::Oversample),
            None => return,
        };
        match phase {
            AutoPhase::Dots(_) => unreachable!(),
            // --- 簡易スキャン: 候補の中を上から降りる ---
            //
            // 占有率は「Nyquistまでのうち実際に使われている割合」で、過剰サンプル
            // 側にいる限り 1/倍率 に一致する。だから (いまの pll_divide)×占有率 が
            // 1:1 の値の推定になる。フルスキャンはこの推定を ±7% の局所探索で
            // 詰めるが、こちらは**候補にスナップするだけ**でよい。候補は 4/3 倍
            // 以上離れているので、推定に -3% のバイアスと ±0.5% のばらつきが
            // あっても取り違えようがない。
            AutoPhase::QuickProbe { i, k, mut best, mut worst } => {
                let thorough = matches!(self.auto.as_ref().map(|a| &a.mode),
                                        Some(AutoMode::Quick { thorough: true, .. }));
                // 位相は32段。感度の有無を見るだけなら 4 点(1/4 ドット刻み)で足りる。
                // 網羅では 8 点(1/8 ドット刻み)
                let np: u8 = if thorough { 8 } else { 4 };
                let step = 32 / np;
                if sharp > best.1 {
                    best = (k * step, sharp);
                }
                worst = worst.min(sharp);
                if k + 1 < np {
                    let n = match self.auto.as_ref().map(|a| &a.mode) {
                        Some(AutoMode::Quick { ladder, .. }) => ladder.len(),
                        _ => 1,
                    };
                    if let Some(a) = self.auto.as_mut() {
                        a.phase = AutoPhase::QuickProbe { i, k: k + 1, best, worst };
                    }
                    let pll = self.tune_pll_divide;
                    self.auto_next(protocol::CFG_KEY_PHASE, ((k + 1) * step) as u32,
                                   format!("候補{}/{n} pll {pll}: 位相 {}/{np}",
                                           i + 1, k + 2),
                                   0);
                    return;
                }
                let ladder = match self.auto.as_ref().map(|a| &a.mode) {
                    Some(AutoMode::Quick { ladder, .. }) => ladder.clone(),
                    _ => return,
                };
                if let Some(AutoMode::Quick { probes, .. }) =
                    self.auto.as_mut().map(|a| &mut a.mode)
                {
                    probes.push((best.0, best.1, worst));
                }
                // --- 次の候補へ。**全部測ってから選ぶ。** ---
                //
                // ★以前は「感度が立った最初の候補で止まり、降りる先は占有率で
                //   枝刈りする」形だった。**枝刈りが効きすぎて実機で外した**
                //   (2026-09-04、31.5kHz の 512x512 で 1104 のまま動かなかった。
                //   降下が一度も起きていなかった)。
                //
                //   枝刈りの根拠は「est = 設定値 × 占有率 は真の htotal の下限」
                //   だったが、これが成り立っていなかった。真値 736 を 1104 で
                //   測ったときの占有率の理論上の上限は 736/1104 = 0.667 なのに、
                //   実測は 0.716 出た(99%エネルギーの裾がノイズを拾う)。下限として
                //   使えない量で枝刈りしていたので、正解が候補から消えていた。
                //
                //   いまは全候補の位相感度を測り、**いちばん感度が強い点**を採る。
                //   しきい値ちょうどの値に結果が左右されず、内訳も残せる。
                //   実測(31.5kHz 512x512): 1104→98% / 736→53% / 552→87%。
                //   正解の 736 が突出するので、取り違えようがない。
                let next = i + 1;
                // ★**はっきり効いたら、下の候補は測らずに止める(サクッと)。** 上の
                //   候補は位相が効かない(過剰サンプル)と確かめてあり、下はドットを
                //   飛ばす側なので測る必要がない。網羅では全部測ってから選ぶ
                let rel_i = if best.1 > 0.0 { worst / best.1 } else { 1.0 };
                let early = !thorough && rel_i <= QUICK_STOP;
                if next < ladder.len() && !early {
                    let c = ladder[next].clone();
                    let n = ladder.len();
                    if let Some(a) = self.auto.as_mut() {
                        a.phase = AutoPhase::QuickProbe {
                            i: next, k: 0, best: (0, 0.0), worst: f32::MAX,
                        };
                    }
                    self.send_cfg(protocol::CFG_KEY_PLL_DIVIDE, c.pll_divide);
                    self.tune_pll_divide = c.pll_divide as i32;
                    self.auto_next(protocol::CFG_KEY_PHASE, 0,
                                   format!("候補{}/{n} pll {}: 位相 1/{np}",
                                           next + 1, c.pll_divide),
                                   300);
                    return;
                }
                // --- 全候補を測り終えた。位相感度がいちばん強い点を採る ---
                let probes = match self.auto.as_ref().map(|a| &a.mode) {
                    Some(AutoMode::Quick { probes, .. }) => probes.clone(),
                    _ => return,
                };
                let (j, min_rel) = if early { (i, rel_i) } else { quick_pick(&probes) };
                let rel_of = |p: &(u8, f32, f32)| if p.1 > 0.0 { p.2 / p.1 } else { 1.0 };
                // 判定の内訳を残す。**これが無くて原因の切り分けに手間をかけた。**
                let mut report = ladder
                    .iter()
                    .zip(probes.iter())
                    .map(|(c, p)| format!("{}→{:.0}%", c.pll_divide, rel_of(p) * 100.0))
                    .collect::<Vec<_>>()
                    .join(" ");
                if probes.len() < ladder.len() {
                    report += &format!("(はっきり効いたので以下 {} 通りは省略)",
                                       ladder.len() - probes.len());
                }
                let c = ladder[j].clone();
                let p = probes[j];
                if let Some(a) = self.auto.as_mut() {
                    a.worst = p.2;
                    a.over = c.oversample;
                    a.report = report;
                }
                if self.tune_pll_divide != c.pll_divide as i32 {
                    self.send_cfg(protocol::CFG_KEY_PLL_DIVIDE, c.pll_divide);
                    self.tune_pll_divide = c.pll_divide as i32;
                }
                // 詰め方: サクッとは 4 点の最良の±4 を 2 刻み(1/16 ドット)、網羅は
                // 8 点の最良の±2 を 1 刻み
                let offs: &[i32] = if thorough { &[-2, -1, 1, 2] } else { &[-4, -2, 2, 4] };
                self.auto_enter_phase_fine(
                    p.0, p.1, offs,
                    format!("pll {} を採用(位相感度 {:.0}%)→ 位相を詰めています",
                            c.pll_divide, min_rel * 100.0));
            }
            AutoPhase::Oversample => {
                // 1:1の pll_divide ≒ 過剰サンプル時の pll_divide x 占有率。
                // 実測では真値に対して -3% の系統バイアスが残るので、局所探索で吸収する
                let est0 = (AUTO_PLL_MAX as f32 * occ).round() as u32;
                // TVPの下限を下回る場合は、下限を満たす最小の整数倍にする。
                // 整数倍なら位相ロックするのでドット間の混ざりは起きない。
                let pmin = self.pll_min_hw();
                let mut est = est0;
                let mut mult = 1u32;
                while est < pmin && mult < 8 {
                    mult += 1;
                    est = est0 * mult;
                }
                if occ > 0.9 || !(AUTO_PLL_MIN..=AUTO_PLL_MAX).contains(&est) {
                    if let Some(a) = self.auto.as_mut() {
                        a.note = format!("推定できません(占有率 {occ:.2})。\
                                          細かい模様が出ている画面で試してください");
                    }
                    // 元の値へ戻さず、ここで諦める(絵が出ない値に置き去りにしない)
                    let back = est.clamp(AUTO_PLL_MIN, AUTO_PLL_MAX);
                    self.send_cfg(protocol::CFG_KEY_PLL_DIVIDE, back);
                    self.tune_pll_divide = back as i32;
                    self.auto = None;
                    return;
                }
                let note = if mult > 1 {
                    format!("推定 {est0}(TVPの下限で{mult}倍= {est})→")
                } else {
                    format!("推定 {est} →")
                };
                self.auto_enter_sweep(est, note);
            }
            AutoPhase::Sweep { cands, i, mut best, mut med } => {
                if sharp > best.1 {
                    best = (cands[i], sharp);
                }
                med.push(sharp);
                let next = i + 1;
                if next < cands.len() {
                    let pll = cands[next];
                    let n = cands.len();
                    if let Some(a) = self.auto.as_mut() {
                        a.phase = AutoPhase::Sweep { cands, i: next, best, med };
                    }
                    self.auto_next(protocol::CFG_KEY_PLL_DIVIDE, pll,
                                   format!("局所探索 {}/{n}", next + 1), 250);
                } else {
                    // 突出度(中央値との比)が低いときは測定が信用できない
                    med.sort_by(|a, b| a.partial_cmp(b).unwrap());
                    let m = med[med.len() / 2];
                    let ratio = if m > 0.0 { best.1 / m } else { 0.0 };
                    if let Some(a) = self.auto.as_mut() {
                        a.phase = AutoPhase::PhaseCoarse { i: 0, best: (0, 0.0), all: Vec::new() };
                        a.note = format!("pll_div {} (突出度 {ratio:.2})→位相", best.0);
                    }
                    self.send_cfg(protocol::CFG_KEY_PLL_DIVIDE, best.0);
                    self.tune_pll_divide = best.0 as i32;
                    self.auto_next(protocol::CFG_KEY_PHASE, 0,
                                   format!("pll_div {} 突出度 {ratio:.2} → 位相 1/16", best.0),
                                   900);
                }
            }
            AutoPhase::PhaseCoarse { i, mut best, mut all } => {
                let cur = i * 2;
                if sharp > best.1 {
                    best = (cur, sharp);
                }
                all.push(sharp);
                if i + 1 < 16 {
                    let nxt = (i + 1) * 2;
                    if let Some(a) = self.auto.as_mut() {
                        a.phase = AutoPhase::PhaseCoarse { i: i + 1, best, all };
                    }
                    self.auto_next(protocol::CFG_KEY_PHASE, nxt as u32,
                                   format!("位相 {}/16", i + 2), 0);
                } else {
                    let worst = all.iter().cloned().fold(f32::MAX, f32::min);
                    // 粗い最良点の周辺を1刻みで詰める
                    let list: Vec<u8> = (0..5)
                        .map(|k| ((best.0 as i32 + k - 2).rem_euclid(32)) as u8)
                        .collect();
                    let first = list[0];
                    if let Some(a) = self.auto.as_mut() {
                        a.worst = worst;
                        a.phase = AutoPhase::PhaseFine { list, i: 0, best };
                    }
                    self.auto_next(protocol::CFG_KEY_PHASE, first as u32,
                                   "位相を詰めています".into(), 0);
                }
            }
            AutoPhase::PhaseFine { list, i, mut best } => {
                if sharp > best.1 {
                    best = (list[i], sharp);
                }
                let next = i + 1;
                if next < list.len() {
                    let ph = list[next];
                    if let Some(a) = self.auto.as_mut() {
                        a.phase = AutoPhase::PhaseFine { list, i: next, best };
                    }
                    self.auto_next(protocol::CFG_KEY_PHASE, ph as u32,
                                   "位相を詰めています".into(), 0);
                } else {
                    let worst = self.auto.as_ref().map_or(0.0, |a| a.worst);
                    let rel = if best.1 > 0.0 { worst / best.1 } else { 1.0 };
                    let attempt = self.auto.as_ref().map_or(0, |a| a.attempt);
                    let pll = self.tune_pll_divide as u32;
                    // 位相感度が1:1の指標になる。1ドット=1サンプルなら、位相を半ドット
                    // 動かせば全サンプルが中央から縁へ移るので鮮鋭度が大きく変わる。
                    // 変わらないなら「半分のサンプルが既に縁にいる」= 過剰サンプル。
                    // 実機の15kHzモードで最悪95%(=変わらない)のまま2.3倍の値に
                    // 着地したので、フルスキャンではその場合に半分にして測り直す。
                    // 半分にできるのは、それがTVPの下限以上のときだけ。下限で
                    // 過剰サンプルを強いられている帯域(15kHz)では位相感度が弱いのが
                    // 正常なので、ここで下げてしまうとPLLが範囲外の無効な領域へ入る
                    // (実機で432まで落ちて絵が壊れた)。
                    //
                    // ★**簡易スキャンではこの再測定をしない。** 探索空間が候補に
                    //   限られているので、位相感度で降りる先は「1つ下の候補」= 真値
                    //   より小さい実在しない設定になり、ドットを飛ばす方へ倒れる。
                    //   そもそも**倍率は分かっている**(選んだ点の oversample)。
                    //   下限のせいで×2になっている点なら位相感度が弱いのは当たり前で、
                    //   これは異常ではないので、判定にそう書けば足りる。
                    let quick = matches!(
                        self.auto.as_ref().map(|a| &a.mode),
                        Some(AutoMode::Quick { .. })
                    );
                    let over = self.auto.as_ref().map_or(1, |a| a.over);
                    let report = self.auto.as_ref().map_or(String::new(), |a| a.report.clone());
                    let thorough = matches!(self.auto.as_ref().map(|a| &a.mode),
                                            Some(AutoMode::Quick { thorough: true, .. }));
                    // ★**位相だけのスキャンは pll_divide に触らない。** 下の「半分にして
                    //   測り直す」は 480p(31.5kHz)だと 858/2 が TVP の下限を超えるので
                    //   通ってしまい、規格値の pll_divide を壊す
                    if matches!(self.auto.as_ref().map(|a| &a.mode),
                                Some(AutoMode::PhaseOnly)) {
                        self.send_cfg(protocol::CFG_KEY_PHASE, best.0 as u32);
                        self.tune_phase = best.0;
                        self.auto = None;
                        let judge = if rel <= PHASE_SENSITIVE {
                            "1ドット=1サンプル"
                        } else {
                            // 横 512 ドットのゲームなどは1ドットが 1.25 サンプルで、
                            // 位相をどこに置いても境目が混ざる。異常ではない
                            "位相で差が出ない絵(1ドットが1サンプルに揃わないモード)"
                        };
                        self.auto_done = Some(format!(
                            "位相 {} で完了({judge}: 最悪の位相は {:.0}%)",
                            best.0, rel * 100.0));
                        return;
                    }
                    if !quick && rel > 0.85 && attempt < 2 && pll / 2 >= self.pll_min_hw() {
                        if let Some(a) = self.auto.as_mut() {
                            a.attempt = attempt + 1;
                        }
                        self.send_cfg(protocol::CFG_KEY_PHASE, 16);
                        self.tune_phase = 16;
                        let half = pll / 2;
                        self.auto_enter_sweep(
                            half,
                            format!("位相感度が弱い({:.0}%)ので {half} で再測定", rel * 100.0));
                        return;
                    }
                    self.send_cfg(protocol::CFG_KEY_PHASE, best.0 as u32);
                    self.tune_phase = best.0;
                    self.auto = None;
                    let at_floor = pll <= self.pll_min_hw() + 8;
                    let judge = if quick && over > 1 {
                        // 候補の htotal がTVPの下限を割るので、整数倍にせざるを
                        // 得なかった点。1:1にはできないが、位相ロックはしている
                        format!("TVPの下限で×{over}オーバーサンプル。このモードは1:1不可")
                    } else if at_floor {
                        "TVPの下限(12MHz)。このモードは1:1不可".to_string()
                    } else if rel <= 0.85 {
                        "1:1".to_string()
                    } else {
                        "要確認".to_string()
                    };
                    // サクッと終えたら覚えておき、同じモードでもう一度押されたら網羅にする
                    if quick && !thorough {
                        self.quick_last = Some((self.scan_key(), std::time::Instant::now()));
                    }
                    let how = match (quick, thorough) {
                        (true, false) => "スキャン",
                        (true, true) => "追加スキャン",
                        _ => "フルスキャン",
                    };
                    // ★**判定の内訳を必ず出す。** 「pll_div 1104 / 位相 0 で完了
                    //   (要確認: 最悪の位相は 98%)」だけでは、候補を1つしか測って
                    //   いないのか全部測って選べなかったのかが分からず、実機で
                    //   外したときに切り分けられなかった(2026-09-04)。
                    let detail = if report.is_empty() {
                        String::new()
                    } else {
                        format!("  候補の位相感度: {report}")
                    };
                    let again = if quick && !thorough {
                        "  気に入らなければ 10 秒以内にもう一度押すと追加スキャン(候補を全部測る)"
                    } else {
                        ""
                    };
                    self.auto_done = Some(format!(
                        "{how}: pll_div {} / 位相 {} で完了({judge}: 最悪の位相は {:.0}%){detail}{again}",
                        pll, best.0, rel * 100.0));
                }
            }
        }
    }

    /// 帯域を下げる設定: 間引きと1行おきに送る(擬似インターレース)。
    ///
    /// ★**「通信」ページに置く。** 以前は同期の調整(上級)の詳細トグルの奥にあったが、
    ///   ネットワークの負荷を下げたいときに比較的よく触るので、伝送形式・ビットレートと
    ///   並べて表に出した。
    pub(crate) fn thinning_ui(&mut self, ui: &mut egui::Ui) {
        let mut send: Vec<(u16, u32)> = Vec::new();
        // フレーム間引き。受信が追いつかない機械での保険。
        // 映像だけを間引き、音声は間引かないので、音の途切れが減る。
        ui.horizontal(|ui| {
            ui.monospace("間引き");
            let mut n = self.frame_skip() as i32;
            if ui.add(egui::DragValue::new(&mut n).range(0..=7))
                .on_hover_text("映像を何フレームに1回にするか。0=毎フレーム、\n\
                                1=2フレームに1回(帯域とfpsが半分)。\n\
                                音声は間引かないので、映像を減らすと\n\
                                音の途切れも減ります。\n\
                                この設定はボードではなくこの Viewer のもので、\n\
                                ボードを掴むたびに書き込みます")
                .changed()
            {
                // 手で変えたら自動は外す(0 に戻したら、また取りこぼせば落とす)
                self.auto_skipped = None;
                self.tune_frame_skip = n as u8;
                send.push((protocol::CFG_KEY_FRAME_SKIP, self.frame_skip_cfg()));
            }
            ui.monospace(self.frame_skip_label());
            if self.auto_skipped.is_some() {
                ui.label(egui::RichText::new("自動").color(theme::AMBER));
            }
        });
        // 1行おきに送る(擬似インターレース)。間引きでは瞬間の帯域が減らない
        ui.horizontal(|ui| {
            if ui.checkbox(&mut self.tune_line_alt, "1行おきに送る(擬似インターレース)")
                .on_hover_text("フレームごとに偶数ライン・奇数ラインを交互に送り、\n\
                                前のフレームの行と織り込んで表示します。\n\
                                間引きはフレームの数を減らすだけで、送るフレームの\n\
                                中では1ラインが同じ速さで来るため、1280x1024 の\n\
                                ように1ラインが速い信号では横縞が残ります。\n\
                                こちらは瞬間の帯域を半分にします。\n\
                                動きの速い所は1行おきに食い違って見えます。\n\
                                本物のインターレースの信号では効きません")
                .changed()
            {
                send.push((protocol::CFG_KEY_LINE_ALT, self.tune_line_alt as u32));
            }
        });
        // インターレースのときだけ、対(2フィールドずつ)かフィールド単位かを選ぶ
        if self.frame_skip() > 0 && self.interlaced() {
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                let mut pairs = !self.frame_skip_fields;
                if ui.checkbox(&mut pairs, "2フィールドずつ")
                    .on_hover_text("インターレースでは連続する2フィールドを組にして\n\
                                    送り、組ごとに間引きます(織り込みが崩れない)。\n\
                                    外すとフィールドを1枚ずつ数えるので fps は倍に\n\
                                    なりますが、片方の極性のフィールドしか届かず\n\
                                    縦の解像度が半分になります")
                    .changed()
                {
                    self.frame_skip_fields = !pairs;
                    send.push((protocol::CFG_KEY_FRAME_SKIP, self.frame_skip_cfg()));
                }
                if self.frame_skip_pair_unsupported() {
                    ui.label(egui::RichText::new("ゲートウェアが未対応(1枚ずつ間引かれます)")
                        .size(11.0).color(theme::AMBER));
                }
            });
        }
        self.queue_config(send);
    }

    fn register_row(ui: &mut egui::Ui, label: &str, val: &mut i32,
                       lo: i32, hi: i32, key: u16, send: &mut Vec<(u16, u32)>) {
        ui.horizontal(|ui| {
            ui.monospace(format!("{label:<10}"));
            if ui.small_button("-").clicked() {
                *val = (*val - 1).max(lo);
                send.push((key, *val as u32));
            }
            ui.add(
                egui::DragValue::new(val)
                    .range(lo..=hi)
                    .speed(1.0),
            );
            if ui.small_button("+").clicked() {
                *val = (*val + 1).min(hi);
                send.push((key, *val as u32));
            }
            if ui.small_button("send").clicked() {
                send.push((key, *val as u32));
            }
        });
    }

    fn manual_gain_ui(&mut self, ui: &mut egui::Ui) {
        let run = self.gain_run.as_ref();
        let preview = run.is_some_and(gain_calib::Run::preview);
        let original = run.map(|r| r.trial).unwrap_or_else(|| gain_calib::Gains {
            coarse: [self.tune_coarse_r, self.tune_coarse_g, self.tune_coarse_b].map(|v| v as u8),
            fine: [self.tune_gain_r, self.tune_gain_g, self.tune_gain_b].map(|v| v as u8),
        });
        let mut gains = original;
        ui.add_enabled_ui(run.is_none() || preview, |ui| {
            // --- TVPの粗ゲイン(入力の振幅に合わせる)---
            //
            // ★**強すぎる信号はここで下げる。** 細ゲインは 1.0〜2.0倍で上げる方向にしか
            //   効かない。一部のアーケード基板のように振幅が大きい映像源では、細ゲインを
            //   0 にしても白が 255 に張り付くので、粗ゲインを既定の1.2倍(N=7)から下げる。
            //   0.5倍(N=0)まで下げられる。基板上に減衰器は無いので、それでも飽和する
            //   信号は基板の外で落とすしかない。
            //
            //   G と B は同じレジスタ(1Bh の [7:4]/[3:0])なので、どちらを触っても
            //   両方の値を詰めて送る。R は 1Ch の [3:0] だけ(ビット割りが違う)。
            //   アーケードは基板と端子の組で覚える。それ以外では FM TOWNS の
            //   ように X68000 の入力設定を借りる機種は、借り元の値を共有する。
            //
            //   **細ゲインより上に置く。** 信号は粗ゲイン(ADC手前のアナログ増幅)→
            //   細ゲインの順に通り、合わせる手順も同じ順(粗で振幅を収めてから、細で
            //   白レベルとホワイトバランスを詰める)。粗を後で変えると細の合わせが崩れる。
            ui.horizontal(|ui| {
                ui.monospace("粗ゲイン");
                ui.monospace("ゲイン = 0.5 + N/10");
            });
            let gain_row = |ui: &mut egui::Ui, label: &str, val: &mut i32, max: i32| {
                let previous = *val;
                ui.horizontal(|ui| {
                    ui.monospace(label);
                    ui.spacing_mut().slider_width = (ui.available_width() - 176.).clamp(80., 360.);
                    ui.add(egui::Slider::new(val, 0..=max).show_value(false));
                    if ui.small_button("-").clicked() { *val = (*val - 1).max(0); }
                    ui.add(egui::DragValue::new(val).range(0..=max).speed(if max == 15 { 0.1 } else { 1. }));
                    if ui.small_button("+").clicked() { *val = (*val + 1).min(max); }
                    if max == 15 {
                        ui.monospace(format!("×{:.1}", 0.5 + *val as f32 / 10.));
                    } else {
                        ui.monospace(format!("×{:.3}", 1. + *val as f32 / 256.));
                    }
                });
                previous != *val
            };
            for (label, v) in ["R", "G", "B"].into_iter().zip(&mut gains.coarse) {
                let mut value = i32::from(*v);
                if gain_row(ui, label, &mut value, 15) { *v = value as u8; }
            }
            // --- TVPの細ゲイン(白バランスと白レベル)---
            //
            // ★**基板ごとに違う。** アナログ3経路のばらつきを埋める値なので、
            //   基板が変われば正解が変わる。v0.9.0 の校正値は R=43 / G=39 / B=35
            //   (白ベタが3chとも RGB555 のコード28=231 に載る)。
            //
            //   合わせ方: 白いベタ塗りの**内側**(縁の立ち上がり途中を除く)を見て、
            //   3chが同じコードに載るようにする。**コードが変わる境目ではなく、
            //   同じコードに載る範囲の中央に置くこと。** 端に置くと温度ドリフトで
            //   1コード揺れる。RGB555 の1コードは 3.6% あるので目に見える。
            //
            //   白を最上位コード(255)まで上げるとX68000の32階調が1:1で載るが、
            //   最上位には上の境目が無いためドリフトに弱く、クリップも検出できない。
            //   階調の並んだ映像源(カラーバー/グレースケールランプ)で
            //   ゲインとオフセットを同時に合わせるまでは、余裕のある値にしておく。
            ui.horizontal(|ui| {
                ui.monospace("細ゲイン");
                ui.monospace("ゲイン = 1 + N/256");
            });
            for (label, v) in ["R", "G", "B"].into_iter().zip(&mut gains.fine) {
                let mut value = i32::from(*v);
                if gain_row(ui, label, &mut value, 255) { *v = value as u8; }
            }
            if let Some(defaults) = self.regs_profile()
                .and_then(|p| gain_calib::Gains::read(&self.input_regs_for_board(p)))
                && ui.add_enabled(gains != defaults, egui::Button::new("ゲインを既定に戻す")).clicked()
            {
                gains = defaults;
            }
        });
        if gains == original { return; }
        if preview {
            self.adjust_preview(gains);
            return;
        }
        let send: Vec<_> = gains.regs().into_iter().zip(original.regs())
            .filter_map(|(new, old)| (new != old).then_some(new)).collect();
        for &(key, value) in &send {
            self.set_tune_mirror(key, value);
        }
        self.gain_sweep.clear_chart();
        self.gain_sweep.result_tab = None;
        self.queue_config(send);
    }

    /// いまの PLL が表すドットクロック[MHz]と、機種の表から分かるその水晶の分周。
    /// アナログの端子で何倍に読んでいるかは PLL だけからは分からないので、機種の
    /// 候補と一致したときだけ元のドットクロックに戻す
    fn current_dot_clock(&self, fh_hz: f64) -> (f64, u32) {
        let pll = self.tune_pll_divide;
        if let Some(p) = self.base_profile() {
            let hit = profiles::candidates(p, fh_hz, 0.15, profiles::LINE_BUFFER_W)
                .into_iter().find(|c| c.pll_divide == pll);
            if let Some(c) = hit {
                let div = p.oscillators.iter()
                    .flat_map(|o| o.dividers.iter().map(move |d| (o.hz, *d as u32)))
                    .find(|(hz, d)| (hz / *d as f64 - c.f_dot).abs() < 1.0)
                    .map_or(1, |(_, d)| d);
                return (c.f_dot / 1e6, div);
            }
        }
        (pll as f64 * fh_hz / 1e6, 1)
    }

    /// 水晶・分周・ドットクロックから PLL を決める欄。
    ///
    /// 基板の刻印や資料に書いてあるのは周波数なので、割り算をこちらでする。
    /// ★**打っている途中の値は送らない。** 1文字ごとに PLL が外れて絵が消えるので、
    ///   Enter か「この値で合わせる」で初めて書く
    fn dot_clock_ui(&mut self, ui: &mut egui::Ui) {
        const DIVS: [u32; 12] = [1, 2, 3, 4, 5, 6, 8, 10, 12, 16, 20, 24];
        if self.pll_locked_by_format() {
            ui.weak("この入力のクロックは規格で決まっているので、調整しません");
            return;
        }
        let fh_hz = self.shared.mode.lock().unwrap().as_ref()
            .map_or(0.0, |m| m.hfreq_mhz_x1000 as f64 / 1000.0);
        let owner = self.geo();
        let moved = self.dotclk_ui.applied.is_some_and(|p| p != self.tune_pll_divide);
        if self.dotclk_ui.owner != owner || moved {
            self.dotclk_ui = DotClkUi { owner, ..Default::default() };
        }
        let (cur, cur_div) = self.current_dot_clock(fh_hz);
        let mut dot = self.dotclk_ui.draft.unwrap_or(cur);
        let mut div = if self.dotclk_ui.div > 0 { self.dotclk_ui.div } else { cur_div };
        let mut edited = false;
        let mut enter = false;
        let mut mhz = |ui: &mut egui::Ui, v: &mut f64| {
            let (changed, e) = mhz_field(ui, v);
            enter |= e;
            changed
        };
        ui.horizontal(|ui| {
            theme::label_col(ui, "水晶");
            let mut xtal = dot * div as f64;
            if mhz(ui, &mut xtal) {
                dot = xtal / div as f64;
                edited = true;
            }
            egui::ComboBox::from_id_salt("dotclk_div")
                .selected_text(format!("÷ {div}"))
                .width(64.0)
                .show_ui(ui, |ui| {
                    for d in DIVS {
                        if ui.selectable_label(d == div, format!("÷ {d}")).clicked() && d != div {
                            // 水晶の値はそのままで、ドットクロックが変わる
                            dot = xtal / d as f64;
                            div = d;
                            edited = true;
                        }
                    }
                });
        }).response.on_hover_text("基板の水晶に書いてある周波数と、それを何分の1にして\n\
                                   使っているか。分周が分からなければ順に試してください");
        ui.horizontal(|ui| {
            theme::label_col(ui, "ドットクロック");
            edited |= mhz(ui, &mut dot);
        });
        if edited {
            self.dotclk_ui.draft = Some(dot);
            self.dotclk_ui.div = div;
            self.dotclk_ui.applied = None;
        }
        match profiles::from_dot_clock(self.input_port, self.base_profile(), dot * 1e6, fh_hz) {
            Err(e) => { ui.colored_label(theme::AMBER, e); }
            Ok(d) => {
                let over = if d.oversample > 1 {
                    format!("(×{} で読み取り)", d.oversample)
                } else {
                    String::new()
                };
                ui.monospace(format!("→ 1ライン {:.2} ドット  PLL {}{over}", d.dots, d.pll_divide));
                if d.fits() {
                    ui.colored_label(theme::OK, "整数に乗っています");
                } else {
                    ui.colored_label(theme::AMBER, format!(
                        "整数から {:.2} ドットずれています。クロックか分周が違うかもしれません",
                        d.residual()));
                }
                let same = d.pll_divide == self.tune_pll_divide;
                // ★同じ値のときも押せるままにする。数字を打ってそのまま押すと、押した
                //   瞬間はまだ前の値(=同じ)なので、無効にしておくと1回目が効かない
                let clicked = ui.horizontal(|ui| {
                    let c = ui.button("この値で合わせる").clicked();
                    if same { ui.weak("いまの設定と同じ"); }
                    c
                }).inner;
                if (clicked || enter) && !same {
                    self.set_pll(d.pll_divide as u32);
                    self.dotclk_ui.draft = Some(dot);
                    self.dotclk_ui.div = div;
                    self.dotclk_ui.applied = Some(d.pll_divide);
                    self.mark_settings_dirty();
                }
            }
        }
    }

    fn tune_ui(&mut self, ui: &mut egui::Ui) {
        let mut send: Vec<(u16, u32)> = Vec::new();
        // ★生の CONFIG レジスタは詳細送り。値そのものは保持したままなので、
        //   send all・自動調整・プロファイル復元は従来どおり効く。
        Self::register_row(ui, "vbp", &mut self.tune_vbp, 0, 400,
            protocol::CFG_KEY_VBP, &mut send);
        // 入力欄の範囲は固定にする。DragValue は範囲外の値を黙って書き換えて
        // 保持するので、上限を pll_div から動的に決めると、読み戻しや pll_div の
        // 変更のたびに hs_offset が勝手に動き、それが送信されてしまった
        // (実機で hs_offset が 160→607 に化けた)。
        // 実際の上限(pll_div/2)は gateware 側で守られるので、ここでは警告に留める。
        Self::register_row(ui, "hs_offset", &mut self.tune_hs_offset, 0, 2304,
            protocol::CFG_KEY_HS_OFFSET, &mut send);
        let hs_max = (self.tune_pll_divide / 2).max(1);
        if self.tune_hs_offset >= hs_max {
            ui.colored_label(
                theme::AMBER,
                format!("hs_offset は {hs_max} 未満に(ボード側で頭打ちになります)"),
            );
        }
        // 下限は「ピクセルクロック12MHz」から決まる。TVP7002のPLLは12〜165MHzしか
        // 保証されておらず(データシート)、下回るとクランプが効かなくなって画面の
        // 下ほど色がずれる。実測でも 12.02MHz は正常、11.25MHz から崩れ始め、
        // 9.72MHz では白の青/赤比が上下で0.43も違った。
        // 上限はgateware側の制限と同じ。超えるとDATACLKがpixドメインのタイミング
        // 制約を超え、実機ではボードごとハングした(4095で14秒)。
        // ★デジタルRGB は TVP を通らないので 12MHz の下限は無い(インベーダーは 4.992MHz)。
        //   下限を掛けると DragValue が表示しただけで値を書き換えてしまう
        let pll_min = match self.shared.mode.lock().unwrap().as_ref() {
            Some(m) if m.hfreq_mhz_x1000 > 0 && self.input_port.uses_tvp() => {
                // fH[Hz] = hfreq_mhz_x1000 / 1000。pll_div >= 12e6 / fH
                let fh = m.hfreq_mhz_x1000 as f64 / 1000.0;
                ((12.0e6 / fh).ceil() as i32).clamp(200, 2304)
            }
            _ => 200,
        };
        // YC8(コンポジット/S端子)は pll_divide が規格で決まる。Viewerの
        // 自動経路(帯域ごとの復元・自動調整・send all)を止めていることを示す。
        let pll_locked = self.pll_locked_by_format();
        // ★送るのを止めたら**表示もボードの実値に合わせる**。片方だけ直すと、
        //   欄に古い値(自動調整が入れた2304など)が残ってボードの実値(1820)と
        //   食い違い、「効いていない」ように見える(実際そう見えた)。
        //   MODE の htotal はボードの pll_divide そのものなので、それを映す。
        if pll_locked {
            if let Some(ht) = self.shared.mode.lock().unwrap().as_ref()
                .map(|m| m.htotal as i32).filter(|h| *h > 0)
            {
                self.tune_pll_divide = ht;
            }
        }
        Self::register_row(ui, "pll_div", &mut self.tune_pll_divide, pll_min, 2304,
            protocol::CFG_KEY_PLL_DIVIDE, &mut send);
        if pll_locked {
            ui.colored_label(
                theme::OK,
                "YC8: pll_div は規格値(NTSC 8fsc=1820)。\n\
                 自動調整・プロファイル・send all では変更しません",
            );
        }
        if self.tune_pll_divide < pll_min {
            ui.colored_label(
                theme::AMBER,
                format!("pll_div は {pll_min} 以上に(12MHz未満はTVPの範囲外)"),
            );
        }
        // 映像ソースのプロファイルから pll_div を決める。
        //
        // レトロPCのドットクロックは水晶を分周した有限個の値しか取らないので、
        // htotal = f_dot / fH が整数になる f_dot を選べば一意に決まる。fH は
        // pll_divide に依存しない絶対値で、MODEが持っている。絵の内容を一切
        // 見ないので、真っ黒な画面でも模様が無くても当たる(スペクトル探索の
        // 「フルスキャン」が変な値に着地するのはここが理由)。
        let fh_hz = self
            .shared
            .mode
            .lock()
            .unwrap()
            .as_ref()
            .map(|m| m.hfreq_mhz_x1000 as f64 / 1000.0)
            .unwrap_or(0.0);
        // 見た目の調整。**復調の校正とは別に持つ。**
        //
        // 信号内の基準(同期40 IRE / バースト40 IRE p-p)に合わせた結果が「正しい」絵で、
        // 既定値はそこを指す。ここはその上に載せる好みの調整。校正の方を歪めると
        // 「どこまでが信号でどこからが好みか」が分からなくなり、後で数値で追えない。
        // ★**折りたたむ。** 常用では触らないが「デバッグ用」でもないので、
        //   詳細トグルではなく畳んで置く。開けばいつでも触れる。
        egui::CollapsingHeader::new("画調")
            .default_open(false)
            .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.monospace("画調");
                if ui.small_button("既定へ").on_hover_text(
                    "信号どおり(彩度1.00 明るさ0 コントラスト1.00 色相0°)へ戻す")
                    .clicked()
                {
                    self.adjust = ntsc::Adjust::default();
                    *self.shared.adjust.lock().unwrap() = Some(self.adjust);
                    self.mark_settings_dirty();
                }
                if self.adjust != ntsc::Adjust::default() {
                    ui.colored_label(theme::AMBER, "信号どおりではない");
                }
            });
            {
                let mut a = self.adjust;
                let mut ch = false;
                theme::align_sliders(ui);
                let row = |ui: &mut egui::Ui, label: &str, v: &mut f32,
                               lo: f32, hi: f32, dec: usize, tip: &str, ch: &mut bool| {
                    ui.horizontal(|ui| {
                        theme::label_col(ui, label);
                        let slider = egui::Slider::new(v, lo..=hi).fixed_decimals(dec);
                        // 数字パッドにはマイナスが無い
                        let r = if lo < 0.0 {
                            soft_keyboard::ascii(ui, |ui| ui.add(slider))
                        } else {
                            ui.add(slider)
                        };
                        *ch |= r
                            .on_hover_text(tip)
                            .changed();
                    });
                };
                row(ui, "彩度", &mut a.saturation, 0.0, 2.0, 2,
                    "色の濃さ。1.00 = バースト(40 IRE p-p)基準の信号どおり", &mut ch);
                row(ui, "明るさ", &mut a.brightness, -20.0, 20.0, 1,
                    "黒レベルを上下する[IRE]。0 = 信号どおり", &mut ch);
                row(ui, "コントラスト", &mut a.contrast, 0.5, 1.5, 2,
                    "1.00 = 信号どおり。色差にも掛かるので色が薄くならない", &mut ch);
                row(ui, "色相", &mut a.hue_deg, -30.0, 30.0, 0,
                    "NTSCのtint。復調の位相基準をずらす[度]。0 = バーストどおり", &mut ch);
                row(ui, "ガンマ", &mut a.gamma, 0.6, 3.0, 2,
                    "1.00 = 信号どおり。**これが正しい。**\n\
                     信号は既にガンマ符号化済みで、それはブラウン管のガンマを見越した\n\
                     ものなので、受け側で補正するものではない。sRGB液晶も同じ復号を\n\
                     するので、そのまま出せばブラウン管と同じ絵になる。\n\
                     \n\
                     上げると中間調が持ち上がる(端点は動かない)。明るい部屋で暗部が\n\
                     潰れて見えるときの対処。1.2〜1.6 あたりが実用的。\n\
                     2.20 は同じ画面のYouTube版と分位9点が平均誤差1.8コードで一致する値\n\
                     (あちらは符号化済みの値を二重符号化した絵。正しいわけではない)",
                    &mut ch);
                if ch {
                    self.adjust = a;
                    *self.shared.adjust.lock().unwrap() = Some(a);
                    self.mark_settings_dirty();
                }
            }
            });
        // ここから下は、値の意味が分かっている人が問題を追うときの道具:
        //   生Yの直視、フィールドの織り込み、帯域と引き換えの調整(全ライン送信/
        //   帯域制限/位相)、同期の切り方、
        //   ボードからの読み戻し、フルスキャン、send all。
        // ★**詳細トグルの奥にはしまわない。** このページ自体が「上級」なので、
        //   開いた人には全部見せる(以前は「調査用の数値と細かい設定を出す」が
        //   既定オフで、開いても大半が隠れていた)。
        {
            // 復調前の生Yをそのまま見る。**artefactの出所を分ける道具。**
            //
            // 「線が二重に見える」「縞が出る」が復調由来なのか、それより前(信号そのもの、
            // 送出側のフィルタ、アナログ経路)なのかは、絵を見比べれば一発で分かる。
            // 生では副搬送波が8サンプル周期の細かい市松模様として見えるのが正常。
            // 設定には保存しない(次に開いたとき灰色で驚くので)。
            {
                let mut v = self.raw_view;
                if ui.checkbox(&mut v, "復調しない(生のYを見る)")
                    .on_hover_text(
                        "NTSC復調を止めて、緑ch(CVBSそのもの)をグレースケールで出す。\n\
                         色は出ないが、二重像や縞が復調より前にあるかを目で分けられる。\n\
                         細かい市松模様は副搬送波(8サンプル周期)で、これは正常")
                    .changed()
                {
                    self.raw_view = v;
                    *self.shared.raw_view.lock().unwrap() = Some(v);
                }
            }
            // 3次元コム。前後のフレームを使うので静止部分の色が綺麗になるが重い。
            // モバイルの CPU では復調が追いつかず受信キューから溢れることがある
            if ui.checkbox(&mut self.ntsc_comb3d, "3次元コム")
                .on_hover_text(
                    "コンポジットの Y/C 分離に前後のフレームも使う。\n\
                     静止部分の色のにじみが減るが CPU を多く使う。\n\
                     復調が追いつかない(遅延が大きい・queue drops が増える)ときは外す")
                .changed()
            {
                self.mark_settings_dirty();
            }
            // 片方のフィールドだけ見る。**織り込みの影響を外すための道具。**
            // 縦線が二重に見えるとき、2枚のフィールドがずれているのか、1枚の中で
            // 既に二重なのかを分けられる。選んだ側を隣のスロットへ複製して全高で出す
            // (黒で間引くとスキャンラインが乗って、かえって見分けにくい)。
            ui.horizontal(|ui| {
                ui.monospace("フィールド");
                let mut v = self.field_view;
                let mut ch = false;
                // ★片フィールド表示は**ラインダブラ**。横線が2行ぶんの太さになるのは
                //   仕様。これを知らないと「横線が二重になった」と読めてしまうので、
                //   ホバーで明示する(実機で実際に紛らわしかった)。
                let tip = "偶数/奇数は片方のフィールドだけを見る切り分け用。\n\
                           ★選んだ側の行を隣へ複製するので、**横線は2行ぶんの太さになる**\n\
                           (縦線の二重化を見るための道具。横方向の判断は「織り込み」で)";
                ch |= ui.selectable_value(&mut v, 0u8, "織り込み")
                    .on_hover_text(tip).changed();
                ch |= ui.selectable_value(&mut v, 1u8, "偶数のみ")
                    .on_hover_text(tip).changed();
                ch |= ui.selectable_value(&mut v, 2u8, "奇数のみ")
                    .on_hover_text(tip).changed();
                if ch {
                    self.field_view = v;
                    *self.shared.field_view.lock().unwrap() = Some(v);
                }
            });
            // 選んだプロファイル(空なら全部試す)での答え
            let vt = self.mode_vtotal();
            let pick = match self.base_profile() {
                Some(p) => profiles::best_vt(p, fh_hz, vt).map(|c| (p.label, c)),
                None => profiles::best_generic_vt(self.input_port, fh_hz, vt).map(|(p, c)| (p.label, c)),
            };
            match pick {
                Some((label, c)) => {
                    ui.horizontal(|ui| {
                        let over = if c.oversample > 1 {
                            format!(" ×{}", c.oversample)
                        } else {
                            String::new()
                        };
                        ui.monospace(format!(
                            "→ {} ({:.4}MHz{})",
                            c.pll_divide,
                            c.f_dot / 1e6,
                            over
                        ));
                        let same = c.pll_divide == self.tune_pll_divide;
                        // YC8 では規格値が正なので、プロファイルの推定値で上書きしない
                        let btn = ui.add_enabled(!same && !pll_locked,
                                                 egui::Button::new("適用"));
                        if pll_locked {
                            btn.clone().on_hover_text(
                                "YC8(コンポジット/S端子)では pll_div は規格値なので\n\
                                 プロファイルからは変更しません");
                        }
                        if btn
                            .on_hover_text(format!(
                                "{label}: fH {:.3}kHz と {} から htotal {}\n\
                                 (整数からのずれ {:.3}カウント)",
                                fh_hz / 1000.0,
                                c.label,
                                c.htotal,
                                c.residual
                            ))
                            .clicked()
                        {
                            self.tune_pll_divide = c.pll_divide;
                            send.push((
                                protocol::CFG_KEY_PLL_DIVIDE,
                                self.tune_pll_divide as u32,
                            ));
                            self.mark_settings_dirty();
                        }
                        if same {
                            ui.monospace("一致");
                        }
                    });
                }
                None if fh_hz > 0.0 => {
                    ui.colored_label(
                        theme::AMBER,
                        "このプロファイルでは説明できない fH です",
                    );
                }
                None => {
                    ui.monospace("MODE 未受信");
                }
            }
            // 実測した有効映像の大きさ。pll_div が妥当かの目安として出す。
            //
            // ここには「目標の有効幅から pll_div を比例計算する」UI(target w / ×8 /
            // → pll)があったが撤去した。比例計算は有効映像の実測が信用できないと
            // 上限まで走り、実機で pll_div が 2304 に達して絵が崩れ、DATACLKが
            // 100MHzを超えてボードごとハングした。いまは下のスキャンが絵の
            // スペクトルから倍率を割り出すので、初期値がどれだけ外れていても収束する。
            let st = self.shared.stats.lock().unwrap().clone();
            // 縦はスロット単位で測っている。プログレッシブでは行が1つ飛びに並ぶので
            // スロットの範囲は実際の行数の2倍になる(上の Mode 表示と同じ理由)。
            // ここは表示だけ映像源の行数に直す。計算に使う st の値はそのまま。
            let il_v = {
                let m = self.shared.mode.lock().unwrap().clone();
                m.map_or(false, |m| m.mflags & 0x0001 != 0) || st.interlace_measured
            };
            let (ah, ay) = if il_v {
                (st.active_h, st.active_y)
            } else {
                (st.active_h / 2, st.active_y / 2)
            };
            ui.monospace(format!(
                "active {}x{} at ({},{})",
                st.active_w, ah, st.active_x, ay
            ));
            // 1ラインがバッファに入り切っていない状態。過剰サンプルの明確な兆候で、
            // このとき外接矩形は有効映像の幅ではなくバッファ幅を表すので、そこから
            // 計算した値は全部おかしくなる(管面の「絵に合わせる」も小さく出る)。
            if st.span_w > 0 && st.span_w as u32 >= self.frame_size.0.max(1) {
                ui.colored_label(
                    theme::AMBER,
                    "1ラインがバッファに入り切っていません(過剰サンプル)",
                );
            }
            // インターレースの設定は撤去した。すべて測定から決まる:
            //   TVPの検出ビット(38h bit5)      インターレースかどうか
            //   生VSYNCの半ライン位相          どちらのフィールドが下か
            //   TVP vtotal / 生ライン数の比    フィールド単位かフレーム単位か
            // 以前は il(方式) / f2_row(折り返し点) / swap(偶奇) / field_src(極性の
            // 取得元) / auto(内容から判定)を人手で設定していたが、どれも信号から
            // 測れる量だった。手動の上書きを残すと誤った値で壊せる経路になる。
            // 実機でX68000のモード0〜18すべてが無調整で表示されることを確認した。
            // TVPのアナログ映像帯域。折り返しの元になる高周波を削る。
            // 15(最小=約95MHz)で、エッジ後の残留エコーが消える(実測 +2.55→+0.01)。
            // 立ち上がりは変わらず最細部が6%落ちるだけなので既定を15にしている。
            // 1ラインまるごと送る。全黒行が続いた直後の数行で非黒範囲の判定が壊れ、
            // 内容があるのに count_px=0 で送られて行が欠ける不具合がある。範囲を
            // 使わなくなるので、これを入れると完全に消える。帯域は htotal 画素ぶんに
            // 増える(31kHz 1104px で約555Mbps。GbEには収まる)。
            if ui.checkbox(&mut self.tune_full_line, "全ライン送信(行欠けの回避)")
                .on_hover_text(
                    "非黒範囲だけを送る最適化を切り、1ラインまるごと送ります。\n\
                     全黒行の直後で行が欠ける不具合を回避できます。\n\
                     帯域は増えます(31kHzで約555Mbps)。")
                .changed()
            {
                send.push((protocol::CFG_KEY_FULL_LINE,
                           if self.tune_full_line { 1 } else { 0 }));
                self.mark_settings_dirty();
            }
            // 間引き・1行おきに送るは「通信」ページへ移した(`thinning_ui`)
            ui.horizontal(|ui| {
                ui.monospace("帯域制限");
                let mut bw = self.tune_video_bw as i32;
                if ui.add(egui::DragValue::new(&mut bw).range(0..=15)).changed() {
                    self.tune_video_bw = bw as u8;
                    send.push((protocol::CFG_KEY_VIDEO_BW, bw as u32));
                }
                ui.monospace(if self.tune_video_bw == 0 { "最大" } else if self.tune_video_bw == 15 { "最小≈95MHz" } else { "" });
            });
            // サンプリング位相。1ドット周期の1/32刻みで、ADCがドットのどこを掴むか。
            // 実測で鮮鋭度が位相だけで2.5倍変わった(最良22 / 既定16は-12% / 最悪4は-60%)。
            // 最適値はモードごとに違うので、モード別設定として保存している。
            ui.horizontal(|ui| {
                ui.monospace("位相");
                let mut ph = self.tune_phase as i32;
                if ui.add(egui::DragValue::new(&mut ph).range(0..=31)).changed() {
                    self.tune_phase = ph as u8;
                    send.push((protocol::CFG_KEY_PHASE, ph as u32));
                }
                if ui.button("-").clicked() {
                    self.tune_phase = (self.tune_phase + 31) % 32;
                    send.push((protocol::CFG_KEY_PHASE, self.tune_phase as u32));
                }
                if ui.button("+").clicked() {
                    self.tune_phase = (self.tune_phase + 1) % 32;
                    send.push((protocol::CFG_KEY_PHASE, self.tune_phase as u32));
                }
                ui.monospace(format!("{:.0}度", self.tune_phase as f32 * 360.0 / 32.0));
            });
            // --- 同期の切り方(SOGスライス閾値と VSOUT の作り方)---
            //
            // ★**この2つは絵を見ながら振って決めるたぐいの値で、合わせ方が確立している。**
            //   失敗の出方が「絵は出ているのに上下に震える」なので、静止画では気づかない。
            //
            //   sog_th(レジスタ10h bit[7:3]): 同期をどの高さで切るか。低すぎると
            //   **暗い映像を同期と誤認**して垂直検出が壊れ、フィールド極性が判定できず、
            //   2枚のフィールドが同じスロットに交互に上書きされて絵が半ライン上下に震える。
            //   S端子で実測(2026-08-15): 既定 0x0B は駄目で、16〜24 が正しい窓、
            //   その中央の 20 を採った。**判定は下の lines/frame が 262/263 に
            //   安定するかで見る**(絵の震えを目で追うより速くて確実)。
            //
            //   sync22h(レジスタ22h): bit0=VS Bypass / bit1=VS Select。既定 0x08 は
            //   VSOUT をハーフライン積算器に作らせるが、**積算器は525ライン
            //   インタレース前提**なので 262ライン progressive では2フレームに1回しか
            //   Vを出さず、どちらが勝つかがロック毎に決まって双安定になる。0x09 に
            //   すると同期セパレータ直結になって決定的になる(X68000 で実測:
            //   織り込みのずれ 0x08 → 4.6〜5.0 / 0x09 → 1.39〜1.44)。
            ui.horizontal(|ui| {
                ui.monospace("同期の切り方").on_hover_text(
                    "同期スライス閾値と VSOUT の作り方。\n\
                     「絵は出ているのに上下に震える」ときはここ。\n\
                     下の lines/frame が 262/263 に安定する範囲を探し、その中央を採る");
            });
            Self::register_row(ui, "  sog_th", &mut self.tune_sog_thresh, 0, 31,
                protocol::CFG_KEY_SOG_THRESH, &mut send);
            Self::register_row(ui, "  sync22h", &mut self.tune_sync_ctl2, 0, 255,
                protocol::CFG_KEY_SYNC_CTL2, &mut send);
            // --- インターレースのフィールド極性 ---
            //
            // ★**「織り込まれない」は絵が出たまま起きるので気づきにくい。**
            //   捕捉側の fld_pos(そのラインを偶数/奇数どちらのスロットへ置くか)は
            //   材料を上から順に試す(retrocastx_capture.py の fld_pos):
            //
            //     il_det が 0            → fld_pos = 0(プログレッシブ扱い)
            //     raw_ok(生TTL同期)      → ~ph_raw ^ field_inv
            //     sog_ok(SOGOUTの位相)   → ~ph_sog ^ field_inv
            //     どれも駄目             → in_f2 の**推測**(当たらないことがある)
            //
            //   コンポジット/S端子には生TTL同期が無いので SOG 経路に頼る。その sog_ok は
            //     (200 < vcnt < 600) && (100 < lowmax < 0x8000)
            //   で、**lowmax が飽和(65535)すると丸ごと落ちる**。落ちると最後の推測に
            //   行き、そこも il_frame=0(TVPのvtotalが1フィールドぶんしか無い)なら
            //   **fld_pos が常に 0 = 両フィールドが同じスロットに交互に上書きされる**。
            //   絵は出るが1ライン分の位置がフィールドごとに入れ替わって震える。
            //   S端子で「lines/frame 525 が正常なのに lowmax が 65535 に張り付く」状態を
            //   実測している(2026-08-15、videoin.py の cmd_status 参照)。
            //
            //   sog_vth は垂直ブロードパルスを見つける閾値[pixクロック]。既定400は
            //   MSX(DATACLK 21.48MHz)で決めた値で、NTSC 8fsc(28.6356MHz)なら
            //   水平同期 ≈135 / ブロードパルス ≈776 の間に入っていればよい。
            Self::register_row(ui, "  sog_vth", &mut self.tune_sog_vth, 0, 4095,
                protocol::CFG_KEY_SOG_VTH, &mut send);
            ui.horizontal(|ui| {
                ui.monospace("  fld_inv");
                let mut fi = self.tune_field_invert != 0;
                if ui.checkbox(&mut fi, "フィールド極性を反転").changed() {
                    self.tune_field_invert = fi as i32;
                    send.push((protocol::CFG_KEY_FIELD_INVERT, fi as u32));
                }
            });
            ui.horizontal(|ui| {
                ui.monospace("  no_raw ");
                let mut nr = self.tune_no_raw_phase != 0;
                if ui.checkbox(&mut nr, "生同期の位相を使わない").changed() {
                    self.tune_no_raw_phase = nr as i32;
                    send.push((protocol::CFG_KEY_NO_RAW_PHASE, nr as u32));
                }
            })
            .response
            .on_hover_text(
                "生同期(TTL)を繋がない方式ではONにする。\n\
                 未接続のシュミットバッファ入力は浮いて自己発振し、上の rawok が\n\
                 誤って立つ。すると**存在しない同期の位相**でフィールド極性が決まり、\n\
                 両フィールドが同じスロットに交互に上書きされて絵が1ライン震える。\n\
                 ONにすると SOGOUT の位相(lowmax が正常なら健全)を使う");
            ui.horizontal(|ui| {
                ui.monospace("  csync  ");
                let mut cs = self.tune_raw_csync != 0;
                if ui.checkbox(&mut cs, "HSYNC の複合同期から V を分離する").changed() {
                    self.tune_raw_csync = cs as i32;
                    send.push((protocol::CFG_KEY_RAW_CSYNC, cs as u32));
                }
            })
            .response
            .on_hover_text(
                "入力3で HSYNC に複合同期を入れる機種(4線)ではONにする。\n\
                 VSYNC のピンに何も来ないので、FPGA が HSYNC の複合同期から V を\n\
                 取り出して生VSYNC の代わりにする。TVP がインターレースを\n\
                 progressive と誤答しても、これで織り込める。\n\
                 分離できているかは il の csync で見る(gw-v1.9.0 以降)");
            // TVP自身が数えた lines/frame。**閾値掃引の合否はここで見る。**
            // 変化する値なので tune 値と違って繰り返し取り直す。
            {
                let now = std::time::Instant::now();
                if self.stat_get_at.map_or(true, |t| now >= t) {
                    self.stat_get_at = Some(now + std::time::Duration::from_millis(700));
                    self.shared.config_get_queue.lock().unwrap().extend([
                        protocol::CFG_KEY_LINES_PER_FRAME,
                        protocol::CFG_KEY_LPF_MSBS,
                        protocol::CFG_KEY_STAT_IL,
                        protocol::CFG_KEY_SOG_LOWMAX,
                        protocol::CFG_KEY_SOG_HLEN,
                    ]);
                }
                let (lpf, msbs) = {
                    let st = self.shared.config_state.lock().unwrap();
                    (st.get(&protocol::CFG_KEY_LINES_PER_FRAME).copied(),
                     st.get(&protocol::CFG_KEY_LPF_MSBS).copied())
                };
                ui.horizontal(|ui| {
                    match lpf {
                        Some(n) => {
                            // 15.7kHz系の正解。262/263(240p)か 525前後(480i)。
                            let sane = (250..=270).contains(&n) || (500..=540).contains(&n);
                            let pi = match msbs {
                                Some(m) if m & 0x20 != 0 => "プログレッシブ",
                                Some(_) => "インターレース",
                                None => "?",
                            };
                            let t = format!("  lines/frame {n}  ({pi})");
                            if sane {
                                ui.monospace(t);
                            } else {
                                ui.colored_label(theme::AMBER, t);
                            }
                        }
                        None => {
                            ui.weak("  lines/frame ---");
                        }
                    }
                })
                .response
                .on_hover_text(
                    "TVPの同期セパレータが数えたライン数(レジスタ37h:38h)。\n\
                     15.7kHz系なら 262/263(240p)か 525前後(480i)に**収束して動かない**\n\
                     のが正しい。sog_th が低すぎて暗部を同期と誤認していると、\n\
                     ここが暴れたり 1 になったりする");
                // インターセレース判定の内訳。**どの材料が0で「織り込まれない」のかを出す。**
                // これが無いと、絵は出ているのに震える状態で切り分けができない。
                let (il, lowmax, hlen) = {
                    let st = self.shared.config_state.lock().unwrap();
                    (st.get(&protocol::CFG_KEY_STAT_IL).copied(),
                     st.get(&protocol::CFG_KEY_SOG_LOWMAX).copied(),
                     st.get(&protocol::CFG_KEY_SOG_HLEN).copied())
                };
                if let Some(il) = il {
                    let bit = |b: u32| if il & (1 << b) != 0 { "1" } else { "0" };
                    ui.horizontal(|ui| {
                        ui.monospace(format!(
                            "  il: raw{} rawok{} P/I{} frame{} D{} csync{}",
                            bit(0), bit(1), bit(2), bit(3), bit(4), bit(6)))
                            .on_hover_text(
                                "捕捉側がフィールド極性を決める材料(key 0x2D)。\n\
                                 raw   = 生VSYNCの半ライン位相が交互か\n\
                                 rawok = 生TTL同期が使えるか(コンポジット/S端子では0)\n\
                                 P/I   = TVPのP/I検出(1=インターレース)\n\
                                 frame = TVPのvtotalが2フィールドを覆っているか\n\
                                 D     = 上下を「生VSYNC → 行の数え直し」の時間で決めているか\n\
                                 (VSOUT がフィールドごとに来るインターレースで 1。\n\
                                  古いゲートウェアでは常に0)\n\
                                 csync = HSYNC の複合同期から V を分離できているか\n\
                                 (csync の設定がONのときだけ。gw-v1.9.0 以降)");
                    });
                }
                // sog_ok の材料。**飽和(65535)しているとSOG経路の極性判定が丸ごと落ちる。**
                if let Some(lm) = lowmax {
                    let sat = lm >= 0x8000;
                    ui.horizontal(|ui| {
                        let t = format!("  SOG lowmax {lm}  hlen {}",
                                        hlen.map_or("---".into(), |v| v.to_string()));
                        if sat {
                            ui.colored_label(theme::AMBER, t)
                                .on_hover_text(
                                    "★最長Low期間が飽和している。捕捉側の sog_ok は\n\
                                     (100 < lowmax < 0x8000) を要求するので、この状態では\n\
                                     **SOGからフィールド極性を取る経路が落ちる**。\n\
                                     両フィールドが同じスロットに書かれ、絵が1ライン揺れる");
                        } else {
                            ui.monospace(t).on_hover_text(
                                "SOGOUTの最長Low期間と水平周期[pixクロック]。\n\
                                 lowmax は垂直ブロードパルス幅(NTSC 8fscなら約776)が\n\
                                 見えているのが正常。65535 は飽和で、極性判定が落ちる");
                        }
                    });
                }
            }
            ui.horizontal(|ui| {
                if ui.button("読む").on_hover_text(
                    "ボードの現在値を取り込んで表示を合わせる").clicked()
                {
                    self.tune_synced = false;
                    self.tune_get_at = None;
                    // 未確認の送信が残っていると読み戻しがその分だけ塞がれるので消す
                    self.tune_pending.clear();
                    self.shared.config_state.lock().unwrap().clear();
                }
            });
            // pll_divide と位相の自動調整。
            //
            // 「→ pll」の比例計算は、有効映像の実測が信用できないと上限まで走る
            // (実機で pll_div が 2304 まで行って絵が崩れた)。こちらは絵の
            // スペクトルから倍率を割り出すので、いまの値がどれだけ外れていても
            // 1回で正しい範囲に入る。
            //
            // ★**簡易とフルの2本立てにしてある。**
            //   すぐ上の「適用」は fH と水晶だけで決める(絵を一切見ない)ので速いが、
            //   同じ fH を作れるドットクロックが複数あると決め切れない。X68000の
            //   31.5kHz がまさにそれで、768x512(1104)と512x512(736)と HRL付き(552)が
            //   全部 fH 31.500kHz ちょうど。「適用」は安全側の最大値=1104 を返すので、
            //   512x512 のときは 1.5倍オーバーサンプルのままになる。
            //
            //   簡易スキャンはその**候補(この例では htotal 4点 = 設定値3通り)だけ**を、
            //   htotal の大きい方から位相を振って調べ、位相感度が立った最初の点を採る。
            //   降りるには「位相を動かしても鮮鋭度が変わらない = 過剰サンプル」という
            //   積極的な証拠を要求するので、迷ったときは大きい側(安全側)に留まる。
            //   フルスキャンは候補という前提を置かずに数十点を舐めるので、桁違いに遅く、
            //   絵に模様が無いと変な値へ着地することもある。
            //   まず簡易、駄目ならフル、という順番で使う。
            let quick_cands = self.scan_candidates();
            ui.horizontal(|ui| {
                if self.auto.is_some() {
                    if ui.button("中止").clicked() {
                        self.cancel_scan();
                    }
                    if let Some(a) = self.auto.as_ref() {
                        ui.monospace(a.note.clone());
                    }
                } else {
                    let n = quick_cands.len();
                    let list = quick_cands
                        .iter()
                        .map(|c| {
                            if c.oversample > 1 {
                                format!("htotal {} → pll {} (×{})",
                                        c.htotal, c.pll_divide, c.oversample)
                            } else {
                                format!("htotal {} → pll {}", c.htotal, c.pll_divide)
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\n         ");
                    let label = if self.thorough_armed() { "追加スキャン" } else { "スキャン" };
                    let btn = ui.add_enabled(n > 0, egui::Button::new(label));
                    let btn = if n > 0 {
                        btn.on_hover_text(format!(
                            "プロファイルの水晶/分周と fH から出る候補を htotal の大きい方から\n\
                             測り、位相がはっきり効いた点(1:1)で止めて位相を合わせます。\n\
                             終わってから 10 秒以内に押すと追加スキャン: 候補を全部測って\n\
                             いちばん効く点を採り、位相も1刻みで詰めます。\n\
                             候補 {n}点:\n\
                             {list}\n\
                             **まずこちらを試す。**\n\
                             どれも感度が立たなければ大きい側に留まります\n\
                             (=過剰サンプル。眠いだけで壊れない)。\n\
                             結果には候補ごとの位相感度が並ぶので、外したときに追えます"
                        ))
                    } else {
                        btn.on_hover_text(
                            "この fH を説明できる候補がありません\n\
                             (MODE未受信か、プロファイルに無いドットクロック)。\n\
                             フルスキャンを使ってください",
                        )
                    };
                    if btn.clicked() {
                        self.auto_done = None;
                        self.auto_start_quick();
                    }
                    if ui.button("フルスキャン")
                        .on_hover_text("候補を前提にせず pll_divide を総当たりで探し、\n\
                                        そのあと位相(0〜31)も振って決めます。\n\
                                        プロファイルに無いモードや未知の機種向け。\n\
                                        文字など細かい模様が出ている画面で実行してください")
                        .clicked()
                    {
                        self.auto_done = None;
                        self.auto_start();
                    }
                }
            });
            if self.auto.is_none() {
                if let Some(d) = self.auto_done.clone() {
                    ui.monospace(d);
                }
            }
            if ui.button("send all").clicked() {
                send.push((protocol::CFG_KEY_VBP, self.tune_vbp as u32));
                send.push((protocol::CFG_KEY_HS_OFFSET, self.tune_hs_offset as u32));
                // YC8 では pll_divide は規格値。保存してある古い値で上書きしない
                if !pll_locked {
                    send.push((protocol::CFG_KEY_PLL_DIVIDE, self.tune_pll_divide as u32));
                }
                send.push((protocol::CFG_KEY_PHASE, self.tune_phase as u32));
                send.push((protocol::CFG_KEY_FULL_LINE,
                           if self.tune_full_line { 1 } else { 0 }));
                send.push((protocol::CFG_KEY_FRAME_SKIP, self.frame_skip_cfg()));
            }
        }
        self.queue_config(send);
    }
}

/// --- NIC受信バッファーの警告 ---
impl Session {
    /// 受信バッファーが小さすぎないかを知らせる。
    ///
    /// **二段構えにしてある。** 設定を読む方は「壊れる前に」警告できて直し方も
    /// 名指しできるが、`*ReceiveBuffers` を公開しないドライバでは空振りする。
    /// 実測のロスはどんなNICでも「いま実際に落ちている」ことを言えるが、
    /// 起きてからしか分からない。どちらかが引っかかれば取りこぼさない。
    /// ウィンドウの操作。
    ///
    /// ★**⌘Q はアプリ全体、⌘W はこのウィンドウ。** 1プロセスになったので
    ///   macOS の作法がそのまま効く。以前は別プロセスだったため ⌘Q が1つしか
    ///   閉じず、「すべて終了」を自前で用意する必要があった。
    fn window_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui
                .small_button("ボード一覧")
                .on_hover_text("⌘N。別のボードはランチャーから開きます")
                .clicked()
            {
                self.want_launcher = true;
            }
            ui.weak(egui::RichText::new(format!("#{}", self.slot_id)).size(10.0))
                .on_hover_text("このウィンドウの番号。設定はこの番号ごとに保存されます");
        });
    }

    /// いま掴んでいるボード(受信スレッドが決める)。
    fn claimed(&self) -> Option<[u8; 6]> {
        *self.shared.claimed.lock().unwrap()
    }

    /// 表示遅延の計測に要るもの: (caps, pixfmt, vfreq[Hz])
    fn photo_lat_inputs(&self) -> (u16, Option<u8>, Option<f32>) {
        let caps = self.claimed()
            .and_then(|mac| self.shared.boards.lock().unwrap().get(&mac).map(|b| b.caps))
            .unwrap_or(0);
        let mode = self.shared.mode.lock().unwrap().clone();
        let pixfmt = mode.as_ref().map(|m| m.pixfmt);
        let vfreq = mode.as_ref().map(|m| m.vfreq_mhz_x1000 as f32 / 1e3);
        (caps, pixfmt, vfreq)
    }

    fn photo_lat_ui(&mut self, ui: &mut egui::Ui) {
        let (caps, pixfmt, vfreq) = self.photo_lat_inputs();
        self.photo_lat.ui(ui, &self.shared, caps, pixfmt, vfreq);
    }

    /// 窓のタイトル。**ボードの名前を出す。** どの窓がどのボードかを、窓の
    /// 中を見ずに分かるように(Dock / タスクバーの一覧にも出る)
    fn window_title(&self) -> String {
        // 録画中はパネルを隠していても分かるように
        #[cfg(any(target_os = "macos", windows))]
        let rec = if self.recording.is_some() { "● 録画中 " } else { "" };
        #[cfg(not(any(target_os = "macos", windows)))]
        let rec = "";
        let mac = match self.board_sel {
            settings::BoardSel::Mac(m) => Some(m),
            _ => self.claimed(),
        };
        let name = mac.map(|m| {
            self.shared.boards.lock().unwrap().get(&m)
                .map_or_else(|| claim::mac_string(&m), |b| b.name.clone())
        });
        match name {
            Some(n) => format!("{rec}{n} — RetroCast X"),
            None => format!("{rec}RetroCast X"),
        }
    }

    /// ボード名を16バイトNUL詰めの4語にする。長すぎるなら None。
    fn name_to_words(name: &str) -> Option<[u32; 4]> {
        let b = name.as_bytes();
        if b.len() > 16 {
            return None;
        }
        let mut buf = [0u8; 16];
        buf[..b.len()].copy_from_slice(b);
        let mut out = [0u32; 4];
        for i in 0..4 {
            out[i] = u32::from_le_bytes(buf[i * 4..i * 4 + 4].try_into().unwrap());
        }
        Some(out)
    }

    fn words_to_name(w: [u32; 4]) -> String {
        let mut buf = [0u8; 16];
        for i in 0..4 {
            buf[i * 4..i * 4 + 4].copy_from_slice(&w[i].to_le_bytes());
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(16);
        String::from_utf8_lossy(&buf[..end]).into_owned()
    }

    /// いま実際に SUBSCRIBE を送っている宛先。
    ///
    /// ★**「ボード」節の中に置く。** これは発見の状況そのもので、どのボードが
    ///   見えているかと一緒に読むもの。タイトルの直下にあったが、アプリの
    ///   見出しの下に技術的な宛先が来ると何の情報か分からない。
    /// ★**指定値ではなく実際の宛先を出す。** ユニキャスト指定で応答が無いと
    ///   ブロードキャストへ落ちるので、ここは走行中に変わる。
    fn sub_dest_ui(&mut self, ui: &mut egui::Ui) {
        let dest = self.shared.sub_dest.lock().unwrap().clone();
        if dest.is_empty() {
            ui.weak(egui::RichText::new("探索: 停止(受信のみ)").size(11.0));
        } else if dest == "255.255.255.255" {
            ui.weak(egui::RichText::new("探索 → ブロードキャスト").size(11.0))
                .on_hover_text(
                    "宛先を指定せずに探しています。ボードは SUBSCRIBE の\n                     送信元へ映像を返すので、サブネットが違っても\n                     同じL2セグメントにいれば届きます。\n                     ブロードキャストになるのはこの2秒ごとの要求だけで、\n                     映像はユニキャストです");
        } else {
            // NICごとのサブネット宛。複数NICがあれば空白区切りで並ぶ
            ui.weak(egui::RichText::new(format!("探索 → {dest}")).size(11.0))
                .on_hover_text(
                    "各NICのサブネット宛ブロードキャストへ2秒ごとに送っています。\n                     限定ブロードキャスト(255.255.255.255)は使いません。\n                     あれは既定経路に載るので、VPN接続中は送信自体が\n                     失敗します(receiver.rs の broadcast_targets 参照)。\n                     サブネットが違っても同じL2セグメントにいれば届きます");
        }
        if MOBILE {
            self.board_ip_ui(ui);
        }
    }

    /// ボードのIPの手入力(モバイル)。
    ///
    /// ★**iOS はブロードキャストを送れないことがある。** マルチキャストの許可
    ///   (entitlement)の無いアプリは送信自体が失敗するので、ボードのIPが
    ///   分かっていればユニキャストで繋がるようにする。ブロードキャストは止めない
    ///   (receiver::Shared::extra_dest)。
    fn board_ip_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            theme::label_col(ui, "ボードのIP");
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.board_ip)
                    .hint_text("自動")
                    .desired_width(140.0),
            );
            let ip = valid_ipv4(&self.board_ip);
            let empty = self.board_ip.trim().is_empty();
            // 打ちかけの値は渡さない(1文字ごとに宛先が変わる)
            if r.changed() && (empty || ip.is_some()) {
                *self.shared.extra_dest.lock().unwrap() = ip.clone();
                self.mark_settings_dirty();
            }
            if !empty && ip.is_none() {
                ui.label(egui::RichText::new("IPv4 で").size(11.0).color(theme::AMBER));
            }
        })
        .response
        .on_hover_text(
            "見つからないときだけ入れてください。ボードのIPは\n\
             PC版 Viewer のボード一覧(起動したときの窓)で確認できます");
    }

    /// 「ボード」欄。**この窓のボードの様子と、個体設定の書き換え。**
    ///
    /// ★**窓の中ではボードを替えない。** ボードはランチャーで選んで窓を開く
    ///   (launcher.rs)。窓の中で替えられると、入力の選択や管面がどのボードの
    ///   ものなのかが窓を見ても分からない。
    ///
    /// ★**名前とIPはEEPROMに焼くまで揮発する。** 試してから決められるようにして
    ///   あるので、UIでも「焼く」を別のボタンにする。
    fn boards_ui(&mut self, ui: &mut egui::Ui) {
        let own = self.claimed();
        let want = match self.board_sel {
            settings::BoardSel::Mac(m) => Some(m),
            _ => own,
        };
        let info = want.and_then(|m| self.shared.boards.lock().unwrap().get(&m).cloned());
        match &info {
            None => {
                ui.label(egui::RichText::new("ボードが見つかりません(電源と LAN を確かめてください)")
                    .size(11.0).color(theme::AMBER));
                if let Some(m) = want {
                    ui.weak(egui::RichText::new(format!("  {}", claim::mac_string(&m))).size(10.0));
                }
                self.sub_dest_ui(ui);
                return;
            }
            Some(b) => {
                ui.horizontal(|ui| {
                    theme::label_col(ui, "ボード");
                    ui.label(format!("{}  {}", b.name, b.addr));
                });
                ui.weak(
                    egui::RichText::new(format!(
                        "  {}  ゲートウェア {}.{}.{}",
                        claim::mac_string(&b.mac),
                        (b.fw_version >> 12) & 0xF,
                        (b.fw_version >> 6) & 0x3F,
                        b.fw_version & 0x3F
                    ))
                    .size(10.0),
                );
                // ★**MACがEEPROM由来でない基板は出荷できない。** 全基板共通の値に
                //   なるので、同じLANに2枚繋ぐと両方通信できなくなる。
                if b.caps & 0x0001 == 0 {
                    ui.label(
                        egui::RichText::new("  ★MACをEEPROMから読めていません(出荷不可)")
                            .size(10.0)
                            .color(theme::AMBER),
                    );
                }
                // 掴めていない理由を出す。黙って映らないのが一番分かりにくい
                if own != Some(b.mac) && self.shared.busy_boards.lock().unwrap().contains(&b.mac) {
                    ui.label(egui::RichText::new("★他の Viewer が使用中です(空き次第つながります)")
                        .size(11.0).color(theme::AMBER))
                        .on_hover_text("ボードの映像送り先はプロトコル上1つだけです。\n\
                                        1枚のボードを2つの Viewer では見られません");
                }
            }
        }

        // つながりの状態。奪われたら押すまで止まっているので、ここでも繋ぎ直せる
        let state = *self.shared.link.lock().unwrap();
        ui.horizontal(|ui| {
            theme::label_col(ui, "状態");
            let (text, col) = match state {
                link::State::Idle => ("未接続", theme::AMBER),
                link::State::Connecting => ("接続中…", theme::AMBER),
                link::State::Live => ("受信中", theme::ACCENT),
                link::State::Lost => ("途絶(戻れば再接続)", theme::AMBER),
                link::State::Taken => ("他の Viewer が使用中", theme::AMBER),
            };
            ui.label(egui::RichText::new(text).size(11.0).color(col));
            if matches!(state, link::State::Taken | link::State::Lost)
                && ui.small_button("接続").on_hover_text("いま掴んでいるボードへ繋ぎ直す(後勝ち)").clicked()
            {
                self.shared.reconnect.store(true, Ordering::Relaxed);
            }
        });

        self.sub_dest_ui(ui);

        // 設定を触れるのは掴んでいるボードだけ
        let Some(target) = own else {
            return;
        };

        // --- 個体設定の読み込み(ボードが変わったら取り直す)---
        let keys = [
            protocol::CFG_KEY_NAME0,
            protocol::CFG_KEY_NAME1,
            protocol::CFG_KEY_NAME2,
            protocol::CFG_KEY_NAME3,
            protocol::CFG_KEY_NET_MODE,
            protocol::CFG_KEY_STATIC_IP,
            protocol::CFG_KEY_IDENT_SAVE,
            protocol::CFG_KEY_IDENT_EE,
        ];
        if self.ident_for != Some(target) {
            let due = self.ident_get_at.map_or(true, |t| t.elapsed() >= std::time::Duration::from_secs(1));
            if due {
                self.ident_get_at = Some(std::time::Instant::now());
                self.shared.config_get_queue.lock().unwrap().extend(keys);
            }
            let st = self.shared.config_state.lock().unwrap();
            if keys.iter().all(|k| st.contains_key(k)) {
                drop(st);
                self.ident_for = Some(target);
            }
        }

        let st = self.shared.config_state.lock().unwrap();
        let got = |k: u16| st.get(&k).copied();
        let words = [
            got(protocol::CFG_KEY_NAME0),
            got(protocol::CFG_KEY_NAME1),
            got(protocol::CFG_KEY_NAME2),
            got(protocol::CFG_KEY_NAME3),
        ];
        let board_name = if words.iter().all(|w| w.is_some()) {
            Some(Self::words_to_name([
                words[0].unwrap(),
                words[1].unwrap(),
                words[2].unwrap(),
                words[3].unwrap(),
            ]))
        } else {
            None
        };
        let net_mode = got(protocol::CFG_KEY_NET_MODE);
        let static_ip = got(protocol::CFG_KEY_STATIC_IP);
        let save_state = got(protocol::CFG_KEY_IDENT_SAVE);
        let ee = got(protocol::CFG_KEY_IDENT_EE);
        drop(st);

        // ★**個体設定は畳む。** 一度決めたら触らないものなので、繋ぎ先の
        //   確認より前に出てくると邪魔になる。ボードが1枚だけの人には、
        //   上の1行(名前とアドレス)だけ見えていれば十分。
        // ★**読み込み中でも見出しは出す。** 値が届いた瞬間に節が生えると、
        //   その下の項目がまとめて動いて押し間違える。
        egui::CollapsingHeader::new("個体設定(名前 / IP)")
            .id_salt("board_ident")
            .default_open(false)
            .show(ui, |ui| match board_name {
                None => {
                    ui.weak("読み込んでいます…");
                }
                Some(name) => {
                    self.ident_body(ui, target, name, net_mode, static_ip, save_state, ee)
                }
            });
    }

    /// 個体設定の中身(名前 / 固定IP / EEPROMへ焼く)。
    #[allow(clippy::too_many_arguments)]
    fn ident_body(
        &mut self,
        ui: &mut egui::Ui,
        target: [u8; 6],
        board_name: String,
        net_mode: Option<u32>,
        static_ip: Option<u32>,
        save_state: Option<u32>,
        ee: Option<u32>,
    ) {
        // ボード側の値が動いたら編集欄を捨てる(自分のSETが着地した場合を含む)
        if self.ident_name_seen.as_deref() != Some(board_name.as_str()) {
            self.ident_name_seen = Some(board_name.clone());
            self.ident_name_edit = None;
        }
        if self.ident_ip_seen != static_ip {
            self.ident_ip_seen = static_ip;
            self.ident_ip_edit = None;
        }

        ui.add_space(6.0);
        // --- 名前 ---
        // ★**使えない文字は削らずに断る。** 黙って直すと、日本語の名前が
        //   一部だけ残った別物になる。送る前に理由を出し、直すのはユーザーに任せる
        let mut try_name = false;
        ui.horizontal(|ui| {
            theme::label_col(ui, "名前");
            let buf = self.ident_name_edit.get_or_insert_with(|| board_name.clone());
            let resp = soft_keyboard::ascii(ui, |ui| ui.add(
                egui::TextEdit::singleline(buf)
                    .desired_width(theme::SLIDER_W + 40.0)
                    .hint_text("英数字と - _ . で16文字まで"),
            ));
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                try_name = true;
            }
        });
        if let Some(why) = self.ident_name_edit.as_deref().and_then(board_name_problem) {
            ui.horizontal(|ui| {
                theme::label_col(ui, "");
                ui.label(egui::RichText::new(why).size(10.0).color(theme::AMBER));
            });
        }
        if self.ident_name_edit.as_deref() != Some(board_name.as_str()) {
            ui.horizontal(|ui| {
                theme::label_col(ui, "");
                // 押せなくはしない。押せないと、なぜ送れないのかが伝わらない
                if ui
                    .button("適用")
                    .on_hover_text("ボードに送る。焼くまでは電源で消えます")
                    .clicked()
                {
                    try_name = true;
                }
                if ui.button("戻す").clicked() {
                    self.ident_name_edit = None;
                }
            });
        }
        let mut send_name: Option<[u32; 4]> = None;
        if try_name {
            let edit = self.ident_name_edit.clone().unwrap_or_default();
            match board_name_problem(&edit) {
                Some(why) => self.toasts.notice(why),
                None => send_name = Self::name_to_words(&edit),
            }
        }
        if let Some(w) = send_name {
            for (k, v) in [
                (protocol::CFG_KEY_NAME0, w[0]),
                (protocol::CFG_KEY_NAME1, w[1]),
                (protocol::CFG_KEY_NAME2, w[2]),
                (protocol::CFG_KEY_NAME3, w[3]),
            ] {
                self.send_cfg(k, v);
            }
            self.ident_name_edit = None;
            self.toasts.info("ボード名を送りました(焼くまでは電源で消えます)");
        }

        // --- IP ---
        ui.add_space(4.0);
        let is_static = net_mode.unwrap_or(0) & 1 != 0;
        let mut set_static: Option<bool> = None;
        ui.horizontal(|ui| {
            theme::label_col(ui, "IP");
            let mut v = is_static;
            if ui
                .selectable_label(!v, "自動")
                .on_hover_text("MAC由来のリンクローカル 169.254.x.y。基板ごとに違うので衝突しない")
                .clicked()
            {
                v = false;
            }
            if ui
                .selectable_label(v, "固定")
                .on_hover_text("ルータ越しなど、ブロードキャストが届かない構成向け")
                .clicked()
            {
                v = true;
            }
            if v != is_static {
                set_static = Some(v);
            }
        });
        if is_static || set_static == Some(true) {
            let cur = static_ip.unwrap_or(0);
            let cur_txt = format!(
                "{}.{}.{}.{}",
                (cur >> 24) & 0xFF,
                (cur >> 16) & 0xFF,
                (cur >> 8) & 0xFF,
                cur & 0xFF
            );
            let mut send_ip: Option<u32> = None;
            ui.horizontal(|ui| {
                theme::label_col(ui, "");
                let buf = self.ident_ip_edit.get_or_insert_with(|| cur_txt.clone());
                ui.add(
                    egui::TextEdit::singleline(buf)
                        .desired_width(theme::SLIDER_W + 10.0)
                        .hint_text("192.168.10.50"),
                );
                let parsed = buf.parse::<std::net::Ipv4Addr>().ok().map(u32::from);
                // ★**0.0.0.0 は受け付けない。** ゲートウェアは 0 を静的扱いしない
                //   ので「固定にしたのにリンクローカルのまま」という説明の付かない
                //   状態になる。ここで止める方が分かりやすい
                let ok = parsed.map_or(false, |v| v != 0);
                if ui
                    .add_enabled(ok && *buf != cur_txt, egui::Button::new("適用"))
                    .clicked()
                {
                    send_ip = parsed;
                }
                if !buf.is_empty() && !ok {
                    ui.label(egui::RichText::new("?").size(11.0).color(theme::AMBER))
                        .on_hover_text("A.B.C.D の形で、0.0.0.0 以外");
                }
            });
            if let Some(v) = send_ip {
                // IPを先、モードを後。逆にすると新しいIPが入る前に静的へ切り替わり、
                // 一瞬だけ古い値(あるいは 0.0.0.0)で名乗る
                self.send_cfg(protocol::CFG_KEY_STATIC_IP, v);
                set_static = Some(true);
                self.ident_ip_edit = None;
            }
        }
        if let Some(v) = set_static {
            self.send_cfg(protocol::CFG_KEY_NET_MODE, v as u32);
            if v {
                self.toasts.notice("固定IPにしました。設定を間違えても、ブロードキャストで見つかるので戻せます");
            } else {
                self.ident_ip_edit = None;
            }
        }

        // --- EEPROMへ焼く ---
        ui.add_space(4.0);
        let ee_txt = match ee.map(|v| ((v >> 1) & 3, v & 1)) {
            Some((0, 1)) => "設定ページ有効",
            Some((1, _)) => "未設定(既定で動作中)",
            Some((2, _)) => "★設定ページが壊れています(既定で動作中)",
            Some((3, _)) => "★EEPROMが応答しません",
            _ => "?",
        };
        ui.horizontal(|ui| {
            theme::label_col(ui, "EEPROM");
            ui.weak(egui::RichText::new(ee_txt).size(11.0));
        });
        ui.horizontal(|ui| {
            theme::label_col(ui, "");
            let busy = save_state == Some(1);
            if ui
                .add_enabled(!busy, egui::Button::new("EEPROMへ焼く"))
                .on_hover_text("次の電源投入からこの名前・IPで上がります")
                .clicked()
            {
                self.send_cfg(protocol::CFG_KEY_IDENT_SAVE, 1);
                self.toasts.info("EEPROMへ焼いています…");
            }
            match save_state {
                Some(1) => {
                    ui.weak("実行中");
                }
                Some(2) => {
                    ui.label(egui::RichText::new("成功").size(11.0).color(theme::OK));
                }
                Some(3) => {
                    ui.label(egui::RichText::new("失敗").size(11.0).color(theme::AMBER));
                }
                _ => {}
            }
        });
        // 焼いている間・焼いた直後は状態を追いかける
        if matches!(save_state, Some(1)) || self.ident_for != Some(target) {
            self.shared
                .config_get_queue
                .lock()
                .unwrap()
                .push(protocol::CFG_KEY_IDENT_SAVE);
        }
    }

    /// 受信バッファーの修正を実行する。パネルとダイアログの両方から呼ぶ。
    fn start_netcheck_fix(&mut self, b: &netcheck::Buffers) {
        self.netcheck_fix = Some(match netcheck::apply_fix(b) {
            Ok(()) => "実行しました。反映を確認しています…".to_string(),
            Err(e) => format!("直せませんでした: {e}"),
        });
        // アダプタのリセットが終わってから調べ直す
        self.netcheck_recheck_at =
            Some(std::time::Instant::now() + std::time::Duration::from_secs(6));
    }

    /// アプリを再起動する。
    ///
    /// ★**受信スレッドを止めてから起こす。** すぐ起こすと、まだこちらが
    ///   UDP 34600 を握っているので新しい方が空きポートへ落ちる。
    fn restart_app(&mut self, ctx: &egui::Context) {
        self.shared.stop.store(true, Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(400));
        if let Ok(exe) = std::env::current_exe() {
            let args: Vec<String> = std::env::args().skip(1).collect();
            let _ = std::process::Command::new(exe).args(&args).spawn();
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// 受信バッファーを調べる相手のIP。
    ///
    /// ★**ボード発見を待たない。** 待つと、新規の機械でいちばん警告が要る場面
    ///   (まだ何も映っていない状態)で黙ってしまう。ブロードキャスト宛でも経路は
    ///   引けるので、送り先の NIC は分かる。取り違えても Unsupported / Unknown に
    ///   落ちるだけで、嘘の警告にはならない(実機のWi-Fiで確認済み)。
    /// ★**全アダプタを見てはいけない。** 知りたいのは「実際に受信に使われる NIC」。
    ///   Wi-Fi と有線が両方生きている機械で誤判定する。
    fn board_addr_for_netcheck(&self) -> Option<String> {
        // 掴んでいるボード → 見えているどれか → 購読の宛先、の順。
        // ボードが2枚あるとき、映していない方の経路で調べないように掴んだ方を先にする
        let claimed = *self.shared.claimed.lock().unwrap();
        let boards = self.shared.boards.lock().unwrap();
        let addr = claimed
            .and_then(|m| boards.get(&m))
            .or_else(|| boards.values().next())
            .map(|b| b.addr.clone())
            .or_else(|| {
                // ★**sub_dest は表示用。** ブロードキャストのときは
                //   `192.168.11.255(en1) 192.168.11.255(en0)` の形なので、先頭の宛先だけ取り出す
                let d = self.shared.sub_dest.lock().unwrap().clone();
                d.split_whitespace().next().map(|l| crate::nic::dest_of_label(l).to_string())
            })?;
        // ポート番号が付くことがあるので落とす
        Some(addr.split(':').next().unwrap_or(&addr).to_string())
    }

    /// NIC の受信バッファーを一度だけ調べ、起動時のダイアログを出すか決める(毎フレーム)。
    ///
    /// ★**「診断」の表示とは別に呼ぶ。** 以前は「診断」を描くときに調べていたので、
    ///   そのページを開くまで起動時のダイアログが出なかった
    fn netcheck_poll(&mut self) {
        // ボードのアドレスが分かってから1回だけ調べる。経路から NIC を決めるので、
        // 相手のIPが要る(Wi-Fiと有線が両方生きている機械で誤判定しないため)
        if self.netcheck.is_none() {
            if let Some(ip) = self.board_addr_for_netcheck() {
                let b = netcheck::probe(&ip);
                self.netcheck_modal_due = b.should_warn() && !self.netcheck_muted;
                self.netcheck = Some(b);
            }
        }
        // ★**ダイアログは映像が5秒ほど流れてから決める。** ジャンボフレームとまとめ送りが
        //   効いていれば、バッファーが小さくても落とさない(`Shared::bulk_ok`)。
        //   起動ごとに1回だけ。パネルは Tab で隠せるので、パネル内の表示だけでは気付けない
        if self.netcheck_modal_due && self.shared.bulk_ticks.load(Ordering::Relaxed) >= 10 {
            self.netcheck_modal_due = false;
            self.netcheck_modal = !self.shared.bulk_ok.load(Ordering::Relaxed);
        }
    }

    fn netcheck_ui(&mut self, ui: &mut egui::Ui, s: &receiver::StatsSnapshot) {
        // ★**直したあと必ず確かめ直す。** 「実行しました」で終わらせると、
        //   UACを拒否した場合やドライバが受け付けなかった場合に、直っていないのに
        //   直った気になる。レジストリを読み直せば事実が分かる。
        if let Some(t) = self.netcheck_recheck_at {
            if t.elapsed() > std::time::Duration::ZERO {
                self.netcheck_recheck_at = None;
                if let Some(addr) = self.board_addr_for_netcheck() {
                    let b = netcheck::probe(&addr);
                    // ★**「警告が消えたか」ではなく「上げられるだけ上げたか」で見る。**
                    //   上限 512 の NIC は上げても警告が残るので、警告で判定すると
                    //   上がったのに「まだ」と言ってしまう
                    if b.can_fix() {
                        self.netcheck_fix = Some(format!(
                            "まだ {} のままです(管理者で拒否した可能性)",
                            b.value().unwrap_or(0)));
                    } else {
                        self.netcheck_fix = Some(if b.nic_limited() {
                            format!("この NIC の上限の {} にしました", b.value().unwrap_or(0))
                        } else {
                            "直りました".to_string()
                        });
                        self.netcheck_restart_ask = true;
                    }
                    self.netcheck_modal = false;
                    self.netcheck = Some(b);
                }
            }
        }

        let warn = theme::AMBER;
        let cfg = self.netcheck.clone().unwrap_or(netcheck::Buffers::Unknown);
        // 実測のロス率。少しだけ受けた段階では判断しない(起動直後の取りこぼしで
        // 毎回警告が出てしまう)
        let total = s.packets + s.lost_packets;
        let ratio = if total > 0 { s.lost_packets as f64 / total as f64 } else { 0.0 };
        let losing = total > 200_000 && ratio > 0.001;

        // まとめ送りが効いていれば小さくても出さない。実際に落としているときは、
        // 設定に関係なく出す
        let small = cfg.should_warn() && !self.shared.bulk_ok.load(Ordering::Relaxed);
        if !small && !losing {
            return;
        }
        if small {
            ui.colored_label(warn, cfg.headline())
            .on_hover_text(
                "NICドライバの受信リングが小さいと、ソケットに届く前に\n                 パケットが捨てられます。映像に穴が開き音が途切れます",
            );
        } else {
            ui.colored_label(warn, format!("パケットを {:.2}% 落としています", ratio * 100.0))
                .on_hover_text(
                    "NICの受信バッファーが小さい可能性があります\n                     (このドライバは設定値を公開していないので確認できません)",
                );
        }
        // ★**モバイルに PowerShell の案内を出しても直せない。** 落ちる理由は
        //   たいてい Wi-Fi の帯域で(Pixel 10 の 11ac でコンポジット約450Mbpsが
        //   7〜9%落ちた)、打てる手は有線にするか帯域を下げるかしかない。
        if MOBILE {
            ui.weak(egui::RichText::new(
                "Wi-Fi では帯域が足りないことがあります。USB の有線LANアダプタを\n\
                 使うか、Tune の「間引き」で帯域を下げてください").size(11.0));
            return;
        }
        // ★**押したら直る**ようにする。管理者権限が要るのでこのプロセスは
        //   昇格させず、ShellExecuteW の runas でこの1コマンドだけ昇格させる。
        //   コピーの方も残す ─ UACを使えない環境や、内容を確認したい人のため。
        if cfg.nic_limited() && !self.board_bundles() {
            ui.weak(egui::RichText::new(netcheck::NIC_ADVICE).size(11.0));
        }
        if self.board_bundles() && !self.shared.bulk_ok.load(Ordering::Relaxed) {
            ui.weak(egui::RichText::new(netcheck::BUNDLE_ADVICE).size(11.0));
        }
        // すでに上限なら、押しても何も変わらないので直し方は出さない
        if cfg.should_warn() && !cfg.can_fix() {
            return;
        }
        let cmd = cfg.fix_command();
        let mut fix_now = false;
        ui.horizontal(|ui| {
            if cfg!(windows) {
                let b = ui.small_button("直す(管理者)").on_hover_text(format!(
                    "次を管理者権限で実行します:\n{cmd}\n\n                     ★実行するとNICが数秒切れます(ドライバがアダプタを\n                     　リセットするため)。映像も一度止まります"
                ));
                if b.clicked() {
                    fix_now = true;
                }
            }
            if ui.small_button("コマンドをコピー").clicked() {
                ui.ctx().copy_text(cmd.clone());
            }
            if !cfg!(windows) {
                ui.weak("管理者のPowerShellで実行");
            }
        });
        if fix_now {
            self.start_netcheck_fix(&cfg);
        }
        if let Some(msg) = &self.netcheck_fix {
            ui.weak(egui::RichText::new(msg).size(11.0));
        }
        ui.add(egui::Label::new(egui::RichText::new(&cmd).monospace().size(10.0)).wrap());
    }
}

/// 受信バッファーが小さいときに起動時へ1回だけ出すダイアログ。
///
/// **modal にしてよいのは設定チェックだけ。** 実際に設定を読んでいて、
/// `Unsupported` / `Unknown` では絶対に出さないので誤警告の経路が無い。しかも
/// 直せば二度と出ない一度きりの修正で、放置すると確実に映像に穴が開く。
/// ロス率ベースの警告は推定なうえセッション中に発火するので、割り込ませない
/// (パネル内の表示だけにしてある)。
///
/// 管理者権限が無くて直せない人に毎回出すのは敵対的なので、「今後表示しない」を
/// 用意して設定に保存する(パネル内の表示は消さない)。
impl Session {
    /// 直ったので再起動を勧める。
    fn netcheck_restart_modal(&mut self, ctx: &egui::Context) {
        if !self.netcheck_restart_ask {
            return;
        }
        let mut close = false;
        let mut restart = false;
        egui::Modal::new(egui::Id::new("netcheck_restart")).show(ctx, |ui| {
            ui.set_max_width(460.0);
            ui.heading("受信バッファーを広げました");
            ui.add_space(6.0);
            let now = self.netcheck.as_ref().and_then(|b| b.value()).unwrap_or(0);
            ui.label(format!(
                "アダプタの受信バッファーが {now} になりました。\n\
                 ★**アプリを再起動してください。** アダプタがリセットされたので\n\
                 　購読が切れており、取りこぼしの記録も残ったままです。"
            ));
            if self.netcheck.as_ref().is_some_and(|b| b.nic_limited()) {
                ui.add_space(4.0);
                ui.label(egui::RichText::new(netcheck::NIC_ADVICE).color(theme::AMBER));
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button("いま再起動する").clicked() {
                    restart = true;
                }
                if ui.button("あとで").clicked() {
                    close = true;
                }
            });
        });
        if restart {
            self.netcheck_restart_ask = false;
            self.restart_app(ctx);
        } else if close {
            self.netcheck_restart_ask = false;
        }
    }

    fn netcheck_modal(&mut self, ctx: &egui::Context) {
        if !self.netcheck_modal {
            return;
        }
        let cfg = self.netcheck.clone().unwrap_or(netcheck::Buffers::Unknown);
        let cmd = cfg.fix_command();
        let can_fix = cfg.can_fix();
        let mut close = false;
        let board_bundles = self.board_bundles();
        let mut mute = false;
        let mut fix_now = false;
        egui::Modal::new(egui::Id::new("netcheck_modal")).show(ctx, |ui| {
            ui.set_max_width(520.0);
            ui.heading("NIC の受信バッファーを広げてください");
            ui.add_space(6.0);
            ui.label(format!(
                "このまま使うとパケットを取りこぼし、映像が欠けたり音が途切れたりする\n\
                 ことがあります。\n\
                 アダプタ「{}」: {}。",
                cfg.adapter().unwrap_or("(不明)"),
                cfg.headline(),
            ));
            // まとめ送りが使えるボードなら、NIC を替える前にそちらを勧める
            if cfg.nic_limited() && !board_bundles {
                ui.add_space(4.0);
                ui.label(egui::RichText::new(netcheck::NIC_ADVICE).color(theme::AMBER));
            }
            if board_bundles {
                ui.add_space(4.0);
                ui.label(netcheck::BUNDLE_ADVICE);
            }
            ui.add_space(6.0);
            // ★**ここにも「直す」を置く。** 右パネルにしか無かったので、
            //   ダイアログを見た人は手作業に誘導されていた ─ 気付かせるための
            //   ダイアログが、いちばん簡単な直し方を隠していた。
            if can_fix {
                ui.label(match (cfg!(windows), cfg.nic_limited()) {
                    (true, true) => "上限まで広げるだけでも減ります。\
                                     「直す(管理者)」を押すと、次を管理者権限で実行します:",
                    (true, false) => "「直す(管理者)」を押すと、次を管理者権限で実行します:",
                    _ => "管理者の PowerShell で次を実行してください:",
                });
                ui.add(
                    egui::Label::new(egui::RichText::new(&cmd).monospace().size(11.0)).wrap(),
                );
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if cfg!(windows) && can_fix {
                    let b = ui.button("直す(管理者)").on_hover_text(
                        "★実行するとNICが数秒切れます\n\
                         (ドライバがアダプタをリセットするため)。映像も一度止まります",
                    );
                    if b.clicked() {
                        fix_now = true;
                        close = true;
                    }
                }
                if can_fix && ui.button("コマンドをコピー").clicked() {
                    ui.ctx().copy_text(cmd.clone());
                }
                if ui.button("あとで").clicked() {
                    close = true;
                }
                if ui
                    .button("今後表示しない")
                    .on_hover_text("このダイアログだけ出さなくなります。\n                                    右パネルの Stats には表示され続けます")
                    .clicked()
                {
                    mute = true;
                    close = true;
                }
            });
        });
        if fix_now {
            self.start_netcheck_fix(&cfg);
        }
        if mute {
            self.netcheck_muted = true;
            self.mark_settings_dirty();
        }
        if close {
            self.netcheck_modal = false;
        }
    }
}

/// --- MimicX リモート入力 ---
impl Session {
    /// 物理キーを MimicX へ転送する。毎フレーム、UIを組む前に呼ぶ
    /// (`raw_input_hook`)。
    ///
    /// **キーの出どころは egui ではなく `keytap`(AppKit のイベント監視)。**
    /// egui が変換した `Key` には JIS の ¥ / _ / かな / 英数 が無く、テンキーも
    /// 最上段の数字に潰れる。転送中に egui へイベントを渡さないのも keytap 側で
    /// 捨てている(渡すと egui が Tab / 矢印 / Escape をフォーカス移動として
    /// 解釈し、パネルのウィジェットにフォーカスが移って転送が中断される)。
    ///
    /// 転送してよいのは「このウィンドウにフォーカスがあり、UIへ文字を打ち込んで
    /// いないとき」だけ。MimicX にフォーカスがあるときは MimicX 自身がキーを
    /// 受け取るので、そもそもここへイベントは来ない(macOS はフォーカスの無い
    /// アプリに配送しない)。だから二重入力にはならない。
    fn remote_step(&mut self, ctx: &egui::Context, raw: &egui::RawInput) {
        if !remote_input::AVAILABLE {
            return;
        }
        if !raw.focused {
            // 以後の解放イベントが届かないので押下状態を忘れる
            self.remote_toggle.reset();
        } else if !self.keytap.as_ref().is_some_and(|k| k.mods().is_toggle_combo()) {
            // 修飾が揃っていない間は組み合わせのラッチを戻す。macOS は ⌘ を
            // 押しながらの keyUp を配送しないことがあり、これが無いと2回目が
            // 効かない。修飾は keytap 側(キーと同じ経路)を見る
            self.remote_toggle.rearm_chord();
        }
        // 転送のON/OFF(⌘+Shift+ESC / F12)を先に判定し、そのキーは転送しない。
        // **転送中でも必ず効く**(これが抜け道になる)
        let mut edge = false;
        let mut forward: Vec<(u32, bool)> = Vec::new();
        for ev in self.keytap.as_mut().map(|k| k.drain()).unwrap_or_default() {
            let Some(code) = remote_input::keycode_from_mac_vk(ev.vk) else {
                remote_input::log_unknown(ev.vk, ev.pressed);
                continue;
            };
            remote_input::log_key(code, Some(ev.vk), ev.pressed, ev.mods);
            let (toggle, eat) = self.remote_toggle.feed(code, ev.pressed, ev.mods);
            edge |= toggle;
            if eat {
                continue;
            }
            // ⌘ を押している間は Mac の操作(⌘Q で終了、など)。押下は実機へ
            // 送らない。X68000 のキーボードに ⌘ は無いので、⌘ 付きの打鍵が
            // 実機向けであることはない。
            //
            // **解放は ⌘ の有無に関わらず送る。** 押している途中で ⌘ を足すと、
            // 解放だけ落ちて実機にキーが押しっぱなしで残る。
            if ev.pressed && ev.mods.command {
                continue;
            }
            // ⌘ 自体も送らない(実機に無いキーで、MimicX も捨てる)
            if matches!(code, winit::keyboard::KeyCode::SuperLeft
                            | winit::keyboard::KeyCode::SuperRight)
            {
                continue;
            }
            // 表に無いキー(メディアキー等)は送らない。MimicX 側も黙って捨てる
            if let Some(usage) = remote_input::usage_from_keycode(code) {
                forward.push((usage, ev.pressed));
            }
        }
        if edge {
            self.remote.toggle();
            if self.remote.enabled() {
                // IME に食われるとキーイベントが届かない。egui/winit は
                // 「テキスト入力中のウィジェットがある」ときだけ IME を許可する
                // ので、フォーカスを外せば IME は無効になる
                ctx.memory_mut(|m| m.stop_text_input());
            }
        }

        // フォーカスを失った瞬間・UIが文字入力を始めた瞬間に全解放される
        // (update の中で送られる)。これを怠るとキーが押しっぱなしで実機に残る。
        // フォーカスは raw の値を見る(ctx 側は1フレーム前の状態)。
        //
        // 譲るのは「文字を打ち込んでいるウィジェットがあるとき」だけにする。
        // 「フォーカスがあるウィジェット」で判定すると、転送を入れるチェック
        // ボックス自身がフォーカスを持ったまま残って転送が始まらない。
        // pll_div などの数値欄へ打ち込む間だけ UI に渡し、外せば転送に戻る。
        //
        // 転送の可否を決めてから流す(順序が逆だと、ONにした最初のフレームの
        // 打鍵が落ちる)。
        // ファイルのダイアログを開いている間も譲る(ファイル名が実機へ流れないように)。
        self.remote.update(raw.focused && !ctx.text_edit_focused() && self.file_dialog.is_none());
        for (usage, pressed) in forward {
            self.remote.key(usage, pressed);
        }
        // 次のイベントを egui へ渡すかどうかを keytap へ伝える
        if let Some(k) = self.keytap.as_ref() {
            k.set_capturing(self.remote.active());
        }
    }

    /// 転送中であることを画面に出す。キーが実機へ流れている状態は見ただけでは
    /// 分からない(映像は転送していなくても同じ)ので、必ず示す。
    /// パネルを隠していても見えるように、最前面レイヤへ置く。
    ///
    /// これ自体がボタンで、押すと転送をやめる。**キーに頼らない抜け道**を必ず
    /// 用意するため(キーボードによっては打ちにくい・そのキーが無いことがあり、
    /// パネルを隠しているとキー以外の手段が無くなる)。
    /// 切断・奪われたときの案内を映像の上に出す。
    ///
    /// ★**黙って黒くしない。** 黒い画面だけだと、入力が無いのか、ボードが
    ///   落ちたのか、他の Viewer に移ったのか見分けが付かない。奪われたときは
    ///   押すまで繋ぎ直さないので、繋ぎ直す手段もここに出す。
    fn link_overlay(&mut self, ctx: &egui::Context) {
        let state = *self.shared.link.lock().unwrap();
        let (msg, button) = match state {
            link::State::Taken => ("他の Viewer がこのボードに接続しました", true),
            link::State::Lost => ("ボードからの映像が途絶えました(戻れば自動で再接続します)", false),
            _ => return,
        };
        let mut connect = false;
        egui::Area::new(egui::Id::new("link_overlay"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgba_unmultiplied(30, 30, 30, 220))
                    .corner_radius(6.0)
                    .inner_margin(egui::Margin::same(14))
                    .show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.label(egui::RichText::new(msg).size(14.0)
                                .color(egui::Color32::WHITE));
                            if button {
                                ui.add_space(6.0);
                                connect = ui.button("接続する")
                                    .on_hover_text("このウィンドウに映像を取り戻します
(相手の Viewer は停止します)")
                                    .clicked();
                            }
                        });
                    });
            });
        if connect {
            self.shared.reconnect.store(true, Ordering::Relaxed);
        }
    }

    /// モバイルの映像の上のボタン。左上に「切断」、右上に「設定」。
    ///
    /// ★**「切断」はパネルの外、映像の左上に置く。** 以前はパネルの先頭に
    ///   「‹ ホーム」「‹ 一覧へ」「映像に戻る」と並んでいて、「‹ 一覧へ」(= このボードを
    ///   閉じる)を「‹ ホーム」のつもりで押しやすかった(iPhone)。
    /// ★**「設定」はパネルを隠しているときだけ。** 出している間はパネルがその場所に
    ///   重なる。映像のタップで出し入れする動きもそのまま残す
    fn mobile_video_buttons(&mut self, ctx: &egui::Context, area: egui::Rect) {
        let pad = 10.0;
        let style = |t: &str| egui::Button::new(egui::RichText::new(t).size(14.0).color(egui::Color32::WHITE))
            .fill(egui::Color32::from_black_alpha(150))
            .stroke(egui::Stroke::new(1.0, egui::Color32::from_white_alpha(60)))
            .corner_radius(6.0)
            .min_size(egui::vec2(64.0, 32.0));
        egui::Area::new(egui::Id::new(("mobile_disconnect", self.slot_id)))
            .order(egui::Order::Foreground)
            .fixed_pos(area.left_top() + egui::vec2(pad, pad))
            .show(ctx, |ui| {
                if ui.add(style("‹ 切断")).clicked() {
                    self.want_close = true;
                }
            });
        if !self.show_panel {
            egui::Area::new(egui::Id::new(("mobile_settings", self.slot_id)))
                .order(egui::Order::Foreground)
                .pivot(egui::Align2::RIGHT_TOP)
                .fixed_pos(area.right_top() + egui::vec2(-pad, pad))
                .show(ctx, |ui| {
                    if ui.add(style("設定")).clicked() {
                        self.show_panel = true;
                        self.mark_settings_dirty();
                    }
                });
        }
    }

    fn remote_badge(&mut self, ctx: &egui::Context) {
        if !self.remote.active() {
            return;
        }
        let mut off = false;
        egui::Area::new(egui::Id::new("remote_input_badge"))
            .order(egui::Order::Foreground)
            .fixed_pos(ctx.content_rect().left_top() + egui::vec2(8.0, 8.0))
            .show(ctx, |ui| {
                let label = egui::RichText::new(format!(
                    "⌨ MimicX 転送中 — {} かクリックで解除",
                    remote_input::TOGGLE_LABEL
                ))
                .size(12.0)
                .color(egui::Color32::WHITE);
                let btn = egui::Button::new(label)
                    .fill(egui::Color32::from_rgba_unmultiplied(170, 40, 40, 215))
                    .corner_radius(4.0);
                off = ui
                    .add(btn)
                    .on_hover_text("キー転送をやめて RetroCastX の操作に戻ります")
                    .clicked();
            });
        if off {
            self.remote.set_enabled(false);
        }
    }

    fn remote_ui(&mut self, ui: &mut egui::Ui) {
        if !remote_input::AVAILABLE {
            ui.weak("リモート入力は macOS 専用です");
            return;
        }
        let mut on = self.remote.enabled();
        if ui
            .checkbox(&mut on, format!("キーを MimicX へ転送 ({})",
                                      remote_input::TOGGLE_LABEL))
            .on_hover_text(format!(
                "このウィンドウで受けた物理キーを MimicX へ流し、\n\
                 実機のキーボード入力にします。\n\
                 転送中は Tab / B などもすべて実機へ行きます。\n\
                 {} か、画面左上に出るバッジのクリックで解除できます。\n\
                 ESC 単独は実機の ESC として送ります。\n\
                 MimicX を起動し、アダプタに接続して\n\
                 キーボード操作画面に入っている必要があります。",
                remote_input::TOGGLE_LABEL_FULL
            ))
            .changed()
        {
            self.remote.set_enabled(on);
            if on {
                ui.ctx().memory_mut(|m| m.stop_text_input());
            }
        }
        if !self.remote.enabled() {
            return;
        }
        if self.remote.connected() {
            ui.monospace(format!(
                "{}  押下 {}",
                if self.remote.active() { "転送中" } else { "待機(未フォーカス/入力中)" },
                self.remote.held()
            ));
        } else {
            ui.colored_label(theme::AMBER, self.remote.status())
                .on_hover_text(format!(
                    "CoreMIDI の宛先 \"{}\" を探しています。\n\
                     MimicX が起動すれば自動で繋がります",
                    remote_input::PORT_NAME
                ));
        }
        // ゲームパッドは MimicX 側が背景でも直接受け取るので転送しない
        // (両方送ると二重入力になる)
        ui.weak("ゲームパッドは MimicX が直接受け取ります");
    }
}

/// ボード名の長さの上限(ANNOUNCE の name 欄が16バイト固定)
const BOARD_NAME_MAX: usize = 16;

/// ボード名に使える文字か。英数字と `-` `_` `.` と空白だけ。
///
/// ★**ASCII に絞る。** 16バイトでは日本語が5文字しか入らず、どこで切れるかが
///   文字数から読めない(プロトコル上は UTF-8 なので、受ける側は日本語も表示する)
fn board_name_char_ok(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ' ')
}

/// ボード名として送れない理由。送れるなら None。
fn board_name_problem(name: &str) -> Option<String> {
    let mut bad: Vec<char> = Vec::new();
    for c in name.chars().filter(|c| !board_name_char_ok(*c)) {
        if !bad.contains(&c) {
            bad.push(c);
        }
    }
    if !bad.is_empty() {
        let shown: Vec<String> = bad
            .iter()
            .take(5)
            .map(|c| if c.is_control() { "制御文字".to_string() } else { format!("「{c}」") })
            .collect();
        let more = if bad.len() > 5 { " など" } else { "" };
        return Some(format!(
            "使用できない文字が含まれています: {}{more}\n\
             使える文字は英数字(A-Z a-z 0-9)と - _ . と空白です",
            shown.join("")
        ));
    }
    let n = name.len();
    if n > BOARD_NAME_MAX {
        return Some(format!("名前は{BOARD_NAME_MAX}文字までです(いま{n}文字)"));
    }
    None
}

/// アプリ本体。**ランチャーと、ボードごとの Viewer の窓を束ねるだけ。**
///
/// ★**1プロセス・複数ウィンドウにする。** 以前はウィンドウごとに別プロセスに
///   していたが、macOS の .app は単一インスタンスなので `open -n` で起こすしか
///   なく、その結果 ⌘Q が1つしか閉じない・Dock に複数並ぶ・「全部閉じてから
///   起動し直す」ができない、と macOS のアプリとして破綻していた。
///   `show_viewport_immediate` は `App::ui` と同じ `&mut Ui` を渡してくるので、
///   セッションの描画関数はそのまま使える。
/// ★**主ウィンドウはランチャー(launcher.rs)。** Viewer の窓はどれも同格で、
///   閉じてもアプリは終わらない。ランチャーを閉じたときだけ終わる。
struct App {
    /// 開いている Viewer。デスクトップは1つずつ別の窓、モバイルは高々1つ
    sessions: Vec<Session>,
    /// 新しいウィンドウを作るときに要る素。**起動時の引数を持ち回す。**
    port: u16,
    bind: String,
    subscribe_to: Option<String>,
    no_vsync: bool,
    decay: f32,
    interlace_decay: f32,
    render_state: Option<eframe::egui_wgpu::RenderState>,
    /// 起動時の引数による上書き。窓を開くたびに当てる
    ov: CliOverrides,
    launcher: launcher::Launcher,
    /// ランチャー窓の位置と大きさ(次の起動で戻す。デスクトップだけ)
    launcher_geom: launcher::GeomTracker,
    /// 前面にあって映像を受けている間、OS のスリープを止める(awake.rs)
    awake: awake::KeepAwake,
    /// タッチの身振りの振り分け(モバイル。touch.rs)
    touch: touch::TouchGesture,
    /// アプリ内デモのボード。デモを開いている間だけ動かす(launcher::DEMO_MAC)
    demo: Option<retrocastx_devsim::embed::Embedded>,
    /// 起動したらデモを開く(環境変数 RCX_DEMO=1)。シミュレータはタップを
    /// 自動化できないので、動作確認やスクリーンショットはこれで開く
    demo_at_start: bool,
}

/// Viewer の窓の識別子(番号ごと)
fn session_viewport(slot: u32) -> egui::ViewportId {
    egui::ViewportId::from_hash_of(("retrocastx-session", slot))
}

impl App {
    /// Viewer を1つ足す。`mac` が None なら接続先は設定のまま(`--no-subscribe` 用)
    fn add_session(&mut self, ctx: &egui::Context, id: u32, mac: Option<[u8; 6]>) {
        let mut cfg = settings::Settings::load_slot(id);
        if let Some(m) = mac {
            // 新しくこのボードに割り当てた番号なら、見た目の好みを揃える
            launcher::inherit_look(id, m, &mut cfg);
            cfg.board_sel = settings::BoardSel::Mac(m);
        }
        // モバイルの「ボードのIP」は一覧の欄が正(番号ごとに入れ直させない)
        if MOBILE {
            cfg.board_ip = self.launcher.board_ip.clone();
        }
        self.ov.apply(&mut cfg);
        let audio = audio_opts(&cfg, &self.ov);
        let mut s = Session::new(
            id, ctx, self.render_state.clone(), self.port, self.subscribe_to.clone(), mac,
            self.bind.clone(), self.no_vsync, self.decay, self.interlace_decay, audio, cfg, None,
        );
        // ★**キー横取りは1つだけ。** AppKit のイベント監視をウィンドウの数だけ
        //   仕掛けると同じキーが何度も実機へ飛ぶ。最初に開いた窓が持つ
        if !self.sessions.iter().any(|s| s.keytap.is_some()) {
            s.keytap = Some(keytap::KeyTap::install(ctx));
        }
        // デモのボードは 127.0.0.1 の空きポートにいる。ブロードキャストでは
        // 見つからないので、そこを宛先に足す(「ボードのIP」の代わり)
        if mac == Some(launcher::DEMO_MAC) {
            if let Some(d) = &self.demo {
                *s.shared.extra_dest.lock().unwrap() = Some(d.addr.to_string());
            }
        }
        // 番号の設定ファイルに接続先を残す(次にこのボードを開く番号になる)
        s.mark_settings_dirty();
        self.sessions.push(s);
    }

    /// ボードの Viewer を開く。開いていれば前に出す。
    fn open_board(&mut self, ctx: &egui::Context, mac: [u8; 6], slot: Option<u32>) {
        let want = settings::BoardSel::Mac(mac);
        if let Some(s) = self.sessions.iter().find(|s| s.board_sel == want) {
            if !MOBILE {
                ctx.send_viewport_cmd_to(session_viewport(s.slot_id), egui::ViewportCommand::Focus);
            }
            return;
        }
        // モバイルは窓が1枚。一覧が見えている時点で前の Viewer は閉じている
        if MOBILE && !self.sessions.is_empty() {
            return;
        }
        let in_use: Vec<u32> = self.sessions.iter().map(|s| s.slot_id).collect();
        let id = slot
            .filter(|i| !in_use.contains(i))
            .or_else(|| launcher::slot_for(mac, &in_use));
        let Some(id) = id else {
            eprintln!("ウィンドウはすでに {} 個開いています(上限)", claim::MAX_SLOTS);
            return;
        };
        self.add_session(ctx, id, Some(mac));
    }

    /// 前回いっしょに開いていたボードの窓を開き直す。
    fn restore_windows(&mut self, ctx: &egui::Context) {
        for (id, mac) in launcher::boards_to_restore() {
            eprintln!("ウィンドウ #{id} を復元します({})", claim::mac_string(&mac));
            self.open_board(ctx, mac, Some(id));
        }
    }

    /// 窓を閉じる。設定を書いてから、GPU テクスチャ(フレーム1枚ぶん)を捨てる
    fn close_sessions(&mut self, ctx: &egui::Context, closed: &[u32]) {
        if closed.is_empty() {
            return;
        }
        let rs = self.render_state.clone();
        self.sessions.retain_mut(|s| {
            if !closed.contains(&s.slot_id) {
                return true;
            }
            s.on_close();
            if let Some(rs) = rs.as_ref() {
                if let Some(m) = rs.renderer.write().callback_resources.get_mut::<render::Blits>() {
                    m.remove(s.slot_id);
                }
            }
            false
        });
        // デモを閉じたらダミーも止める(信号を作り続けると電池を食う)
        let demo_open = self.sessions.iter()
            .any(|s| s.board_sel == settings::BoardSel::Mac(launcher::DEMO_MAC));
        if !demo_open {
            self.demo = None;
        }
        // キー横取りを持っていた窓が閉じたら、残っている窓へ渡す
        if !self.sessions.iter().any(|s| s.keytap.is_some()) {
            if let Some(s) = self.sessions.first_mut() {
                s.keytap = Some(keytap::KeyTap::install(ctx));
            }
        }
    }

    /// ランチャーを描く(デスクトップは主ウィンドウ、モバイルは Viewer が無いとき)
    fn launcher_ui(&mut self, root: &mut egui::Ui) {
        let here: std::collections::HashSet<[u8; 6]> = self
            .sessions
            .iter()
            .filter_map(|s| match s.board_sel {
                settings::BoardSel::Mac(m) => Some(m),
                _ => s.claimed(),
            })
            .collect();
        let ctx = root.ctx().clone();
        if MOBILE {
            safe_area_spacers(root);
        }
        let out = egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(root.visuals().panel_fill))
            .show(root, |ui| self.launcher.ui(ui, &here))
            .inner;
        if out.ip_changed {
            *self.launcher.disc.extra_dest.lock().unwrap() = valid_ipv4(&self.launcher.board_ip);
            // ★**0番の設定に残す。** モバイルの Viewer は 0番で開くので、そちらの
            //   「ボードのIP」と同じ欄になる
            let mut cfg = settings::Settings::load_slot(0);
            cfg.board_ip = self.launcher.board_ip.clone();
            cfg.save_slot(0);
        }
        if let Some(m) = out.open {
            self.open_board(&ctx, m, None);
        }
        if out.open_demo || std::mem::take(&mut self.demo_at_start) {
            if self.demo.is_none() {
                match retrocastx_devsim::embed::Embedded::start(launcher::DEMO_NAME, launcher::DEMO_MAC) {
                    Ok(d) => {
                        eprintln!("デモのボードを {} で動かします", d.addr);
                        self.demo = Some(d);
                    }
                    Err(e) => eprintln!("デモのボードを動かせません: {e}"),
                }
            }
            if self.demo.is_some() {
                self.open_board(&ctx, launcher::DEMO_MAC, None);
            }
        }
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        // スクロールのつもりの縦スワイプがスライダーを動かさないよう、egui に
        // 渡す前に身振りを決める
        if MOBILE {
            self.touch.filter(&mut raw_input.events, raw_input.time.unwrap_or_default());
            #[cfg(target_os = "ios")]
            soft_keyboard::fix_events(&mut raw_input.events);
            // 慣性で滑っている間は、指が離れていても描き続けて進める
            if self.touch.flinging() {
                ctx.request_repaint();
            }
            // ★**パネルは「戻る」の身振りで閉じる。** iOS は左端からのエッジ
            //   スワイプ(touch.rs が判定)、Android は「戻る」(ジェスチャー
            //   ナビゲーションの左端スワイプも OS が「戻る」キーにして渡してくる)。
            //   パネルが閉じているときの「戻る」は何もしない(アプリは閉じない)
            let back = raw_input.events.iter().any(|e| {
                matches!(e, egui::Event::Key { key: egui::Key::BrowserBack, pressed: true, .. })
            });
            if self.touch.take_edge_swipe() || back {
                // モバイルは窓が1枚なので、最初のセッションのパネル
                if let Some(s) = self.sessions.first_mut().filter(|s| s.show_panel) {
                    s.show_panel = false;
                    s.mark_settings_dirty();
                    ctx.request_repaint();
                }
            }
        }
    }

    fn on_exit(&mut self) {
        for s in &mut self.sessions {
            s.on_close();
        }
        self.launcher_geom.flush();
        audio_dump::finish();
    }

    /// ★**窓が全部隠れている間も Viewer の窓を出し続ける。** eframe は主ウィンドウと
    ///   その子の窓がどれも見えていない(最小化か occluded)周には `ui` を呼ばず、
    ///   `logic` だけを呼ぶ。egui はその周に `show_viewport_immediate` されなかった
    ///   子の窓を**捨てる**ので、Space を切り替えて全部が隠れた瞬間に Viewer の窓が
    ///   閉じられ、次に描いたときに**今いる Space へ既定の大きさで**作り直されていた
    ///   (位置と大きさは初回しか指定しないため。`viewport_shown`)。
    ///   隠れている周はここで同じ窓を出す(`keep_session_windows`)。
    ///
    /// ★**隠れている周に Viewer の UI を回さない。** 描画先が隠れていると wgpu は
    ///   取得を断って(Occluded)すぐ戻るので vsync で待たない。そこで UI が出す
    ///   「8ms 後にまた描け」が待たれずにすぐ次の周を呼び、**毎秒 1900 周**回って
    ///   音が途切れた(実測)。窓を捨てさせないだけなら中身は要らない。
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if MOBILE || self.sessions.is_empty() {
            return;
        }
        // eframe が `ui` を飛ばす条件(is_viewport_or_descendant_visible)と同じ。
        // 見えるかどうか分からない窓は見えているとみなす
        let any_visible = ctx.input(|i| {
            i.raw.viewports.is_empty()
                || i.raw.viewports.values().any(|v| v.visible().unwrap_or(true))
        });
        if !any_visible {
            self.keep_session_windows(ctx);
            #[cfg(any(target_os = "macos", windows))]
            self.keep_recording(ctx);
        }
    }

    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = root.ctx().clone();
        if MOBILE {
            // どれかの窓が前面にあり、その窓が映像を受けているか(スリープ抑止の条件)
            let mut playing_in_front = false;
            // ★**モバイルは窓が1枚。** Viewer を開いている間はそれを、閉じたら一覧を出す
            if let Some(s) = self.sessions.first_mut() {
                playing_in_front |= ctx.input(|i| i.focused) && s.receiving_video();
                s.only_window = true;
                s.ui(root);
            } else {
                self.launcher_ui(root);
            }
            self.finish_pass(&ctx, playing_in_front, Vec::new(), None);
        } else {
            // ここの ctx.input は主ウィンドウ(ランチャー)のもの
            let (inner, outer) = ctx.input(|i| (i.viewport().inner_rect, i.viewport().outer_rect));
            self.launcher_geom.observe(inner, outer);
            self.launcher_ui(root);
            self.session_windows(&ctx);
        }
    }
}

impl App {
    /// 窓が全部隠れている周に、Viewer の窓(と配信窓)を egui に捨てさせないよう
    /// 出しておく。中身は描かず、再描画も頼まない(`logic` 参照)。
    fn keep_session_windows(&mut self, ctx: &egui::Context) {
        let mut closed: Vec<u32> = Vec::new();
        for s in self.sessions.iter_mut() {
            let builder = egui::ViewportBuilder::default().with_title(s.window_title());
            ctx.show_viewport_immediate(session_viewport(s.slot_id), builder, |ui, _class| {
                if ui.ctx().input(|i| i.viewport().close_requested()) {
                    closed.push(s.slot_id);
                    return;
                }
                s.keep_clean_output(ui.ctx());
            });
        }
        self.finish_pass(ctx, false, closed, None);
    }

    /// デスクトップの Viewer の窓を出す(`ui` から)。
    fn session_windows(&mut self, ctx: &egui::Context) {
        // どれかの窓が前面にあり、その窓が映像を受けているか(スリープ抑止の条件)
        let mut playing_in_front = false;
        let mut closed: Vec<u32> = Vec::new();
        let only_window = self.sessions.len() == 1;
        let mut lowlat: Option<Vec<String>> = None;
        {
            // Viewer の窓。**ここで &mut Ui が降ってくる**ので、どの窓も同じ描画関数
            for s in self.sessions.iter_mut() {
                let mut builder = egui::ViewportBuilder::default().with_title(s.window_title());
                if !s.viewport_shown {
                    // 初回だけ前回の位置と大きさを指定する。以後は触らない
                    builder = builder.with_inner_size(s.window_size);
                    if let Some(p) = s.window_pos {
                        builder = builder.with_position(p);
                    }
                    if let Some(icon) = appicon::egui_icon() {
                        builder = builder.with_icon(icon);
                    }
                    s.viewport_shown = true;
                }
                ctx.show_viewport_immediate(session_viewport(s.slot_id), builder, |ui, _class| {
                    if ui.ctx().input(|i| i.viewport().close_requested()) {
                        closed.push(s.slot_id);
                        return;
                    }
                    // MimicX へのキー転送。フォーカスはこの窓のものを見る
                    if s.keytap.is_some() {
                        let raw = ui.ctx().input(|i| i.raw.clone());
                        s.remote_step(ui.ctx(), &raw);
                    }
                    playing_in_front |= ui.ctx().input(|i| i.focused) && s.receiving_video();
                    // 低遅延全画面をこの窓のモニタに開くため、窓の中心を覚えておく
                    s.monitor_at = ui.ctx().input(|i| {
                        let r = i.viewport().outer_rect.or(i.viewport().inner_rect)?;
                        let native = i.viewport().native_pixels_per_point?;
                        Some(fullscreen::desktop_point(r, i.pixels_per_point(), native))
                    });
                    s.only_window = only_window;
                    s.ui(ui);
                });
                // 低遅延全画面はアプリを起動し直すので、録画が途中で切れる
                #[cfg(any(target_os = "macos", windows))]
                if s.recording.is_some() && std::mem::take(&mut s.want_lowlat_fs) {
                    s.toasts.notice("録画中は低遅延全画面に切り替えられません");
                }
                if std::mem::take(&mut s.want_lowlat_fs) && only_window {
                    let mac = *s.shared.claimed.lock().unwrap();
                    // ★**番号を渡す。** 全画面は管面や音量をその番号の設定から読む
                    let mut extra = vec!["--fullscreen".to_string(), "--return-window".to_string(),
                                         "--slot".to_string(), s.slot_id.to_string()];
                    if s.fs_vsync {
                        extra.push("--vsync".into());
                    }
                    if s.photo_lat.active_high {
                        extra.push("--photo-lat-high".into());
                    }
                    // 計測中なら止めてから移る。切り替えのあいだの点滅を測らない
                    // (全画面に入ってから ⌘L で始め直す)
                    if s.photo_lat.running() {
                        s.photo_lat.stop(&s.shared);
                        photo_lat::flush(&s.shared, std::time::Duration::from_millis(300));
                    }
                    if let Some((x, y)) = s.monitor_at {
                        extra.push("--monitor-at".into());
                        extra.push(format!("{x},{y}"));
                    }
                    if let Some(m) = mac {
                        extra.push("--mac".into());
                        extra.push(format_mac(&m));
                    }
                    // 設定(vsync の選択を含む)を書いてから渡す
                    s.on_close();
                    lowlat = Some(extra);
                }
            }
        }
        self.finish_pass(ctx, playing_in_front, closed, lowlat);
    }

    /// 窓を出し終えたあとの後始末(スリープ抑止・閉じた窓・低遅延全画面への移行)
    fn finish_pass(&mut self, ctx: &egui::Context, playing_in_front: bool,
                   mut closed: Vec<u32>, lowlat: Option<Vec<String>>) {
        // 録画中は裏に回っていても眠らせない
        #[cfg(any(target_os = "macos", windows))]
        let playing_in_front = playing_in_front
            || self.sessions.iter().any(|s| s.recording.is_some() && s.receiving_video());
        self.awake.set(playing_in_front);
        for s in &mut self.sessions {
            // モバイルの「一覧へ」
            if std::mem::take(&mut s.want_close) {
                closed.push(s.slot_id);
            }
            // デスクトップの「ボード一覧」/ ⌘N
            if std::mem::take(&mut s.want_launcher) {
                ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Focus);
            }
        }
        self.close_sessions(ctx, &closed);
        if let Some(extra) = lowlat {
            if relaunch(&extra) {
                ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
            }
        }
    }
}

impl Session {
    /// 終了時にも保存する(遅延書込の待ち時間中に閉じても取りこぼさない)
    fn on_close(&mut self) {
        // 録画中なら、残りを書いてファイルを閉じるまで待つ
        #[cfg(any(target_os = "macos", windows))]
        self.finish_recording();
        if self.dot_scanning() { self.cancel_scan(); }
        self.cancel_gain();
        // 押しっぱなしのキーを実機に残さない。ここで送らないと操作不能になる
        self.remote.set_enabled(false);
        // 遅延を無視して即座に書く
        self.settings_dirty = Some(std::time::Instant::now() - std::time::Duration::from_secs(1));
        self.flush_settings();
    }

    /// UI に依存しない毎フレームの処理。フレームの受け取り、受信スレッドへの設定、
    /// 入力設定・帯域・モードの追従、簡易スキャンの進行、設定の保存。
    ///
    /// ★**低遅延全画面からも呼ぶ(fullscreen.rs)。** 全画面は別のプロセスで UI を
    ///   持たないが、モードの追従と簡易スキャンはウィンドウと同じものを使う。以前は
    ///   全画面が自前で幾何だけを作っていて、全画面の中でモードが変わると PLL・位相が
    ///   前のモードのまま、管面も機種の初期値を引かずに右下へ寄り、S キーの簡易スキャンも
    ///   無かった(2026-12-06)。ここへ足すものは UI(egui の入力・描画)に触らないこと
    fn tick(&mut self, ctx: &egui::Context) {
        // ドット復元の係数を受信スレッドへ渡す(組立時に生のADCコードへ掛ける)。
        // 毎フレームの store は Relaxed で十分に安い。
        let pll = self.dot_pll();
        let dots = self.dot_settings(pll);
        // Normal PLL scans must see the original image, independent of restoration.
        let raw_scan = self.auto.is_some() && !self.dot_scanning();
        let code = if !raw_scan && pll > 0 && pll % 2 == 0 && pll % dots.mode.stride() as u32 == 0
            && matches!(self.input_port, profiles::Port::Rgb21 | profiles::Port::Rgb15) {
            dots.mode.code(dots.phase)
        } else { 0 };
        *self.shared.tail.lock().unwrap() = (dots.tail_enabled && code != 0 && self.auto.is_none()).then_some(dots.tail);
        self.shared.dot_code.store(code, std::sync::atomic::Ordering::Relaxed);
        self.shared.native_correction.store(if raw_scan || !dots.native_enabled || dots.mode != dots::Mode::Off { 0 } else { dots.inverse | (dots.native_right << 16) }, std::sync::atomic::Ordering::Relaxed);
        // スキャンは復元していない絵で測る
        self.shared.dots512.store(self.auto.is_none() && self.dots512_applies(),
            std::sync::atomic::Ordering::Relaxed);
        self.shared.comb3d.store(self.ntsc_comb3d, std::sync::atomic::Ordering::Relaxed);
        self.shared.deint.store(self.deint_mode.to_u8(), std::sync::atomic::Ordering::Relaxed);
        // ラインごとの表示は計測帯に描くので、計測帯があるときだけ内訳を作らせる
        self.shared.deint_debug.store(
            self.deint_show_rows && self.letterbox == letterbox::Style::Ruler,
            std::sync::atomic::Ordering::Relaxed,
        );
        self.shared.deint_tint.store(self.deint_tint, std::sync::atomic::Ordering::Relaxed);
        // コンポーネントなら RGB888 の3チャンネルを Pr/Y/Pb として RGB に直させる
        self.shared.ycbcr.store(
            self.regs_profile().is_some_and(|p| p.ycbcr),
            std::sync::atomic::Ordering::Relaxed,
        );
        // デジタルRGB は機種の色の方式(8色 / RGBI / PC-6001 系)で RGBI4 を展開させる
        self.shared.palette.store(self.palette().to_u8(), std::sync::atomic::Ordering::Relaxed);
        let t_tex = std::time::Instant::now();
        self.refresh_texture(&ctx);
        self.pace.note_upload(t_tex.elapsed());
        // ★**何も触っていなくても定期的に保存する。** 保存されるのは「最後に
        //   使っていた時刻」で、これが復元の判断材料になる。変更時だけ書いて
        //   いると、開いたまま放置したウィンドウが復元されなくなる。
        if self.settings_beat.map_or(true, |t: std::time::Instant| {
            t.elapsed() >= std::time::Duration::from_secs(20)
        }) {
            self.settings_beat = Some(std::time::Instant::now());
            self.mark_settings_dirty();
        }
        // 変更があれば少し待って1回だけ保存する(スライダー操作中の連続書込を避ける)
        self.flush_settings();
        // ★パネルの外に置く。Tab で隠していても全画面でも、電源を入れ直したあとに
        //   入力設定が入り直さないと「選んであるのに映らない」ままになる。
        //   ボードを替えたなら、先にそのボードの端子と機種へ替えておく
        let live_histogram = self.gain_sweep.open && self.gain_sweep.tab == gain_hist::Tab::Adjust
            && matches!(self.input_port, profiles::Port::Rgb21 | profiles::Port::Rgb15);
        // Consume the request even when the loupe or histogram also needs raw frames.
        let tail_capture = std::mem::take(&mut self.tail_trial.capture);
        self.shared.loupe_enabled.store(self.loupe.enabled || live_histogram || tail_capture, Ordering::Relaxed);
        self.follow_board_input();
        self.apply_input_regs_on_connect();
        // 間引きはこの Viewer の設定。掴んだボードへ書く(パネルの外。隠していても効く)
        self.apply_frame_skip();
        self.watch_auto_skip();
        // コンポーネントは送出範囲を固定して1ラインを1パケットに収める
        self.apply_send_window();
        self.apply_video_src();
        // 同じくパネルの外。端子ごとの割り当てと機種(またはボードの入力系統)から
        // 鳴らす系統を決める
        self.update_auto_audio();
        // 端子ボタンの信号表示と機種の推定に使う。パネルを開いた瞬間に分かっているように
        self.watch_signal();
        self.track_mode_switch();
        // ★**帯域・モードの追従もパネルの外。** 以前は Tune 欄を描くときに
        //   呼んでいたので、パネルを隠したまま起動すると mon_key が 0 のままで、
        //   コンポジットの管面が NTSC の形にならなかった(レイアウトはドット比の
        //   横長、シェーダは 4:3 で、iOS で絵が中央に小さく出た)。帯域ごとの
        //   PLL/位相の復元も、S キーで始めた簡易スキャンの進行も止まっていた
        self.auto_step();
        self.scan_after_switch();
        self.follow_band();
        self.hold_dots512_pll();
        self.autofit_tick();
        self.follow_mode();
        self.sync_tune_from_board();
        self.tick_gain(ctx);
        #[cfg(any(target_os = "macos", windows))]
        self.tick_recording();
    }

    fn ui(&mut self, root: &mut egui::Ui) {
        let t_ui = std::time::Instant::now();
        let ctx = root.ctx().clone();
        self.tick(&ctx);
        self.poll_file_dialog(&ctx);
        // ウィンドウ内寸を覚えておき、次回起動時に復元する
        let (inner, outer) = ctx.input(|i| (i.viewport().inner_rect, i.viewport().outer_rect));
        // モバイルの窓は画面そのものなので覚えない(上の run_gui のコメント)
        if let Some(r) = inner.filter(|_| !MOBILE) {
            let sz = r.size();
            if (sz - self.window_size).length() > 1.0 {
                self.window_size = sz;
                self.mark_settings_dirty();
            }
        }
        // ★**位置は外枠(`outer_rect`)で覚える。** `with_position` が指すのは
        //   外枠なので、内枠(`inner_rect`)を渡すと**毎回タイトルバーの高さだけ
        //   下へずれる**。ウィンドウが画面の下へ歩いていって張り付いた。
        if let Some(r) = outer.or(inner).filter(|_| !MOBILE) {
            if self.window_pos.map_or(true, |p| (r.min - p).length() > 1.0) {
                self.window_pos = Some(r.min);
                self.mark_settings_dirty();
            }
        }

        // Tab で操作パネルを出し入れする。隠すと戻すUIが無くなるので、
        // キーだけは常に効くようにしておく(テキスト入力中は除く)。
        // パネルは管面の上に重なるだけなので、出し入れしても管面もウィンドウも
        // 大きさは変わらない。
        //
        // MimicX への転送中はここへ来ない。raw_input_hook が先にイベントを
        // 取り除いているので、Tab も B も X68000 のキーとして送られる
        // (⌘+Shift+ESC で転送を切れば元に戻る)。
        // ⌘N(Windows/Linux は Ctrl+N)でランチャーを前に出す。別のボードは
        // そこから開く(窓の中ではボードを替えない)
        if !MOBILE && root.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::N)) {
            self.want_launcher = true;
        }
        // ⌘W で自分を閉じる(macOS の作法。⌘Q はアプリ全体)
        if root.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::W)) {
            root.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // ⌘F で低遅延全画面へ(全画面の中の ⌘F / ESC で戻る)。ボタンと同じく、
        // ウィンドウが1枚のときだけ(全部を閉じて起動し直すため)
        if !MOBILE && root.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F))
            && self.only_window
        {
            self.want_lowlat_fs = true;
        }
        // ⌘L で表示遅延の計測を開始/停止(低遅延全画面でも同じキー)
        if root.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::L)) {
            let (caps, pixfmt, _) = self.photo_lat_inputs();
            self.photo_lat.toggle(&self.shared, caps, pixfmt);
        }
        if root.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Tab)) {
            self.show_panel = !self.show_panel;
            self.mark_settings_dirty();
        }
        // B で筐体の枠を出し入れする。プルダウンの選択は保つので、機種を選び直さずに
        // 「枠あり/なし」を見比べられる。
        if root.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::B)) {
            self.bezel_off = !self.bezel_off;
            self.mark_settings_dirty();
        }
        self.fit_shortcut(root.ctx());
        // S で簡易スキャン。モードが変わるたびに走らせるものなので、パネルを
        // 開かずに叩けるようにする。実行中は無視する(中止はボタンから)。
        //
        // ★**入力欄にフォーカスがあるときは拾わない。** 数値欄に "s" を打った
        //   だけでスキャンが始まると事故になる(Tab/B は従来どおりの挙動)。
        {
            let typing = root.memory(|m| m.focused().is_some());
            if !typing
                && root.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::S))
                && self.auto.is_none()
            {
                self.auto_start_quick();
            }
        }
        if MOBILE {
            safe_area_spacers(root);
        }
        // 映像の領域(安全領域の内側)。モバイルの「切断」「設定」をこの隅に置く
        let video_area = root.available_rect_before_wrap();
        // ★**操作パネルは管面の上に重ねる。** 以前は右パネルとして管面の領域を
        //   押しのけていたので、出し入れするたびに管面の大きさが変わり、それに
        //   ウィンドウを合わせ直すと窓が縮んでいった。ウィンドウの大きさは
        //   ユーザーが決めたものから動かさず、管面はその中に最大で収め、パネルは
        //   サイドメニューとして上に被せる。
        //
        // ★**狭い画面(スマホの縦持ち)ではパネルを画面幅いっぱいにする。** 横に
        //   並べるとパネルが画面からはみ出し、映像も切手大に潰れる。映像とは
        //   切り替えて見る(先頭の「映像に戻る」、映像のタップで行き来する)。
        let panel_full = MOBILE && self.show_panel && root.available_width() < 720.0;
        // パネルの左端。管面がここにかかるなら、避けられる範囲で管面を左へ寄せる
        let mut panel_left: Option<f32> = None;
        if self.show_panel {
        // モバイルの安全領域(safe_area_spacers が取った残り)の内側に置く
        let screen = root.available_rect_before_wrap();
        let w = if panel_full { screen.width() } else { PANEL_WIDTH.min(screen.width()) };
        panel_left = Some(screen.right() - w);
        egui::Area::new(egui::Id::new("info"))
            .order(egui::Order::Middle)
            .fixed_pos(egui::pos2(screen.right() - w, screen.top()))
            .show(&ctx, |ui| {
            // 地はうっすら透かす。管面に重ねているので、裏の映像が見えている方が
            // 「押しのけていない」ことが分かり、調整の結果もパネル越しに追える
            let frame = egui::Frame::side_top_panel(ui.style())
                .fill(ui.visuals().panel_fill.gamma_multiply(PANEL_OPACITY))
                // 影は付けない。地が透けるので、裏に敷いた影まで透けて全体が暗く濁る
                .stroke(ui.visuals().widgets.noninteractive.bg_stroke);
            let inner = egui::vec2(w, screen.height()) - frame.total_margin().sum();
            frame.show(ui, |ui| {
            ui.set_min_size(inner);
            ui.set_max_size(inner);
            // ★**横にはスクロールさせない。** 以前は全幅(縦持ちのスマホ)のときに
            //   横スクロールも付けていた。右パネルだったころは、画面幅より広い行が
            //   パネルを押し広げ、左端が画面の外へ消えたため。いまのパネルは幅を
            //   固定して重ねているので押し広げられず、横スクロールは指の縦の動きの
            //   わずかな横ずれで左右に揺れるだけだった(iPhone / Pixel)。広い行は
            //   パネルの幅で折り返す。縦スクロールはページ本体だけ(`panel_ui`)
            self.panel_ui(ui);
            });
        });
        }   // if self.show_panel

        // 管面の外(余白)は letterbox が描く。管面の中は実CRTと同じで、掃引が
        // 届かない場所・信号が無いときは黒。余白まで黒にすると両者の区別が
        // つかないので、余白には別の地を敷く。
        let central = egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(egui::Color32::BLACK))
            .show(root, |ui| {
                // パネルが全幅のときは何も置かない。待機表示の文字ぶんでも幅を
                // 取ると、その分だけパネルの左端に重なって隠す
                if panel_full {
                    return;
                }
                // 映像が無くても枠は描く。実機のCRTは映像が無くても筐体があるので、
                // 待機中に枠だけ消えるのは不自然。開口部は黒にして待機表示を中に出す。
                let has_video = self.frame_size.0 > 0;
                let avail = ui.available_size();
                let (area, _r) = ui.allocate_exact_size(avail, egui::Sense::hover());
                // 実際のCRTと同じ考え方で、ドット数ではなく管面の形が表示を決める。
                // 枠なしの形はシェーダと同じ計算(shown_tube_aspect)で決める
                let bez = self.active_bezel();
                // 枠ありなら管面の形は開口部が決める。枠は実在モニタの寸法なので、
                // tube_aspect(4:3など)ではなく開口部の比に従うのが筋。
                // 映像が無く管面の比も「そのまま」なら形が決まらないので 4:3 で待つ。
                let aspect = match bez {
                    Some(b) => b.screen_aspect(),
                    None if self.tube_aspect_eff() > 0.0 || has_video => self.shown_tube_aspect(),
                    None => 4.0 / 3.0,
                };
                let disp = if self.rotate % 2 == 1 {
                    egui::vec2(1.0, aspect)
                } else {
                    egui::vec2(aspect, 1.0)
                };
                // hole: 余白を描かない範囲(枠ありなら枠全体) / tube: 管面
                let (hole, tube) = match bez {
                    // --- 枠なし: 管面を領域いっぱいに ---
                    None => {
                        let fit = (avail.x / disp.x).min(avail.y / disp.y);
                        let size = disp * fit;
                        let t = egui::Rect::from_center_size(area.center(), size);
                        (t, t)
                    }
                    // --- 枠あり: 枠全体を領域に収め、その中の開口部に管面を置く ---
                    Some(b) => {
                        let outer = egui::vec2(b.outer_aspect(), 1.0);
                        let fit = (avail.x / outer.x).min(avail.y / outer.y);
                        let bsize = outer * fit;
                        // 枠のテクスチャを必要な幅で用意する。幅が変わったら作り直す
                        // (拡大されたSVGがぼけないように)。ラスタライズは重いので
                        // 幅は64px刻みに丸めて、リサイズ中に作り直し続けないようにする。
                        let ppp = ui.ctx().pixels_per_point();
                        let want_w = (((bsize.x * ppp) as u32).max(64) + 63) / 64 * 64;
                        let stale = self
                            .bezel_tex
                            .as_ref()
                            .map_or(true, |(_, w)| *w != want_w);
                        if stale {
                            if let Some((rgba, w, h)) = b.rasterize(want_w) {
                                let img = egui::ColorImage::from_rgba_unmultiplied(
                                    [w as usize, h as usize], &rgba);
                                let tex = ui.ctx().load_texture(
                                    "bezel", img, egui::TextureOptions::LINEAR);
                                self.bezel_tex = Some((tex, want_w));
                            }
                        }
                        // 枠を領域の中央に置く
                        let brect = egui::Rect::from_center_size(area.center(), bsize);
                        // 開口部を枠の座標から実座標へ写す
                        let sx = bsize.x / b.view.0;
                        let sy = bsize.y / b.view.1;
                        let srect = egui::Rect::from_min_size(
                            brect.min + egui::vec2(b.screen[0] * sx, b.screen[1] * sy),
                            egui::vec2(b.screen[2] * sx, b.screen[3] * sy),
                        );
                        (brect, srect)
                    }
                };
                // ★**パネルを開いているときは、管面をパネルの左に寄せる。**
                //   パネルは重ねて出すので、管面が窓の中央のままだとパネルの2倍の
                //   幅を広げないと隙間が空かない。パネルと並べる余裕が無ければ窓の左端に
                //   付け(隠れる幅を極力減らす)、余裕があれば窓からパネルを除いた
                //   残りの中央に置く(geometry::panel_dodge)。
                //   目盛りは管面の外に打つので、その帯も含めて測る。
                let (hole, tube) = match panel_left {
                    Some(pl) => {
                        let side = if bez.is_none() && self.letterbox == letterbox::Style::Ruler {
                            letterbox::RULER_SIDE
                        } else {
                            0.0
                        };
                        let dx = geometry::panel_dodge(area.min.x, hole.min.x - side,
                                                       hole.max.x + side, pl);
                        let d = egui::vec2(dx, 0.0);
                        (hole.translate(d), tube.translate(d))
                    }
                    None => (hole, tube),
                };
                // 無信号の端子から届いたフレームは描かない(`no_signal`)。
                // 管面の形は最後の絵のまま残し、待機表示と同じく中に状態を出す
                let no_signal = has_video && self.no_signal();
                let shown = has_video && !no_signal;
                // 余白。枠ありなら目盛りは枠に重なるので打たない
                let info = self.letterbox_info(area, tube, shown,
                                               ui.ctx().pixels_per_point());
                letterbox::paint(ui.painter(), area, hole, bez.is_none().then_some(tube),
                                 self.letterbox, &info);
                // 管面 → 枠。枠は開口部が抜けているので後から重ねる。
                // 前面を離れているあいだは映像を止めているので黒(lifecycle.rs)
                // ★**取り込みの無い端子(デジタルRGB)では前の端子の絵を出さない。**
                //   TVP は前の系統を見続けているので、そのまま描くと「入力4 を
                //   選んだのに X68000 が映っている」ことになる
                if shown && !lifecycle::paused() && !self.standby() {
                    self.paint_tube(ui, tube);
                } else {
                    ui.painter().rect_filled(tube, 0.0, egui::Color32::BLACK);
                }
                if self.standby() {
                    ui.painter().text(
                        tube.center(),
                        egui::Align2::CENTER_CENTER,
                        format!("入力{} {} {}\n待機中(映像の取り込みは未対応)",
                                self.input_port.number(), self.input_port.jack(),
                                self.profile_label(&self.source_profile)),
                        egui::FontId::proportional(16.0),
                        egui::Color32::from_gray(150),
                    );
                }
                if no_signal {
                    ui.painter().text(
                        tube.center(),
                        egui::Align2::CENTER_CENTER,
                        format!("入力{} {}\n信号がありません",
                                self.input_port.number(), self.input_port.jack()),
                        egui::FontId::proportional(16.0),
                        egui::Color32::from_gray(150),
                    );
                }
                if bez.is_some() {
                    if let Some((tex, _)) = self.bezel_tex.as_ref() {
                        ui.painter().image(
                            tex.id(), hole,
                            egui::Rect::from_min_max(egui::pos2(0.0, 0.0),
                                                     egui::pos2(1.0, 1.0)),
                            egui::Color32::WHITE,
                        );
                    }
                }
                if shown && !self.mode_switch.blanking() && !lifecycle::paused() && !self.standby() {
                    let params = self.render_params();
                    self.loupe.paint(ui, tube, panel_left, params, self.gain_run.is_some());
                }
                if !has_video {
                    ui.painter().text(
                        tube.center(), egui::Align2::CENTER_CENTER,
                        "waiting for stream...",
                        egui::FontId::proportional(14.0),
                        egui::Color32::from_gray(90));
                }
            });
        // モバイルには Tab キーが無いので、映像のタップでパネルを出し入れする。
        // 中央に押せる部品は無い(映像と枠を描くだけ)ので、タップを横取りしても困らない
        if MOBILE && !self.loupe.enabled && central.response.interact(egui::Sense::click()).clicked() {
            self.show_panel = !self.show_panel;
            self.mark_settings_dirty();
        }
        // 映像が見えているときだけ(パネルが全幅のときは映像が隠れている)
        if MOBILE && !panel_full {
            self.mobile_video_buttons(&ctx, video_area);
        }

        self.remote_badge(&ctx);
        self.link_overlay(&ctx);
        self.toasts.show(&ctx);
        self.netcheck_poll();
        self.netcheck_modal(&ctx);
        self.netcheck_restart_modal(&ctx);
        self.clean_output(&ctx);
        self.jumbo_notice();
        self.timing_window(&ctx);
        self.tube_adjust_window(&ctx);
        self.tail_window(&ctx);
        self.histogram_window(&ctx);

        // ★**映像が来ている間は連続で描画する。**
        //
        //   以前は受信側が1フレームごとに request_repaint() を呼ぶだけだったので、
        //   描画レートがフレーム到着レート(59.8Hz)に一致していた。**同じレートで
        //   取りに行くと、到着の揺らぎで必ず衝突して取りこぼす。** 実測:
        //
        //       描画  60.0Hz → 新フレーム間隔 52.6〜53.9Hz(8%落とす)
        //       描画 119.8Hz → 新フレーム間隔 59.5〜59.7Hz(ほぼ全部拾う)
        //
        //   120Hz になっていたのは、マウス操作で入力イベント由来の再描画が増え、
        //   たまたまディスプレイの上限(ProMotion)まで上がったとき。狙って
        //   そうする。ディスプレイの refresh より速くは回らないので上限は勝手に
        //   決まるし、CPUは UI 0.4〜0.8ms なので倍になっても余裕がある。
        //
        //   ★**同期する先が違う。** 揃えるべきは「フレームの到着」ではなく
        //     「表示のタイミング」で、そこは我々が決められない。だから
        //     細かく見に行くしかない。
        if self.shared.mode.lock().unwrap().is_some() {
            // ★**上限を掛ける。** 無制限にすると no-vsync では240Hzまで回り、
            //   CPUだけで 0.33ms × 240 = 1コアの8% を使う(presentも同じ回数)。
            //   必要なのは「到着の揺らぎより細かく見に行く」ことだけで、実測では
            //   120Hz(間隔8.3ms)で 59.5〜59.7Hz が出ていた。8msで頭打ちにする。
            //   vsync有効なら present 側で60Hzに制限されるので、この値は効かない。
            ctx.request_repaint_after(std::time::Duration::from_millis(8));
        } else {
            // 映像が無いときはUI(統計・発見リスト)の更新だけでよい
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
        self.pace.note_ui(t_ui.elapsed());
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}


#[cfg(test)]
mod tests {
    /// ★**行って戻ると元の起動に戻ること。** 全画面の切り替えの引数が残ると、
    ///   戻ったつもりで全画面に入り直す(抜けられなくなる)。`--board` などは残す
    #[test]
    fn relaunch_round_trip_keeps_user_args() {
        let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let orig = v(&["--board", "192.168.10.50", "--mac", "AA:BB:CC:DD:EE:FF"]);
        let to_fs = relaunch_args(orig.clone().into_iter(),
            &v(&["--fullscreen", "--return-window", "--vsync", "--monitor-at", "-960,540",
                 "--mac", "11:22:33:44:55:66"]));
        assert_eq!(to_fs, v(&["--board", "192.168.10.50", "--fullscreen", "--return-window",
                              "--vsync", "--monitor-at", "-960,540",
                              "--mac", "11:22:33:44:55:66"]));
        let back = relaunch_args(to_fs.into_iter(), &v(&["--mac", "11:22:33:44:55:66"]));
        assert_eq!(back, v(&["--board", "192.168.10.50", "--mac", "11:22:33:44:55:66"]));
        assert_eq!(parse_mac(&format_mac(&[0x11, 0x22, 0x33, 0x44, 0x55, 0x66])),
                   [0x11, 0x22, 0x33, 0x44, 0x55, 0x66]);
    }

    use super::*;

    #[test]
    fn fit_shortcut_alternates_only_after_success() {
        let cfg = settings::Settings::default();
        let audio = audio_opts(&cfg, &CliOverrides::default());
        let mut s = Session::new(0, &Default::default(), None, 0, None, None,
            "invalid".into(), false, 1.0, 1.0, audio, cfg, None);
        s.tube_time_based = true;
        s.mon_key = 31;
        *s.shared.mode.lock().unwrap() = Some(protocol::Mode {
            mode_id: 1, pixfmt: 0, mflags: 0, hactive: 640, htotal: 800,
            vactive: 480, vtotal: 525, dotclk_hz: 0, hfreq_mhz_x1000: 0,
            vfreq_mhz_x1000: 0, frame_clocks: 0, frame_lines: 0,
            frame_vsyncs: 0, sys_clk_hz: 0, seq: 0,
        });
        for fill in [geometry::FIT_FILL, 1.0, geometry::FIT_FILL] {
            s.shared.stats.lock().unwrap().span_w = 0;
            let before = s.mon;
            s.toggle_fit();
            assert_eq!(s.mon, before);
            {
                let mut stats = s.shared.stats.lock().unwrap();
                stats.span_w = 640;
                stats.span_h = 960;
            }
            s.toggle_fit();
            assert_eq!(s.mon, geometry::fit_mon_fill(&s.render_params(), fill).unwrap());
        }
    }

    /// 一瞬だけの大きな値は最大に採らず、続いた値だけ採る
    #[test]
    fn a_brief_spike_does_not_become_the_shown_size() {
        let t0 = std::time::Instant::now();
        let at = |ms| t0 + std::time::Duration::from_millis(ms);
        let hold = std::time::Duration::from_millis(1500);
        let mut p = None;
        assert_eq!(grow_max(0, 960, &mut p, at(0), hold), 960);
        assert_eq!(grow_max(960, 1368, &mut p, at(100), hold), 960);
        assert_eq!(grow_max(960, 950, &mut p, at(600), hold), 960);
        assert_eq!(grow_max(960, 1142, &mut p, at(1700), hold), 960);
        assert_eq!(grow_max(960, 1140, &mut p, at(2500), hold), 960);
        assert_eq!(grow_max(960, 1141, &mut p, at(3200), hold), 1140);
    }

    /// MSX の推定は、周辺色や文字の範囲によらず、モードのドット数で出す
    #[test]
    fn msx_estimate_is_the_mode_width() {
        let mut cfg = settings::Settings::default();
        cfg.input_port = profiles::Port::Rgb21;
        let audio = audio_opts(&cfg, &CliOverrides::default());
        let mut s = Session::new(0, &Default::default(), None, 0, None, None,
            "invalid".into(), false, 1.0, 1.0, audio, cfg, None);
        s.source_profile = "msx".into();
        s.tune_pll_divide = 1368;
        s.frame_size = (2048, 524);
        *s.shared.mode.lock().unwrap() = Some(protocol::Mode {
            mode_id: 1, pixfmt: 0, mflags: 0, hactive: 2048, htotal: 1368,
            vactive: 524, vtotal: 262, dotclk_hz: 0, hfreq_mhz_x1000: 15_700_000,
            vfreq_mhz_x1000: 59_922, frame_clocks: 0, frame_lines: 0,
            frame_vsyncs: 0, sys_clk_hz: 0, seq: 0,
        });
        for w in [960, 1140] {
            {
                let mut st = s.shared.stats.lock().unwrap();
                (st.span_w, st.span_h) = (w, 383);
            }
            for (step, want) in [(None, None), (Some(2), Some(512)), (Some(4), Some(256))] {
                s.dot_width.step = step;
                assert_eq!(s.shown_size_est().unwrap().3, want, "{w} {step:?}");
                let label = s.shown_size_label().unwrap();
                match want {
                    Some(d) => assert_eq!(label, format!("{w}×191 ({d}ドットモード)")),
                    None => assert_eq!(label, format!("{w}×191")),
                }
            }
        }
    }

    /// X68000 の 31.5kHz / 568 ラインでは、前に 736 で合わせてあっても 1104 で待つ。
    /// VGA(525 ライン)や、切ってあるときは触らない
    #[test]
    fn x68000_31k_waits_at_1104() {
        for (port_key, vtotal, on, want) in
            [("x68000", 568, true, 1104), ("", 568, true, 1104),
             ("x68000", 525, true, 736), ("x68000", 568, false, 736)]
        {
            let mut cfg = settings::Settings::default();
            cfg.input_port = profiles::Port::Rgb15;
            cfg.dots512 = on;
            let audio = audio_opts(&cfg, &CliOverrides::default());
            let mut s = Session::new(0, &Default::default(), None, 0, None, None,
                "invalid".into(), false, 1.0, 1.0, audio, cfg, None);
            s.source_profile = port_key.into();
            s.pll_key = 31;
            s.tune_pll_divide = 736;
            *s.shared.mode.lock().unwrap() = Some(protocol::Mode {
                mode_id: 1, pixfmt: 0, mflags: 0, hactive: 2048, htotal: 736,
                vactive: 1136, vtotal, dotclk_hz: 0, hfreq_mhz_x1000: 31_500_000,
                vfreq_mhz_x1000: 55_458, frame_clocks: 0, frame_lines: 0,
                frame_vsyncs: 0, sys_clk_hz: 0, seq: 0,
            });
            s.hold_dots512_pll();
            assert_eq!(s.tune_pll_divide, want, "{port_key:?} {vtotal} {on}");
        }
    }

    /// SYSTEM24(24.39kHz・424 ライン)で fH が少し揺れても、推定の答えは変わらない。
    /// 別の信号になったら推定し直す
    #[test]
    fn estimate_does_not_flip_with_fh_jitter() {
        let port = profiles::Port::Rgb15;
        let fhs = [24_391.0, 24_392.5, 24_394.0, 24_396.0, 24_388.0, 24_333.0];
        let raw: std::collections::BTreeSet<_> = fhs.iter()
            .map(|&f| profiles::estimate_vt(port, f, 424).map(|(p, _)| p.key)).collect();
        assert!(raw.len() > 1, "前提: 推定し直すと答えが割れる {raw:?}");
        let mut held = None;
        let first = hold_estimate(&mut held, port, fhs[0], 424).unwrap().key;
        for f in fhs {
            assert_eq!(hold_estimate(&mut held, port, f, 424).map(|p| p.key), Some(first));
        }
        assert_eq!(hold_estimate(&mut held, port, 31_500.0, 568).map(|p| p.key), Some("x68000"));
    }

    /// 31 → 15kHz の切り替わりで、帯域だけ先に変わり、MODE の諸元はまだ前のもの
    /// (フレームと一緒に出るので遅れる)瞬間がある。そこで分周を決めない
    #[test]
    fn band_change_waits_for_the_matching_mode() {
        let mut cfg = settings::Settings::default();
        cfg.input_port = profiles::Port::Rgb15;
        let audio = audio_opts(&cfg, &CliOverrides::default());
        let mut s = Session::new(0, &Default::default(), None, 0, None, None,
            "invalid".into(), false, 1.0, 1.0, audio, cfg, None);
        s.source_profile = "x68000".into();
        s.geo_prof = s.geo();
        let mode = |khz: u32, fv: u32, vtotal| protocol::Mode {
            mode_id: 1, pixfmt: 0, mflags: 0, hactive: 2048, htotal: 1104,
            vactive: vtotal * 2, vtotal, dotclk_hz: 0, hfreq_mhz_x1000: khz,
            vfreq_mhz_x1000: fv, frame_clocks: 0, frame_lines: 0,
            frame_vsyncs: 0, sys_clk_hz: 0, seq: 0,
        };
        let (m31, m15) = (mode(31_500_000, 55_458, 568), mode(15_980_000, 61_340, 261));
        let key = geometry::fv_hz(&m15).map_or(15, |f| geometry::band_fv_key(15, f));
        let geo = s.geo_prof.clone();
        s.band_pll.insert((geo, key), [1216, 12]);
        (s.pll_key, s.tune_pll_divide, s.tune_phase) = (31, 1104, 20);
        s.pll_loaded = [1104, 20];
        // 帯域は 15kHz に確定、shared.mode は 31kHz のまま
        let now = std::time::Instant::now();
        s.mode_switch.on_mode(15, 2, 522, 0, now);
        s.mode_switch.on_mode(15, 3, 522, 0, now);
        *s.shared.mode_band.lock().unwrap() = receiver::ModeBand {
            band: 15, repeats: 3, vactive: 522, frame_clocks: 0,
            fv: geometry::fv_hz(&m15), seq: 3,
        };
        assert_eq!(s.mode_switch.band(), Some(15));
        *s.shared.mode.lock().unwrap() = Some(m31);
        s.follow_band();
        assert_eq!((s.pll_key, s.tune_pll_divide), (31, 1104), "古い諸元で決めた");
        *s.shared.mode.lock().unwrap() = Some(m15);
        s.follow_band();
        s.hold_dots512_pll();
        assert_eq!((s.pll_key, s.tune_pll_divide, s.tune_phase), (key, 1216, 12));
    }

    /// ドットクロックの欄は、打っている途中では値を変えず、Enter で値の確定と
    /// 「Enter が押された」が同じフレームに来る(そのフレームで適用するので)
    #[test]
    fn mhz_field_commits_only_on_enter() {
        let ctx = egui::Context::default();
        let mut v = 7.159_f64;
        let mut frame = |v: &mut f64, events: Vec<egui::Event>| {
            let mut out = (false, false);
            let _ = ctx.run_ui(egui::RawInput { events, ..Default::default() },
                               |ui| out = mhz_field(ui, v));
            out
        };
        let key = |key, pressed| egui::Event::Key {
            key, physical_key: None, pressed, repeat: false, modifiers: Default::default(),
        };
        frame(&mut v, vec![]);
        frame(&mut v, vec![key(egui::Key::Tab, true), key(egui::Key::Tab, false)]);
        frame(&mut v, vec![]);
        for c in ["4", ".", "9", "9", "2"] {
            frame(&mut v, vec![egui::Event::Text(c.into())]);
            assert_eq!(v, 7.159, "打っている途中で値が変わった");
        }
        let got = frame(&mut v, vec![key(egui::Key::Enter, true)]);
        assert_eq!((v, got), (4.992, (true, true)));
    }

    #[test]
    fn fit_buttons_and_shortcut_share_the_same_scale() {
        let cfg = settings::Settings::default();
        let audio = audio_opts(&cfg, &CliOverrides::default());
        let mut s = Session::new(0, &Default::default(), None, 0, None, None,
            "invalid".into(), false, 1.0, 1.0, audio, cfg, None);
        s.mon_key = MON_KEY_NTSC;
        let [w, x, h, y] = MON_NTSC;
        let inset = [w / 0.9, x, h / 0.9, y];
        s.fit_geometry(true);
        assert_eq!(s.mon, MON_NTSC);
        // 配信窓と本体の共通入力経路。長押し・修飾付き・解放では切り替えない。
        let ctx = egui::Context::default();
        let key = |pressed, modifiers| egui::Event::Key {
            key: egui::Key::F, physical_key: Some(egui::Key::F),
            pressed, repeat: false, modifiers,
        };
        let input = egui::RawInput {
            events: vec![
                key(true, egui::Modifiers::NONE),
                key(true, egui::Modifiers::NONE),
                key(false, egui::Modifiers::NONE),
                key(true, egui::Modifiers::SHIFT),
                key(false, egui::Modifiers::SHIFT),
            ],
            ..Default::default()
        };
        let _ = ctx.run_ui(input, |ui| s.fit_shortcut(ui.ctx()));
        assert_eq!(s.mon, inset);
        s.fit_geometry(false);
        assert_eq!(s.mon, inset);
        s.toggle_fit();
        assert_eq!(s.mon, MON_NTSC);
    }

    #[test]
    fn arcade_rotation_and_manual_gains_follow_board() {
        use profiles::Port::{Rgb15, Rgb21};
        let cfg = settings::Settings::default();
        let audio = audio_opts(&cfg, &CliOverrides::default());
        // 無効な bind で受信を開始せず、実際の切替・調整・再適用の経路を使う。
        let mut session = Session::new(0, &Default::default(), None, 0, None, None,
            "invalid".into(), false, 1.0, 1.0, audio, cfg, None);
        session.switch_input(Rgb15, "arcade_truxton2".into());
        assert_eq!(session.rotate, 3);
        session.set_rotation(1);
        session.store_mode("test".into());
        assert_eq!(session.modes["test"][4], 0);
        let out = session.profile_for_export();
        assert_eq!(userprof::UserProfile::parse(&out.format(), "rot").unwrap().rotation, Some(1));
        session.switch_input(Rgb15, "arcade_mahoudai".into());
        assert_eq!(session.rotate, 3);
        session.switch_input(Rgb15, "arcade_m62".into());
        assert_eq!(session.rotate, 0);
        session.switch_input(Rgb21, "arcade_truxton2".into());
        assert_eq!(session.rotate, 1);
        let machine = "port = rgb15\nbase = arcade_csync\n";
        session.user_profiles = ["a", "b"].map(|id| userprof::UserProfile::parse(machine, id).unwrap()).to_vec();
        let mut expected = Vec::new();
        for (n, (board, port)) in [("u:a", Rgb21), ("u:b", Rgb21),
            ("arcade_m62", Rgb21), ("arcade_m72", Rgb21), ("arcade_m62", Rgb15),
            ("u:a", Rgb15), ("u:b", Rgb15)]
            .into_iter().enumerate()
        {
            let regs = session.select_input(port, board.into());
            session.queue_config(regs);
            let values = [n as u32, 0x23 + n as u32, 80 + n as u32, 90, 100];
            let edits: Vec<_> = profiles::GAIN_KEYS.into_iter().zip(values).collect();
            session.queue_config(edits);
            expected.push((board, port, values));
        }
        for (board, port, values) in expected {
            let regs = session.select_input(port, board.into());
            for pair in profiles::GAIN_KEYS.into_iter().zip(values) {
                assert!(regs.contains(&pair), "{board} {port:?}: {pair:?}");
            }
        }
        assert!(!session.reg_overrides.keys().any(|(p, _)| p == "msx" || p == profiles::ARCADE));
        let export = session.profile_for_export();
        let imported = userprof::UserProfile::parse(&export.format(), "copy").unwrap();
        assert_eq!(imported.gains.len(), 10);
        assert!(imported.on_port(Rgb15) && imported.on_port(Rgb21));
        session.user_profiles.push(imported);
        let regs = session.select_input(Rgb21, "u:copy".into());
        assert!(regs.contains(&(protocol::CFG_KEY_COARSE_GAIN_GB, 0x24)));
    }

    /// 新しい機種の名前の欄が、いまのモードが既定でなくても出ること。以前は既定の
    /// モードのときだけ出していて、合わせた機種からは作れなかった
    #[test]
    fn new_machine_name_is_shown_whatever_the_mode_state() {
        fn texts(s: &egui::Shape, out: &mut String) {
            match s {
                egui::Shape::Text(t) => { out.push_str(t.galley.text()); out.push('\n'); }
                egui::Shape::Vec(v) => v.iter().for_each(|s| texts(s, out)),
                _ => {}
            }
        }
        let mut cfg = settings::Settings::default();
        cfg.input_port = profiles::Port::Rgb15;
        let audio = audio_opts(&cfg, &CliOverrides::default());
        let mut s = Session::new(0, &Default::default(), None, 0, None, None,
            "invalid".into(), false, 1.0, 1.0, audio, cfg, None);
        s.switch_input(profiles::Port::Rgb15, "x68000".into());
        s.mon_key = s.mode_rows()[0].mon_key;
        for (tuned, want) in [(false, RowState::Default), (true, RowState::Custom)] {
            if tuned {
                let r = s.mode_rows().into_iter().find(|r| r.current).unwrap();
                s.mon_bands.insert((s.geo(), r.mon_key), [0.7, 0.01, 0.8, 0.02]);
            }
            let now = s.mode_rows().into_iter().find(|r| r.current).unwrap();
            assert!(now.state == want);
            s.open_new_machine();
            let ctx = egui::Context::default();
            let mut seen = String::new();
            let out = ctx.run_ui(Default::default(), |ui| s.machine_page(ui));
            out.shapes.iter().for_each(|c| texts(&c.shape, &mut seen));
            assert!(seen.contains("X68000 (自分用)"), "カスタム={tuned}\n{seen}");
        }
    }

    /// 元にした機種を汎用からアーケードに替えると、同期の受け方が4線になり、
    /// 合わせた管面・PLL・ゲイン・回転は変わらない。戻せば5線に戻る
    #[test]
    fn changing_the_base_switches_sync_and_keeps_the_picture() {
        use profiles::Port::*;
        let mut cfg = settings::Settings::default();
        cfg.input_port = Rgb15;
        let audio = audio_opts(&cfg, &CliOverrides::default());
        let mut s = Session::new(0, &Default::default(), None, 0, None, None,
            "invalid".into(), false, 1.0, 1.0, audio, cfg, None);
        let text = "port = rgb15\nbase = \nmon.24v58 = 0.76,0.01,0.9,0.02\nbandpll.24v58 = 800,3\n";
        let u = userprof::UserProfile::parse(text, "sys24").unwrap();
        s.user_profiles = vec![u.clone()];
        let regs = s.select_input(Rgb15, u.key.clone());
        s.queue_config(regs);
        s.set_rotation(3);
        s.queue_config(vec![(protocol::CFG_KEY_GAIN_R, 77)]);
        let reg = |regs: &[(u16, u32)], k| regs.iter().find(|r| r.0 == k).map(|r| r.1);

        let new = s.with_base(&u, profiles::ARCADE).unwrap();
        assert_eq!((&new.mon, &new.pll), (&u.mon, &u.pll));
        s.user_profiles = vec![new.clone()];
        let regs = s.select_input(Rgb15, u.key.clone());
        assert_eq!(reg(&regs, protocol::CFG_KEY_SYNC_CTL), Some(0x53));
        assert_eq!(reg(&regs, protocol::CFG_KEY_RAW_CSYNC), Some(1));
        assert_eq!(reg(&regs, protocol::CFG_KEY_GAIN_R), Some(77));
        assert_eq!(s.rotate, 3);
        // 既定の回転を持つ基板(M72 は 0)に替えても、いまの向きのまま
        assert_eq!(s.with_base(&u, "arcade_m72").unwrap().rotation, Some(3));

        let back = s.with_base(&new, "").unwrap();
        s.user_profiles = vec![back];
        let regs = s.select_input(Rgb15, u.key.clone());
        assert_eq!(reg(&regs, protocol::CFG_KEY_SYNC_CTL), Some(0x52));
        assert_eq!(reg(&regs, protocol::CFG_KEY_RAW_CSYNC), Some(0));

        // その端子に無い機種、知らない機種には替えられない
        assert!(s.with_base(&u, "composite").is_none());
        assert!(s.with_base(&u, "nothing").is_none());
        // 入力2 で使っている間は、入力2 で選べなくなる元には替えられない
        s.user_profiles = vec![new.clone()];
        s.select_input(Rgb21, u.key.clone());
        assert!(s.with_base(&new, "").is_none());
        assert!(s.with_base(&new, "arcade_m72").is_some());
    }

    /// コンポジットの管面の初期値が、ビデオデッキの窓(1820サンプル/ラインで
    /// 285〜1743、480ライン)を、デッキと同じ縦横比 1.274 で映すこと。
    #[test]
    fn ntsc_tube_matches_vcr_window() {
        let p = render::Params {
            htotal: 1820, vtotal: 525.0, time_based: true,
            h_size: MON_NTSC[0], h_pos: MON_NTSC[1],
            v_size: MON_NTSC[2], v_pos: MON_NTSC[3],
            ..Default::default()
        };
        let w = p.effective_window();
        let (x0, x1) = (w[0] * 1820.0, w[1] * 1820.0);
        assert!((x0 - 285.0).abs() < 1.5 && (x1 - 1743.0).abs() < 1.5, "横 {x0}..{x1}");
        assert!(((x0 + x1) * 0.5 - 1014.0).abs() < 1.5, "中心が中央の点に来ない");
        let (y0, y1) = (w[2] * 525.0, w[3] * 525.0);
        assert!((y0 - 35.6).abs() < 0.5 && (y1 - 515.6).abs() < 0.5, "縦 {y0}..{y1}");
        let aspect = geometry::NTSC_TUBE_ASPECT;
        assert!((aspect - 1.274).abs() < 0.005, "縦横比 {aspect}");
    }

    /// ★**ANNOUNCE の name は16バイト固定。** 日本語は1文字3バイトなので、
    ///   「5文字までしか入らない」ことに UI 側で気付ける必要がある。
    #[test]
    fn board_name_roundtrips_and_bounds() {
        for n in ["", "a", "retrocastx-i5", "0123456789abcdef", "エックス"] {
            let w = Session::name_to_words(n).expect("16バイト以内なのに拒否された");
            assert_eq!(Session::words_to_name(w), n, "往復で変わった: {n:?}");
        }
        // 17バイトは入らない
        assert!(Session::name_to_words("0123456789abcdefg").is_none());
        // UTF-8 は文字数ではなくバイト数で効く(6文字=18バイト)
        assert!(Session::name_to_words("あいうえおか").is_none());
        assert!(Session::name_to_words("あいうえお").is_some());
    }

    /// ★**使えない文字は削らずに理由を返す。** 黙って削ると日本語の名前が
    ///   別物になる(実機で分かりにくかった)。ハイフン入りは通す
    #[test]
    fn board_name_problem_rejects_instead_of_stripping() {
        for ok in ["proto-1", "retrocastx-i5", "Board_2.a b", "0123456789abcdef", ""] {
            assert_eq!(super::board_name_problem(ok), None, "{ok:?} を断った");
        }
        let why = super::board_name_problem("試作-1").expect("日本語を通した");
        assert!(why.contains("「試」「作」"), "{why}");
        assert!(why.contains("使える文字"), "{why}");
        assert!(super::board_name_problem("a/b").is_some());
        assert!(super::board_name_problem("0123456789abcdefg").unwrap().contains("17文字"));
    }

    /// 語の並びが**電線上のバイト順**と一致していること。ここがずれると
    /// 名前が4バイトごとに入れ替わって出る。
    #[test]
    fn name_words_match_wire_order() {
        let w = Session::name_to_words("ABCDEFGH").unwrap();
        assert_eq!(w[0], u32::from_le_bytes(*b"ABCD"));
        assert_eq!(w[1], u32::from_le_bytes(*b"EFGH"));
        assert_eq!(w[2], 0);
    }
    use super::{quick_pick, sig_from_pair, Sig, PHASE_SENSITIVE};

    /// 無信号の TVP の fH は**安定して**範囲外にいる。2026-11-25 に入力3(何も
    /// 繋いでいない D-SUB15)で読んだ値は 836 → 837Hz で、差は許容(4Hz)に収まる。
    /// 「漂うかどうか」だけで決めると信号ありに倒れ、届いた緑がかった絵を描いて
    /// しまう(`no_signal`)。範囲も見ること
    #[test]
    fn sig_from_pair_rejects_a_steady_free_running_tvp() {
        assert_eq!(sig_from_pair([Some(836), Some(837)]), Sig::No);
        // 本物(X68000 31kHz)と、漂う未接続(SOG)
        assert_eq!(sig_from_pair([Some(31_388), Some(31_389)]), Sig::Yes);
        assert_eq!(sig_from_pair([Some(40_120), Some(57_310)]), Sig::No);
        assert_eq!(sig_from_pair([None, Some(837)]), Sig::Unknown);
    }

    /// ★**実機で測った値をそのまま固定する。**
    ///
    /// 2026-09-04、X68000 の 31.5kHz 512x512(高解像度、真の htotal は 736)を
    /// 候補ごとに位相8点振って測った実測値。正解の 736 が突出する。
    ///
    /// ```text
    ///     pll 1104  最良 160.25  最悪 156.58  → 98%   1.5倍オーバーサンプル
    ///     pll  736  最良 377.11  最悪 200.92  → 53%   ★1:1
    ///     pll  552  最良 406.15  最悪 351.23  → 87%
    /// ```
    ///
    /// このとき実機は 1104 のまま動かなかった。原因は判定ではなく、降りる先を
    /// 占有率で枝刈りしていたこと(真値 736 が候補から消えていた)。判定材料の側は
    /// このとおり十分な差が出ていたので、**枝刈りを外して全候補を測る**形にした。
    #[test]
    fn quick_pick_uses_the_real_measurements() {
        let probes = [
            (4u8, 160.25f32, 156.58f32),   // pll 1104
            (24, 377.11, 200.92),          // pll 736 ← 正解
            (8, 406.15, 351.23),           // pll 552
        ];
        let (j, rel) = quick_pick(&probes);
        assert_eq!(j, 1, "736(添字1)ではなく添字{j}を選んだ");
        assert!((rel - 0.533).abs() < 0.01, "位相感度 {rel:.3}");
        assert!(rel <= PHASE_SENSITIVE);
    }

    /// **鮮鋭度の絶対値が大きい方に釣られないこと。**
    ///
    /// 上の実測でも 552 の最良鮮鋭度(406)は 736(377)より大きい。鮮鋭度の最大値で
    /// 選ぶと 552 を採ってしまう(= 真値より小さい値なのでドットを飛ばす)。
    /// 見るのは**同じ設定内での比**であって絶対値ではない。
    #[test]
    fn quick_pick_ignores_absolute_sharpness() {
        let probes = [
            (4u8, 160.25f32, 156.58f32),
            (24, 377.11, 200.92),
            (8, 406.15, 351.23),
        ];
        let peak = probes
            .iter()
            .enumerate()
            .max_by(|a, b| a.1 .1.partial_cmp(&b.1 .1).unwrap())
            .unwrap()
            .0;
        assert_eq!(peak, 2, "鮮鋭度の最大は 552 のはず");
        assert_ne!(quick_pick(&probes).0, peak, "絶対値に釣られている");
    }

    /// どれも感度が立たないなら**いちばん大きい候補**へ倒す。
    ///
    /// TVPの下限12MHzで1:1にできないモード(X68000の15kHz帯など)がこれ。
    /// 全部が過剰サンプルなのでどれを選んでも絵は壊れないが、推測で降りない。
    #[test]
    fn quick_pick_falls_back_to_the_largest() {
        let probes = [
            (0u8, 100.0f32, 96.0f32),   // 96%
            (0, 100.0, 92.0),           // 92% ← 最小だがしきい値を下回らない
            (0, 100.0, 95.0),           // 95%
        ];
        let (j, rel) = quick_pick(&probes);
        assert_eq!(j, 0, "安全側(添字0)に倒していない");
        assert!(rel > PHASE_SENSITIVE);
    }

    /// 候補が1つだけなら当然それを返す(X68000のVGAモードなど)
    #[test]
    fn quick_pick_single_candidate() {
        assert_eq!(quick_pick(&[(0u8, 100.0f32, 40.0f32)]).0, 0);
    }
}
