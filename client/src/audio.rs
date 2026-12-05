//! AUDIOパケットの再生(cpal)。
//!
//! 受信スレッドが `AudioPlayer::push` でサンプルをリングバッファへ積み、cpalの
//! 出力コールバックが取り出して鳴らす。ネットワークのジッタを吸収するため、
//! 再生開始前に `prebuffer_ms` 分だけ溜める。溜まりすぎ(遅延の蓄積)は古い
//! サンプルを捨てて `max_ms` 以内に保つ。
//!
//! ボードのサンプルレート(48kHz, XO由来)と PC のオーディオデバイスのレートは
//! 独立した水晶なので長時間ではわずかにずれる。**実測 12.5ppm**(2.3時間で
//! 滞留が 72ms → 175ms に育った)。何もしないと上限240msに達して古いサンプルを
//! まとめて捨てるので、数時間ごとにプチッと鳴る。
//!
//! そこで読み出し側で連続的に吸収する(ASRC)。滞留量が目標から離れた分だけ
//! 読み出しの歩幅を ±0.1% の範囲で変え、線形補間で出す。12.5ppm を打ち消すのに
//! 必要な歩幅は 0.00125% なので、可聴域から桁で下にある。

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

/// 副系統(S/PDIF を混ぜる)の設定。
///
/// ★**AudioStats に置いてはいけない。** AudioStats は AudioPlayer と一緒に
///   出力デバイスやソースを切り替えるたびに作り直される。「混ぜたい」という
///   意思はアプリ側の設定であって再生器の状態ではないので、再生器より長生きする
///   場所に置く。ここを間違えると、再生器が作り直された瞬間に S/PDIF が黙って
///   落ち、パネルを開くまで戻らない(実際そうなった)。
#[derive(Debug)]
pub struct AuxCtl {
    pub on: AtomicBool,
    pub gain_bits: AtomicU32,
}

impl Default for AuxCtl {
    fn default() -> Self {
        Self { on: AtomicBool::new(false), gain_bits: AtomicU32::new(1.0f32.to_bits()) }
    }
}

impl AuxCtl {
    pub fn set(&self, on: bool, gain: f32) {
        self.on.store(on, Ordering::Relaxed);
        self.gain_bits.store(gain.to_bits(), Ordering::Relaxed);
    }
}

pub struct AudioStats {
    /// 現在のバッファ長[フレーム]
    pub buffered: AtomicU64,
    /// 枯渇(無音で埋めた)回数
    pub underruns: AtomicU64,
    /// 溢れて捨てたフレーム数
    pub dropped: AtomicU64,
    /// 受信したAUDIOパケット数
    pub packets: AtomicU64,
    /// デバイスの実サンプルレート
    pub device_rate: AtomicU64,
    /// 主系統の**入力**レート。デバイス側とは別物。
    /// ★S/PDIF を主系統に選んだときも状態を見たいので、副系統と同じように記録する。
    pub src_rate: AtomicU64,
    /// 再生中か(プリバッファ完了)
    pub playing: AtomicBool,
    /// 音量。f32をビットパターンで持つ(コールバックからロックなしで読むため)。
    /// 1.0=原音、0.0=無音。1.0超も許すが、クリップは出力時に飽和させる。
    pub gain_bits: AtomicU32,

    // --- 副系統(S/PDIF を主系統へ混ぜる)の統計 ---
    pub aux_buffered: AtomicU64,
    pub aux_underruns: AtomicU64,
    pub aux_packets: AtomicU64,
    /// 副系統の実サンプルレート(S/PDIF は 44.1kHz のこともある)
    pub aux_rate: AtomicU64,

    // --- 枯渇の切り分け ---
    // ★**枯渇は回数だけでは原因が分からない。** 溜めは約80msあり、ボードと
    //   PC の水晶差(数十ppm)は ASRC が吸収しているので、枯渇するのは
    //   「音声が76ms以上届かなかった」か「出力側が一度に大きく読んだ」かの
    //   どちらか。届いていない時間と1回の読み出し量を並べて見れば分けられる。
    /// 時刻の基準。以下の *_us はここからの経過[µs]
    pub epoch: std::time::Instant,
    /// 最後に主系統の音声を積んだ時刻
    pub last_push_us: AtomicU64,
    /// 主系統の到着間隔の最大[µs](開いてから)。枯渇しなくても近い所まで来ていたかが分かる
    pub arrival_gap_max_us: AtomicU64,
    /// 最後に枯渇した時刻(0=まだ)
    pub last_underrun_us: AtomicU64,
    /// 最後に枯渇した瞬間、最後の到着から何µs経っていたか
    pub last_underrun_gap_us: AtomicU64,
    /// 出力コールバック1回で要求されたフレーム数の最大
    pub cb_frames_max: AtomicU64,
    /// 出力側の遅延[µs]: いま書いたサンプルが実際に鳴るまで(デバイスとOSの分)。
    /// 体感の遅延はおおよそ「溜め + これ」。溜めだけ削っても、ここが大きいと縮まない
    pub out_latency_us: AtomicU64,
    /// 実際に頼んだデバイスのバッファ[フレーム](0=デバイス任せ)
    pub dev_buffer_frames: AtomicU64,
    /// レベルメーター用: 前回取り出してからの L/R のピーク(振幅)。主系統の音量と
    /// ミュートを掛ける前、S/PDIF を混ぜた後。正の f32 のビット列は大小の順が数値と同じなので fetch_max で積める
    pub peak_bits: [AtomicU32; 2],
}

