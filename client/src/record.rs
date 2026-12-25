//! 仮想CRTの管面を動画に書く(macOS と Windows。音声は record_audio.rs)。
//!
//! ```text
//! retrocastx-viewer --record out.mov --record-size 1440x1080 --headless 30
//! ```
//!
//! 画面には頼らない。受信スレッドが組み立てたフレームを1枚残らず受け取り、
//! ウィンドウと同じシェーダ(render.rs)で画面外に描いて、OS のエンコーダ
//! (record_mac.rs / record_win.rs)へ渡す。
//!
//! ★**`Shared::latest_frame` から取らない。** あれは最新の1枚だけなので、描く側が
//!   遅れた回のフレームが抜ける。表示なら困らないが、録画では抜けがそのまま残る。
//!   専用の待ち行列(`receiver::FrameTap`)で受ける。
//!
//! ★**時刻は届いた時刻ではなく、VSYNC の番号と測った周期から作る(`Clock`)。**
//!   届く時刻は OS の都合で数 ms 揺れる。コマごとの時刻を動画に書けるので、
//!   55.46Hz も 61.5Hz も、途中で変わっても、そのままの間隔で残る。
//!
//! ★**少し遅らせて描く(`LAG`)。** モードが切り替わった最初の崩れたフレームは、
//!   届いた時点ではまだ切り替わりと分からない(modeswitch.rs は Session の周回で
//!   判定する)。遅らせれば、判定が出てから黒にするかを決められる。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::wgpu;

use crate::receiver::{FrameTap, Shared, TapAudio, TapFrame};
use crate::record_audio::Track;
use crate::record_os::{Codec, Writer};
use crate::render;

/// フレームが届いてから描くまで待つ時間
const LAG: Duration = Duration::from_millis(80);
/// 描き方(`View`)が来るのを待つ上限。届いてからの時間
const VIEW_WAIT: Duration = Duration::from_millis(300);
/// 待ち行列の深さ。31kHz では1枚 5MB なので、詰まっても 160MB まで
const QUEUE: usize = 32;
/// 音声の待ち行列の深さ。1系統で毎秒 200 個なので、4系統でも約2秒分
const AUDIO_QUEUE: usize = 2048;
/// これだけフレームが来なければ、黒を1枚入れる(最後の絵を映し続けない)
const NO_FRAME: Duration = Duration::from_millis(500);

pub struct Opts {
    pub path: PathBuf,
    /// 動画の画素数。ウィンドウと違い、画面の倍率に関係なくこの大きさになる
    pub size: (u32, u32),
    pub codec: Codec,
}

/// `1440x1080` を読む。エンコーダの都合で偶数だけ
pub fn parse_size(s: &str) -> Option<(u32, u32)> {
    let (w, h) = s.split_once('x')?;
    let (w, h) = (w.parse().ok()?, h.parse().ok()?);
    let ok = |v: u32| (64..=8192).contains(&v) && v % 2 == 0;
    (ok(w) && ok(h)).then_some((w, h))
}

/// その時点の描き方。Session の周回ごとに `Recorder::note_view` で渡す
#[derive(Clone, Copy)]
struct View {
    at: Instant,
    params: render::Params,
    blank: bool,
}

/// `t` に届いたフレームの描き方を決めるのに、ここまでの描き方が要る(周回1つ分は早くてよい)
fn enough_until(t: Instant) -> Instant {
    t + LAG - Duration::from_millis(16)
}

/// `t` に届いたフレームの描き方。前後のどこかで黒なら黒にする。
///
/// ★**前後は時間だけで切らない。** 窓が隠れている間は描き方が毎秒9回しか来ない
///   (実測、2026-12-25)。`t` の直前の1つと、`enough_until` を過ぎた最初の1つまでを見る
fn view_for(views: &VecDeque<View>, t: Instant) -> Option<View> {
    let end = views.iter().position(|v| v.at >= enough_until(t)).map_or(views.len(), |i| i + 1);
    let from = views.iter().rposition(|v| v.at + Duration::from_millis(20) < t)
        .map_or(0, |i| if views.get(i + 1).is_some_and(|v| v.at <= t) { i + 1 } else { i });
    let mut v = *views.range(..end).next_back()?;
    v.blank |= views.range(from.min(end)..end).any(|v| v.blank);
    Some(v)
}