impl AudioStats {
    pub fn now_us(&self) -> u64 {
        self.epoch.elapsed().as_micros() as u64
    }

    /// 出力コールバック1回分のピークを積む(meter.rs が取り出す)
    pub fn note_peaks(&self, l: f32, r: f32) {
        self.peak_bits[0].fetch_max(l.abs().to_bits(), Ordering::Relaxed);
        self.peak_bits[1].fetch_max(r.abs().to_bits(), Ordering::Relaxed);
    }

    /// 前回からのピークを取り出して 0 に戻す
    pub fn take_peaks(&self) -> [f32; 2] {
        self.peak_bits.each_ref().map(|b| f32::from_bits(b.swap(0, Ordering::Relaxed)))
    }
}

impl Default for AudioStats {
    fn default() -> Self {
        Self {
            buffered: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            packets: AtomicU64::new(0),
            device_rate: AtomicU64::new(0),
            src_rate: AtomicU64::new(0),
            playing: AtomicBool::new(false),
            gain_bits: AtomicU32::new(1.0f32.to_bits()),
            aux_buffered: AtomicU64::new(0),
            aux_underruns: AtomicU64::new(0),
            aux_packets: AtomicU64::new(0),
            aux_rate: AtomicU64::new(0),
            epoch: std::time::Instant::now(),
            last_push_us: AtomicU64::new(0),
            arrival_gap_max_us: AtomicU64::new(0),
            last_underrun_us: AtomicU64::new(0),
            last_underrun_gap_us: AtomicU64::new(0),
            cb_frames_max: AtomicU64::new(0),
            out_latency_us: AtomicU64::new(0),
            dev_buffer_frames: AtomicU64::new(0),
            peak_bits: [AtomicU32::new(0), AtomicU32::new(0)],
        }
    }
}

/// 滞留量から次の読み出し歩幅を決める。**ゆっくり動かすこと。**
///
/// 速く動かすと音程が揺れて聞こえる。滞留が目標から離れた割合に比例して歩幅を
/// 変える比例制御で、定常偏差は残るがそれでよい: 12.5ppm を打ち消すのに必要なのは
/// 滞留が目標より 1.25% 多い状態(80msなら+1ms)で、遅延としては無視できる。
///
/// 歩幅は ±0.1%(1000ppm)で頭打ちにする。打ち消したいのは十数ppmなので桁で余る。
fn track_ratio(ratio: f64, base: f64, have: f64, target: f64) -> f64 {
    let err = ((have - target) / target.max(1.0)).clamp(-1.0, 1.0);
    let want = (base * (1.0 + err * 0.001)).clamp(base * 0.999, base * 1.001);
    ratio + (want - ratio) * 0.05
}

struct Ring {
    /// s16 のインターリーブ列(L,R,L,R,...)
    buf: std::collections::VecDeque<i16>,
    /// プリバッファ達成後に true
    started: bool,
    // --- 非同期サンプルレート変換(ASRC)の状態 ---
    /// 補間の左右の入力フレーム
    a: (f32, f32),
    b: (f32, f32),
    /// a と b の間の位置 [0,1)
    frac: f64,
    /// 出力1フレームあたり進む入力フレーム数。base_ratio からのずれが追従量
    ratio: f64,
    /// 入力レート / 出力レート。
    ///
    /// ★**ここを 1.0 決め打ちにしてはいけない。** 追従は ±0.1% しか動かないので、
    ///   レートが本当に違う入力(S/PDIF は 44.1kHz のことがある)では
    ///   追いつかず、バッファが片方向に溢れるか枯れる。アナログ系統は
    ///   PCM1808 の 48kHz 固定なので今まで表面化しなかっただけ。
    base_ratio: f64,
    /// a,b を読み込んだか(枯渇後は読み直す)
    primed: bool,
    /// このコールバックで枯渇したか(回数を数えるための一時フラグ)
    dry: bool,
}

impl Ring {
    /// 送られてきたレートに合わせて基準比を決める。
    /// 変化したときだけ動かす(毎パケット書き換えると追従が乱れる)。
    fn set_source_rate(&mut self, src_hz: u32, dev_hz: u32) {
        if src_hz == 0 || dev_hz == 0 {
            return;
        }
        // ★**素直に信じない。** gateware の rate_hz は「1秒間に数えたフレーム数」
        //   なので、ロックした直後の1秒は途中までの値(12000 など)が乗る。
        //   そのまま基準比にすると 1/4 の速さで鳴って、次の1秒まで直らない。
        //   実在するレートの範囲から外れた値は無視する。
        if !(32_000..=192_000).contains(&src_hz) {
            return;
        }
        let base = src_hz as f64 / dev_hz as f64;
        if (base - self.base_ratio).abs() > 1e-4 {
            self.base_ratio = base;
            self.ratio = base;
        }
    }