/// VSYNC の番号と周期から、動画の中の時刻[秒]を作る。
///
/// ★**届くのが一度遅れただけで合わせ直さない。** 番号が続いているなら、遅れたのは
///   経路で、信号は止まっていない(Wi-Fi は 86ms の抜けがあり、PC が忙しくても遅れる)。
///   50ms ずれたら即座に合わせ直していた頃は、45秒の録画に 123ms と 1ms の間隔が
///   混ざった(コマの重複・抜けは 0 のまま、2026-12-25)。ずれが続いたときだけ直す
struct Clock {
    origin: Instant,
    last: Option<(u16, f64)>,
    fv: f64,
    /// `SLACK` を超えたずれが続いている枚数
    off: u32,
    /// 直近のずれ[秒]。**遅れて届くことはあっても、早く届くことはない**ので、
    /// 最小のものを本当のずれとみなす(音声の record_audio.rs と同じ)
    late: VecDeque<f64>,
    /// 直前の1枚が黒だったか
    blank: bool,
}

impl Clock {
    /// 届いた時刻とのずれ[秒]。これを超えるのが `PATIENCE` 枚続いたら合わせ直す
    const SLACK: f64 = 0.05;
    const PATIENCE: u32 = 60;
    /// これを超えたら待たずに合わせ直す(信号が途切れた、ボードが再起動した)
    const JUMP: f64 = 0.5;
    /// ずれを1枚ごとに戻す割合と、その上限(周期に対して)。1枚の間隔は最大でも
    /// 0.5%(約 90µs)しか変わらない
    const PULL: f64 = 0.02;
    const PULL_MAX: f64 = 0.005;
    /// ずれを見る枚数(約1秒)と、遅れの側へ動かすのに要る枚数
    const WINDOW: usize = 60;
    const ENOUGH: usize = 30;
    /// 黒が明けたときに一度に直すのに要る枚数
    const BACK: usize = 3;

    fn new(origin: Instant) -> Self {
        Self { origin, last: None, fv: 0.0, off: 0, late: VecDeque::new(), blank: false }
    }

    /// `blank` は黒にするフレームか。モードの切り替わりの間は VSYNC が止まることが
    /// あり、番号から時間を測れないので、ずれたらすぐ届いた時刻に合わせる
    fn at(&mut self, idx: u16, arrived: Instant, fv: f64, blank: bool) -> f64 {
        let arr = arrived.saturating_duration_since(self.origin).as_secs_f64();
        let new_fv = (fv - self.fv).abs() > self.fv * 0.001;
        let switched = blank || new_fv;
        self.fv = fv;
        if new_fv {
            // 前の周期で測ったずれは使えない
            self.late.clear();
        }
        // 切り替わりが終わって絵が戻る1枚。黒の間に測ったずれをここで一度に直す。
        // 少しずつ直すと、戻った絵がしばらく音から数 ms ずれたままになる
        let back = self.blank && !blank && self.late.len() >= Self::BACK;
        self.blank = blank;
        let t = match self.last {
            // 0 秒は `Settle` がこの1枚に合わせて決めてある
            None => 0.0,
            Some((i, t)) => {
                let n = idx.wrapping_sub(i);
                let pred = t + n as f64 / fv.max(1.0);
                let err = arr - pred;
                self.off = if err.abs() < Self::SLACK { 0 } else { self.off + 1 };
                let follow = n > 0 && fv > 1.0 && err.abs() < Self::JUMP
                    && (self.off == 0 || (!switched && self.off < Self::PATIENCE));
                if n > 0 && fv > 1.0 && err.abs() < Self::JUMP && !new_fv {
                    self.late.push_back(err);
                    if self.late.len() > Self::WINDOW {
                        self.late.pop_front();
                    }
                }
                let min = self.late.iter().copied().fold(f64::INFINITY, f64::min);
                if follow {
                    let max = Self::PULL_MAX / fv;
                    let shift = if back {
                        min.max(t + 0.001 - pred)
                    } else if min < 0.0 || (min.is_finite() && self.late.len() >= Self::ENOUGH) {
                        (min * Self::PULL).clamp(-max, max)
                    } else {
                        0.0
                    };
                    self.late.iter_mut().for_each(|l| *l -= shift);
                    pred + shift
                } else {
                    // ★**この1枚の時刻には合わせない。** 遅れが続いて直すときは、この枚も
                    //   遅れているかもしれない。直近でいちばん早かった枚に合わせる
                    let to = if self.off >= Self::PATIENCE && err.abs() < Self::JUMP { pred + min } else { arr };
                    if !switched {
                        eprintln!("録画: 時刻を合わせ直しました({:+.0} ms)", (to - pred) * 1000.0);
                    }
                    self.late.clear();
                    self.off = 0;
                    to.max(t + 0.001)
                }
            }
        };
        self.last = Some((idx, t));
        t
    }
}

/// 録り始める前に、動画の 0 秒を決める。
///
/// ★**最初に届いた1枚の時刻を 0 秒にしない。** それがたまたま遅れていると、絵が
///   音に対してその分ずれたまま始まる(devsim で 37ms、2026-12-25)。約0.5秒分を見て、
///   いちばん早く届いた枚を基準にする
struct Settle {
    first: Option<(u16, Instant)>,
    last: u16,
    n: u32,
    min: f64,
}

impl Settle {
    const FRAMES: u32 = 30;

    fn new() -> Self {
        Self { first: None, last: 0, n: 0, min: 0.0 }
    }

    /// 決まれば (音声の仮の 0 秒からの差[秒], 0 秒)。`steady` は信号が落ち着いているか。
    /// 仮の 0 秒が決まった(やり直した)ときは `restart` に入れる
    fn feed(&mut self, idx: u16, at: Instant, fv: f64, steady: bool,
            restart: &mut Option<Instant>) -> Option<(f64, Instant)> {
        // ★**番号が続かなければやり直す。** 繋いだ直後の1枚目は、前に繋いでいたときの
        //   残りがボードから届くことがある(実機で約20秒前の絵が先頭に入った、2026-12-25)
        let follows = (1..=4).contains(&idx.wrapping_sub(self.last));
        self.last = idx;
        let Some((i, t0)) = self.first.filter(|_| follows && steady && fv > 1.0) else {
            (self.first, self.n, self.min) = (Some((idx, at)), 0, 0.0);
            *restart = Some(at);
            return None;
        };
        let due = idx.wrapping_sub(i) as f64 / fv;
        self.min = self.min.min(at.saturating_duration_since(t0).as_secs_f64() - due);
        self.n += 1;
        let zero = due + self.min;
        (self.n >= Self::FRAMES && zero > 0.0).then(|| (zero, t0 + Duration::from_secs_f64(zero)))
    }
}

#[derive(Default)]
pub struct Counters {
    /// 動画に書いた枚数(黒を含む)
    pub written: AtomicU64,
    /// そのうち黒
    pub black: AtomicU64,
    /// 描画かエンコードが間に合わず捨てた枚数
    pub dropped: Arc<AtomicU64>,
    /// 番号が飛んだ枚数(ボードから届かなかった)
    pub missing: AtomicU64,
    /// 描いて渡すまでにかかった時間の最大[µs](読むと 0 に戻る)
    pub worst_us: AtomicU64,
    /// いま書いてある長さ[ms]
    pub len_ms: AtomicU64,
    /// 書いた音の最大の振幅(読むと 0 に戻る。無音のまま録っていないかを見る)
    pub peak: AtomicU64,
}

pub struct Recorder {
    shared: Arc<Shared>,
    views: Arc<Mutex<VecDeque<View>>>,
    pub counters: Arc<Counters>,
    pub path: PathBuf,
    stop: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<Result<f64, String>>,
}