    /// ASRC を1フレーム進めて出力を返す。枯渇したら None(呼び側は無音を出す)。
    /// 枯渇したら `dry` を立てるので、呼び側はコールバックあたり1回だけ数える。
    fn next_frame(&mut self) -> Option<(f32, f32)> {
        if !self.primed {
            match (self.pop_frame(), self.pop_frame()) {
                (Some(a), Some(b)) => {
                    self.a = a; self.b = b; self.frac = 0.0; self.primed = true;
                }
                _ => { self.started = false; self.dry = true; return None; }
            }
        }
        let t = self.frac as f32;
        let out = (self.a.0 + (self.b.0 - self.a.0) * t,
                   self.a.1 + (self.b.1 - self.a.1) * t);
        self.frac += self.ratio;
        while self.frac >= 1.0 {
            match self.pop_frame() {
                Some(nx) => { self.a = self.b; self.b = nx; self.frac -= 1.0; }
                None => {
                    self.started = false;
                    self.primed = false;
                    self.dry = true;
                    break;
                }
            }
        }
        Some(out)
    }

    fn pop_frame(&mut self) -> Option<(f32, f32)> {
        let l = self.buf.pop_front()?;
        let r = self.buf.pop_front()?;
        Some((l as f32 / 32768.0, r as f32 / 32768.0))
    }
}

/// 再生バッファへ積む側の口。受信スレッドへ渡すために再生器から切り出してある。
///
/// ★**音声は受信スレッドで直接積む。** 以前は映像と同じキュー(約0.34秒分)を
///   通って組立スレッドで積んでいたので、組立が76ms止まるだけで(パケットは
///   1つも失われていないのに)音声だけ枯渇した。cpal::Stream は Send とは
///   限らないので再生器ごとは渡さず、リングと統計だけを持つこれを渡す。
#[derive(Clone)]
pub struct AudioFeed {
    ring: Arc<Mutex<Ring>>,
    /// 副系統(S/PDIF)。主系統に混ぜて出す
    aux_ring: Arc<Mutex<Ring>>,
    pub stats: Arc<AudioStats>,
    /// 再生するsource(0=RGB端子音声, 1=MSX(ミニDIN8), 2=S/PDIF, 3=コンポジット)
    pub source: u8,
    max_frames: usize,
}

pub struct AudioPlayer {
    /// 積む側。受信スレッドへはこれの複製を渡す
    pub feed: AudioFeed,
    /// 副系統の設定。再生器より長生きする(作り直しても設定が消えないように)
    pub aux: Arc<AuxCtl>,
    pub stats: Arc<AudioStats>,
    /// 実際に開いたデバイス名(UI表示用)
    pub device_name: String,
    /// 再生するsource(0=RGB端子音声, 1=MSX(ミニDIN8), 2=S/PDIF, 3=コンポジット)
    pub source: u8,
    /// Drop時にストリームを止める。保持するだけでよい。
    _stream: Option<cpal::Stream>,
}