impl Recorder {
    /// 録画を始める。**すぐ戻る**(GPU とエンコーダの用意は録画のスレッドでする)ので、
    /// 用意に失敗したことは `done` / `finish` で分かる
    pub fn start(shared: Arc<Shared>, opts: Opts) -> Result<Self, String> {
        let counters = Arc::new(Counters::default());
        let views = Arc::new(Mutex::new(VecDeque::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let path = opts.path.clone();
        let (c, v, st, sh) = (counters.clone(), views.clone(), stop.clone(), shared.clone());
        // エンコーダのオブジェクトはスレッドをまたげないので、中で作る
        let thread = std::thread::Builder::new().name("record".into()).spawn(move || {
            let tube = Tube::new(opts.size)?;
            let writer = Writer::new(&opts.path, opts.size, opts.codec)?;
            // 用意ができてから受け取り始める。先に受け口を付けると、用意の間に溢れる
            let (tx, rx) = sync_channel(QUEUE);
            let (atx, arx) = sync_channel(AUDIO_QUEUE);
            {
                // ★`stop` は受け口の鍵を持って見る。用意の間に止められたのに
                //   受け口を付けると、外す人がいなくなって終わらない
                let mut tap = sh.frame_tap.lock().unwrap();
                if !st.load(Ordering::Relaxed) {
                    *sh.audio_tap.lock().unwrap() = Some(atx);
                    *tap = Some(FrameTap { tx, dropped: c.dropped.clone() });
                } else {
                    // 送り口を持ったままだと run が終わりに気づかない
                    drop((tx, atx));
                }
            }
            let r = run(rx, arx, tube, writer, &c, &v);
            // 途中で失敗したときも受け口を残さない
            *sh.frame_tap.lock().unwrap() = None;
            *sh.audio_tap.lock().unwrap() = None;
            r
        }).map_err(|e| e.to_string())?;
        Ok(Self { shared, views, counters, path, stop, thread })
    }

    /// 止めるよう頼む。**待たない。** 残りを書いて閉じ終わると `done` が true になる
    pub fn stop(&self) {
        let mut tap = self.shared.frame_tap.lock().unwrap();
        self.stop.store(true, Ordering::Relaxed);
        // 送り口を落とすと、録画側は残りを書いてから抜ける
        *tap = None;
        *self.shared.audio_tap.lock().unwrap() = None;
    }

    pub fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// 録画のスレッドが終わったか(止めて閉じ終わった、または失敗した)
    pub fn done(&self) -> bool {
        self.thread.is_finished()
    }

    /// いまの描き方を渡す。Session の周回ごとに呼ぶ
    pub fn note_view(&self, params: render::Params, blank: bool) {
        let now = Instant::now();
        let mut v = self.views.lock().unwrap();
        v.push_back(View { at: now, params, blank });
        // 待ち行列が詰まっていても、そのフレームが届いた頃の描き方を引けるように残す
        while v.front().is_some_and(|f| now.duration_since(f.at) > Duration::from_secs(3)) {
            v.pop_front();
        }
    }

    /// 溜まっているフレームを書き終えてファイルを閉じる。動画の長さ[秒]を返す
    pub fn finish(self) -> Result<f64, String> {
        self.stop();
        self.thread.join().map_err(|_| "録画のスレッドが落ちました".to_string())?
    }
}

fn run(rx: Receiver<TapFrame>, arx: Receiver<TapAudio>, mut tube: Tube, mut writer: Writer,
       c: &Counters, views: &Mutex<VecDeque<View>>) -> Result<f64, String> {
    let mut clock: Option<Clock> = None;
    let mut settle = Settle::new();
    let t_start = Instant::now();
    let mut track = Track::new();
    let mut idle_black = false;
    let mut last_t = 0.0f64;
    let mut period = 1.0 / 60.0;
    // `t` までの音を先に書いてから、その時刻の絵を書く。片方だけ進めると、
    // エンコーダがもう片方を待って受け取らなくなる
    let sound = |track: &mut Track, writer: &mut Writer, t: f64| -> Result<(), String> {
        while let Ok(a) = arx.try_recv() {
            track.push(&a);
        }
        while let Some((from, pcm)) = track.next(t) {
            let peak = pcm.iter().flatten().map(|v| v.unsigned_abs()).max().unwrap_or(0);
            c.peak.fetch_max(peak as u64, Ordering::Relaxed);
            writer.append_audio(&pcm, from)?;
        }
        Ok(())
    };
    let put = |tube: &mut Tube, writer: &mut Writer, pic: Option<(&TapFrame, render::Params)>,
               t: f64| {
        let t0 = Instant::now();
        tube.draw(pic.map(|(f, p)| (&f.frame.rgba[..], f.frame.width as u32,
                                    f.frame.height as u32, p)));
        let r = tube.read(|px, stride| writer.append(px, stride, t));
        c.written.fetch_add(1, Ordering::Relaxed);
        if pic.is_none() {
            c.black.fetch_add(1, Ordering::Relaxed);
        }
        c.worst_us.fetch_max(t0.elapsed().as_micros() as u64, Ordering::Relaxed);
        r
    };
    loop {
        let f = match rx.recv_timeout(NO_FRAME) {
            Ok(f) => f,
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {
                if let Some(k) = &clock {
                    let t = (k.origin.elapsed() - LAG).as_secs_f64();
                    sound(&mut track, &mut writer, t)?;
                    if !idle_black {
                        last_t = t.max(last_t + 0.001);
                        put(&mut tube, &mut writer, None, last_t)?;
                        idle_black = true;
                    }
                    // 黒のまま映像を待っている間も、録画の時間は進んでいる
                    c.len_ms.store((t.max(last_t) * 1000.0) as u64, Ordering::Relaxed);
                }
                continue;
            }
        };
        let idx = f.frame.frame_idx;
        if clock.is_none() {
            // 信号が無い・切り替わり中でも、2秒待ったら黒から録り始める
            let steady = view_for(&views.lock().unwrap(), f.at).is_some_and(|v| !v.blank)
                || t_start.elapsed() > Duration::from_secs(2);
            let mut restart = None;
            let zero = settle.feed(idx, f.at, f.fv, steady, &mut restart);
            if let Some(t) = restart {
                track.start(t);
            }
            while let Ok(a) = arx.try_recv() {
                track.push(&a);
            }
            let Some((by, origin)) = zero else { continue };
            track.rebase(by);
            clock = Some(Clock::new(origin));
        }
        std::thread::sleep((f.at + LAG).saturating_duration_since(Instant::now()));
        // 描き方がまだ来ていなければ待つ(窓が隠れている間。待ち行列が溢れない所まで)
        while f.at.elapsed() < VIEW_WAIT
            && views.lock().unwrap().back().is_some_and(|v| v.at < enough_until(f.at))
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        let k = clock.as_mut().unwrap();
        if let Some((i, _)) = k.last {
            let n = idx.wrapping_sub(i);
            if !idle_black && (2..=60).contains(&n) {
                c.missing.fetch_add(n as u64 - 1, Ordering::Relaxed);
            }
        }
        let view = view_for(&views.lock().unwrap(), f.at);
        let blank = view.is_none_or(|v| v.blank);
        last_t = k.at(idx, f.at, f.fv, blank).max(last_t + if last_t > 0.0 { 1e-4 } else { 0.0 });
        idle_black = false;
        if f.fv > 1.0 {
            period = 1.0 / f.fv;
        }
        let pic = view.filter(|v| !v.blank).map(|v| {
            // 512ドットの格子は絵ごとに決まるので、そのフレームのものを使う
            (&f, render::Params { dots512: f.frame.dots512.map(|g| g.uniform()), ..v.params })
        });
        sound(&mut track, &mut writer, last_t)?;
        put(&mut tube, &mut writer, pic, last_t)?;
        c.len_ms.store((last_t * 1000.0) as u64, Ordering::Relaxed);
    }
    if clock.is_none() {
        writer.cancel();
        return Err("フレームが届きませんでした".into());
    }
    let end = last_t + period;
    sound(&mut track, &mut writer, end)?;
    writer.finish(end)?;
    Ok(end)
}

/// 管面を画面外に描いて、画素を読み出す
struct Tube {
    device: wgpu::Device,
    queue: wgpu::Queue,
    blit: render::EguiBlit,
    target: wgpu::Texture,
    /// Windows のエンコーダには NV12 で渡す
    #[cfg(windows)]
    nv12: crate::nv12::Nv12,
    buf: wgpu::Buffer,
    stride: u32,
}

impl Tube {
    fn new((w, h): (u32, u32)) -> Result<Self, String> {
        // 表示とは別のデバイス。録画の読み出し待ちで表示を止めない
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        if let Some(b) = render::preferred_backends() {
            desc.backends = b;
        }
        let instance = wgpu::Instance::new(desc);
        let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
            .map_err(|e| format!("GPU が使えません: {e}"))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))
            .map_err(|e| format!("GPU が使えません: {e}"))?;
        // エンコーダへ渡す並び(BGRA。Windows はこの後 NV12 にする)で描く。値は表示用の 8bit をそのまま通す
        let format = wgpu::TextureFormat::Bgra8Unorm;
        let blit = render::EguiBlit::new(&device, format);
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("record"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        // NV12 は1画素 1.5 バイト(明るさ h 行と色差 h/2 行)、BGRA は 4 バイト
        let (row, rows) = if cfg!(windows) { (w, h * 3 / 2) } else { (w * 4, h) };
        let stride = row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("record"),
            size: stride as u64 * rows as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Ok(Self {
            #[cfg(windows)]
            nv12: crate::nv12::Nv12::new(&device, &target),
            device, queue, blit, target, buf, stride,
        })
    }

    /// 1枚描く。None なら黒
    fn draw(&mut self, pic: Option<(&[u8], u32, u32, render::Params)>) {
        // 作れない寸法のフレームは黒にする(render::texture_fits)
        let pic = pic.filter(|(rgba, w, h, _)| render::texture_fits(&self.device, rgba, *w, *h));
        if let Some((rgba, w, h, p)) = &pic {
            self.blit.upload(&self.device, &self.queue, rgba, *w, *h);
            self.blit.pipeline.write_uniforms(&self.queue, &self.blit.uniform, p, *w, *h,
                self.target.width() as f32, self.target.height() as f32);
        }
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let view = self.target.create_view(&Default::default());
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("record"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            if let (Some(_), Some((_, _, bind, _, _))) = (&pic, self.blit.tex.as_ref()) {
                rp.set_pipeline(&self.blit.pipeline.pipeline);
                rp.set_bind_group(0, bind, &[]);
                rp.draw(0..3, 0..1);
            }
        }
        #[cfg(windows)]
        self.nv12.encode(&mut enc, &self.buf, self.stride);
        #[cfg(not(windows))]
        enc.copy_texture_to_buffer(self.target.as_image_copy(), wgpu::TexelCopyBufferInfo {
            buffer: &self.buf,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0, bytes_per_row: Some(self.stride), rows_per_image: None },
        }, self.target.size());
        self.queue.submit([enc.finish()]);
    }

    fn read(&self, f: impl FnOnce(&[u8], usize) -> Result<(), String>) -> Result<(), String> {
        self.buf.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        self.device.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| e.to_string())?;
        let r = f(&self.buf.slice(..).get_mapped_range(), self.stride as usize);
        self.buf.unmap();
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(v: f64) -> Duration {
        Duration::from_secs_f64(v / 1000.0)
    }

    /// 届く時刻が揺れても、コマの間隔は信号の周期のまま
    #[test]
    fn clock_ignores_arrival_jitter() {
        let t0 = Instant::now();
        let mut k = Clock::new(t0);
        let fv = 55.459;
        let mut prev = k.at(65_530, t0, fv, false);
        for i in 1..2000u32 {
            let jitter = [0.0, 6.0, 1.0, 9.0, 3.0][i as usize % 5];
            let t = k.at(65_530u16.wrapping_add(i as u16),
                         t0 + ms(i as f64 * 1000.0 / fv + jitter), fv, false);
            assert!((t - prev - 1.0 / fv).abs() < 50e-6, "{i}: {}", t - prev);
            prev = t;
        }
    }

    /// 1枚届かなければ間隔が2倍になり、後ろはずれない
    #[test]
    fn clock_keeps_a_gap_for_a_missing_frame() {
        let t0 = Instant::now();
        let mut k = Clock::new(t0);
        k.at(1, t0, 50.0, false);
        k.at(2, t0 + ms(20.0), 50.0, false);
        assert!((k.at(4, t0 + ms(60.0), 50.0, false) - 0.06).abs() < 1e-6);
    }