/// 利用可能な出力デバイス名の一覧(UIの選択肢用)。
pub fn output_devices() -> Vec<String> {
    let host = cpal::default_host();
    match host.output_devices() {
        Ok(it) => it
            .filter_map(|d| d.description().ok().map(|x| x.name().to_string()))
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// 既定出力デバイスの名前(UIで「既定」を示すため)。
pub fn default_output_device_name() -> Option<String> {
    let d = cpal::default_host().default_output_device()?;
    d.description().ok().map(|x| x.name().to_string())
}

/// 溜め量に見合ったデバイスのバッファ[フレーム]。None ならデバイス任せ。
///
/// ★**溜めを削るならデバイスのバッファも削る。** macOS の既定は 512フレーム
///   (48kHzで10.7ms)で、コールバックはその単位でまとめて読む。溜め20msに
///   対して1回で10.7ms持っていかれると、パケットの到着(5ms刻み)との兼ね合いで
///   すぐ底を突く。溜めの1/4程度(2の冪、64..512)にする。溜めが大きいときは
///   既定のまま(今まで実績のある動作を変えない)。
fn device_buffer_frames(prebuffer_frames: usize, supported: &cpal::SupportedBufferSize)
    -> Option<u32>
{
    if prebuffer_frames >= 2048 {
        return None;
    }
    let want = ((prebuffer_frames / 4).max(64) as u32).next_power_of_two().min(512);
    // 2の冪に切り上げると1/4を超えるので、1段下げる
    let want = if want as usize > prebuffer_frames / 4 && want > 64 { want / 2 } else { want };
    match supported {
        cpal::SupportedBufferSize::Range { min, max } => Some(want.clamp(*min, *max)),
        cpal::SupportedBufferSize::Unknown => Some(want),
    }
}

impl AudioPlayer {
    /// 出力デバイスを開いて再生を始める。デバイスが無い/開けない場合も
    /// Err にせず「再生なし」で動作継続できるよう Option を返す。
    /// device_name=None なら既定デバイス。
    pub fn new(
        source: u8,
        prebuffer_ms: u32,
        max_ms: u32,
        device_name: Option<&str>,
        aux: Arc<AuxCtl>,
    ) -> Option<Self> {
        let host = cpal::default_host();
        let device = match device_name {
            Some(want) => host
                .output_devices()
                .ok()?
                .find(|d| {
                    d.description().map(|x| x.name() == want).unwrap_or(false)
                })
                .or_else(|| host.default_output_device())?,
            None => host.default_output_device()?,
        };
        let dev_name = device
            .description()
            .map(|x| x.name().to_string())
            .unwrap_or_default();
        let cfg = device.default_output_config().ok()?;
        let device_rate = cfg.sample_rate();
        let channels = cfg.channels() as usize;

        let prebuffer_frames = (device_rate as u64 * prebuffer_ms as u64 / 1000) as usize;
        let max_frames = (device_rate as u64 * max_ms as u64 / 1000) as usize;

        let ring = Arc::new(Mutex::new(Ring {
            buf: std::collections::VecDeque::with_capacity(max_frames * 2 + 4096),
            started: false,
            a: (0.0, 0.0),
            b: (0.0, 0.0),
            frac: 0.0,
            ratio: 1.0,
            base_ratio: 1.0,
            primed: false,
            dry: false,
        }));
        // 副系統(S/PDIF を混ぜる)。使わなくても確保しておく——ON にした瞬間から
        // 積めるようにしておかないと、切り替えでデバイスを開き直すことになる。
        let aux_ring = Arc::new(Mutex::new(Ring {
            buf: std::collections::VecDeque::with_capacity(max_frames * 2 + 4096),
            started: false,
            a: (0.0, 0.0),
            b: (0.0, 0.0),
            frac: 0.0,
            ratio: 1.0,
            base_ratio: 1.0,
            primed: false,
            dry: false,
        }));
        let stats = Arc::new(AudioStats::default());
        stats.device_rate.store(device_rate as u64, Ordering::Relaxed);

        let ring_cb = ring.clone();
        let aux_cb = aux_ring.clone();
        let aux_ctl = aux.clone();
        let stats_cb = stats.clone();
        let err_fn = |e| eprintln!("audio stream error: {e}");

        // 出力は f32 に限定(macOS/CoreAudioの既定。他形式は必要になったら追加)
        if cfg.sample_format() != cpal::SampleFormat::F32 {
            eprintln!(
                "audio: 未対応のサンプル形式 {:?} なので再生しません",
                cfg.sample_format()
            );
            return None;
        }
        let mut stream_cfg = cfg.config();
        let dev_buf = device_buffer_frames(prebuffer_frames, cfg.buffer_size());
        if let Some(n) = dev_buf {
            stream_cfg.buffer_size = cpal::BufferSize::Fixed(n);
        }
        stats.dev_buffer_frames.store(dev_buf.unwrap_or(0) as u64, Ordering::Relaxed);
        let data_cb =
                move |out: &mut [f32], info: &cpal::OutputCallbackInfo| {
                    let ts = info.timestamp();
                    stats_cb.out_latency_us.store(
                        ts.playback.duration_since(ts.callback).as_micros() as u64,
                        Ordering::Relaxed);
                    let mut m = ring_cb.lock().unwrap();
                    let mut x = aux_cb.lock().unwrap();
                    // 音量はコールバックの頭で1回読む(ブロック内で一定にする)
                    let gain = f32::from_bits(stats_cb.gain_bits.load(Ordering::Relaxed));
                    let aux_gain = f32::from_bits(aux_ctl.gain_bits.load(Ordering::Relaxed));
                    let aux_on = aux_ctl.on.load(Ordering::Relaxed);
                    stats_cb.cb_frames_max
                        .fetch_max((out.len() / channels.max(1)) as u64, Ordering::Relaxed);

                    // プリバッファに満たない間は無音(頭切れ/断続を防ぐ)。
                    // ★**系統ごとに独立に待つ。** 副系統(S/PDIF)は繋がっていない
                    //   ことが普通なので、そちらの充填を待つと主系統まで鳴らなくなる。
                    if !m.started && m.buf.len() >= prebuffer_frames * 2 {
                        m.started = true;
                        stats_cb.playing.store(true, Ordering::Relaxed);
                    }
                    if aux_on && !x.started && x.buf.len() >= prebuffer_frames * 2 {
                        x.started = true;
                    }
                    if !m.started && !(aux_on && x.started) {
                        out.fill(0.0);
                        stats_cb.buffered.store((m.buf.len() / 2) as u64, Ordering::Relaxed);
                        return;
                    }

                    // --- ASRC の追従。**ゆっくり動かす。** 速く動かすと音程が
                    //     揺れて聞こえる。滞留がプリバッファ量から離れた割合に
                    //     比例して歩幅を変える比例制御で、12.5ppm を打ち消すのに
                    //     必要なのは滞留が目標より 1.25% 多い状態(80msなら+1ms)。
                    let have = (m.buf.len() / 2) as f64;
                    m.ratio = track_ratio(m.ratio, m.base_ratio, have, prebuffer_frames as f64);
                    let have_x = (x.buf.len() / 2) as f64;
                    x.ratio = track_ratio(x.ratio, x.base_ratio, have_x, prebuffer_frames as f64);

                    // ★**枯渇は「回数」で数える。** 以前はサンプルフレームごとに
                    //   +1 していたので、1回の枯渇でコールバックの残り全部
                    //   (512フレームなら最大512)が加算され、数として読めなかった。
                    m.dry = false;
                    x.dry = false;
                    let (mut pk_l, mut pk_r) = (0.0f32, 0.0f32);
                    for f in out.chunks_mut(channels) {
                        let (mut lf, mut rf) = (0.0f32, 0.0f32);
                        // メーター用: 主系統の音量(とミュート)を掛ける前の値
                        let (mut ml, mut mr) = (0.0f32, 0.0f32);
                        if m.started {
                            if let Some((a, b)) = m.next_frame() {
                                lf += a * gain;
                                rf += b * gain;
                                ml += a;
                                mr += b;
                            }
                        }
                        if aux_on && x.started {
                            if let Some((a, b)) = x.next_frame() {
                                lf += a * aux_gain;
                                rf += b * aux_gain;
                                ml += a * aux_gain;
                                mr += b * aux_gain;
                            }
                        }
                        // ★**混ぜてから飽和させる。** 系統ごとにクリップすると、
                        //   片方が歪んでいるのか合計で溢れたのかが分からなくなる。
                        pk_l = pk_l.max(ml.abs());
                        pk_r = pk_r.max(mr.abs());
                        let (lf, rf) = (lf.clamp(-1.0, 1.0), rf.clamp(-1.0, 1.0));
                        for (i, sm) in f.iter_mut().enumerate() {
                            // ステレオ以上は L,R を先頭2chへ、残りは0
                            *sm = match i { 0 => lf, 1 => rf, _ => 0.0 };
                        }
                    }
                    stats_cb.note_peaks(pk_l, pk_r);
                    if m.dry {
                        stats_cb.playing.store(false, Ordering::Relaxed);
                        stats_cb.underruns.fetch_add(1, Ordering::Relaxed);
                        let now = stats_cb.now_us();
                        let last = stats_cb.last_push_us.load(Ordering::Relaxed);
                        stats_cb.last_underrun_gap_us
                            .store(now.saturating_sub(last), Ordering::Relaxed);
                        stats_cb.last_underrun_us.store(now.max(1), Ordering::Relaxed);
                    }
                    if x.dry {
                        stats_cb.aux_underruns.fetch_add(1, Ordering::Relaxed);
                    }
                    stats_cb.buffered.store((m.buf.len() / 2) as u64, Ordering::Relaxed);
                    stats_cb
                        .aux_buffered
                        .store((x.buf.len() / 2) as u64, Ordering::Relaxed);
                };
        // ★**固定バッファを断られたらデバイス任せで開き直す。** 複数出力装置など、
        //   指定の大きさを受け付けない出力がある。開けないよりは遅延が大きい方がよい。
        let stream = match device.build_output_stream(stream_cfg.clone(), data_cb.clone(), err_fn, None) {
            Ok(st) => st,
            Err(e) if dev_buf.is_some() => {
                eprintln!("audio: デバイスのバッファ {} フレームを断られたので既定で開きます: {e}",
                          dev_buf.unwrap());
                stats.dev_buffer_frames.store(0, Ordering::Relaxed);
                device.build_output_stream(cfg.config(), data_cb, err_fn, None).ok()?
            }
            Err(_) => return None,
        };
        stream.play().ok()?;

        Some(Self {
            feed: AudioFeed { ring, aux_ring, stats: stats.clone(), source, max_frames },
            aux,
            stats,
            device_name: dev_name,
            source,
            _stream: Some(stream),
        })
    }

    /// 音量を設定する(1.0=原音)。コールバックは次のブロックから反映する。
    pub fn set_gain(stats: &AudioStats, gain: f32) {
        stats.gain_bits.store(gain.to_bits(), Ordering::Relaxed);
    }
}

impl AudioFeed {
    /// デバイスを開かずに積む口だけ作る(試験用)
    #[cfg(test)]
    pub fn for_test(source: u8) -> Self {
        let ring = || Arc::new(Mutex::new(Ring {
            buf: Default::default(), started: false,
            a: (0.0, 0.0), b: (0.0, 0.0), frac: 0.0,
            ratio: 1.0, base_ratio: 1.0, primed: false, dry: false,
        }));
        let stats = Arc::new(AudioStats::default());
        stats.device_rate.store(48_000, Ordering::Relaxed);
        Self { ring: ring(), aux_ring: ring(), stats, source, max_frames: 48_000 }
    }

    /// AUDIOパケットのペイロード(s16le L/R interleaved)を積む。
    pub fn push(&self, samples: &[u8], rate_hz: u32) {
        self.stats.src_rate.store(rate_hz as u64, Ordering::Relaxed);
        let now = self.stats.now_us();
        let prev = self.stats.last_push_us.swap(now, Ordering::Relaxed);
        if prev != 0 {
            self.stats.arrival_gap_max_us.fetch_max(now - prev, Ordering::Relaxed);
        }
        let mut r = self.ring.lock().unwrap();
        r.set_source_rate(rate_hz, self.stats.device_rate.load(Ordering::Relaxed) as u32);
        for c in samples.chunks_exact(2) {
            r.buf.push_back(i16::from_le_bytes([c[0], c[1]]));
        }
        // 溜まりすぎ(遅延の蓄積)は古い方を捨てて上限内に保つ
        let max = self.max_frames * 2;
        if r.buf.len() > max {
            let excess = r.buf.len() - max;
            r.buf.drain(..excess);
            self.stats
                .dropped
                .fetch_add((excess / 2) as u64, Ordering::Relaxed);
        }
        self.stats.packets.fetch_add(1, Ordering::Relaxed);
        self.stats
            .buffered
            .store((r.buf.len() / 2) as u64, Ordering::Relaxed);
    }

    /// 副系統(S/PDIF)へ積む。主系統とは別のリング・別のレート・別の音量。
    pub fn push_aux(&self, samples: &[u8], rate_hz: u32) {
        let mut r = self.aux_ring.lock().unwrap();
        r.set_source_rate(rate_hz, self.stats.device_rate.load(Ordering::Relaxed) as u32);
        for c in samples.chunks_exact(2) {
            r.buf.push_back(i16::from_le_bytes([c[0], c[1]]));
        }
        // 溜まりすぎ(遅延の蓄積)は古い方を捨てて上限内に保つ
        let max = self.max_frames * 2;
        if r.buf.len() > max {
            let excess = r.buf.len() - max;
            // ★溢れを主系統と混ぜて数えない。どちらが詰まったのか分からなくなる
            r.buf.drain(..excess);
        }
        self.stats.aux_packets.fetch_add(1, Ordering::Relaxed);
        self.stats
            .aux_buffered
            .store((r.buf.len() / 2) as u64, Ordering::Relaxed);
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    /// ボードとPCの水晶のずれを ASRC が吸収すること。
    ///
    /// ★実機で 2.3時間に滞留が 72ms → 175ms に育った(12.5ppm)。何もしないと
    ///   上限240msに達して古いサンプルをまとめて捨てるので、数時間ごとにプチッと鳴る。
    ///   ここではその状況を早送りで再現し、**追従があれば発散しない**ことを見る。
    fn simulate(drift_ppm: f64, track: bool) -> (f64, f64) {
        let rate = 48000.0f64;
        let target = rate * 0.080;             // プリバッファ 80ms
        let max = rate * 0.240;                // 上限 240ms
        let block = 512.0;                     // コールバック1回のフレーム数
        let mut have = target;
        let mut ratio = 1.0f64;
        let mut peak: f64 = have;
        // 4時間ぶん回す。12.5ppm なら 80ms から上限240msまで 3.6時間かかる
        // (実測の 2.3時間で +103ms = 44.8ms/時 と一致する)
        let blocks = (rate * 3600.0 * 4.0 / block) as usize;
        for _ in 0..blocks {
            if track {
                ratio = track_ratio(ratio, 1.0, have, target);
            }
            // 生産は drift ぶん速い/遅い、消費は歩幅ぶん
            have += block * ((1.0 + drift_ppm * 1e-6) - ratio);
            if have > max {
                have = max;                    // 実装と同じく捨てる
            }
            if have < 0.0 {
                have = 0.0;
            }
            peak = peak.max(have);
        }
        (have, peak / rate * 1000.0)
    }

    #[test]
    fn asrc_absorbs_clock_drift() {
        let rate = 48000.0f64;
        let target_ms = 80.0;
        // 追従なし: 実機と同じ 12.5ppm で上限240msまで育つ
        let (_, peak_off) = simulate(12.5, false);
        assert!(peak_off >= 239.0,
                "追従なしで上限に達しない = 試験になっていない: 最大 {peak_off:.0}ms");
        // 追従あり: 目標付近に収まる
        let (end_on, peak_on) = simulate(12.5, true);
        let end_ms = end_on / rate * 1000.0;
        assert!((end_ms - target_ms).abs() < 8.0,
                "4時間後の滞留が目標から離れた: {end_ms:.1}ms(目標 {target_ms}ms)");
        assert!(peak_on < 120.0, "途中で膨らみすぎ: 最大 {peak_on:.0}ms");
        // 逆向き(PCが速い)でも枯渇しない
        let (end_neg, _) = simulate(-12.5, true);
        let neg_ms = end_neg / rate * 1000.0;
        assert!((neg_ms - target_ms).abs() < 8.0,
                "逆向きのずれで滞留がずれた: {neg_ms:.1}ms");
    }

    /// 歩幅の変化量が可聴域から桁で下にあること(音程が揺れて聞こえないこと)
    #[test]
    fn asrc_correction_is_inaudible() {
        let mut ratio = 1.0f64;
        for _ in 0..10000 {
            ratio = track_ratio(ratio, 1.0, 48000.0 * 0.240, 48000.0 * 0.080);
        }
        assert!(ratio <= 1.001 + 1e-9, "歩幅が上限を超えた: {ratio}");
        // 滞留が上限まで振れても補正は 0.1% = 約1.7セント
        let cents = 1200.0 * (ratio.ln() / 2.0f64.ln());
        assert!(cents.abs() < 3.0, "音程が {cents:.2} セント動く(3セント未満に)");
    }
}

#[cfg(test)]
mod rate_tests {
    use super::*;

    fn ring() -> Ring {
        Ring {
            buf: Default::default(), started: false,
            a: (0.0, 0.0), b: (0.0, 0.0), frac: 0.0,
            ratio: 1.0, base_ratio: 1.0, primed: false, dry: false,
        }
    }

    /// ★**44.1kHz の入力を 48kHz のデバイスへ出せること。**
    ///   追従は基準比の ±0.1% しか動かないので、基準比を入れずに 1.0 のままだと
    ///   1秒あたり 3900 フレームぶん食い違い、バッファが片方向に振り切れる。
    ///   S/PDIF を混ぜる以上ここは避けて通れない(アナログ系統は 48kHz 固定
    ///   だったので今まで表面化していなかった)。
    #[test]
    fn base_ratio_follows_the_source_rate() {
        let mut r = ring();
        r.set_source_rate(44_100, 48_000);
        assert!((r.base_ratio - 44_100.0 / 48_000.0).abs() < 1e-9, "{}", r.base_ratio);
        // 追従はその周りだけを動く
        let tracked = track_ratio(r.ratio, r.base_ratio, 100.0, 100.0);
        assert!((tracked - r.base_ratio).abs() < r.base_ratio * 0.002,
                "基準比から離れた: {tracked}");
    }

    /// 同じレートが続く間は基準比を動かさない(毎パケット書き換えると追従が乱れる)
    #[test]
    fn base_ratio_is_stable_for_the_same_rate() {
        let mut r = ring();
        r.set_source_rate(48_000, 48_000);
        r.ratio = 1.0005;                 // 追従で動いた状態
        r.set_source_rate(48_000, 48_000);
        assert_eq!(r.ratio, 1.0005, "同じレートなのに追従値が捨てられた");
    }

    /// レートが変わったら入れ直す(S/PDIF は機器を差し替えると変わる)
    #[test]
    fn base_ratio_resets_when_the_rate_changes() {
        let mut r = ring();
        r.set_source_rate(48_000, 48_000);
        r.set_source_rate(44_100, 48_000);
        assert!((r.ratio - 44_100.0 / 48_000.0).abs() < 1e-9, "{}", r.ratio);
    }

    /// 0 は無視する(MODE/AUDIO が来る前のレート未確定を踏まない)
    #[test]
    fn zero_rate_is_ignored() {
        let mut r = ring();
        r.set_source_rate(0, 48_000);
        assert_eq!(r.base_ratio, 1.0);
    }
}

/// iOS の音声セッションを「再生」カテゴリにする。**出力を開く前に呼ぶこと。**
///
/// 既定の SoloAmbient のままだと、本体横の消音スイッチで音が出なくなる
/// (ゲームの音を聴くアプリでは不具合にしか見えない)。cpal はカテゴリに
/// 触らないので、こちらで決める。
#[cfg(target_os = "ios")]
pub fn prepare_session() {
    use objc2_avf_audio::{AVAudioSession, AVAudioSessionCategoryPlayback};
    unsafe {
        let session = AVAudioSession::sharedInstance();
        if let Some(cat) = AVAudioSessionCategoryPlayback {
            if let Err(e) = session.setCategory_error(cat) {
                eprintln!("audio: AVAudioSession のカテゴリを設定できない: {e:?}");
            }
        }
        if let Err(e) = session.setActive_error(true) {
            eprintln!("audio: AVAudioSession を有効にできない: {e:?}");
        }
    }
}

#[cfg(not(target_os = "ios"))]
pub fn prepare_session() {}

/// 実測レートを「標準レート + ずれ[ppm]」として言い表す。
///
/// ★**丸めない。** 44101 を 44100 と表示してしまうと、本当に非標準のレート
///   (壊れた復号や未対応の機器)が来たときに気づけなくなる。実際 S/PDIF の
///   復号が壊れていたとき 24645 という値が出ていて、それが異常だと一目で
///   分かることに価値があった。
///
///   一方で 1Hz の差は 44.1kHz では 23ppm でしかなく、水晶の公差(±20〜100ppm)
///   の範囲内。**送出側とボードの水晶がずれているという事実**であって異常では
///   ないので、そう読めるように出す。
pub fn describe_rate(hz: u32) -> String {
    const STD: [u32; 6] = [32_000, 44_100, 48_000, 88_200, 96_000, 192_000];
    // 公差の広い水晶でも 200ppm 程度。それを超えるものは標準レートと呼べない
    const TOL_PPM: i64 = 500;
    for std in STD {
        let ppm = (hz as i64 - std as i64) * 1_000_000 / std as i64;
        if ppm.abs() <= TOL_PPM {
            let name = if std % 1000 == 0 {
                format!("{}kHz", std / 1000)
            } else {
                format!("{:.1}kHz", std as f32 / 1000.0)
            };
            return if ppm == 0 {
                name
            } else {
                format!("{name} ({ppm:+}ppm)")
            };
        }
    }
    format!("{hz} Hz")
}

#[cfg(test)]
mod rate_name_tests {
    use super::describe_rate;

    /// ちょうどなら素直に出す
    #[test]
    fn exact_rates_are_plain() {
        assert_eq!(describe_rate(48_000), "48kHz");
        assert_eq!(describe_rate(44_100), "44.1kHz");
    }

    /// 水晶差はずれとして出す(丸めて隠さない)
    #[test]
    fn small_offsets_are_shown_as_ppm() {
        assert_eq!(describe_rate(44_101), "44.1kHz (+22ppm)");
        assert_eq!(describe_rate(47_998), "48kHz (-41ppm)");
    }

    /// ★**標準外はそのまま出す。** 復号が壊れているときの 24645 のような値が
    ///   「44.1kHz」に化けると、異常を見逃す。
    #[test]
    fn non_standard_rates_stay_raw() {
        assert_eq!(describe_rate(24_645), "24645 Hz");
        assert_eq!(describe_rate(25_314), "25314 Hz");
    }

    /// 公差を超えたものは標準レート扱いしない
    #[test]
    fn far_offsets_are_not_snapped() {
        assert_eq!(describe_rate(44_200), "44200 Hz");
    }
}

#[cfg(test)]
mod low_latency_tests {
    use super::*;

    /// 溜めが大きいときはデバイス任せ(実績のある動作を変えない)、
    /// 小さいときは溜めの1/4以下の2の冪にする
    #[test]
    fn device_buffer_follows_prebuffer() {
        let any = cpal::SupportedBufferSize::Range { min: 15, max: 4096 };
        assert_eq!(device_buffer_frames(3840, &any), None);       // 80ms
        assert_eq!(device_buffer_frames(2880, &any), None);       // 60ms
        assert_eq!(device_buffer_frames(1920, &any), Some(256));  // 40ms
        assert_eq!(device_buffer_frames(960, &any), Some(128));   // 20ms
        assert_eq!(device_buffer_frames(480, &any), Some(64));    // 10ms
        // デバイスの範囲には従う
        let narrow = cpal::SupportedBufferSize::Range { min: 256, max: 4096 };
        assert_eq!(device_buffer_frames(960, &narrow), Some(256));
    }

    /// ★**実際の届き方で、溜め20msでも枯渇せず目標付近に留まること。**
    ///   ボードは 240フレーム(5ms)ずつまとめて送り、出力は 128フレームずつ
    ///   読む。平均だけ見る試験だと、この「のこぎり波」で底を突くのを見逃す。
    ///   水晶差は実測の約50ppm(PCが速い)に余裕を見て100ppm。
    #[test]
    fn small_buffer_survives_packet_granularity() {
        let pre = 960usize;            // 20ms
        let pkt = 240usize;            // 5ms/パケット
        let cb = 128usize;
        let drift = 100e-6;            // 入力が 100ppm 遅い = PCが速い
        let mut r = Ring {
            buf: Default::default(), started: false,
            a: (0.0, 0.0), b: (0.0, 0.0), frac: 0.0,
            ratio: 1.0, base_ratio: 1.0, primed: false, dry: false,
        };
        let mut next_pkt = 0.0f64;     // 次のパケット到着[出力フレーム時刻]
        let mut underruns = 0;
        let (mut lo, mut hi) = (usize::MAX, 0usize);
        // 10分ぶん
        let cbs = 48_000 * 600 / cb;
        for i in 0..cbs {
            let t = (i * cb) as f64;
            while next_pkt <= t {
                for _ in 0..pkt { r.buf.push_back(0); r.buf.push_back(0); }
                next_pkt += pkt as f64 * (1.0 + drift);
            }
            if !r.started && r.buf.len() >= pre * 2 { r.started = true; }
            if !r.started { continue; }
            let have = (r.buf.len() / 2) as f64;
            r.ratio = track_ratio(r.ratio, r.base_ratio, have, pre as f64);
            r.dry = false;
            for _ in 0..cb {
                r.next_frame();
            }
            if r.dry { underruns += 1; }
            if i > cbs / 10 {           // 立ち上がりを除いて溜めの幅を見る
                lo = lo.min(r.buf.len() / 2);
                hi = hi.max(r.buf.len() / 2);
            }
        }
        assert_eq!(underruns, 0, "溜め20msで枯渇した");
        assert!(lo > 0 && hi < pre * 2, "溜めが目標から外れた: {lo}..{hi} フレーム");
    }
}