    /// 番号が続いていても、大きくずれたら届いた時刻に合わせ直す。時刻は戻らない
    #[test]
    fn clock_resyncs_and_never_goes_back() {
        let t0 = Instant::now();
        let mut k = Clock::new(t0);
        k.at(1, t0, 50.0, false);
        assert!((k.at(2, t0 + ms(3000.0), 50.0, false) - 3.0).abs() < 1e-6);
        assert!(k.at(3, t0 + ms(100.0), 50.0, false) > 3.0);
    }

    /// 届くのが一時的に遅れて、後から追いついても、間隔は変わらない
    #[test]
    fn clock_rides_through_a_late_burst() {
        let t0 = Instant::now();
        let mut k = Clock::new(t0);
        let mut prev = k.at(0, t0, 50.0, false);
        for i in 1..200u16 {
            let late = if (100..115).contains(&i) { 150.0 - (i - 100) as f64 * 10.0 } else { 0.0 };
            let t = k.at(i, t0 + ms(i as f64 * 20.0 + late), 50.0, false);
            assert!((t - prev - 0.02).abs() < 20e-6, "{i}: {}", t - prev);
            prev = t;
        }
    }

    /// ずれたまま戻らなければ合わせ直す。切り替わりの間ならすぐ
    #[test]
    fn clock_resyncs_when_the_shift_stays() {
        for blank in [false, true] {
            let t0 = Instant::now();
            let mut k = Clock::new(t0);
            k.at(0, t0, 50.0, false);
            let first = (1..100u16).find(|&i| {
                let arr = i as f64 * 20.0 + 200.0;
                (k.at(i, t0 + ms(arr), 50.0, blank) - arr / 1000.0).abs() < 1e-6
            });
            assert_eq!(first, Some(if blank { 1 } else { Clock::PATIENCE as u16 }));
        }
    }

    /// 黒の間に付いたずれは、絵が戻る1枚で直す。戻った後は間隔を変えない
    #[test]
    fn clock_is_right_when_the_picture_returns() {
        let t0 = Instant::now();
        let mut k = Clock::new(t0);
        k.at(0, t0, 50.0, false);
        // 切り替わり: 番号は続くが、信号は 30ms 遅れて始まる。届くのは揺れる
        let arr = |i: u16| i as f64 * 20.0 + 30.0 + [6.0, 0.0, 9.0][i as usize % 3];
        for i in 1..12 {
            k.at(i, t0 + ms(arr(i)), 50.0, true);
        }
        for i in 12..200 {
            let t = k.at(i, t0 + ms(arr(i)), 50.0, false);
            assert!((t - (i as f64 * 0.02 + 0.03)).abs() < 1e-3, "{i}: {t}");
        }
    }

    /// 切り替わりの判定が後から出ても、その前に届いたフレームから黒にする
    #[test]
    fn view_blanks_frames_that_arrived_just_before_the_switch() {
        let t0 = Instant::now();
        let v = |at: f64, blank| View { at: t0 + ms(at), params: Default::default(), blank };
        // 周回は 16ms おき。116〜400ms が切り替わり中
        let views: VecDeque<_> = (0..40).map(|i| i as f64 * 16.0 + 4.0)
            .map(|at| v(at, (116.0..400.0).contains(&at))).collect();
        let blank = |t: f64| view_for(&views, t0 + ms(t)).unwrap().blank;
        assert!(!blank(10.0));
        assert!(blank(100.0));
        assert!(blank(140.0));
        assert!(!blank(480.0));
    }

    /// 描き方が 110ms おきにしか来なくても、切り替わりの前後を黒にする
    #[test]
    fn view_blanks_with_sparse_views() {
        let t0 = Instant::now();
        let v = |at: f64, blank| View { at: t0 + ms(at), params: Default::default(), blank };
        let views: VecDeque<_> = [v(0.0, false), v(110.0, false), v(220.0, true), v(330.0, false),
                                  v(440.0, false)].into();
        let blank = |t: f64| view_for(&views, t0 + ms(t)).unwrap().blank;
        assert!(!blank(40.0));
        assert!(blank(100.0));
        assert!(blank(200.0));
        assert!(blank(300.0));
        assert!(!blank(340.0));
    }

    #[test]
    fn size_must_be_even() {
        assert_eq!(parse_size("1440x1080"), Some((1440, 1080)));
        assert_eq!(parse_size("1441x1080"), None);
        assert_eq!(parse_size("1440"), None);
    }

    /// 1枚目が古い残り、その次の数枚が遅れていても、0 秒は本当の間隔に合う
    #[test]
    fn settle_skips_the_stale_frame_and_late_start() {
        let t0 = Instant::now();
        let ms = |v: f64| t0 + Duration::from_secs_f64(v / 1000.0);
        let mut s = Settle::new();
        let mut re = None;
        assert!(s.feed(9000, t0, 50.0, true, &mut re).is_none());
        let mut got = None;
        for k in 0..40u16 {
            let late = if k < 5 { 40.0 } else { (k % 3) as f64 };
            got = s.feed(100 + k, ms(100.0 + k as f64 * 20.0 + late), 50.0, true, &mut re);
            if got.is_some() {
                got = got.map(|g| (g.0, g.1 - Duration::from_secs_f64(k as f64 * 0.02)));
                break;
            }
        }
        // 仮の 0 秒は番号の続いた1枚目(古い残りの次)
        assert_eq!(re, Some(ms(140.0)));
        let off = got.unwrap().1.duration_since(ms(100.0)).as_secs_f64();
        assert!(off.abs() < 1e-4, "{off}");
    }
}
