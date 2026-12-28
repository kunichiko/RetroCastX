//! UDP receive thread: subscribe keepalive + frame reassembly.
//! Publishes the latest completed frame and stats through `Shared`.

use std::collections::HashMap;
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::Mutex;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::assembler::{CompletedFrame, FrameAssembler};
use crate::audio::AudioPlayer;
use crate::protocol::{self as proto, Packet};

/// スケジューラに「これは対話的な処理だ」と伝える。
///
/// ★実機で、**Macを操作している間だけ**フレームが落ちた(マウス移動やアプリ
///   切り替え)。描画は60Hz出ていてCPU側も0.7msなのに、受信〜組立のスレッドが
///   横取りされてキューが溢れる(queue drops 2007 / orphan lines 54049)。
///   既定のQoSだと、UI操作中の window server や他アプリに負ける。
///
/// 48000パケット/秒を落とさず捌くのは実質リアルタイム処理なので、
/// USER_INTERACTIVE を要求する。効かない環境では単に無視される。
///
/// ★**iOS ではこれが無いと省電力コアに回される。** iPhone 15 Pro の実測で、
///   組立のスレッドが時間の約7割を E コアで走り、組立の遅延が 540ms まで
///   溜まった(Time Profiler)。iOS も同じ API なので Apple 全体で効かせる。
#[cfg(target_vendor = "apple")]
pub(crate) fn raise_thread_qos() {
    // QOS_CLASS_USER_INTERACTIVE
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0);
    }
}

/// Android は QoS の代わりにスレッドの nice 値を上げる。-8 は Android の
/// THREAD_PRIORITY_URGENT_DISPLAY(画面の更新に使う優先度)。アプリ自身の
/// スレッドなので権限は要らない。失敗しても既定の優先度で動くだけ
#[cfg(target_os = "android")]
pub(crate) fn raise_thread_qos() {
    // Linux では PRIO_PROCESS + 0 が「呼んだスレッド」を指す
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, -8);
    }
}

/// Windows は呼んだスレッドの優先度を HIGHEST(通常クラスで 10)に上げる。
/// macOS の USER_INTERACTIVE と同じ位置づけで、受信・組立・低遅延全画面の描画が
/// 他のアプリやブラウザに横取りされないようにする。TIME_CRITICAL にしないのは、
/// 復調のワーカー(ntsc.rs)のように CPU を使い切るスレッドも呼ぶので、UI や
/// OS を止めないため。権限は要らず、失敗しても既定の優先度で動くだけ
#[cfg(windows)]
pub(crate) fn raise_thread_qos() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
    };
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
}

#[cfg(not(any(target_vendor = "apple", target_os = "android", windows)))]
pub(crate) fn raise_thread_qos() {}

/// フレーム全体を走査する解析(noise/abox/tune/weave)を何フレームに1回やるか。
/// デスクトップは毎フレーム、モバイルは CPU が足りないので4フレームに1回
const METER_EVERY: u32 = if cfg!(any(target_os = "ios", target_os = "android")) { 4 } else { 1 };

pub struct Config {
    pub port: u16,
    /// 受信ソケットを縛るローカルアドレス。既定は 0.0.0.0(全IF)。
    ///
    /// ★**VPN 接続中でも指定は要らない**(2026-09-04以降)。かつては 0.0.0.0 からの
    ///   255.255.255.255 宛 SUBSCRIBE が point-to-point の utun に載ろうとして
    ///   `Can't assign requested address` で失敗するため `--bind` が必須だったが、
    ///   宛先を**NICごとのサブネット宛**にしたので既定経路を参照しなくなった
    ///   (詳細は `broadcast_targets`)。実測: VPN接続のまま `--bind` 無しで
    ///   644フレーム / 58.8Mbps / lost 0。
    ///
    ///   いまは「NICを1つに絞りたい」ときだけ指定する。指定するとブロードキャストの
    ///   宛先もそのNICだけになる。
    pub bind: String,
    /// SUBSCRIBE keepalive の宛先。None なら購読しない(sender_sim等の受け専用)。
    pub subscribe_to: Option<String>,
    /// 購読対象ボードのMAC。None ならワイルドカード(単一ボードLAN専用)。
    /// 複数ボード環境では discover で得たMACを指名する。
    /// 起動時に指名するボードのMAC(`--mac`)。**初期値にすぎない** ─
    /// 以後は `Shared::target_mac` を UI が書き換える。
    pub target_mac: Option<[u8; 6]>,
    /// 欠損ライン減衰率(1.0=前フレーム保持, 0.8=毎フレーム80%へ暗転)。
    pub decay: f32,
    /// インターレース時の減衰率(1.0=減衰しない)。既定1.0。
    pub interlace_decay: f32,
    /// 音声再生の設定。
    pub audio: AudioOpts,
}

// device に String を持つので Copy は外す(構築は起動時の一度きり)
#[derive(Clone)]
pub struct AudioOpts {
    /// 出力デバイスを開くか(`--no-audio` で false)
    pub enabled: bool,
    /// 起動時に鳴らす系統(bit n = source n)と系統ごとの音量。**初期値にすぎない** ─
    /// 以後は UI が `Shared::mix` を書き換える。headless / 低遅延全画面はこのまま
    pub mask: u8,
    pub gains: [f32; crate::audio::N_SOURCES],
    /// プリバッファ[ms]。小さいほど低遅延だが枯渇しやすい。
    pub prebuffer_ms: u32,
    /// バッファ上限[ms]。超えた分は古いサンプルを捨てて遅延の蓄積を防ぐ。
    pub max_ms: u32,
    /// 使う出力デバイス名。None なら OS の既定。
    ///
    /// ★**起動時からこれを使う。** 以前は常に既定デバイスで開いていたので、
    ///   UI が切替要求を出すまで「設定と違うデバイスで鳴っている」状態だった。
    pub device: Option<String>,
}

impl Default for AudioOpts {
    fn default() -> Self {
        // D-SUB15音声を既定に。溜めの既定は settings::DEFAULT_AUDIO_BUFFER_MS
        let ms = crate::settings::DEFAULT_AUDIO_BUFFER_MS;
        Self { enabled: true, mask: 0b0001, gains: [1.0; crate::audio::N_SOURCES],
               prebuffer_ms: ms, max_ms: audio_max_ms(ms), device: None }
    }
}

#[derive(Default, Clone)]
pub struct StatsSnapshot {
    pub packets: u64,
    pub mbps: f32,
    pub fps: f32,
    pub lost_packets: u64,
    /// 秒間パケット数(直近の集計区間)
    pub pps: f32,
    /// 秒間に受けた UDP の数。まとめ送りのときは pps より少ない
    pub dps: f32,
    /// 直近の集計区間で増えた lost の毎秒
    pub lost_per_s: f32,
    /// 受信スレッドのキューが満杯で捨てた数。lost の内訳を分ける
    pub queue_drops: u64,
    pub orphan_lines: u64,
    pub frames: u64,
    /// 復調が追いつかず、復調せずに飛ばしたフィールドの数
    pub decode_skipped: u64,
    /// 暗部でフレーム間に値が変わった画素の割合[%](=点状ノイズの量)
    pub noise_flicker: f32,
    /// そのずれの平均振幅[/255]
    pub noise_level: f32,
    /// 有効映像(黒でない範囲)の外接矩形。pll_div/hs_offset/vbp を数値で合わせるため。
    /// 内容が無い(真っ暗な)フレームでは直前の値を保持する。
    pub active_x: u16,
    pub active_y: u16,
    pub active_w: u16,
    pub active_h: u16,
    /// 織り込みのずれ具合(小さいほど正しい)。インターレースの自動判定に使う
    pub weave_err: f32,
    /// weave_err を更新した回数。UIが「新しい測定が来たか」を判定するのに使う
    pub weave_n: u64,
    /// 水平方向の鋭さ(隣接サンプル差の二乗和を画素数で正規化)。
    /// 1ドット=1サンプルのとき最大になる。pll_divideの局所探索に使う
    pub sharp_h: f32,
    /// 水平スペクトルのうちエネルギーの99%が収まる帯域の割合(0..1)。
    /// k倍に過剰サンプルすると 1/k に近づくので、意図的に過剰サンプルしてから
    /// 割れば1:1の pll_divide が1回の測定で出る
    pub occ_h: f32,
    /// 上2つを更新した回数。UIが「新しい測定が来たか」を判定するのに使う
    pub tune_n: u64,
    /// 明るい画素の外接矩形(しきい値を超える画素が1つでもある行/列)。
    /// active_* より絵の広がりを正しく拾うので、管面の幾何にはこちらを使う
    pub span_x: u16,
    pub span_y: u16,
    pub span_w: u16,
    pub span_h: u16,
    /// 太らせても埋まらなかった行数(前フレームの残りが減衰して見える行)。
    /// 0でないと薄い影が出る
    pub unfilled_rows: u32,
    /// NTSC復調の状態(YC8のときだけ。0本ならロックしていない)
    pub ntsc_locked: u32,
    /// コムに使ったライン間隔(1 or 2)。0ならロックしていない
    pub ntsc_comb_step: u8,
    /// 隣接ライン(コム間隔ぶん)の位相差[度]。180°付近が正常
    pub ntsc_phase_deg: f32,
    /// 3次元(動き適応フレームコム)を使えた行数
    pub ntsc_lines_3d: u32,
    /// そのうち「動いている」と判定した画素の割合(0..1)
    pub ntsc_motion_frac: f32,
    /// 1フレーム前との副搬送波位相のズレ |ε| の中央値[度]。DATACLK は HSYNC に
    /// ロックしていて副搬送波にはロックしていないので歩く。フレームコムの
    /// 消し残し(= フレームごとに反転するドットクロール)は C·sin(ε/2)。
    /// 実測で 4.8°、これを補正している。大きくなったら基板側を疑う。
    pub ntsc_phase_drift_deg: f32,
    /// 赤ch(C)にバーストが載っていた = S端子として復調した。
    /// このときコムは一切使わない(クロスカラーもドットクロールも原理的に無い)
    pub ntsc_svideo: bool,
    /// バーストが無いので白黒として出した(黒レベルだけ校正)。
    /// 白黒のパターンジェネレータなど
    pub ntsc_mono: bool,
    /// TBC で並べ直した行ごとのずれの二乗平均平方根[サンプル]。取り込み位置の
    /// 揺れの大きさ(コンポジットのとき)
    pub ntsc_tbc_rms: f32,
    /// バーストが実際に乗っている区間 [サンプル](タイミングチャート。ntsc::Info)
    pub ntsc_burst_x: Option<(f32, f32)>,
    /// バーストが乗っている行の範囲(フレームバッファの行)
    pub ntsc_burst_rows: Option<(u32, u32)>,
    /// フレーム差し替えでUIを待った時間の、直近区間での合計[ms]と最大[ms]。
    /// **落ちる原因の切り分け用。** ここが長いと生産側が詰まる
    pub publish_wait_ms: f32,
    pub publish_wait_max_ms: f32,
    /// 測定で「インタレースの1フィールドずつ来ている」と判定しているか。
    /// mflags では判定できないので、埋まる行のパリティの交互性で決めている
    pub interlace_measured: bool,
}

/// 外接矩形の左右の端から、なまりの裾の列を最大 1 サンプルずつ落とす。
///
/// ★**絵の端はアナログの立ち上がりでなまり、外側の 1 サンプルもしきい値を超える。**
///   外接矩形は本来より広く測れ、1:1 の 640 ドットが 641、XGA が 1025 と出ていた。
///   端の列の強さ(`prof`)が、すぐ内側の列の半分に届かなければ裾とみなして落とす。
///   比べる相手は隣の列なので、縁ごと薄暗い絵(どの列も同じくらい暗い)は削らない。
///   落とすのは片側 1 サンプルまでで、細い薄い線が端にあっても大きくは縮まない
fn trim_soft_edges(prof: &[f32], l: usize, r: usize) -> (usize, usize) {
    if r <= l + 2 || r >= prof.len() {
        return (l, r);
    }
    let soft = |edge: f32, inner: f32| edge < 0.5 * inner;
    let l2 = if soft(prof[l], prof[l + 1]) { l + 1 } else { l };
    let r2 = if soft(prof[r], prof[r - 1]) { r - 1 } else { r };
    (l2, r2)
}

/// pll_divide と位相を自動で決めるための測定器。
///
/// 有効映像の中だけを見て、水平方向の鋭さとスペクトル占有率を出す。
/// 鋭さは局所探索(1:1の近傍で最大になる)、占有率は倍率の割り出しに使う。
/// 詳しい原理は host/python/retrocastx/pll_tune.py の autotune のコメント参照。
#[derive(Default)]
struct TuneMeter {
    nth: u32,
    pub sharp: f32,
    pub occ: f32,
    pub n: u64,
    re: Vec<f32>,
    im: Vec<f32>,
    pow: Vec<f32>,
    /// 測定に使った範囲。管面の幾何にも使う(ActiveBox より絵の広がりを正しく拾う)
    pub bx: u16,
    pub by: u16,
    pub bw: u16,
    pub bh: u16,
    /// 測ったフレームの大きさ。変わったら測定値を捨てる(`forget_if_resized`)
    frame: (usize, usize),
}

impl TuneMeter {
    /// フレームの大きさが変わったら(モードが変わったら)前の測定値を捨てる。
    ///
    /// ★**捨てないと前の機種の値が残る。** 測り直すまでの間、統計は前のモードの
    ///   外接矩形を出し続ける。H Total 848 の PC-9801 で、前の機種の幅 1057 が
    ///   解像度表示に残った(2026-12-08)。大きさは間引きの前に見るので、新しい
    ///   フレームの最初の1回で消える
    fn forget_if_resized(&mut self, width: usize, height: usize) {
        if self.frame != (width, height) {
            self.frame = (width, height);
            (self.bx, self.by, self.bw, self.bh) = (0, 0, 0, 0);
        }
    }

    /// その場でビット反転並べ替え + バタフライの radix-2 FFT。
    /// 依存を増やしたくないので自前。長さは2の冪であること。
    fn fft(re: &mut [f32], im: &mut [f32]) {
        let n = re.len();
        let mut j = 0usize;
        for i in 1..n {
            let mut bit = n >> 1;
            while j & bit != 0 {
                j ^= bit;
                bit >>= 1;
            }
            j |= bit;
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let mut len = 2usize;
        while len <= n {
            let ang = -2.0 * std::f32::consts::PI / len as f32;
            let (wr, wi) = (ang.cos(), ang.sin());
            let mut i = 0;
            while i < n {
                let (mut cr, mut ci) = (1.0f32, 0.0f32);
                for k in 0..len / 2 {
                    let (ur, ui) = (re[i + k], im[i + k]);
                    let (vr, vi) = (
                        re[i + k + len / 2] * cr - im[i + k + len / 2] * ci,
                        re[i + k + len / 2] * ci + im[i + k + len / 2] * cr,
                    );
                    re[i + k] = ur + vr;
                    im[i + k] = ui + vi;
                    re[i + k + len / 2] = ur - vr;
                    im[i + k + len / 2] = ui - vi;
                    let nr = cr * wr - ci * wi;
                    ci = cr * wi + ci * wr;
                    cr = nr;
                }
                i += len;
            }
            len <<= 1;
        }
    }

    /// 測定に使う範囲を自分で決める。
    ///
    /// ActiveBox は「その列の20%以上の行が明るいか」で判定するため、細い線ばかりの
    /// 画面ではベタ塗りのブロックだけが残る(実機のCRTCHK 15kHz画面で幅125になり、
    /// 平坦な赤ベタの中だけをFFTしていて占有率が無意味な値になった)。
    /// こちらは「明るい画素が1つでもあるか」で見る。絵の広がりを取りたいだけなので
    /// これで十分で、しきい値の取り方に鈍い。
    fn bounds(rgba: &[u8], width: usize, height: usize) -> Option<(usize, usize, usize, usize)> {
        const TH: f32 = 40.0;
        let lum = |row: &[u8], x: usize| -> f32 {
            let i = x * 4;
            0.299 * row[i] as f32 + 0.587 * row[i + 1] as f32 + 0.114 * row[i + 2] as f32
        };
        let (mut x0, mut x1) = (usize::MAX, 0usize);
        let (mut y0, mut y1) = (usize::MAX, 0usize);
        // 列ごとの最も明るい画素。端の裾を落とすのに使う(trim_soft_edges)
        let mut colmax = vec![0.0f32; width];
        for y in (0..height).step_by(2) {
            let row = &rgba[y * width * 4..(y + 1) * width * 4];
            let mut any = false;
            for x in 0..width {
                let v = lum(row, x);
                if v > colmax[x] { colmax[x] = v }
                if v > TH {
                    if x < x0 { x0 = x }
                    if x > x1 { x1 = x }
                    any = true;
                }
            }
            if any {
                if y < y0 { y0 = y }
                if y > y1 { y1 = y }
            }
        }
        if x0 == usize::MAX || y0 == usize::MAX || x1 <= x0 + 64 || y1 <= y0 + 8 {
            return None;
        }
        let (x0, x1) = trim_soft_edges(&colmax, x0, x1);
        Some((x0, y0, x1 - x0 + 1, y1 - y0 + 1))
    }

    fn feed(&mut self, rgba: &[u8], width: usize, height: usize) {
        self.forget_if_resized(width, height);
        self.nth += 1;
        if self.nth % 4 != 0 {
            return;             // 毎フレームやる必要はない(CPUを食うだけ)
        }
        let Some((bx, by, bw, bh)) = Self::bounds(rgba, width, height) else {
            return;
        };
        self.bx = bx as u16;
        self.by = by as u16;
        self.bw = bw as u16;
        self.bh = bh as u16;
        // 端4サンプルは外接矩形のぶれで落とす
        if bw < 72 || bh < 8 {
            return;
        }
        let (x0, w) = (bx + 4, bw.saturating_sub(8));
        // FFT用に2の冪へ切り出す(中央寄せ)
        let mut n = 1usize;
        while n * 2 <= w {
            n *= 2;
        }
        if n < 64 {
            return;
        }
        let xs = x0 + (w - n) / 2;
        if self.pow.len() != n {
            self.pow = vec![0.0; n];
            self.re = vec![0.0; n];
            self.im = vec![0.0; n];
        }
        self.pow.iter_mut().for_each(|v| *v = 0.0);
        // Hann窓。左右の端の段差が偽の高域になるのを防ぐ
        let win: Vec<f32> = (0..n)
            .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / n as f32).cos())
            .collect();
        let mut sharp = 0.0f64;
        let mut nsharp = 0u64;
        let mut nrow = 0u32;
        for y in (by..by + bh).step_by(2) {
            let row = &rgba[y * width * 4..(y + 1) * width * 4];
            let lum = |x: usize| -> f32 {
                let i = x * 4;
                0.299 * row[i] as f32 + 0.587 * row[i + 1] as f32 + 0.114 * row[i + 2] as f32
            };
            // 鋭さは切り出した範囲そのままで測る
            let mut prev = lum(x0);
            for x in x0 + 1..x0 + w {
                let v = lum(x);
                let d = (v - prev) as f64;
                sharp += d * d;
                prev = v;
            }
            nsharp += (w - 1) as u64;
            // スペクトルは行ごとにDCを抜いてから窓を掛ける
            let mean: f32 = (0..n).map(|i| lum(xs + i)).sum::<f32>() / n as f32;
            for i in 0..n {
                self.re[i] = (lum(xs + i) - mean) * win[i];
                self.im[i] = 0.0;
            }
            let (mut re, mut im) = (std::mem::take(&mut self.re), std::mem::take(&mut self.im));
            Self::fft(&mut re, &mut im);
            for i in 1..n / 2 {
                self.pow[i] += re[i] * re[i] + im[i] * im[i];
            }
            self.re = re;
            self.im = im;
            nrow += 1;
        }
        if nrow == 0 || nsharp == 0 {
            return;
        }
        // 信号帯域の上端を「ノイズ床の何倍か」で決める。
        //
        // 累積エネルギーが99%に達する点で測るとノイズに弱い。ノイズは帯域全体に
        // 平らに乗るので、上の方が全部ノイズでも累積は少しずつ増え続け、上端を
        // 過大評価する(実機の15kHzモードで倍率を2.3倍も取り違えた)。
        // 過剰サンプル中は帯域の上端が純粋なノイズなので、そこから床を推定できる。
        let half = n / 2;
        let tail = &self.pow[half - half / 10..half];
        let mut t: Vec<f32> = tail.to_vec();
        t.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let floor = t[t.len() / 2].max(1e-12);
        // 3点移動平均で平滑してから、床の4倍を超える最も高い周波数を探す
        let mut edge = 1usize;
        for i in 2..half - 1 {
            let sm = (self.pow[i - 1] + self.pow[i] + self.pow[i + 1]) / 3.0;
            if sm > floor * 4.0 {
                edge = i;
            }
        }
        self.occ = edge as f32 / (half - 1) as f32;
        self.sharp = (sharp / nsharp as f64) as f32;
        self.n += 1;
    }
}

/// 有効映像の外接矩形を求める。ノイズを拾わないよう、しきい値を超える画素が
/// 一定数ある行/列だけを「内容あり」とみなす。
#[derive(Default)]
struct ActiveBox {
    nth: u32,
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    col: Vec<u16>,
    /// 列ごとの明るさの合計(RGB の最大の和)。端の裾を落とすのに使う
    col_sum: Vec<f32>,
    /// 測ったフレームの大きさ。変わったら測定値を捨てる(`TuneMeter` と同じ理由)
    frame: (usize, usize),
}

impl ActiveBox {
    fn feed(&mut self, rgba: &[u8], width: usize, height: usize) {
        if self.frame != (width, height) {
            self.frame = (width, height);
            (self.x, self.y, self.w, self.h) = (0, 0, 0, 0);
        }
        self.nth = self.nth.wrapping_add(1);
        if self.nth % 8 != 0 || width == 0 || height == 0 {
            return;
        }
        const TH: u8 = 24; // RGB555の3LSB相当。点状ノイズを拾わない程度
        // 「内容あり」とみなす条件は画素数の比で決める。以前は行・列とも一律4画素
        // だったが、512行のうち4行(0.8%)ではノイズを内容と誤認し、同じ絵で外接矩形が
        // 634→917 まで跳ねた。比を0.05〜0.5のどこに取っても結果が変わらないことを
        // 実測で確認している(host/python/retrocastx/pll_tune.py probe)。
        let col_min = (height / 5).max(4) as u16;   // 列: 全行の20%
        let row_min = (width / 20).max(4) as u16;   // 行: 全幅の5%
        self.col.clear();
        self.col.resize(width, 0);
        self.col_sum.clear();
        self.col_sum.resize(width, 0.0);
        let (mut top, mut bot) = (u16::MAX, 0u16);
        for y in 0..height {
            let row = &rgba[y * width * 4..(y + 1) * width * 4];
            let mut n = 0u16;
            for (x, px) in row.chunks_exact(4).enumerate() {
                self.col_sum[x] += px[0].max(px[1]).max(px[2]) as f32;
                if px[0] > TH || px[1] > TH || px[2] > TH {
                    n += 1;
                    self.col[x] = self.col[x].saturating_add(1);
                }
            }
            if n >= row_min {
                if top == u16::MAX {
                    top = y as u16;
                }
                bot = y as u16;
            }
        }
        if top == u16::MAX {
            return; // 内容なし(真っ暗)。直前の値を保持する
        }
        let left = self.col.iter().position(|&c| c >= col_min);
        let right = self.col.iter().rposition(|&c| c >= col_min);
        let (Some(l), Some(r)) = (left, right) else {
            // ★**文字がまばらで条件を満たす列が無いときは、全部捨てる。** 横だけ前の値を
            //   残すと、明るい周辺色で測った幅が、周辺色を黒にした後も有効映像の幅として
            //   残った(MSX2 の WIDTH 80 で `COLOR 15,0,0`、2026-12-23)。範囲は
            //   `TuneMeter` の外接矩形から決まる(geometry::union_rect)
            (self.x, self.y, self.w, self.h) = (0, 0, 0, 0);
            return;
        };
        let (l, r) = trim_soft_edges(&self.col_sum, l, r);
        self.x = l as u16;
        self.w = (r - l + 1) as u16;
        self.y = top;
        self.h = bot - top + 1;
    }
}

/// インターレースの織り込みのずれ具合を測る。小さいほど正しい。
///
/// 同一フィールドの上下(y-1, y+1)がよく一致している画素だけを見て、その間に
/// 挟まれた行(=別フィールド)が中間値からどれだけ外れるかを測る。上下が一致
/// している場所は縦方向に滑らかなので、正しく織り込めていれば間の行も中間値
/// 付近に来るはず。フィールドの割当を間違えると絵の別の位置が入るので外れる。
///
/// 単純な「隣接行の差 ÷ 1行飛ばしの差」も試したが、黒地に細い線という絵では
/// ノイズに埋もれて候補間の差が1%も出ず判別できなかった。上下が一致する場所に
/// 限ると1.6倍の差がつく(実機で確認)。絵の内容には依存しない。
#[derive(Default)]
struct WeaveMeter {
    nth: u32,
    pub err: f32,
    pub n: u64,
}

impl WeaveMeter {
    fn feed(&mut self, rgba: &[u8], width: usize, height: usize) {
        self.nth = self.nth.wrapping_add(1);
        if self.nth % 2 != 0 || width == 0 || height < 8 {
            return;
        }
        const AGREE: i32 = 8; // 上下が「一致している」とみなす差
        const ACTIVE: i32 = 20; // 暗すぎる所はノイズしか無いので除く
        let l = |y: usize, x: usize| -> i32 {
            let i = (y * width + x) * 4;
            // 輝度の近似。緑を重く見るだけで十分(比較にしか使わない)
            (rgba[i] as i32 + 2 * rgba[i + 1] as i32 + rgba[i + 2] as i32) / 4
        };
        let (mut sum, mut cnt) = (0f64, 0u64);
        for y in 1..height - 1 {
            // 負荷を抑えるため2画素飛ばし。統計量なので密に見る必要はない
            for x in (0..width).step_by(2) {
                let (up, dn) = (l(y - 1, x), l(y + 1, x));
                if (up - dn).abs() < AGREE && up.max(dn) > ACTIVE {
                    sum += ((2 * l(y, x) - up - dn).abs() as f64) / 2.0;
                    cnt += 1;
                }
            }
        }
        if cnt >= 500 {
            self.err = (sum / cnt as f64) as f32;
            self.n += 1;
        }
    }
}

/// 連続フレームの差分から暗部ノイズを測る。静止した絵は差分に出ないので、
/// 内容にほぼ依存せずノイズ量だけを拾える(host/retrocastx/noise_meter.py と同趣旨。
/// あちらは中央値からのずれ、こちらは前フレームとの差なので値は完全一致しない)。
/// Viewerを開いたまま測れるようにするために内蔵している。
#[derive(Default)]
struct NoiseMeter {
    prev: Vec<u8>,
    nth: u32,
    pub flicker: f32,
    pub level: f32,
}

impl NoiseMeter {
    /// RGBA8フレームを食わせる。負荷を抑えるため4フレームに1回、画素も4つ飛ばしで見る。
    fn feed(&mut self, rgba: &[u8]) {
        self.nth = self.nth.wrapping_add(1);
        if self.nth % 4 != 0 {
            return;
        }
        if self.prev.len() != rgba.len() {
            self.prev = rgba.to_vec();
            return;
        }
        const DARK: i32 = 24; // RGB555の3LSB相当(8bit展開で24)
        let (mut n, mut chg, mut sum) = (0u32, 0u32, 0u64);
        // 4画素(16バイト)おきにサンプル
        for i in (0..rgba.len()).step_by(16) {
            let (a, b) = (&rgba[i..i + 3], &self.prev[i..i + 3]);
            let mx = a.iter().chain(b.iter()).map(|&v| v as i32).max().unwrap_or(0);
            if mx > DARK {
                continue; // 明部は絵の変化と区別できないので暗部だけ見る
            }
            n += 1;
            let d = (0..3)
                .map(|c| (a[c] as i32 - b[c] as i32).abs())
                .max()
                .unwrap_or(0);
            if d > 0 {
                chg += 1;
                sum += d as u64;
            }
        }
        if n > 0 {
            self.flicker = chg as f32 * 100.0 / n as f32;
            self.level = if chg > 0 { sum as f32 / chg as f32 } else { 0.0 };
        }
        self.prev.copy_from_slice(rgba);
    }
}

/// フレーム全体を走査する測定器の一式。
#[derive(Default)]
struct Meters {
    noise: NoiseMeter,
    abox: ActiveBox,
    tune: TuneMeter,
    weave: WeaveMeter,
}

impl Meters {
    fn feed(&mut self, rgba: &[u8], width: usize, height: usize, shared: &Shared) {
        self.noise.feed(rgba);
        self.abox.feed(rgba, width, height);
        let n0 = self.tune.n;
        self.tune.feed(rgba, width, height);
        if self.tune.n != n0 {
            *shared.tune_live.lock().unwrap() = (self.tune.n, self.tune.sharp, self.tune.occ);
        }
        self.weave.feed(rgba, width, height);
        *shared.meters.lock().unwrap() = self.readings();
    }

    fn readings(&self) -> MeterReadings {
        MeterReadings {
            noise: (self.noise.flicker, self.noise.level),
            abox: (self.abox.x, self.abox.y, self.abox.w, self.abox.h),
            span: (self.tune.bx, self.tune.by, self.tune.bw, self.tune.bh),
            tune: (self.tune.n, self.tune.sharp, self.tune.occ),
            weave: (self.weave.n, self.weave.err),
        }
    }
}

/// 測定器の最新の値。`tick_stats` が統計へ写す
#[derive(Default, Clone, Copy)]
pub struct MeterReadings {
    /// (ちらつき%, 平均の大きさ)
    noise: (f32, f32),
    /// ActiveBox の x, y, w, h
    abox: (u16, u16, u16, u16),
    /// TuneMeter の外接矩形 x, y, w, h
    span: (u16, u16, u16, u16),
    /// (測定回数, 鋭さ, 占有率)
    tune: (u64, f32, f32),
    /// (測定回数, ずれ)
    weave: (u64, f32),
}

/// 測定を受け持つスレッド。
///
/// ★**組み立てのスレッドで測らない。** 測定は8フレームに1回全部が重なり、Windows 機
///   (i7-8700T)では 18〜25ms かかった。1フレーム(18ms)を超えるので次のフレームの
///   完成が遅れ、間隔が 9ms / 27ms に割れて、60Hz の描画1回に2枚入った分が捨てられた
///   (55.4fps の信号で表示 48〜51fps、2026-12-23)
///
/// ★**待ち行列は持たない。** 測定中に来たフレームは測らずに飛ばす。溜めると古い絵の
///   測定値が後から出て、スキャンが設定を変える前の値を採ってしまう
struct MeterThread {
    tx: Option<std::sync::mpsc::SyncSender<Arc<CompletedFrame>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl MeterThread {
    fn spawn(shared: Arc<Shared>) -> Self {
        // 深さ 0 = 相手が受け取りを待っているときだけ渡せる
        let (tx, rx) = std::sync::mpsc::sync_channel::<Arc<CompletedFrame>>(0);
        let thread = std::thread::spawn(move || {
            let mut meters = Meters::default();
            while let Ok(f) = rx.recv() {
                meters.feed(&f.rgba, f.width, f.height, &shared);
            }
        });
        Self { tx: Some(tx), thread: Some(thread) }
    }

    /// 手が空いていれば渡して true。測定中なら何もせず false(待たない)
    fn offer(&self, frame: &Arc<CompletedFrame>) -> bool {
        self.tx.as_ref().is_some_and(|tx| tx.try_send(frame.clone()).is_ok())
    }
}

impl Drop for MeterThread {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// 使い終わったフレームから、もう誰も読んでいないものを1つ取り出す。
///
/// 描画や測定がまだ読んでいるものは残す。空いているものは次のために1つだけ取って
/// おく(測定が1枚つかんでいる間も、画面のバッファを確保し直さずに済む)
fn take_idle<T>(retired: &mut Vec<Arc<T>>) -> Option<T> {
    let i = retired.iter().position(|f| Arc::strong_count(f) == 1)?;
    let taken = Arc::try_unwrap(retired.swap_remove(i)).ok();
    let mut kept = false;
    retired.retain(|f| Arc::strong_count(f) > 1 || !std::mem::replace(&mut kept, true));
    taken
}

#[derive(Clone)]
pub struct BoardInfo {
    pub addr: String,
    pub name: String,
    pub mac: [u8; 6],
    pub fw_version: u16,
    /// bit0 = MACを基板のEEPROMから読めた。**落ちている基板は出荷してはいけない**
    /// (全基板共通のMACになるので、同じLANに2枚繋ぐと両方通信できなくなる)。
    pub caps: u16,
    pub last_seen: Instant,
}

/// ANNOUNCE を一覧へ反映する。
///
/// ★**キーはMAC。IPで索ってはいけない。** 以前は送信元アドレスをキーにしていた
///   ので、固定IPに切り替えた瞬間に**1枚の基板が2枚に見えた**(古いアドレスの
///   エントリが残り、期限も無かった)。実機で踏んでいる(2026-09-08)。
///   IPはボードの属性であって同一性ではない。
pub fn upsert_board(
    boards: &mut HashMap<[u8; 6], BoardInfo>,
    src_ip: &str,
    a: &proto::Announce,
    now: Instant,
) {
    boards.insert(
        a.mac,
        BoardInfo {
            addr: src_ip.to_string(),
            name: a.name.clone(),
            mac: a.mac,
            fw_version: a.fw_version,
            caps: a.caps,
            last_seen: now,
        },
    );
}

/// MODE パケット1つぶんの帯域の記録。
///
/// ★**同じ帯域が続いた回数を数える。** ボードは fH を1秒窓で数えるので、モードを
///   切り替えた直後に1回だけ「混ざった値」(15kHz と 31kHz の間で約24kHz)が来る。
///   2回続いた帯域だけを使えば、それを採らずに済む(modeswitch.rs)
#[derive(Clone, Copy, Debug, Default)]
pub struct ModeBand {
    pub band: u32,
    pub repeats: u32,
    pub vactive: u32,
    /// 1フレームの組の sys クロック数(0 = 付いていない古いゲートウェア)。
    /// 端子を替えた直後に届く、前の信号の MODE を見分けるのに使う(modeswitch.rs)
    pub frame_clocks: u32,
    /// 同じ MODE の垂直周波数[Hz](`geometry::fv_hz`。組が無ければ None)。
    /// ★**帯域と同じ MODE から取る。** 管面を引くキー(帯域 × 垂直周波数)を、別々に
    ///   届いた MODE から組むと、切り替わりの瞬間に新しい帯域と前のモードの fV が
    ///   組になり、`24v60`(24kHz なのに VGA の 60Hz)のような実在しない組ができた
    pub fv: Option<u32>,
    /// MODE を受けた通し番号(UI が同じ MODE を2回数えないため)
    pub seq: u64,
}

/// ログに付ける時刻[ms](最初に呼んだときから)。モード切り替えのように、
/// 受信スレッドと UI のどちらで何が先に起きたかを並べて見るため
pub fn log_ms() -> u64 {
    static T0: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// 届いた MODE を1つ残らずログに出すか(環境変数 RCX_MODE_LOG)
fn mode_log_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RCX_MODE_LOG").is_some())
}

/// 完成したフレームを1枚残らず受け取る口(録画。record.rs)。
///
/// ★**受信スレッドは待たない。** 相手が詰まっていれば捨てて数える
pub struct FrameTap {
    pub tx: std::sync::mpsc::SyncSender<TapFrame>,
    pub dropped: Arc<AtomicU64>,
}

/// `Shared::audio_tap` に流す音声の1パケット(録画。record_audio.rs)
pub struct TapAudio {
    pub source: u8,
    pub rate: u32,
    /// 系統ごとの音量(`MixCtl`)
    pub gain: f32,
    /// s16le の L/R
    pub samples: Vec<u8>,
    /// 届いた時刻(最後のサンプルを取り込んだ直後)
    pub at: Instant,
}

/// `FrameTap` に流す1枚
pub struct TapFrame {
    pub frame: Arc<CompletedFrame>,
    /// 最初のラインが届いた時刻
    pub at: Instant,
    /// そのときの垂直周波数[Hz]。分からなければ 0
    pub fv: f64,
}

#[derive(Default)]
pub struct Shared {
    /// ドット復元(1タップ逆フィルタ)の係数 a ×1000。0 = 無効。
    /// UI から live に変えられるよう Atomic で持つ(詳細は assembler の dot_a_milli)。
    pub native_correction: AtomicU32, // left (low 16), right (high 16), thousandths
    pub dot_code: AtomicU32,
    /// 分周 1104 のまま 512 ドットを見分けて復元するか(dots512.rs)。UI が毎フレーム書く
    pub dots512: AtomicBool,
    pub tail: Mutex<Option<crate::tail::Controls>>,
    /// RGB888 の3チャンネルを Pr/Y/Pb として RGB に直すか(コンポーネント入力)。
    /// UI が選んでいる映像ソースから毎フレーム書く(詳細は assembler の ycbcr)。
    pub ycbcr: AtomicBool,
    /// デジタルRGB(RGBI4)の色の方式(`Palette::to_u8`)。UI が選んでいる
    /// 機種から毎フレーム書く(詳細は assembler の palette)
    pub palette: std::sync::atomic::AtomicU8,
    frame: Mutex<Option<Arc<CompletedFrame>>>,
    /// 録画中だけ入る(`FrameTap`)
    pub frame_tap: Mutex<Option<FrameTap>>,
    /// 録画中だけ入る。鳴らす系統の音声を、再生器を通さずに渡す
    pub audio_tap: Mutex<Option<std::sync::mpsc::SyncSender<TapAudio>>>,
    /// 1フレームを何本の帯に分けて渡すか(0 = 分けない)。低遅延全画面が書く
    /// (assembler の `slices`)。帯は `slices_q` に積み、frame と同じく repaint で知らせる
    pub slices: AtomicU32,
    pub slices_q: Mutex<std::collections::VecDeque<crate::assembler::Slice>>,
    /// フレーム更新の世代カウンタ(UIはこれでテクスチャ再アップロードを判定)
    pub frame_gen: AtomicU64,
    /// 描画遅延の集計(描画側が1秒ごとに書く)。パネル/端末の表示用
    pub latency: Mutex<crate::latency::LatencySnapshot>,
    /// ボードとの往復時間(rtt.rs)。受信スレッドが問い合わせて数える
    pub rtt: Mutex<crate::rtt::Rtt>,
    pub mode: Mutex<Option<proto::Mode>>,
    /// 届いた MODE の帯域と、同じ帯域が何回続いたか(modeswitch.rs が使う)
    pub mode_band: Mutex<ModeBand>,
    pub stats: Mutex<StatsSnapshot>,
    /// 位相・PLL を決めるための最新の測定 (測定回数, 鋭さ, 占有率)。
    ///
    /// ★**統計(0.5 秒ごと)を通さず、測るたびに出す。** 簡易スキャンは統計の
    ///   tune_n で新しい測定を待っていたが、統計は 0.5 秒前の写しのことがあり、
    ///   設定を変える前の絵の値を変えた後の値として採っていた(位相 20 の点に
    ///   位相 16 の 331 が入った、実測 2026-12-08)。測定は 4 フレームに1回(約 70ms)
    pub tune_live: Mutex<(u64, f32, f32)>,
    /// 測定器の最新の値(`MeterThread` が書き、`tick_stats` が統計へ写す)
    meters: Mutex<MeterReadings>,
    /// 見つかっているボード。**キーはMAC。**
    ///
    /// ★**IPで索いてはいけない。** 以前は送信元アドレスをキーにしていたので、
    ///   固定IPに切り替えた瞬間に**同じ基板が2枚に見えた**(古いアドレスの
    ///   エントリが残る)。IPはボードの属性であって同一性ではない。
    ///   MAC は EUI-48 なので基板ごとに必ず違う。
    pub boards: Mutex<HashMap<[u8; 6], BoardInfo>>,
    /// どのボードに繋ぐか。**UIから実行時に変えられる。**
    ///
    /// ★**「自動」と「特定の基板」を分ける。** 1枚しか持っていない人には勝手に
    ///   繋がるのが正しいが、3画面で使う人は「この窓はこの基板」が固定されて
    ///   いないと並びが毎回入れ替わる。
    pub board_sel: Mutex<crate::settings::BoardSel>,
    /// 実際に掴めたボード。**購読を出しているのはこれだけ。**
    ///
    /// ★**判定は受信スレッドに置く。** UI に置いたら `--headless` と
    ///   `--fullscreen` が素通りして、取り合いがそのまま起きた(実測)。
    ///   購読を出している側が掴む、が唯一ずれない置き場所。
    pub claimed: Mutex<Option<[u8; 6]>>,
    /// 他のウィンドウが使用中のボード。UI の表示用。
    pub busy_boards: Mutex<std::collections::HashSet<[u8; 6]>>,
    /// ボードとのつながり(受信スレッドが書く。UI の表示用)。
    pub link: Mutex<crate::link::State>,
    /// UI →受信スレッド: 「接続」が押された。奪われていても奪い返す。
    pub reconnect: AtomicBool,
    /// UI →受信スレッド: 診断の「リセット」が押された。累計のカウンタ
    /// (pkts / lost / queue drops / frames など)を 0 に戻す。
    ///
    /// ★**カウンタは受信スレッドが持っているので、受信スレッドに戻させる。**
    ///   UI 側で「押した時点の値」を引いて見せる手もあるが、それだとロス率の
    ///   警告や他のページの表示が累計のままになり、画面ごとに数字が食い違う
    pub stats_reset: AtomicBool,
    /// UI →受信スレッド: ジャンボフレームを使いたい(設定)。ボードが対応していて
    /// (caps bit6)、まだ失敗していなければ SUBSCRIBE で頼む
    pub jumbo_want: AtomicBool,
    /// UI →受信スレッド: 複数のラインを1つの UDP にまとめて受けたい(設定)。
    /// ボードが対応していれば(caps bit7)SUBSCRIBE で頼む。ジャンボとは独立で、
    /// まとめる上限は max_payload(標準なら 1472)
    pub bundle_want: AtomicBool,
    /// 受けた UDP の数(`Stats::packets` はまとめた中のラインも1つずつ数える)
    datagrams: AtomicU64,
    /// 受信スレッド→UI: いまジャンボを頼んでいる
    pub jumbo_active: AtomicBool,
    /// 受信スレッド→UI: 頼んだのに大きなパケットが届いていない(警告を出す)。
    /// 届いたら消える。設定は変えない(`jumbo_watch`)
    ///
    /// ★**経路のどこかが対応していないと、大きなパケットは黙って全部捨てられる**
    ///   (受け手の NIC の MTU、ハブ)。落ちた分は seq の飛び(lost)に出る
    pub jumbo_undelivered: AtomicBool,
    /// 標準 MTU を超える UDP を受けた数(集計ごとに 0 に戻す)
    jumbo_got: AtomicU32,
    /// 2つ以上のラインが入った UDP を受けた数(集計ごとに 0 に戻す)
    bundle_got: AtomicU32,
    /// 受信スレッド→UI: ジャンボフレームとまとめ送りの両方が**実際に効いている**。
    /// 設定ではなく届いたもので決める(ハブや古いゲートウェアで効かないことがある)
    ///
    /// ★**効いていれば、NIC の受信バッファーが小さくても警告しない。** TS-P330(I219)で
    ///   負荷をかけて、既定の 256 でも 512 でも 3 回とも lost 0。まとめないと 2048 でも
    ///   落ちた(2026-12-28)
    pub bulk_ok: AtomicBool,
    /// 映像が流れている集計の回数。起動直後の警告を、効くかどうかが決まるまで待つため
    pub bulk_ticks: AtomicU32,
    /// 受信スレッド→UI: 受けた最大の UDP(標準 MTU を超えたものだけ記録)
    pub jumbo_max_seen: AtomicU32,
    /// 落ち続けている集計の回数(ジャンボを頼んでいる間だけ数える)
    jumbo_bad: AtomicU32,
    /// UI →受信スレッド: 頼む大きさが変わったので、2秒ごとの延長を待たずにすぐ伝える
    pub jumbo_renew_now: AtomicBool,
    /// UI →受信スレッド: この時刻までは「届いていない」の判定をしない。
    /// NIC の設定を直している間(アダプタがリセットされて数秒切れる)の取りこぼしを、
    /// ジャンボの失敗と取り違えないため
    pub jumbo_hold_until: Mutex<Option<Instant>>,
    /// UI →受信スレッド: 映像を受けるのを止める(画面は黒、届いたものは組み立てない)。
    ///
    /// ★**NIC の設定を変える間に使う。** アダプタがリセットされて数秒切れ、その間と
    ///   前後の取りこぼしで絵が盛大に崩れた(2026-12-12)。止めて黒にしておき、
    ///   設定が終わって落ち着いてから接続し直す。解除したら seq の追跡をやり直し、
    ///   止めていた間を lost に数えない
    pub paused: AtomicBool,
    pub stop: AtomicBool,
    /// 音声再生の統計(再生器が無い場合は既定値のまま)
    pub audio: Mutex<Option<Arc<crate::audio::AudioStats>>>,
    /// 再生バッファへ積む口。**受信スレッドが直接積む**ために置く
    /// (組立スレッドの詰まりで音声が枯れないように)。再生器と一緒に差し替わる。
    pub audio_feed: Mutex<Option<crate::audio::AudioFeed>>,
    /// 端末へ記録済みの枯渇回数(増えた分だけ1行ずつ出すため)
    pub logged_underruns: AtomicU64,
    /// 前の集計から、パケットが届かなかった最長の時間[µs](受信スレッドが入れる)
    pub rx_gap_max_us: AtomicU64,
    /// 取りこぼしの場所の手がかり(`LossPlace`)
    loss_place: Mutex<LossPlace>,
    /// 音量(ミュート込み)。**再生器を開いた瞬間に掛ける。** 再生器の既定は 1.0
    /// なので、ここに置かないと開いた直後(と開き直すたび)に一瞬 100% で鳴る。
    /// None なら再生器の既定のまま(headless など音量を持たない起動)
    pub gain: Mutex<Option<f32>>,
    /// 音声の溜め[ms](0=起動時の設定のまま)。UIが変えて、再生器を開き直すときに使う。
    /// ★再生器の側に置かない(作り直すたびに消える。MixCtl と同じ理由)
    pub audio_buffer_ms: std::sync::atomic::AtomicU32,
    /// どの系統を混ぜて鳴らすかと系統ごとの音量。
    /// ★**再生器より長生きさせる。** 出力デバイスや溜めを変えると
    ///   AudioPlayer は作り直されるので、設定を向こうに置くと消える。
    pub mix: Arc<crate::audio::MixCtl>,
    /// UI→受信スレッドへの切替要求。cpalのStreamは生成スレッドから動かせないので、
    /// UIは要求を置くだけにして、受信スレッドが再生器を作り直す。
    pub audio_request: Mutex<Option<AudioRequest>>,
    /// 現在の再生状態(UI表示用)
    pub audio_now: Mutex<AudioNow>,
    pub loupe_enabled: AtomicBool,
    pub gain_sampling: AtomicBool,
    pub gain_pending: AtomicBool,
    pub gain_capture: Mutex<Option<crate::gain_calib::Capture>>,
    /// 一時ゲインは開始時のボードだけに送る。通常の入力切替は後から上書きできる。
    pub gain_write: Mutex<Option<([u8; 6], crate::gain_calib::Gains)>>,
    /// UI→ボードへ送るCONFIG要求(key, value)。受信スレッドが取り出して送信する。
    /// ソケットは受信スレッドが持っているので、UIから直接は送れない。
    pub config_queue: Mutex<Vec<(u16, u32)>>,
    /// ボードから返ってきた現在値(key→value)。UIはこれで自分の表示を実体に
    /// 合わせる。読み戻さないと、チェックボックスの表示とボードの状態が食い違い、
    /// 「チェックが外れているのに効いている」状態になる。
    pub config_state: Mutex<HashMap<u16, u32>>,
    /// UI→ボードへの現在値問い合わせ(key)。応答は config_state に入る。
    pub config_get_queue: Mutex<Vec<u16>>,
    /// 種別ごとの受信数 [LINE, AUDIO, MODE, INFO, CONFIG, その他]。
    /// 「何も来ない」ときに、どの種類が届いていないかで原因を絞る。
    /// ブロードキャストだけ届いてユニキャストが届かない、などが見える。
    pub kind_counts: [AtomicU64; 6],
    /// 受信スレッドが「キューが満杯」で捨てたパケット数。
    ///
    /// 組立が追いつかない量。lost(OSのUDPバッファ溢れ+ここで捨てた分)の
    /// 内訳を分けるために持つ。捨て場所を作ったなら見えるようにしておかないと、
    /// どちらが詰まっているのか判断できない。
    pub queue_drops: AtomicU64,
    /// 送信そのものが失敗しているときの説明。None なら送れている。
    ///
    /// **「何も映らない」を「送れていない」と区別するために持つ。** VPNが既定経路を
    /// 握っていると送信が EADDRNOTAVAIL で落ちるが、以前は `let _ =` で捨てていたので
    /// 症状が受信側の問題と見分けられなかった。
    pub net_error: Mutex<Option<String>>,
    /// いま実際に SUBSCRIBE / CONFIG を送っている宛先。UI表示用。
    ///
    /// 指定値そのものではない。ユニキャスト指定で何も返ってこない場合は
    /// ブロードキャストへ切り替えるので、そのときはここが変わる。
    pub sub_dest: Mutex<String>,
    /// 手入力のボードIP(モバイルの「ボードのIP」欄)。空でなければ SUBSCRIBE を
    /// **ブロードキャストに加えて**ここへも送る。
    ///
    /// ★**iOS の逃げ道。** iOS はマルチキャストの許可(entitlement)が無いと
    ///   ブロードキャストを送れないので、ユニキャストでしか届かない。
    /// ★**置き換えずに足す。** 置き換えると他のボードの発見が止まる。
    pub extra_dest: Mutex<Option<String>>,
    /// インターレース時の残光(前フィールドの行をどれだけ残すか)。
    /// UIから実行時に変えられるよう Shared 経由で渡す。None なら起動時の値のまま。
    pub interlace_decay: Mutex<Option<f32>>,
    /// 復調せず、生のY(緑ch=CVBSそのもの)をグレースケールで見る。
    /// **切り分けの道具。** 「二重に見える」等がデコーダ由来か、それより前(信号や
    /// 送出側)かを、絵を見るだけで分けられる。None なら変更なし。
    pub raw_view: Mutex<Option<bool>>,
    /// 3次元コムを使うか(assembler の comb3d)。UI が毎フレーム書く
    pub comb3d: AtomicBool,
    /// インターレースの出し方(assembler::Deint::to_u8)。UI が毎フレーム書く。
    /// 0 = 書かれていない(全画面・headless)で、既定の動き適応になる
    pub deint: AtomicU8,
    /// デインターレースの行ごとの内訳をフレームに付けるか(計測帯の色分け)。UI が書く
    pub deint_debug: AtomicBool,
    /// 補間した画素に色を重ねるか(調査表示)。UI が書く
    pub deint_tint: AtomicBool,
    /// 表示するフィールド。0=織り込み / 1=偶数スロット / 2=奇数スロット。
    /// 織り込みの影響を外して1枚だけ見るための切り分け用。None なら変更なし。
    pub field_view: Mutex<Option<u8>>,
    /// 見た目の調整(彩度・明るさ・コントラスト・色相)。None なら変更なし。
    pub adjust: Mutex<Option<crate::ntsc::Adjust>>,
}

#[derive(Clone, Default)]
pub struct AudioRequest {
    /// 出力デバイス名。None なら既定デバイス。
    pub device: Option<String>,
}

#[derive(Clone, Default)]
pub struct AudioNow {
    pub device: String,
    /// 設定で選ばれているデバイス名。`device` と食い違っていたら開けなかった。
    ///
    /// ★**黙って既定デバイスへ落ちるのをやめる。** 起動直後は CoreAudio の
    ///   列挙が揃っていないことがあり、保存した名前が見つからずに別のデバイスが
    ///   開かれる。ユーザーからは「音が鳴らない」としか見えないので、
    ///   食い違いを表に出す(実機で起きた: 2026-09-06)。
    pub wanted: Option<String>,
}

pub fn spawn(
    cfg: Config,
    shared: Arc<Shared>,
    repaint: impl Fn() + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    // `--mac` は**初期値**。以後は UI が shared 側を書き換える
    if let Some(m) = cfg.target_mac {
        *shared.board_sel.lock().unwrap() = crate::settings::BoardSel::Mac(m);
    }
    // 500Mbps級のバーストに耐えるよう受信バッファを拡大(OSデフォルトは
    // 数十KBで、フレームクローン等で受信スレッドが一瞬停まるだけで溢れる)
    let raw = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )?;
    // 受信バッファ。500Mbps級のバーストに耐えるだけ確保したい。
    //
    // 要求しても OS が黙って上限で切るので、大きい方から順に試して
    // 「実際に確保できた値」を読み戻して表示する。macOS は
    // kern.ipc.maxsockbuf(既定8MB程度)で頭打ちになるが、Windows は
    // もっと積める。以前は 8MB を要求して結果を見ていなかった。
    //
    // 足りないと、受信スレッドが一瞬止まるだけで取りこぼす。実測: Windows の
    // 低スペック機で 280Mbps を受けて lost 9.9%。280Mbps なら 8MB は
    // 0.23秒ぶんしか無い。
    for mb in [64usize, 32, 16, 8, 4] {
        if raw.set_recv_buffer_size(mb << 20).is_ok() {
            break;
        }
    }
    match raw.recv_buffer_size() {
        Ok(n) => eprintln!("recv buffer: {:.1} MB", n as f64 / (1 << 20) as f64),
        Err(e) => eprintln!("recv buffer: 読めません ({e})"),
    }
    // ★SO_REUSEPORT で Viewer と `videoin capture` を共存させようとしたが**駄目だった**
    //   (2026-08-15)。macOS では bind は通るようになるものの、ブロードキャストは
    //   片方のソケットにしか配られず、capture が無言で0行になる。
    //   「Viewerを閉じてください」と明示的に失敗する方がまだ良いので、付けない。
    let bind_ip: std::net::Ipv4Addr = cfg.bind.parse().map_err(|e| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput,
                            format!("--bind {} を解釈できません ({e})", cfg.bind))
    })?;
    // ★**塞がっていたら空きポートへ落ちる。** ボードは ANNOUNCE も CONFIG応答も
    //   映像も**受け取ったパケットの送信元ポートへ返す**(2026-09-08 に実測)ので、
    //   34600 を掴んでいる必要は無い。ここで諦めていたため
    //   **Viewer を2つ起動できず、LAN上の2台を同時に見られなかった**。
    // ★**購読するときは最初から空きポートで待ち受ける。** 34600 を掴むのは、購読せずに
    //   送られてくるのを待つとき(`--no-subscribe`、sender_sim 相手)だけ。Viewer が
    //   34600 を持っていると、同じ機械で後から起動したダミーデバイス(devsim)が
    //   127.0.0.1 側にしか bind できず、その Viewer からは返事が自分に戻って繋がらない
    //   (ランチャーの「デバイスシミュレータを起動」で必ず起きる)
    let want = if cfg.subscribe_to.is_some() { 0 } else { cfg.port };
    match raw.bind(&std::net::SocketAddr::from((bind_ip, want)).into()) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            raw.bind(&std::net::SocketAddr::from((bind_ip, 0)).into())?;
            eprintln!(
                "UDP {} は使用中なので空きポートで待ち受けます\n\
                 (ボードは送信元ポートへ返すので動作に支障はありません。\n\
                 2つ目の Viewer の窓や、同じ機械のほかのツールが使っています)",
                cfg.port
            );
        }
        Err(e) => return Err(e),
    }
    let sock: UdpSocket = raw.into();
    if let Ok(a) = sock.local_addr() {
        eprintln!("待ち受け: {a}");
    }
    sock.set_read_timeout(Some(Duration::from_millis(200)))?;
    // 送信で止まり続けない(SEND_TIMEOUT)。複製した送信用のソケットも同じ実体なので効く
    sock.set_write_timeout(Some(SEND_TIMEOUT))?;
    // 届いた NIC を取る(ボードがどの NIC の先に居るか。nic::Paths)
    crate::nic::enable_recv_ifindex(&sock);
    if cfg.subscribe_to.is_some() {
        sock.set_broadcast(true)?;
    }
    Ok(std::thread::spawn(move || run(cfg, sock, shared, repaint)))
}

/// 受信スレッドで AUDIO パケットを再生バッファへ積む。
fn push_audio(shared: &Shared, pkt: &[u8], at: Instant) {
    let Ok(Packet::Audio(a)) = proto::parse(pkt) else { return };
    if let Some(tap) = shared.audio_tap.lock().unwrap().as_ref() {
        if let Some(gain) = shared.mix.gain_of(a.source) {
            // 録画が詰まっていれば捨てる(受信を待たせない)
            let _ = tap.try_send(TapAudio {
                source: a.source, rate: a.rate_hz, gain, samples: a.samples.to_vec(), at });
        }
    }
    let feed = shared.audio_feed.lock().unwrap();
    let Some(feed) = feed.as_ref() else { return };
    // ★**全系統を再生器へ渡す。** ボードは audio_enable_mask の既定 0b1111 で
    //   全系統を送ってくる。どれを鳴らすかは再生器が `MixCtl` を見て決める
    //   (鳴らさない系統も数えるので、届いているかは音声ページで見える)
    if feed.is_lead(a.source) {
        crate::audio_dump::push(shared as *const Shared as usize, a.samples, a.rate_hz);
    }
    feed.push(a.source, a.samples, a.rate_hz);
}

/// 受信専用スレッド。`recv_from` だけを回して、他は一切やらない。
///
/// 以前は1本のスレッドで「受信 → パース → 画素書き込み → フレーム完成時の
/// コピー → 計測4種」を直列にやっていた。その間 recv_from が呼ばれないので、
/// OSのUDPバッファが溢れて取りこぼす。300Mbps・27000パケット/秒では、
/// 受信バッファを64MBにしてもフレーム完成のたびに空く時間が効いて、
/// Windowsの低スペック機で lost が3%残った(確保をやめても変わらなかったので、
/// 原因はコピー量ではなく「直列にやっていること」そのもの)。
///
/// 受信側が何にも待たされなくなるので、コアが2つ以上あれば組立と並列に動く。
/// キューが満杯なら捨てる。捨てた分は組立側のseq追跡で lost に出るので、
/// 黙って消えることはない。
/// 受信スレッド → 組立: (バッファ, 長さ, 送信元, 受けた時刻, 届いた NIC)
type RxPacket = (Vec<u8>, usize, std::net::IpAddr, Instant, Option<u32>);

fn rx_thread(
    sock: UdpSocket,
    stop: Arc<Shared>,
    tx: std::sync::mpsc::SyncSender<RxPacket>,
    free_rx: std::sync::mpsc::Receiver<Vec<u8>>,
) {
    // 返却済みバッファは1回の受信に1個だけ取る。組立側がまとめて返しても recv を後回しにしない。
    let mut spare = None;
    let mut last_rx: Option<Instant> = None;
    while !stop.stop.load(Ordering::Relaxed) {
        // ★**大きなバッファはジャンボを頼んでいるときだけ。** キューは最大 16384 個
        //   持てるので、常に 9KB にすると組立が詰まったとき 150MB 食う
        let want = if stop.jumbo_active.load(Ordering::Relaxed) { proto::MAX_DGRAM } else { 2048 };
        let mut buf = spare.take().or_else(|| free_rx.try_recv().ok()).unwrap_or_default();
        if buf.len() < want {
            buf.resize(want, 0);
        }
        match crate::nic::recv(&sock, &mut buf) {
            Ok((n, addr, ifindex)) => {
                // 受け取った時刻。描画遅延の基準(latency.rs)。キューで待つ前に取る
                let rx_t = Instant::now();
                if let Some(t) = last_rx.replace(rx_t) {
                    stop.rx_gap_max_us.fetch_max(rx_t.duration_since(t).as_micros() as u64,
                                                 Ordering::Relaxed);
                }
                if n > proto::STD_PAYLOAD {
                    stop.jumbo_max_seen.fetch_max(n as u32, Ordering::Relaxed);
                    stop.jumbo_got.fetch_add(1, Ordering::Relaxed);
                }
                // ★**音声はここで積む。** 組立スレッドへのキューは約0.34秒分あり、
                //   組立が76ms止まるだけで(1パケットも失われていないのに)音声の
                //   溜め(約80ms)が尽きる。パケット自体は組立側へも渡す
                //   (seq は映像と共通なので、渡さないと lost に数えられる)。
                if n >= 3 && buf[2] == proto::TYPE_AUDIO {
                    push_audio(&stop, &buf[..n], rx_t);
                }
                if let Err(e) = tx.try_send((buf, n, addr.ip(), rx_t, ifindex)) {
                    // キューが満杯 = 組立側が遅れている。捨てて受信を続ける。
                    // ここで待つと受信が止まり、OSのバッファを溢れさせてしまう。
                    stop.queue_drops.fetch_add(1, Ordering::Relaxed);
                    // 捨てたバッファは戻して使い回す(満杯が続くときに
                    // 毎パケット確保しないため)
                    let (b, ..) = match e {
                        std::sync::mpsc::TrySendError::Full(v) => v,
                        std::sync::mpsc::TrySendError::Disconnected(v) => v,
                    };
                    spare = Some(b);
                }
            }
            Err(_) => spare = Some(buf), // タイムアウト。バッファは戻す
        }
    }
}

/// ブロードキャスト送信の宛先を、**NICごとのサブネット宛**で列挙する。
///
/// ★**`255.255.255.255`(限定ブロードキャスト)を使ってはいけない。**
///   限定ブロードキャストはサブネット経路を持たないので既定経路に載る。既定経路が
///   point-to-point の VPN トンネル(utun*)だと送信元アドレスを割り当てられず、
///   `Can't assign requested address` で送信そのものが失敗する。VPNに繋いだまま
///   Viewer を起動するとボードが見つからない、という形で出る(2026-09-04)。
///
///   サブネット宛(例 192.168.11.255)なら経路が「そのNICのサブネット経路」に
///   決まるので、既定経路を一切参照しない。実測でも、bind を 0.0.0.0 のまま
///   192.168.11.255 へ送ればVPN接続中でもレジスタの読み書きが通った
///   (255.255.255.255 は同条件で EADDRNOTAVAIL)。
///
///   **ボードと別サブネットでも届く。** ボード 192.168.10.50 / PC 192.168.11.24 で
///   確認済み。同じL2にいればL2ブロードキャストで届き、返りはボード側の
///   `retrocastx_net.py`(受信パケットから相手のMACを学習する層)が処理する。
///
/// ★**Windows で 169.254 の NIC が列挙されるのは if-addrs の `link-local` のおかげ。**
///   外すと直結のボードが見つからなくなる(Cargo.toml のコメント)。
///
/// `bind` に具体的なアドレスが指定されていれば、そのNICだけに絞る(明示指定を尊重)。
/// 候補が1つも作れないときだけ、最後の手段として限定ブロードキャストを返す。
pub(crate) fn broadcast_targets(bind: &str) -> Vec<crate::nic::Target> {
    let pinned: Option<std::net::Ipv4Addr> = bind
        .parse::<std::net::Ipv4Addr>()
        .ok()
        .filter(|a| !a.is_unspecified());
    let ifs = if_addrs::get_if_addrs().unwrap_or_default();
    let wifi = crate::nic::wifi_names();
    pick_targets(
        ifs.into_iter().filter_map(|i| match i.addr {
            if_addrs::IfAddr::V4(v4) => Some(Nic {
                wifi: wifi.contains(&i.name),
                name: i.name,
                index: i.index,
                ip: v4.ip,
                netmask: v4.netmask,
                bcast: v4.broadcast,
            }),
            _ => None,
        }),
        pinned,
    )
}

/// NIC の列挙結果1つ(IPv4 のアドレス1つぶん)
#[derive(Clone)]
struct Nic {
    name: String,
    index: Option<u32>,
    ip: std::net::Ipv4Addr,
    netmask: std::net::Ipv4Addr,
    bcast: Option<std::net::Ipv4Addr>,
    wifi: bool,
}

/// `broadcast_targets` の選び方だけを切り出したもの。NICの列挙結果を受ける。
///
/// 実機のNIC構成に依存せずに規則を試験できるように分けてある。
///
/// ★**宛先が同じでも NIC が違えば別に数える。** Wi-Fi と Ethernet の両方が
///   169.254/16 を持つと宛先はどちらも 169.254.255.255 になるが、まとめると
///   OS の経路が選んだ片方(Wi-Fi)からしか出ない(nic.rs)。
fn pick_targets(
    ifs: impl Iterator<Item = Nic>,
    pinned: Option<std::net::Ipv4Addr>,
) -> Vec<crate::nic::Target> {
    let mut out: Vec<crate::nic::Target> = Vec::new();
    for n in ifs {
        if n.ip.is_loopback() {
            continue;
        }
        // point-to-point(VPNトンネル等)は broadcast を持たないので自然に落ちる
        let Some(b) = n.bcast else { continue };
        if pinned.is_some_and(|p| p != n.ip) {
            continue;
        }
        let dest = b.to_string();
        if out.iter().any(|t| t.dest == dest && t.ifindex == n.index) {
            continue;
        }
        out.push(crate::nic::Target {
            dest,
            ifindex: n.index,
            local: Some((n.ip, n.netmask)),
            name: n.name,
            wifi: n.wifi,
        });
    }
    if out.is_empty() {
        // NICを列挙できない環境向けの保険。VPN下では失敗するが、
        // 失敗したことは net_error で見えるようにしてある
        out.push(crate::nic::Target::plain("255.255.255.255"));
    }
    out
}

/// ボードを掴めずに待っている理由
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wait {
    /// 指定したボードがまだ見つかっていない
    Searching,
    /// 見つかっているが、別の Viewer が使っている
    Busy,
}

/// 掴めなかったときの理由。言うことが無ければ None。
///
/// ★**「見つからない」と「使用中」を分ける。** ボードを指定した窓は、そのボードの
///   ANNOUNCE が届く前に別のボードが見えることがよくある。以前はそこで「見つかった
///   ボード(別のボード)はすべて使用中」と出ていた(誰も使っていないのに)。
fn why_waiting(sel: crate::settings::BoardSel, macs: &[[u8; 6]]) -> Option<Wait> {
    use crate::settings::BoardSel;
    match sel {
        BoardSel::None => None,
        BoardSel::Mac(m) if !macs.contains(&m) => Some(Wait::Searching),
        BoardSel::Mac(_) => Some(Wait::Busy),
        BoardSel::Auto if macs.is_empty() => None,
        BoardSel::Auto => Some(Wait::Busy),
    }
}

impl Shared {
    pub fn frame_snapshot(&self) -> (u64, Option<Arc<CompletedFrame>>) {
        let frame = self.frame.lock().unwrap();
        (self.frame_gen.load(Ordering::Relaxed), frame.clone())
    }

    pub fn latest_frame(&self) -> Option<Arc<CompletedFrame>> {
        self.frame.lock().unwrap().clone()
    }
}

/// 画面を黒にする(切断・奪われたとき)。
///
/// ★**フレームを消すのではなく黒で上書きする。** 描画側は新しいフレームが来た
///   ときだけテクスチャを差し替えるので、None にしても最後の絵が残る。
fn blank_screen(shared: &Shared, repaint: &impl Fn()) {
    let mut latest = shared.frame.lock().unwrap();
    if let Some(f) = latest.as_mut() {
        let f = Arc::make_mut(f);
        for px in f.rgba.chunks_exact_mut(4) {
            px.copy_from_slice(&[0, 0, 0, 255]);
        }
        f.raw_rgb = None;
        f.stamps = None;
    }
    shared.frame_gen.fetch_add(1, Ordering::Release);
    drop(latest);
    *shared.mode.lock().unwrap() = None;
    repaint();
}

/// 宛先すべてへ送り、成功した数を返す。0 なら1つも出せていない。
/// SUBSCRIBE が1つも出せなかったときの案内。原因が OS ごとに違う
#[cfg(not(target_os = "ios"))]
pub(crate) const SEND_FAIL_HINT: &str = "VPN が既定経路を握っていると限定ブロードキャストが送れません。\n\
                              有線/Wi-Fi のNICが有効か、ボードと同じL2にいるかを確認してください";
/// ★**iOS はブロードキャストの送信に Apple の許可(マルチキャストの entitlement)が
///   要る。** 無いと送信自体が失敗するので、ボードのIPを入れてもらう。
///   ローカルネットワークの許可を拒否した場合も同じ症状になる。
#[cfg(target_os = "ios")]
pub(crate) const SEND_FAIL_HINT: &str = "「ボードのIP」にボードのアドレスを入れてください。\n\
                              設定 > プライバシー > ローカルネットワーク で\n\
                              RetroCast X が許可されているかも確認してください";

pub(crate) fn send_all(
    sock: &UdpSocket, port: u16, targets: &[crate::nic::Target], extra: Option<&str>, pkt: &[u8],
) -> usize {
    let mut ok = 0usize;
    for t in targets {
        if crate::nic::send(sock, t, port, pkt).is_ok() {
            ok += 1;
        }
    }
    // 手入力のボードIP・デモのボード。宛先に既にあれば重ねない
    if let Some(e) = extra.filter(|e| !targets.iter().any(|t| t.dest == *e)) {
        if crate::nic::send(sock, &crate::nic::Target::plain(e), port, pkt).is_ok() {
            ok += 1;
        }
    }
    ok
}

/// 送信がこれ以上かかったら諦める。
///
/// ★**送信で止まり続けてはいけない。** macOS は混んだ NIC(溢れた Wi-Fi)の
///   ソケットの送信を待たせ、ネットワークが空いた後も `sendto` が戻らないことが
///   あった。受信スレッドがそこで止まり、同じロックを取りに来た UI ごと固まった
///   (2026-12-06。sample で `__sendto` と `Mutex::lock` を確認)。
///   送れなかった分は次の延長・問いかけで送り直すので、捨ててよい。
pub(crate) const SEND_TIMEOUT: Duration = Duration::from_millis(50);

fn run(cfg: Config, sock: UdpSocket, shared: Arc<Shared>, repaint: impl Fn()) {
    // 受信専用スレッドへ渡す。送信(SUBSCRIBE/CONFIG)はこちらのスレッドが
    // 複製したソケットで行う。同じソケットなので、ボードが覚える送信元は変わらない。
    let send_sock = match sock.try_clone() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("ソケットを複製できません: {e}");
            return;
        }
    };
    // ★深さは**実測のパケットレート**で決めること。コメントが古くなっていた。
    //   YC8(全ライン)では実測 48000パケット/秒 なので、8192段では 0.17秒しか
    //   吸収できない(「27000/秒に対し0.3秒」と書いてあった)。
    //   実機で、Macを操作している間だけ組立が横取りされてここが溢れた
    //   (queue drops 2007 / orphan lines 54049)。16384段 = 約0.34秒にする。
    let (tx, rx) = std::sync::mpsc::sync_channel::<RxPacket>(16384);
    let (free_tx, free_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    {
        let shared = shared.clone();
        std::thread::spawn(move || {
            raise_thread_qos();
            rx_thread(sock, shared, tx, free_rx)
        });
    }
    // 組立スレッド(この関数)も上げる
    raise_thread_qos();

    // 音声再生器(デバイスが開けなければ再生なしで続行)
    // ★起動時から設定のデバイスを使う。以前は None(既定デバイス)で開いて
    //   いたので、UIが要求を出すまで別のデバイスで鳴っていた。
    let mut audio_dev: Option<String> = cfg.audio.device.clone();
    shared.mix.set(cfg.audio.mask, cfg.audio.gains);
    let mut audio = open_audio(&cfg, &shared, audio_dev.as_deref());
    let mut last_dev_retry = Instant::now();
    let mut asm = FrameAssembler::new();
    // `Shared::paused` の前回の値(切り替わりで画面を消す・seq をやり直すため)
    let mut was_paused = false;
    // コンポジットの復調は常駐スレッドで行う(受信を止めないため)
    asm.enable_decode_worker();
    asm.set_decay(cfg.decay);
    asm.set_interlace_decay(cfg.interlace_decay);
    let mut sub_seq: u16 = 0;
    // 奪う/延長する/止まるの判断(link.rs)。送るのはここ
    let mut link = crate::link::Link::default();
    let mut linked_mac: Option<[u8; 6]> = None;
    // 映像を受けている間は OS に休ませない(awake.rs)
    let mut no_nap = crate::awake::NoNap::default();
    let mut settle = LossSettle::default();
    settle.begin(&asm, &shared);
    // 発見用の問いかけ(ワイルドカード+ANNOUNCE_ONLY)
    let mut last_probe: Option<Instant> = None;
    // 掴んでいるボード。**落とすとロックが外れる**ので持ち続ける
    let mut claim: Option<crate::claim::Claim> = None;
    let mut last_claim: Option<Instant> = None;
    // 掴めずに待っている理由。**変わったときだけ**言う(同じことを繰り返さない)
    let mut waiting: Option<Wait> = None;
    let mut last_geom: Option<Instant> = None;
    let mut last_report = Instant::now();
    let mut bytes_since = 0u64;
    let mut frame_rate = FrameRate::default();
    // フレーム差し替えでUIを待った時間(合計と最大)。統計で出す
    let mut publish_wait_us = 0u64;
    let mut publish_wait_max_us = 0u64;
    let meters = MeterThread::spawn(shared.clone());
    // 解析の間引き(下の METER_EVERY)
    let mut meter_tick = 0u32;
    let mut retired = Vec::new();
    // モード変化ログ用の直近キー
    let mut mode_key: Option<(u16, u16, u16, u16, u32, u32, u32)> = None;
    // 実際の送信先。ユニキャストを指定されても、経路が無い環境では何も返って
    // こない(Macを再起動して en0 のエイリアスが消えた状態がこれ)。その場合は
    // ブロードキャストへ落とす。ボードは SUBSCRIBE の送信元へ返すので、
    // 別サブネットでも同じL2にいれば届く(実測: フル帯域で受信できた)。
    // 逆にユニキャストへ「上げる」ことはしない。宛先サブネットへの経路が
    // 必要になり、エイリアス無しでは送れなくなるため。
    let mut dest = cfg.subscribe_to.clone();
    let broadcast = "255.255.255.255".to_string();
    let mut got_any = false;
    // 映像を送ってきている送信元(下の「他のボードのパケットを数えない」)
    let mut stream_src: Option<std::net::IpAddr> = None;
    let started = Instant::now();
    let mut fell_back = false;
    // ブロードキャスト時の実際の宛先(NICごとのサブネット宛)。NICは後から増減する
    // (Wi-Fiに繋ぐ、ケーブルを差す、VPNを上げ下げする)ので定期的に作り直す。
    let mut targets: Vec<crate::nic::Target> = Vec::new();
    let mut targets_at: Option<Instant> = None;
    // ボードがどの NIC の先に居るかと、映像を受ける NIC(nic::Paths)
    let mut paths = crate::nic::Paths::default();
    let mut via: Option<u32> = None;
    // NIC ごとの問いかけ(nic::Prober)。返事を受ける間隔は last_poll
    let mut prober = crate::nic::Prober::default();
    let mut last_poll = Instant::now();
    let mut probe_buf = vec![0u8; 2048];
    if let Some(d) = dest.clone() {
        *shared.sub_dest.lock().unwrap() = d;
    }

    loop {
        let stopping = shared.stop.load(Ordering::Acquire);
        if stopping && !shared.gain_pending.load(Ordering::Acquire) { break; }
        // 宛先の実体を決める。ユニキャスト指定ならその1つ、ブロードキャストなら
        // NICごとのサブネット宛(理由は broadcast_targets のコメント)。
        let bcast = dest.as_deref() == Some(&broadcast);
        if bcast {
            if targets_at.map_or(true, |t| t.elapsed() >= Duration::from_secs(10)) {
                targets_at = Some(Instant::now());
                let fresh = broadcast_targets(&cfg.bind);
                if fresh != targets {
                    *shared.sub_dest.lock().unwrap() = crate::nic::labels(&fresh);
                    prober.sync(&fresh);
                    targets = fresh;
                }
            }
        } else if let Some(d) = &dest {
            if targets.len() != 1 || targets[0].dest != *d {
                targets = vec![crate::nic::Target::plain(d)];
                *shared.sub_dest.lock().unwrap() = d.clone();
            }
        } else {
            targets.clear();
        }
        // 購読キープアライブ(ボードは10秒で失効させる)
        // ユニキャスト指定で3秒間何も来なければブロードキャストへ落とす
        if !got_any && !fell_back && dest.is_some() && dest.as_deref() != Some(&broadcast)
            && started.elapsed() >= Duration::from_secs(3)
        {
            eprintln!("{} から応答が無いのでブロードキャストで探します",
                      dest.as_deref().unwrap_or("?"));
            dest = Some(broadcast.clone());
            fell_back = true;
            *shared.sub_dest.lock().unwrap() = broadcast.clone();
            link.retake();   // すぐ送り直す
        }
        let extra = shared.extra_dest.lock().unwrap().clone();
        if !targets.is_empty() || extra.is_some() {
            // ★**掴めたボードにだけ購読を出す。** 以前はワイルドカードで購読して
            //   いたので、**LANに2枚あると両方が同時に映像を送ってきて**どちらも
            //   組み立てられず、2つ目のウィンドウを開くと1枚を奪い合った。
            //   発見は下の ANNOUNCE_ONLY が担うので、ここは指名だけでよい。
            //
            // ★**奪うのは起動時・選び直し・「接続」だけ。** 定期の延長は RENEW で、
            //   奪われた後に出しても奪い返さない(link.rs)。
            if shared.reconnect.swap(false, Ordering::Relaxed) {
                link.connect(Instant::now());
            }
            if shared.jumbo_renew_now.swap(false, Ordering::Relaxed) {
                link.renew_now();
            }
            let was_taken = link.state == crate::link::State::Taken;
            let (action, blank) = link.tick(Instant::now());
            if !was_taken && link.state == crate::link::State::Taken {
                eprintln!("他の Viewer がこのボードに接続したので停止します");
            }
            if blank {
                blank_screen(&shared, &repaint);
            }
            if let (Some(c), true) = (claim.as_ref(), action != crate::link::Action::None) {
                let mac = c.mac;
                let mp = jumbo_request(&shared, &mac);
                let bundle = bundle_request(&shared, &mac);
                let pkt = if action == crate::link::Action::Take {
                    proto::pack_take(sub_seq, &mac, mp, bundle)
                } else {
                    proto::pack_renew(sub_seq, &mac, mp, bundle)
                };
                // ★**送信失敗を黙って捨てない。** 以前は `let _ =` で捨てていたので、
                //   VPNで送れないときの症状が「何も映らない」だけになり、原因を
                //   突き止めるのに何度も時間を使った。1つも出せていないなら言う。
                // ★**映像を受ける NIC だけへ出す**(nic::Paths)。全 NIC へ出すと、
                //   どの NIC で映像を受けるかが届いた順で決まる
                let ctl = crate::nic::only_via(&targets, via);
                let ok = send_all(&send_sock, cfg.port, &ctl, extra.as_deref(), &pkt);
                *shared.net_error.lock().unwrap() = if ok == 0 {
                    Some(format!("SUBSCRIBE を送信できません(宛先 {})。\n{}",
                                 crate::nic::labels(&ctl), SEND_FAIL_HINT))
                } else {
                    None
                };
                sub_seq = sub_seq.wrapping_add(1);
            }

            // ★**指名すると他のボードが見えなくなる。** 指名した SUBSCRIBE は
            //   MACの一致しないボードが**完全に無視する**(応答もしない)ので、
            //   一覧から消えて選び直せなくなる。発見だけは全ボードへ問いかける。
            //   ANNOUNCE_ONLY なので映像の送り先は変わらない。
            // ★**常に出す。** 指名した購読には他のボードが応答しないので、
            //   これが唯一の発見手段になる。ANNOUNCE_ONLY なので送り先は動かない。
            if last_probe.map_or(true, |t: Instant| t.elapsed() >= Duration::from_secs(3)) {
                last_probe = Some(Instant::now());
                let pkt = proto::pack_subscribe(sub_seq, true, &proto::WILDCARD_MAC);
                send_all(&send_sock, cfg.port, &targets, extra.as_deref(), &pkt);
                // NIC ごとにも問う。ボードがどの NIC の先に居るかを知るため(nic::Paths)
                prober.send(cfg.port, &pkt);
                sub_seq = sub_seq.wrapping_add(1);
            }
            // NIC ごとの問いかけへの返事。一覧にも載せる(映像を受けるソケットを
            // NIC に縛った後は、他の NIC の先のボードはこちらでしか見えない)。
            // ★**link には渡さない。** 宛先がこのソケットではないので「あなた宛でない」になる
            if last_poll.elapsed() >= Duration::from_millis(100) {
                last_poll = Instant::now();
                let now = Instant::now();
                prober.poll(&mut probe_buf, |pkt, src, ifindex| {
                    if let Ok(Packet::Announce(a)) = proto::parse(pkt) {
                        paths.on_announce(a.mac, ifindex, now);
                        let mut boards = shared.boards.lock().unwrap();
                        upsert_board(&mut boards, &src.ip().to_string(), &a, now);
                    }
                });
            }

            // ★**居なくなったボードは消す。** 抜いた基板が一覧に残ると、
            //   選べてしまうのに映像が来ない状態になる。問いかけへの応答は
            //   2〜3秒ごとに来るので、10秒来なければ居ない。
            {
                let mut boards = shared.boards.lock().unwrap();
                boards.retain(|_, b| b.last_seen.elapsed() < Duration::from_secs(10));
            }
            paths.expire(Instant::now());

            // --- どのボードを掴むか ---
            //
            // ロックの確認はファイルを open するので、毎周は回さない。
            // ただし**まだ1枚も掴めていないなら急ぐ**(起動直後に映像が出るまでの
            // 待ちがそのまま延びる)。
            let hurry = claim.is_none();
            if hurry || last_claim.map_or(true, |t: Instant| t.elapsed() >= Duration::from_secs(1))
            {
                last_claim = Some(Instant::now());
                let mut macs: Vec<[u8; 6]> =
                    shared.boards.lock().unwrap().keys().copied().collect();
                macs.sort();
                // 居なくなったボードは手放す。持ったままだと、戻ってくるまで
                // 他のウィンドウも掴めない
                if claim.as_ref().map_or(false, |c| !macs.contains(&c.mac)) {
                    claim = None;
                }
                let sel = *shared.board_sel.lock().unwrap();
                // 指定が変わったら掴み直す
                let keep = match (sel, claim.as_ref()) {
                    (crate::settings::BoardSel::None, _) => false,
                    (crate::settings::BoardSel::Mac(w), Some(c)) => c.mac == w,
                    (_, Some(_)) => true,
                    (_, None) => false,
                };
                if !keep {
                    claim = None;
                }
                if claim.is_none() {
                    // ★**「特定の基板」は他へ流れない。** 3画面で使うときに、
                    //   指定した基板が見つからないからといって隣の基板を掴んだら
                    //   並びが入れ替わる。見つかるまで未選択で待つ。
                    let candidates: Vec<[u8; 6]> = match sel {
                        crate::settings::BoardSel::None => Vec::new(),
                        crate::settings::BoardSel::Mac(m) => vec![m],
                        crate::settings::BoardSel::Auto => macs.clone(),
                    };
                    for m in candidates {
                        if !macs.contains(&m) {
                            continue;
                        }
                        // 他の NIC からの返事を待つ(nic::Paths の SETTLE)
                        if !paths.settled(m, &targets, Instant::now()) {
                            continue;
                        }
                        if let Some(c) = crate::claim::Claim::try_take(m) {
                            claim = Some(c);
                            break;
                        }
                    }
                    // 掴めたら次の購読をすぐ出す(下の on_claim)
                    if claim.is_some() {
                        waiting = None;
                    } else {
                        // ★**理由を言う。** フルスクリーンにはUIが無く、
                        //   headless も「no mode 0.0 fps」が並ぶだけなので、
                        //   黙っていると壊れているようにしか見えない。
                        let why = why_waiting(sel, &macs);
                        if why.is_some() && why != waiting {
                            waiting = why;
                            match (why, sel) {
                                (Some(Wait::Searching), crate::settings::BoardSel::Mac(m)) => {
                                    eprintln!("ボード {} を探しています", crate::claim::mac_string(&m));
                                }
                                _ => {
                                    let names: Vec<String> = shared
                                        .boards
                                        .lock()
                                        .unwrap()
                                        .values()
                                        .filter(|b| match sel {
                                            crate::settings::BoardSel::Mac(m) => b.mac == m,
                                            _ => true,
                                        })
                                        .map(|b| b.name.clone())
                                        .collect();
                                    eprintln!(
                                        "ボード({})は別の Viewer が使用中です。\n\
                                         空くまで待ちます(1枚のボードは同時に1つの Viewer でしか見られません)",
                                        names.join(", ")
                                    );
                                }
                            }
                        }
                    }
                }
                let own = claim.as_ref().map(|c| c.mac);
                // 映像を受ける NIC。掴む前(下の on_claim の SUBSCRIBE より前)に決める
                let board_ip = own.and_then(|m| {
                    shared.boards.lock().unwrap().get(&m).and_then(|b| b.addr.parse().ok())
                });
                let pick = own.and_then(|m| paths.choose(m, board_ip, &targets, via));
                if pick != via {
                    let name = |i: Option<u32>| {
                        targets.iter().find(|t| i.is_some() && t.ifindex == i)
                            .map_or("(全 NIC)".to_string(), |t| t.name.clone())
                    };
                    eprintln!("映像を受ける NIC: {} → {}", name(via), name(pick));
                    // 送信元のアドレスが変わるので、延長(RENEW)は受け付けられない。
                    // 通常の SUBSCRIBE で送り先を移す
                    if via.is_some() && pick.is_some() {
                        link.retake();
                    }
                    // ★**映像を受けるソケットごと NIC に縛る。** macOS は NIC の指定が
                    //   ブロードキャストに効かず、経路の控えが指す NIC から出る(nic.rs)
                    if let Err(e) = crate::nic::bind_to_if(&send_sock, pick) {
                        eprintln!("NIC に縛れません: {e}");
                    }
                    via = pick;
                }
                if own != linked_mac {
                    linked_mac = own;
                    match own {
                        Some(m) => link.on_claim(m, Instant::now()),
                        None => link.on_release(),
                    }
                }
                *shared.claimed.lock().unwrap() = own;
                *shared.busy_boards.lock().unwrap() = macs
                    .into_iter()
                    .filter(|m| crate::claim::taken_by_other(m, own))
                    .collect();
            }
        }

        {
            // 移り変わりを端末に残す(切断・奪われたが後から追えるように)
            let mut cur = shared.link.lock().unwrap();
            if *cur != link.state {
                eprintln!("link: {:?} → {:?}", *cur, link.state);
                *cur = link.state;
                let live = link.state == crate::link::State::Live;
                no_nap.set(live);
                match link.state {
                    crate::link::State::Idle | crate::link::State::Connecting =>
                        settle.begin(&asm, &shared),
                    crate::link::State::Live => settle.live(Instant::now(), &asm, &shared),
                    _ => settle.cancel(),
                }
            }
        }
        // ★**奪われている間はボードの設定を触らない。** いま見ている相手の
        //   画面が変わってしまう。
        let quiet = link.state == crate::link::State::Taken;

        // UIからのCONFIG要求をボードへ送る(画枠パラメータの実行時調整)
        //
        // ★**キューのロックを握ったまま送らない。** 送信が詰まると、キューへ積もうと
        //   した UI まで止まって窓ごと固まった(SEND_TIMEOUT)。取り出してから送る
        {
            let (items, gain_write) = {
                let mut queue = shared.config_queue.lock().unwrap();
                let gain = if shared.gain_pending.load(Ordering::Acquire) {
                    let mut pending = shared.gain_write.lock().unwrap();
                    shared.gain_pending.store(false, Ordering::Release);
                    pending.take()
                } else { None };
                (std::mem::take(&mut *queue), gain)
            };
            let owned = claim.as_ref().map(|c| c.mac);
            let trial = gain_write.filter(|(mac, _)| Some(*mac) == owned);
            if (trial.is_some() || !items.is_empty()) && !((targets.is_empty() && extra.is_none()) || quiet) {
                let mac = owned.unwrap_or(proto::WILDCARD_MAC);
                let ctl = crate::nic::only_via(&targets, via);
                for (key, value) in trial.into_iter().flat_map(|(_, g)| g.regs()).chain(items) {
                    let pkt = proto::pack_config(sub_seq, 0, 0, key, value, &mac);
                    send_all(&send_sock, cfg.port, &ctl, extra.as_deref(), &pkt);
                    sub_seq = sub_seq.wrapping_add(1);
                }
            }
        }

        if stopping { break; }

        // 画枠パラメータ(vbp/hs_offset/pll_divide)は表示の幾何に必要なので、
        // UIの有無に関わらず受信側で持っておく。フルスクリーンにはUIが無い。
        {
            let due = last_geom.map_or(true, |t: Instant| t.elapsed() >= Duration::from_secs(2));
            if due {
                last_geom = Some(Instant::now());
                let st = shared.config_state.lock().unwrap();
                let want: Vec<u16> = [proto::CFG_KEY_VBP, proto::CFG_KEY_HS_OFFSET]
                    .into_iter()
                    .filter(|k| !st.contains_key(k))
                    .collect();
                drop(st);
                if !want.is_empty() {
                    shared.config_get_queue.lock().unwrap().extend(want);
                }
            }
        }

        // UIからの現在値問い合わせ(GET)。起動直後にボードの実体へ表示を合わせる
        // (ロックを握ったまま送らない。上の CONFIG と同じ)
        {
            let keys: Vec<u16> = shared.config_get_queue.lock().unwrap().drain(..).collect();
            if !keys.is_empty() && !((targets.is_empty() && extra.is_none()) || quiet) {
                let mac = claim.as_ref().map(|c| c.mac).unwrap_or(proto::WILDCARD_MAC);
                let ctl = crate::nic::only_via(&targets, via);
                for key in keys {
                    let pkt = proto::pack_config(sub_seq, 0, 1, key, 0, &mac);
                    send_all(&send_sock, cfg.port, &ctl, extra.as_deref(), &pkt);
                    sub_seq = sub_seq.wrapping_add(1);
                }
            }
        }

        // 往復時間の問い合わせ(rtt.rs)。繋がっている相手にだけ、1つずつ送る
        // (ロックを握ったまま送らない。上の CONFIG と同じ)
        {
            let due = {
                let mut rtt = shared.rtt.lock().unwrap();
                if (targets.is_empty() && extra.is_none()) || quiet {
                    rtt.reset();
                    false
                } else {
                    rtt.due(Instant::now())
                }
            };
            if due {
                let mac = claim.as_ref().map(|c| c.mac).unwrap_or(proto::WILDCARD_MAC);
                let pkt = proto::pack_config(sub_seq, 0, 1, proto::CFG_KEY_BUILD_ID, 0, &mac);
                let ctl = crate::nic::only_via(&targets, via);
                send_all(&send_sock, cfg.port, &ctl, extra.as_deref(), &pkt);
                sub_seq = sub_seq.wrapping_add(1);
            }
        }

        // ★**選んだデバイスを開けなかったら、後から開けるようになったか見に行く。**
        //   起動直後は CoreAudio の列挙が揃っていないことがあり、保存した名前が
        //   見つからずに既定デバイス(別物)が開かれる。ユーザーからは「音が
        //   鳴らない」としか見えず、デバイスを選び直すまで直らなかった。
        //   後から挿したデバイスにも同じ理屈で追従できる。
        if last_dev_retry.elapsed() >= Duration::from_secs(2) {
            last_dev_retry = Instant::now();
            let want = audio_dev.clone();
            let opened = audio.as_ref().map(|p| p.device_name.clone());
            if let (Some(w), Some(o)) = (want.as_ref(), opened.as_ref()) {
                if w != o && crate::audio::output_devices().iter().any(|d| d == w) {
                    eprintln!("audio: 選んだ出力デバイス「{w}」が開けるようになったので開き直します");
                    audio = open_audio(&cfg, &shared, Some(w.as_str()));
                }
            }
        }

        // UIからの音声切替要求(デバイス/source)を反映する
        if let Some(req) = shared.audio_request.lock().unwrap().take() {
            audio_dev = req.device.clone();
            audio = open_audio(&cfg, &shared, audio_dev.as_deref());
        }

        // 受信スレッドから受け取る。ここでパース以降を全部やるが、受信側は
        // 待たされないので取りこぼしにはつながらない。
        let (dgram, dgram_len, src_ip, rx_t, rx_if) = match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(v) => {
                got_any = true;
                v
            }
            Err(_) => {
                asm.finish_seq_if_idle(Instant::now());
                settle.apply(Instant::now(), &mut asm, &shared);
                tick_stats(&shared, &mut asm, &mut last_report,
                   &mut bytes_since, &mut frame_rate,
                   &mut publish_wait_us, &mut publish_wait_max_us);
                continue;
            }
        };
        bytes_since += dgram_len as u64;
        shared.datagrams.fetch_add(1, Ordering::Relaxed);
        // まとめ送り(CAP_BUNDLE)なら、1つの UDP に複数の LINE が入っている
        if proto::split(&dgram[..dgram_len]).nth(1).is_some() {
            shared.bundle_got.fetch_add(1, Ordering::Relaxed);
        }
        for buf in proto::split(&dgram[..dgram_len]) {
            let n = buf.len();
            if n >= 3 {
                let k = match buf[2] {
                    proto::TYPE_LINE => 0,
                    proto::TYPE_AUDIO => 1,
                    proto::TYPE_MODE => 2,
                    proto::TYPE_INFO => 3,
                    proto::TYPE_CONFIG => 4,
                    _ => 5,
                };
                shared.kind_counts[k].fetch_add(1, Ordering::Relaxed);
            }

            // CONFIG応答(ボードが受理した現在値)を端末に出す。設定が届いているか、
            // どの値が入ったかを確認できるようにする。
            if n >= 24 && buf[2] == proto::TYPE_CONFIG
                && buf[3] & proto::CFG_FLAG_REPLY != 0
            {
                let key = u16::from_le_bytes([buf[18], buf[19]]);
                let val = u32::from_le_bytes([buf[20], buf[21], buf[22], buf[23]]);
                if shared.gain_sampling.load(Ordering::Relaxed) {
                    if let Some(c) = shared.gain_capture.lock().unwrap().as_mut() {
                        if c.ip == src_ip { c.reply(key, val, rx_t); }
                    }
                }
                let name = match key {
                    proto::CFG_KEY_VBP => "vbp",
                    proto::CFG_KEY_HS_OFFSET => "hs_offset",
                    proto::CFG_KEY_PLL_DIVIDE => "pll_divide",
                    proto::CFG_KEY_INTERLACE => "interlace",
                    proto::CFG_KEY_F2_ROW => "f2_row",
                    proto::CFG_KEY_FIELD_SWAP => "field_swap",
                    _ => "key",
                };
                // 往復時間の問い合わせへの応答なら数える(100msおきなので端末には出さない)
                let probe = key == proto::CFG_KEY_BUILD_ID
                    && shared.rtt.lock().unwrap().on_reply(rx_t);
                // 表示遅延の計測は集計を数百msおきに読むので、端末を埋めないよう出さない
                if !probe && !(proto::CFG_KEY_PLAT_CTL..=proto::CFG_KEY_PLAT_SUM).contains(&key) {
                    eprintln!("[{:7}] config reply: {name}(0x{key:04x}) = {val}", log_ms());
                }
                shared.config_state.lock().unwrap().insert(key, val);
            }

            // モード変化を端末にログする(モード表を作る調査用)。ボードが毎秒送る
            // 実測値なので、X68000のモードを切り替えると1行出る。Viewerを開いたまま
            // 操作できるように、専用ツールではなくここで記録する。
            if n >= 3 && buf[2] == proto::TYPE_MODE {
                if let Ok(Packet::Mode(m)) = proto::parse(buf) {
                    {
                        let band = crate::geometry::band_of(m.hfreq_mhz_x1000 as f32 / 1_000_000.0);
                        let mut mb = shared.mode_band.lock().unwrap();
                        mb.repeats = if mb.seq > 0 && mb.band == band { mb.repeats + 1 } else { 1 };
                        mb.band = band;
                        mb.vactive = m.vactive as u32;
                        mb.frame_clocks = m.frame_clocks;
                        mb.fv = crate::geometry::fv_hz(&m);
                        mb.seq += 1;
                        // RCX_MODE_LOG=1 のときは1つ残らず出す(切り替えの途中に何が
                        // 届いたかを見るため。毎秒2本ほど出るので普段は出さない)。
                        // fc/fl は1フレームの組の生の値(0 = 付いていない/測れていない)
                        if mode_log_enabled() {
                            eprintln!(
                                "[{:7}] MODE  h {:.3}kHz v {:.2}Hz  fc {} fl {}  vact {} htot {}  band {} x{}",
                                log_ms(), m.hfreq_mhz_x1000 as f64 / 1e6,
                                m.vfreq_mhz_x1000 as f64 / 1e3, m.frame_clocks, m.frame_lines,
                                m.vactive, m.htotal, band, mb.repeats);
                        }
                    }
                    // 実測値は測定分解能のぶん常に揺れる(fHは1秒窓の計数なので±1Hz、
                    // fVは8秒積算で0.125Hz刻み)。量子化では境界で必ずばたつくので、
                    // 相対誤差のしきい値で「本当にモードが変わったか」を判定する。
                    let changed = match mode_key {
                        None => true,
                        Some(p) => {
                            let rel = |a: u32, b: u32, tol: f64| {
                                let (a, b) = (a as f64, b as f64);
                                (a - b).abs() > b.max(1.0) * tol
                            };
                            p.0 != m.hactive || p.1 != m.vactive
                                || p.2 != m.htotal || p.3 != m.vtotal
                                || rel(m.dotclk_hz, p.4, 0.01)
                                || rel(m.hfreq_mhz_x1000, p.5, 0.01)
                                || rel(m.vfreq_mhz_x1000, p.6, 0.02)
                        }
                    };
                    if changed {
                        mode_key = Some((
                            m.hactive, m.vactive, m.htotal, m.vtotal,
                            m.dotclk_hz, m.hfreq_mhz_x1000, m.vfreq_mhz_x1000,
                        ));
                        eprintln!(
                            "mode: active {}x{}  total {}x{}  dotclk {:.4}MHz  \
                             h {:.3}kHz  v {:.2}Hz",
                            m.hactive, m.vactive, m.htotal, m.vtotal,
                            m.dotclk_hz as f64 / 1e6,
                            m.hfreq_mhz_x1000 as f64 / 1e6,
                            m.vfreq_mhz_x1000 as f64 / 1e3
                        );
                    }
                }
            }

            // 発見情報はアセンブラと別に集計(送信元アドレスが正)
            if let Ok(Packet::Announce(a)) = proto::parse(buf) {
                {
                    let mut boards = shared.boards.lock().unwrap();
                    upsert_board(&mut boards, &src_ip.to_string(), &a, Instant::now());
                }
                if let Some(i) = rx_if {
                    paths.on_announce(a.mac, i, Instant::now());
                }
                // ★**映像を受ける NIC 以外に届いた ANNOUNCE で「奪われた」と疑わない。**
                //   発見の問いかけは全 NIC へ出すので、Wi-Fi 側への返事は「送信中・あなた宛
                //   でない」になる(ボードから見て宛先のアドレスが違う)
                if via.is_none() || rx_if.is_none() || rx_if == via {
                    link.on_announce(a.mac, a.flags, Instant::now());
                }
            }
            // 映像の流れは送り先にしか来ない。来ている間はつながっている
            if n >= 3 && matches!(buf[2], proto::TYPE_LINE | proto::TYPE_MODE | proto::TYPE_AUDIO) {
                link.on_stream(Instant::now());
            }
            // ★**映像の送り元以外のパケットは組み立てに渡さない。** 組み立て側は seq の
            //   飛びを lost に数えるが、seq はボードごとの別の数列。同じ LAN の別のボードも
            //   (発見用の SUBSCRIBE に応えて)1秒ごとに ANNOUNCE をこちらへ送ってくるので、
            //   交互に届くたびに数万の「飛び」になり、1つも落としていないのに lost が
            //   18万に達して自動の間引きまで入った(2026-11-22、実機 + ダミーデバイス)。
            //   送り元は映像(LINE/MODE/AUDIO)が来るたびに取り直すので、ボードを
            //   切り替えても新しい方に移る
            if n >= 3 && matches!(buf[2], proto::TYPE_LINE | proto::TYPE_MODE | proto::TYPE_AUDIO) {
                stream_src = Some(src_ip);
            }
            if stream_src.is_some_and(|s| s != src_ip) {
                continue;
            }
            // ★**奪われた後に届いた残りは描かない。** 消した画面に古い絵が戻る。
            if link.state == crate::link::State::Taken {
                continue;
            }
            // NIC の設定中は組み立てない(`Shared::paused`)
            let paused = shared.paused.load(Ordering::Relaxed);
            if paused != was_paused {
                was_paused = paused;
                if paused {
                    blank_screen(&shared, &repaint);
                } else {
                    asm.resync_seq();
                }
            }
            if paused {
                continue;
            }

            // UIから残光が変わっていたら取り込む(フレーム完成時だけで十分)
            if let Some(d) = shared.interlace_decay.lock().unwrap().take() {
                asm.set_interlace_decay(d);
            }
            if let Some(v) = shared.raw_view.lock().unwrap().take() {
                asm.set_raw_view(v);
            }
            if let Some(v) = shared.field_view.lock().unwrap().take() {
                asm.set_field_view(v);
            }
            if let Some(a) = shared.adjust.lock().unwrap().take() {
                asm.set_adjust(a);
            }
            asm.tail = *shared.tail.lock().unwrap();
            asm.dot_code = shared.dot_code.load(Ordering::Relaxed);
            asm.dots512 = shared.dots512.load(Ordering::Relaxed);
            let native = shared.native_correction.load(Ordering::Relaxed);
            asm.dot_a_milli = native & 0xffff;
            asm.dot_right_milli = native >> 16;
            asm.ycbcr = shared.ycbcr.load(Ordering::Relaxed);
            asm.palette = crate::palette::Palette::from_u8(shared.palette.load(Ordering::Relaxed));
            asm.comb3d = shared.comb3d.load(Ordering::Relaxed);
            asm.slices = shared.slices.load(Ordering::Relaxed);
            asm.deint = crate::assembler::Deint::from_u8(shared.deint.load(Ordering::Relaxed));
            asm.deint_debug = shared.deint_debug.load(Ordering::Relaxed);
            asm.deint_tint = shared.deint_tint.load(Ordering::Relaxed);
            if shared.gain_sampling.load(Ordering::Relaxed) && buf.get(2) == Some(&proto::TYPE_LINE) {
                if let Ok(Packet::Line(line)) = proto::parse(buf) {
                    if let Some(capture) = shared.gain_capture.lock().unwrap().as_mut() {
                        if capture.ip == src_ip { capture.feed(&line, rx_t); }
                    }
                }
            }
            asm.loupe_enabled = shared.loupe_enabled.load(Ordering::Relaxed);
            let fed = asm.feed_at(buf, rx_t);
            if let Some(sl) = asm.take_slice() {
                let mut q = shared.slices_q.lock().unwrap();
                // 描画側が止まっている(画面が隠れている等)なら溜めない。
                // フレーム全体が届けばそれで追いつく
                if q.len() >= 64 {
                    q.clear();
                }
                q.push_back(sl);
                drop(q);
                repaint();
            }
            if let Some(mut frame) = fed.or_else(|| asm.take_decoded()) {
                frame_rate.frame(Instant::now());
                *shared.mode.lock().unwrap() = asm.mode.clone();
                // UI は Arc を受け取るだけ。GPU 転送と並行して次のフレームを公開できる。
                let t_wait = Instant::now();
                let mut latest = shared.frame.lock().unwrap();
                if let Some(stamps) = frame.stamps.as_mut() {
                    stamps.published = Instant::now();
                }
                let frame = Arc::new(frame);
                if let Some(tap) = shared.frame_tap.lock().unwrap().as_ref() {
                    let at = frame.stamps.as_ref().map_or_else(Instant::now, |s| s.first);
                    let fv = asm.mode.as_ref().map_or(0.0, |m| m.fv_exact());
                    if tap.tx.try_send(TapFrame { frame: frame.clone(), at, fv }).is_err() {
                        tap.dropped.fetch_add(1, Ordering::Relaxed);
                    }
                }
                let old = latest.replace(frame);
                shared.frame_gen.fetch_add(1, Ordering::Release);
                drop(latest);
                let us = t_wait.elapsed().as_micros() as u64;
                publish_wait_us = publish_wait_us.saturating_add(us);
                if us > publish_wait_max_us { publish_wait_max_us = us; }
                repaint();
                // ★**計測は渡した後に、1つ前のフレームで行う。** 以前は渡す前に新しい
                //   フレームで計測していた。計測は2〜8フレームに1回ずつ重く(最大約5ms)、
                //   その回だけ渡すのが遅れて表示の間隔が 12.5ms / 23.5ms に割れた。
                //   到着は 18.03±0.1ms と正確なのに、60Hz のモニタでは同じ
                //   リフレッシュに2枚入ったフレームが捨てられていた(全画面で約5%)。
                //   統計が1フレーム遅れるだけなので、計測の意味は変わらない。
                if let Some(old) = old {
                    // ★**モバイルでは4フレームに1回だけ測る。** 4つともフレーム全体を
                    //   走査するので、Pixel 10 で 8fsc のコンポジットでは1コアの
                    //   約3割を使っていた。表示用の統計なので間引いても困らない
                    meter_tick = meter_tick.wrapping_add(1);
                    if meter_tick % METER_EVERY == 0 {
                        meters.offer(&old);
                    }
                    // 転送中・測定中なら次回以降に回収。新たな読み手は最新フレームだけを取る。
                    retired.push(old);
                    if let Some(f) = take_idle(&mut retired) {
                        asm.loupe_spare = f.raw_rgb.filter(|_| asm.loupe_enabled);
                        asm.recycle(f.rgba);
                    }
                }
            }
        }
        // 使い終わったバッファを受信スレッドへ返す。返さないと毎パケット
        // 確保することになり、27000回/秒のアロケーションで元の木阿弥になる。
        // 受信スレッドが終了していて送れなくても、単に落とすだけで害はない。
        let _ = free_tx.send(dgram);

        settle.apply(Instant::now(), &mut asm, &shared);
        tick_stats(&shared, &mut asm, &mut last_report,
                   &mut bytes_since, &mut frame_rate,
                   &mut publish_wait_us, &mut publish_wait_max_us);
    }
}

/// 溜めの上限[ms]。これを超えたら古い方を捨てる。
///
/// 溜めの3倍が基本だが、溜めを小さくしたときに3倍では詰まった後の
/// まとめ届き(数十ms)を捨ててしまうので、最低でも +40ms は取る。
pub fn audio_max_ms(prebuffer_ms: u32) -> u32 {
    (prebuffer_ms * 3).max(prebuffer_ms + 40)
}

/// 音声再生器を開き、Sharedの表示用状態を更新する。`--no-audio` なら開かない。
fn open_audio(
    cfg: &Config,
    shared: &Shared,
    device: Option<&str>,
) -> Option<AudioPlayer> {
    let player = cfg.audio.enabled.then(|| {
        let (pre, max) = match shared.audio_buffer_ms.load(Ordering::Relaxed) {
            0 => (cfg.audio.prebuffer_ms, cfg.audio.max_ms),
            ms => (ms, audio_max_ms(ms)),
        };
        let p = AudioPlayer::new(pre, max, device, shared.mix.clone());
        if p.is_none() {
            eprintln!("audio: 出力デバイスを開けないため音声再生を無効化します");
        }
        p
    }).flatten();
    if let Some(p) = player.as_ref() {
        if let Some(g) = *shared.gain.lock().unwrap() {
            AudioPlayer::set_gain(&p.stats, g);
        }
    }
    *shared.audio.lock().unwrap() = player.as_ref().map(|p| p.stats.clone());
    *shared.audio_feed.lock().unwrap() = player.as_ref().map(|p| p.feed.clone());
    *shared.audio_now.lock().unwrap() = AudioNow {
        device: player.as_ref().map(|p| p.device_name.clone()).unwrap_or_default(),
        wanted: device.map(|d| d.to_string()),
    };
    player
}

/// SUBSCRIBE で頼む max_payload。設定がオンで、ボードが対応していれば
/// ジャンボ、それ以外は 0(標準)。頼んでいるかを UI 向けに残す
fn jumbo_request(shared: &Shared, mac: &[u8; 6]) -> u16 {
    let caps = shared.boards.lock().unwrap().get(mac).map_or(0, |b| b.caps);
    let on = shared.jumbo_want.load(Ordering::Relaxed)
        && caps & proto::CAP_JUMBO != 0;
    if shared.jumbo_active.swap(on, Ordering::Relaxed) != on {
        shared.jumbo_bad.store(0, Ordering::Relaxed);
        shared.jumbo_undelivered.store(false, Ordering::Relaxed);
    }
    if on { proto::JUMBO_PAYLOAD } else { 0 }
}

/// SUBSCRIBE でまとめ送りを頼むか。設定がオンで、ボードが対応しているとき
fn bundle_request(shared: &Shared, mac: &[u8; 6]) -> bool {
    shared.bundle_want.load(Ordering::Relaxed)
        && shared.boards.lock().unwrap().get(mac)
            .is_some_and(|b| b.caps & proto::CAP_BUNDLE != 0)
}

/// ジャンボを頼んでいる間、集計ごとに見て、大きなパケットが届いていなければ警告を立てる。
///
/// ★**警告するだけで、設定も頼み方も変えない。** 以前は標準に戻してチェックも外して
///   いたが、他の Viewer に奪われただけで外れた(2026-12-28)。勝手に外さず、どうするかは
///   使う人が決める
/// ★**「大きなパケットが1つも来ない」ことを条件にする。** 経路のどこかが通さないと、
///   標準を超えるものは1つも届かない。1つでも来ていれば経路は通しているので、落ちて
///   いても原因は別(受け手の負荷など)。警告は大きなパケットが来たら消す
/// ★**1回の集計(0.5秒)で判断しない。** 10% 以上落ちる集計が3回(約1.5秒)続いたら
fn jumbo_watch(shared: &Shared, lost_new: u64, pkts_new: u64) {
    let big = shared.jumbo_got.swap(0, Ordering::Relaxed);
    let multi = shared.bundle_got.swap(0, Ordering::Relaxed);
    if pkts_new >= 500 {
        shared.bulk_ok.store(big > 0 && multi > 0, Ordering::Relaxed);
        shared.bulk_ticks.fetch_add(1, Ordering::Relaxed);
    }
    if !shared.jumbo_active.load(Ordering::Relaxed) {
        return;
    }
    if big > 0 {
        shared.jumbo_bad.store(0, Ordering::Relaxed);
        shared.jumbo_undelivered.store(false, Ordering::Relaxed);
        return;
    }
    if shared.jumbo_hold_until.lock().unwrap().is_some_and(|t| Instant::now() < t) {
        shared.jumbo_bad.store(0, Ordering::Relaxed);
        return;
    }
    let total = lost_new + pkts_new;
    if total < 500 {
        return;   // 映像が止まっている・始まったばかり。判断しない
    }
    if lost_new * 10 < total {
        shared.jumbo_bad.store(0, Ordering::Relaxed);
    } else if shared.jumbo_bad.fetch_add(1, Ordering::Relaxed) + 1 >= 3
        && !shared.jumbo_undelivered.swap(true, Ordering::Relaxed)
    {
        eprintln!("ジャンボフレームが届いていません(直近 {lost_new} / {total} を落とした)");
    }
}

/// 直前の区間と合わせた、最長の無着と OS あふれ。
///
/// ★**2区間ぶんで出す。** 受け取りが止まったこと(無着・あふれ)は止まった直後の集計に
///   入り、seq の飛び(lost)は溜まった分を読み終えた次の集計に入ることがある。1区間だけ
///   だと、0.4 秒止めて 14,729 個落とした試験で、どちらも 0 と出た(2026-12-23)
#[derive(Default)]
struct LossPlace {
    gap_us: u64,
    /// あふれの累計。1つ前と2つ前の集計のもの
    full: [Option<u32>; 2],
}

impl LossPlace {
    /// この区間の最長の無着と、あふれの累計を渡す。2区間の(最長の無着, あふれた数)を返す
    fn tick(&mut self, gap_us: u64, full: Option<u32>) -> (u64, Option<u32>) {
        let gap = gap_us.max(self.gap_us);
        self.gap_us = gap_us;
        let from = self.full[1].or(self.full[0]);
        self.full = [full, self.full[0]];
        (gap, full.zip(from).map(|(a, b)| a.wrapping_sub(b)))
    }
}

/// ボードを探し始めてから、映像が来て `HOLD` たつまでの取りこぼしを数えない。
///
/// 映像は `Live` になる少し前から届く。探している間(`Idle`)も、前の持ち主へ送っていた
/// 映像やボードの返事がとびとびに届き、間の seq を欠落と数えて2万個になった。
///
/// ★**起動した直後は、受信が追いつかずに落とす。** 低遅延全画面はアプリの起動し直しで
///   切り替わるので、そのたびに数百個(多いと1万個)が lost に載った。絵が出る前の
///   一度きりのもので、続いている取りこぼしと紛れるので外す(2026-12-23)
#[derive(Default)]
struct LossSettle {
    /// 接続を始めたときの (lost, qdrop)
    base: Option<(u64, u64)>,
    /// `Live` になった時刻
    live_at: Option<Instant>,
    /// 外した数。終わりに端末へ1行残す
    dropped: u64,
}

impl LossSettle {
    const HOLD: Duration = Duration::from_secs(1);

    fn begin(&mut self, asm: &FrameAssembler, shared: &Shared) {
        self.live_at = None;
        // もう外している最中(探している → 接続中)なら、最初の基準のまま続ける
        if self.base.is_none() {
            self.base = Some((asm.stats.lost_packets, shared.queue_drops.load(Ordering::Relaxed)));
            self.dropped = 0;
        }
    }

    fn live(&mut self, now: Instant, asm: &FrameAssembler, shared: &Shared) {
        if self.base.is_none() {
            self.begin(asm, shared);
        }
        self.live_at = Some(now);
    }

    fn cancel(&mut self) {
        *self = Self::default();
    }

    /// 集計(`tick_stats`)の前に毎周呼ぶ
    fn apply(&mut self, now: Instant, asm: &mut FrameAssembler, shared: &Shared) {
        let Some((lost, qdrop)) = self.base else { return };
        // 途中で「リセット」されたら(累計が減ったら)、その値より増やさない
        let n = asm.stats.lost_packets.saturating_sub(lost);
        if n > 0 {
            asm.stats.lost_packets = lost;
            self.dropped += n;
        }
        if shared.queue_drops.load(Ordering::Relaxed) > qdrop {
            shared.queue_drops.store(qdrop, Ordering::Relaxed);
        }
        if self.live_at.is_some_and(|t| now.duration_since(t) >= Self::HOLD) {
            self.base = None;
            if self.dropped > 0 {
                eprintln!("[{:7}] 接続した直後に落とした {} 個は数えません",
                          log_ms(), self.dropped);
            }
        }
    }
}

/// 累計のカウンタを 0 に戻す(診断の「リセット」)。
///
/// ★**写しの側も一緒に 0 にする。** 毎秒の値(pps / lost_per_s)は「前回の写しとの差」で
///   出しているので、組立の側だけ戻すと次の集計が負になり(saturating_sub で 0)、
///   1回ぶん 0pps と出る
fn reset_counters(shared: &Shared, asm: &mut FrameAssembler) {
    asm.resync_seq();
    asm.stats = crate::assembler::Stats::default();
    shared.queue_drops.store(0, Ordering::Relaxed);
    let mut s = shared.stats.lock().unwrap();
    s.packets = 0;
    s.lost_packets = 0;
    s.queue_drops = 0;
    s.orphan_lines = 0;
    s.frames = 0;
    s.decode_skipped = 0;
    s.lost_per_s = 0.0;
}

/// 組み立て終えたフレームの毎秒の枚数。
///
/// ★**枚数を集計の長さで割らない。** 集計は 0.5 秒ごとなので、59.54Hz は 30 枚の回と
///   29 枚の回があり、60.0 と 57.9 を行き来して「落としている」ように見えた。
///   前の集計の最後のフレームから今回の最後のフレームまでの時間で割れば、端数が出ない。
#[derive(Default)]
struct FrameRate {
    n: u32,
    /// いちばん新しいフレームの時刻
    last: Option<Instant>,
    /// 前の集計の最後のフレームの時刻
    mark: Option<Instant>,
}

impl FrameRate {
    fn frame(&mut self, now: Instant) {
        self.n += 1;
        self.last = Some(now);
    }

    /// 集計して次の区間へ移る。`secs` は集計の長さで、基準にするフレームがまだ無い
    /// とき(映り始め・途切れた後)だけ使う
    fn take(&mut self, secs: f32) -> f32 {
        let n = std::mem::take(&mut self.n);
        if n == 0 {
            // 途切れていた時間を次の区間に含めない
            self.mark = None;
            return 0.0;
        }
        let span = self.mark.zip(self.last).map(|(a, b)| (b - a).as_secs_f32());
        self.mark = self.last;
        match span {
            Some(t) if t > 0.0 => n as f32 / t,
            _ => n as f32 / secs,
        }
    }
}

fn tick_stats(
    shared: &Shared,
    asm: &mut FrameAssembler,
    last_report: &mut Instant,
    bytes_since: &mut u64,
    frame_rate: &mut FrameRate,
    publish_wait_us: &mut u64,
    publish_wait_max_us: &mut u64,
) {
    if shared.stats_reset.swap(false, Ordering::Relaxed) {
        reset_counters(shared, asm);
    }
    let dt = last_report.elapsed();
    if dt < Duration::from_millis(500) {
        return;
    }
    let secs = dt.as_secs_f32();
    // ★**枯渇は起きたつど端末へ1行残す。** パネルは最後の1回しか見せないので、
    //   間隔や、その時の lost/qdrop との対応は記録からしか読めない。
    if let Some(a) = shared.audio.lock().unwrap().as_ref() {
        let n = a.underruns.load(Ordering::Relaxed);
        let logged = shared.logged_underruns.swap(n, Ordering::Relaxed);
        if n > logged {
            eprintln!(
                "audio underrun #{n}: 無着 {:.0} ms  gap max {:.1} ms  cb max {} f  \
                 lost {}  qdrop {}",
                a.last_underrun_gap_us.load(Ordering::Relaxed) as f64 / 1000.0,
                a.arrival_gap_max_us.load(Ordering::Relaxed) as f64 / 1000.0,
                a.cb_frames_max.load(Ordering::Relaxed),
                asm.stats.lost_packets,
                shared.queue_drops.load(Ordering::Relaxed));
        }
    }
    let mut stats = shared.stats.lock().unwrap();
    // 毎秒の値は前回の集計との差から出す(組立が作り直されて減ったら 0)
    let pps = asm.stats.packets.saturating_sub(stats.packets) as f32 / secs;
    let dps = shared.datagrams.swap(0, Ordering::Relaxed) as f32 / secs;
    let lost_per_s = asm.stats.lost_packets.saturating_sub(stats.lost_packets) as f32 / secs;
    // ★**落としたら端末へ1行残す。** パネルの lost は累計しか見せないので、いつ・どの
    //   場面で・何個まとめて落ちたかは記録からしか読めない。NIC の統計はドライバ次第で
    //   当てにならない(Realtek の USB アダプタは捨てた数を数えていなかった、
    //   2026-12-12)ので、seq の飛びから数えたこちらを正とする
    //   ★**受信スレッドのキューで捨てた分(qdrop)も並べる。** lost は seq の飛びなので
    //     OS の手前で落ちた分とこちらで捨てた分の合計。分けて出さないと、Viewer の中で
    //     落としたのか外で落ちたのか区別できない
    let lost_new = asm.stats.lost_packets.saturating_sub(stats.lost_packets);
    jumbo_watch(shared, lost_new, asm.stats.packets.saturating_sub(stats.packets));
    let qdrops = shared.queue_drops.load(Ordering::Relaxed);
    // ★**落ちた場所を分ける。** 「OSあふれ」は Mac に届いたのに受け取りが間に合わなかった分
    //   (Mac 全体の数なので、他のアプリの分も混じる)。0 のままで無着が長ければ、NIC より
    //   手前で途切れている
    let gap = shared.rx_gap_max_us.swap(0, Ordering::Relaxed);
    let (gap, full) = shared.loss_place.lock().unwrap().tick(gap, crate::nic::udp_socket_full());
    if lost_new > 0 {
        let full = full.map_or(String::new(), |f| format!("  OSあふれ +{f}"));
        eprintln!("[{:7}] lost +{lost_new}  qdrop +{}  ({:.0} pkt/s)  計 lost {} qdrop {qdrops}\
                   {full}  最長無着 {:.1}ms",
                  log_ms(), qdrops.saturating_sub(stats.queue_drops),
                  asm.stats.packets.saturating_sub(stats.packets) as f32 / secs,
                  asm.stats.lost_packets, gap as f64 / 1000.0);
    }
    let m = *shared.meters.lock().unwrap();
    *stats = StatsSnapshot {
        packets: asm.stats.packets,
        pps,
        dps,
        lost_per_s,
        mbps: (*bytes_since as f32 * 8.0) / secs / 1e6,
        fps: frame_rate.take(secs),
        lost_packets: asm.stats.lost_packets,
        queue_drops: shared.queue_drops.load(Ordering::Relaxed),
        orphan_lines: asm.stats.orphan_lines,
        frames: asm.stats.frames,
        decode_skipped: asm.stats.decode_skipped,
        noise_flicker: m.noise.0,
        noise_level: m.noise.1,
        active_x: m.abox.0,
        active_y: m.abox.1,
        weave_err: m.weave.1,
        weave_n: m.weave.0,
        sharp_h: m.tune.1,
        span_x: m.span.0,
        span_y: m.span.1,
        span_w: m.span.2,
        span_h: m.span.3,
        unfilled_rows: asm.unfilled_rows,
        ntsc_locked: asm.ntsc_info.as_ref().map(|i| i.lines_locked).unwrap_or(0),
        ntsc_comb_step: asm.ntsc_info.as_ref().map(|i| i.comb_step as u8).unwrap_or(0),
        ntsc_phase_deg: asm.ntsc_info.as_ref().map(|i| i.phase_delta_deg).unwrap_or(0.0),
        ntsc_lines_3d: asm.ntsc_info.as_ref().map(|i| i.lines_3d).unwrap_or(0),
        ntsc_motion_frac: asm.ntsc_info.as_ref().map(|i| i.motion_frac).unwrap_or(0.0),
        ntsc_phase_drift_deg: asm.ntsc_info.as_ref().map(|i| i.phase_drift_deg).unwrap_or(0.0),
        ntsc_svideo: asm.ntsc_info.as_ref().map(|i| i.svideo).unwrap_or(false),
        ntsc_mono: asm.ntsc_info.as_ref().map(|i| i.mono).unwrap_or(false),
        ntsc_tbc_rms: asm.ntsc_info.as_ref().map(|i| i.tbc_rms).unwrap_or(0.0),
        ntsc_burst_x: asm.ntsc_info.as_ref().and_then(|i| i.burst_x),
        ntsc_burst_rows: asm.ntsc_info.as_ref().and_then(|i| i.burst_rows),
        publish_wait_ms: *publish_wait_us as f32 / 1000.0,
        publish_wait_max_ms: *publish_wait_max_us as f32 / 1000.0,
        interlace_measured: asm.interlace_measured,
        occ_h: m.tune.2,
        tune_n: m.tune.0,
        active_w: m.abox.2,
        active_h: m.abox.3,
    };
    *last_report = Instant::now();
    *bytes_since = 0;
    *publish_wait_us = 0;
    *publish_wait_max_us = 0;
}


#[cfg(test)]
mod tests {
    use super::*;

    /// 59.54Hz を 0.5 秒ごとに集計しても 58 と 60 を行き来しない。途切れたら 0 に落ち、
    /// 戻った最初の区間に途切れた時間を含めない
    #[test]
    fn frame_rate_has_no_counting_error() {
        let t0 = Instant::now();
        let at = |s: f64| t0 + Duration::from_secs_f64(s);
        let mut r = FrameRate::default();
        let (mut k, mut got): (u32, Vec<f32>) = (0, Vec::new());
        for tick in 1..=20 {
            while k as f64 / 59.54 < tick as f64 * 0.5 {
                r.frame(at(k as f64 / 59.54));
                k += 1;
            }
            got.push(r.take(0.5));
        }
        assert!(got[1..].iter().all(|f| (f - 59.54).abs() < 0.05), "{got:?}");
        assert_eq!(r.take(0.5), 0.0);
        for k in 0..30 {
            r.frame(at(100.0 + k as f64 / 60.0));
        }
        assert_eq!(r.take(0.5), 60.0);
    }

    #[test]
    fn blanking_publishes_black_while_the_renderer_holds_the_previous_frame() {
        let shared = Shared::default();
        *shared.frame.lock().unwrap() = Some(Arc::new(CompletedFrame {
            grid: None, dot_scores: None, dots512: None, dots512_verdict: None,
            raw_rgb: None, frame_idx: 0, width: 1, height: 1, rgba: vec![255; 4], fill_ratio: 1.0,
            stamps: None, lines: 1, deint_rows: None,
        }));
        let drawing = shared.latest_frame().unwrap();
        blank_screen(&shared, &|| {});
        assert_eq!(drawing.rgba, [255; 4]);
        assert_eq!(shared.latest_frame().unwrap().rgba, [0, 0, 0, 255]);
    }

    /// 明るい周辺色の画面から、黒い周辺色に文字がまばらな画面へ変わったら、前の横幅を
    /// 残さない。MSX2 の WIDTH 80 で `COLOR 15,0,0` にした後も、周辺色まで含めた 1140
    /// サンプルを有効映像の幅と出していた(実機、2026-12-23)
    #[test]
    fn sparse_text_after_a_bright_border_forgets_the_old_width() {
        let (w, h) = (1368usize, 524usize);
        let fill = |f: &mut Vec<u8>, x0: usize, x1: usize, y0: usize, y1: usize, v: u8| {
            for y in y0..y1 { for x in x0..x1 {
                f[(y * w + x) * 4..(y * w + x) * 4 + 3].fill(v);
            } }
        };
        let mut a = ActiveBox::default();
        let mut bright = vec![0u8; w * h * 4];
        fill(&mut bright, 200, 1340, 30, 500, 120);
        for _ in 0..16 { a.feed(&bright, w, h); }
        assert_eq!((a.x, a.w), (200, 1140));
        // 上に3行、下に1行だけ文字がある
        let mut text = vec![0u8; w * h * 4];
        for y in [80, 100, 120, 440] { fill(&mut text, 292, 900, y, y + 14, 200); }
        for _ in 0..16 { a.feed(&text, w, h); }
        let b = TuneMeter::bounds(&text, w, h).unwrap();
        let r = crate::geometry::union_rect(
            (b.0 as u32, b.1 as u32, b.2 as u32, b.3 as u32),
            (a.x as u32, a.y as u32, a.w as u32, a.h as u32));
        assert_eq!((r.0, r.2), (292, 608), "前の画面の幅が残っている");
    }

    /// 1行が「左の裾 60、本体 640 列(200)、右の裾 60」の絵。裾だけが落ちて 640 になる。
    /// 縁ごと暗い絵(本体が 50 一色)は削らない
    #[test]
    fn soft_edge_tail_is_trimmed() {
        let (w, h) = (800usize, 64usize);
        let make = |body: u8, tail: u8| {
            let mut v = vec![0u8; w * h * 4];
            for y in 0..h {
                for x in 99..=740 {
                    let c = if x == 99 || x == 740 { tail } else { body };
                    let i = (y * w + x) * 4;
                    v[i..i + 3].fill(c);
                }
            }
            v
        };
        let f = make(200, 60);
        let b = TuneMeter::bounds(&f, w, h).unwrap();
        assert_eq!((b.0, b.2), (100, 640));
        let mut a = ActiveBox::default();
        for _ in 0..8 { a.feed(&f, w, h); }
        assert_eq!((a.x, a.w), (100, 640));
        // 暗い絵: 端の列も本体と同じ明るさ(裾ではない)なので 642 のまま
        let d = make(50, 50);
        let b = TuneMeter::bounds(&d, w, h).unwrap();
        assert_eq!((b.0, b.2), (99, 642));
        let mut a = ActiveBox::default();
        for _ in 0..8 { a.feed(&d, w, h); }
        assert_eq!((a.x, a.w), (99, 642));
    }

    /// フレームの大きさが変わったら、前のモードで測った矩形を出し続けない
    #[test]
    fn meters_forget_previous_mode_on_resize() {
        let frame = |w: usize, h: usize, lit: bool| {
            let mut v = vec![0u8; w * h * 4];
            if lit {
                v.iter_mut().for_each(|b| *b = 200);
            }
            v
        };
        let (mut tune, mut abox) = (TuneMeter::default(), ActiveBox::default());
        let big = frame(1057, 64, true);
        for _ in 0..8 {
            tune.feed(&big, 1057, 64);
            abox.feed(&big, 1057, 64);
        }
        assert_eq!((tune.bw, abox.w), (1057, 1057));
        // 新しいモードの最初のフレーム(真っ暗で、まだ測れない)
        let small = frame(848, 32, false);
        tune.feed(&small, 848, 32);
        abox.feed(&small, 848, 32);
        assert_eq!((tune.bw, tune.bh, abox.w, abox.h), (0, 0, 0, 0));
    }

    /// ★**指定したボードが見えないうちは「探しています」。** 別のボードが先に
    ///   見えても、それを「使用中」と言わない(実機で誤表示した)
    #[test]
    fn waiting_reason_separates_searching_from_busy() {
        use crate::settings::BoardSel;
        let (a, b) = ([2u8, 0, 0, 0, 0, 0xa], [2u8, 0, 0, 0, 0, 0xb]);
        assert_eq!(why_waiting(BoardSel::Mac(a), &[b]), Some(Wait::Searching));
        assert_eq!(why_waiting(BoardSel::Mac(a), &[]), Some(Wait::Searching));
        assert_eq!(why_waiting(BoardSel::Mac(a), &[a, b]), Some(Wait::Busy));
        assert_eq!(why_waiting(BoardSel::Auto, &[]), None);
        assert_eq!(why_waiting(BoardSel::Auto, &[a]), Some(Wait::Busy));
        assert_eq!(why_waiting(BoardSel::None, &[a]), None);
    }

    fn ann(mac: [u8; 6], name: &str) -> proto::Announce {
        proto::Announce {
            flags: 0,
            mac,
            udp_port: 34600,
            fw_version: 0x0243,
            caps: 1,
            name: name.to_string(),
            seq: 0,
        }
    }

    /// ★**同じ基板がIPを変えても1枚のまま。** 固定IPに切り替えた瞬間に
    ///   「2枚見つかりました」と出て、指名を促す警告まで表示された
    ///   (2026-09-08 に実機で踏んだ)。IPをキーにしていたのが原因。
    #[test]
    fn changing_ip_does_not_duplicate_a_board() {
        let mac = [0x74, 0xc9, 0x0f, 0x7c, 0x84, 0x29];
        let mut boards = HashMap::new();
        let now = Instant::now();
        upsert_board(&mut boards, "169.254.132.41", &ann(mac, "retrocastx-i5"), now);
        upsert_board(&mut boards, "10.0.0.42", &ann(mac, "retrocastx-i5"), now);
        assert_eq!(boards.len(), 1, "IPを変えただけで2枚に見えている");
        assert_eq!(boards[&mac].addr, "10.0.0.42", "新しいアドレスになっていない");
    }

    /// MACが違えば別の基板。ここまで潰してしまうと本当の複数台が見えなくなる。
    #[test]
    fn different_macs_stay_separate() {
        let mut boards = HashMap::new();
        let now = Instant::now();
        upsert_board(&mut boards, "169.254.132.41", &ann([1, 2, 3, 4, 5, 6], "a"), now);
        upsert_board(&mut boards, "169.254.9.9", &ann([1, 2, 3, 4, 5, 7], "b"), now);
        assert_eq!(boards.len(), 2);
    }

    /// ★**居なくなったら消える。** 抜いた基板が残ると、選べるのに映像が
    ///   来ないボードが一覧に居座る。
    #[test]
    fn stale_boards_expire() {
        let mut boards = HashMap::new();
        let old = Instant::now() - Duration::from_secs(30);
        upsert_board(&mut boards, "169.254.1.1", &ann([1; 6], "gone"), old);
        upsert_board(&mut boards, "169.254.1.2", &ann([2; 6], "here"), Instant::now());
        boards.retain(|_, b| b.last_seen.elapsed() < Duration::from_secs(10));
        assert_eq!(boards.len(), 1);
        assert_eq!(boards[&[2u8; 6]].name, "here");
    }
    use super::{pick_targets, Nic};
    use std::net::Ipv4Addr;

    fn ip(s: &str) -> Ipv4Addr {
        s.parse().unwrap()
    }

    /// (アドレス, ブロードキャスト) から NIC を作る。名前と番号はアドレスごとに別
    fn nics(v: &[(&str, Option<&str>)]) -> Vec<Nic> {
        v.iter()
            .enumerate()
            .map(|(k, (a, b))| Nic {
                name: format!("en{k}"),
                index: Some(k as u32 + 1),
                ip: ip(a),
                netmask: ip("255.255.255.0"),
                bcast: b.map(ip),
                wifi: false,
            })
            .collect()
    }

    fn dests(t: Vec<crate::nic::Target>) -> Vec<String> {
        t.into_iter().map(|t| t.dest).collect()
    }

    /// ★**実在するNICがあるなら 255.255.255.255 を返してはいけない。**
    ///
    /// 限定ブロードキャストは既定経路に載るので、VPN接続中は送信自体が
    /// EADDRNOTAVAIL で落ちる。ここが崩れると「VPNを繋いだままだとボードが
    /// 見つからない」に戻る(2026-09-04 に .app で実際に踏んだ)。
    #[test]
    fn prefers_per_nic_directed_broadcast() {
        let ifs = nics(&[
            ("127.0.0.1", Some("127.255.255.255")),  // ループバック
            ("192.168.11.24", Some("192.168.11.255")), // 有線
            ("172.23.24.193", None),                   // VPN(point-to-point)
        ]);
        let got = dests(pick_targets(ifs.into_iter(), None));
        assert_eq!(got, vec!["192.168.11.255"], "得られた宛先: {got:?}");
    }

    /// 複数NICがあれば全部へ出す。どれがボードと同じL2かは分からないので、
    /// 絞らずに並べる(2秒ごとに数十バイトなので実害は無い)。
    #[test]
    fn lists_every_usable_nic() {
        let ifs = nics(&[
            ("192.168.11.24", Some("192.168.11.255")),
            ("10.0.0.5", Some("10.0.0.255")),
            ("127.0.0.1", Some("127.255.255.255")),
        ]);
        let got = pick_targets(ifs.into_iter(), None);
        assert_eq!(got[1].ifindex, Some(2), "NIC を指定して送れること");
        assert_eq!(dests(got), vec!["192.168.11.255", "10.0.0.255"]);
    }

    /// 同じNICの同じサブネットに複数アドレスが付いていても宛先は1つにまとめる
    #[test]
    fn dedups_same_subnet() {
        let mut ifs = nics(&[
            ("192.168.11.24", Some("192.168.11.255")),
            ("192.168.11.33", Some("192.168.11.255")),
        ]);
        ifs[1].index = ifs[0].index;
        assert_eq!(dests(pick_targets(ifs.into_iter(), None)), vec!["192.168.11.255"]);
    }

    /// ★**NICが違えば、宛先が同じでもまとめない。** Wi-Fi と Ethernet の両方が
    ///   169.254/16 を持つと、まとめた方は OS の経路が選んだ Wi-Fi からしか出ず、
    ///   直結した Ethernet にボードが居ても届かなかった(2026-12-06)。
    #[test]
    fn keeps_same_subnet_on_different_nics() {
        let ifs = nics(&[
            ("169.254.10.1", Some("169.254.255.255")),
            ("169.254.49.117", Some("169.254.255.255")),
        ]);
        let got = pick_targets(ifs.into_iter(), None);
        assert_eq!(got.len(), 2);
        assert_ne!(got[0].ifindex, got[1].ifindex);
    }

    /// --bind で明示指定したらそのNICだけに絞る(明示指定を尊重する)
    #[test]
    fn pinned_bind_restricts_to_that_nic() {
        let ifs = nics(&[
            ("192.168.11.24", Some("192.168.11.255")),
            ("10.0.0.5", Some("10.0.0.255")),
        ]);
        assert_eq!(
            dests(pick_targets(ifs.clone().into_iter(), Some(ip("10.0.0.5")))),
            vec!["10.0.0.255"]
        );
        // 指定したアドレスがどのNICにも無ければ候補ゼロ → 最後の手段
        assert_eq!(
            dests(pick_targets(ifs.into_iter(), Some(ip("192.168.99.1")))),
            vec!["255.255.255.255"]
        );
    }

    /// 使えるNICが1つも無いときだけ限定ブロードキャストへ落ちる。
    /// VPN下では送れないが、送れないことは net_error でUIに出る。
    #[test]
    fn falls_back_only_when_nothing_usable() {
        let ifs = nics(&[("127.0.0.1", Some("127.255.255.255")), ("172.23.24.193", None)]);
        assert_eq!(dests(pick_targets(ifs.into_iter(), None)), vec!["255.255.255.255"]);
    }
}

#[cfg(test)]
mod rx_audio_tests {
    use super::*;
    use crate::protocol::testutil::pack_audio;

    /// ★**音声は受信スレッドの時点で再生バッファに積まれること。**
    ///   組立スレッドを一切回さない(=組立が止まっている状態)で、実際の
    ///   rx_thread に UDP で AUDIO を送り、積まれるかを見る。以前の経路
    ///   (組立スレッドで積む)ならここは 0 のまま。パケットは組立側にも
    ///   渡ること(seq を共通で追うため)も見る。
    #[test]
    fn audio_is_pushed_by_rx_thread_even_if_assembly_is_stalled() {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
        let addr = sock.local_addr().unwrap();
        let shared = Arc::new(Shared::default());
        let feed = crate::audio::AudioFeed::for_test(0b0001); // RGB だけ鳴らす
        let stats = feed.stats.clone();
        *shared.audio_feed.lock().unwrap() = Some(feed);

        let (tx, rx) = std::sync::mpsc::sync_channel(16);
        let (_free_tx, free_rx) = std::sync::mpsc::channel();
        let sh = shared.clone();
        let th = std::thread::spawn(move || rx_thread(sock, sh, tx, free_rx));

        let out = UdpSocket::bind("127.0.0.1:0").unwrap();
        let pcm = vec![0u8; 240 * 4];
        out.send_to(&pack_audio(1, 0, 48_000, &pcm), addr).unwrap();
        // 鳴らしていない source(MSX)は積まない(数えるだけ)
        out.send_to(&pack_audio(2, 1, 48_000, &pcm), addr).unwrap();

        let t0 = Instant::now();
        while stats.packets.load(Ordering::Relaxed) == 0
            && t0.elapsed() < Duration::from_secs(2)
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(stats.packets.load(Ordering::Relaxed), 1, "受信スレッドで積まれていない");
        assert_eq!(stats.buffered.load(Ordering::Relaxed), 240);
        assert!(stats.last_push_us.load(Ordering::Relaxed) > 0);
        assert_eq!(stats.src[1].packets.load(Ordering::Relaxed), 1, "MSX が数えられていない");
        assert_eq!(stats.src[1].buffered.load(Ordering::Relaxed), 0, "鳴らさない MSX を積んだ");
        // 組立側へも2つとも渡っている
        assert!(rx.recv_timeout(Duration::from_secs(1)).is_ok());
        assert!(rx.recv_timeout(Duration::from_secs(1)).is_ok());

        shared.stop.store(true, Ordering::Relaxed);
        th.join().unwrap();
    }
}

#[cfg(test)]
mod stats_reset_tests {
    use super::*;

    #[test]
    fn loss_place_covers_the_previous_tick_too() {
        let mut p = LossPlace::default();
        assert_eq!(p.tick(2_000, Some(10)), (2_000, None));
        assert_eq!(p.tick(400_000, Some(500)), (400_000, Some(490)));
        // 欠落が次の集計で見つかっても、止まった区間が見える
        assert_eq!(p.tick(1_800, Some(500)), (400_000, Some(490)));
        assert_eq!(p.tick(1_900, Some(500)), (1_900, Some(0)));
        assert_eq!(p.tick(1_900, None), (1_900, None));
    }

    /// 接続を始めてから、映像が来て1秒までは数えず、それより前の累計は残し、後は数える
    #[test]
    fn losses_right_after_going_live_are_not_counted() {
        let shared = Shared::default();
        let mut asm = FrameAssembler::new();
        let mut s = LossSettle::default();
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        // 始まる前は触らない
        asm.stats.lost_packets = 5;
        s.apply(at(0), &mut asm, &shared);
        assert_eq!(asm.stats.lost_packets, 5);
        s.begin(&asm, &shared);
        for ms in [0, 600, 1500] {
            // 1つ目は Live になる前(探している間・接続中)に届いた分
            if ms == 600 { s.live(at(500), &asm, &shared); }
            asm.stats.lost_packets += 200;
            shared.queue_drops.fetch_add(30, Ordering::Relaxed);
            s.apply(at(ms), &mut asm, &shared);
            assert_eq!(asm.stats.lost_packets, 5, "{ms}");
            assert_eq!(shared.queue_drops.load(Ordering::Relaxed), 0, "{ms}");
        }
        assert_eq!(s.dropped, 600);
        // 探している間に落とした分も、接続中へ移ったときに基準へ混ぜない
        let mut s2 = LossSettle::default();
        s2.begin(&asm, &shared);
        asm.stats.lost_packets += 20_000;
        s2.begin(&asm, &shared);
        s2.apply(at(0), &mut asm, &shared);
        assert_eq!(asm.stats.lost_packets, 5);
        asm.stats.lost_packets += 7;
        s.apply(at(1600), &mut asm, &shared);
        assert_eq!(asm.stats.lost_packets, 12);
    }

    /// 実際の集計 `tick_stats` を回し、リセットが**集計の間隔(500ms)を待たずに**
    /// 効くこと、写しのカウンタも 0 になり、その後の毎秒の値がリセット後の差から
    /// 出ることを見る。
    #[test]
    fn reset_zeroes_counters_through_tick_stats() {
        let shared = Shared::default();
        let mut asm = FrameAssembler::new();
        asm.stats.packets = 1_000_000;
        asm.stats.lost_packets = 2_000;
        asm.stats.frames = 300;
        shared.queue_drops.store(7, Ordering::Relaxed);
        let (mut bytes, mut frames, mut w, mut wmax) = (0u64, FrameRate::default(), 0u64, 0u64);
        let mut last = Instant::now() - Duration::from_secs(1);
        tick_stats(&shared, &mut asm, &mut last,
                   &mut bytes, &mut frames, &mut w, &mut wmax);
        assert_eq!(shared.stats.lock().unwrap().lost_packets, 2_000);

        shared.stats_reset.store(true, Ordering::Relaxed);
        // 直前に集計したばかり(500ms 未満)でもリセットは効く
        tick_stats(&shared, &mut asm, &mut last,
                   &mut bytes, &mut frames, &mut w, &mut wmax);
        assert!(!shared.stats_reset.load(Ordering::Relaxed), "要求が下りていない");
        assert_eq!((asm.stats.packets, asm.stats.lost_packets, asm.stats.frames), (0, 0, 0));
        assert_eq!(shared.queue_drops.load(Ordering::Relaxed), 0);
        {
            let s = shared.stats.lock().unwrap();
            assert_eq!((s.packets, s.lost_packets, s.queue_drops, s.frames), (0, 0, 0, 0));
        }

        // リセット後に届いた分だけが数えられ、毎秒の値もその差から出る
        asm.stats.packets = 500;
        asm.stats.lost_packets = 1;
        last = Instant::now() - Duration::from_secs(1);
        tick_stats(&shared, &mut asm, &mut last,
                   &mut bytes, &mut frames, &mut w, &mut wmax);
        let s = shared.stats.lock().unwrap();
        assert_eq!((s.packets, s.lost_packets), (500, 1));
        assert!(s.pps > 400.0 && s.lost_per_s > 0.5, "pps {} lost/s {}", s.pps, s.lost_per_s);
    }
}

#[cfg(test)]
mod jumbo_tests {
    use super::*;

    /// 集計を1回進める(0.5秒経ったことにする)。packets / lost は累計で渡す
    fn tick(shared: &Shared, asm: &mut FrameAssembler, packets: u64, lost: u64) {
        asm.stats.packets = packets;
        asm.stats.lost_packets = lost;
        let (mut bytes, mut frames, mut w, mut wmax) = (0u64, FrameRate::default(), 0u64, 0u64);
        let mut last = Instant::now() - Duration::from_secs(1);
        tick_stats(shared, asm, &mut last,
                   &mut bytes, &mut frames, &mut w, &mut wmax);
    }

    /// ★**大きなパケットが来ないまま落ち続けたら警告する。設定と頼み方は変えない。**
    ///   実際の集計 `tick_stats` を通して、3回続いたら警告すること、途中で落ちなく
    ///   なれば数え直すこと、頼んでいないときは何もしないこと、大きなパケットが
    ///   来ていれば落ちていても警告せず、出ていた警告も消えることを見る。
    #[test]
    fn warns_when_jumbo_is_not_delivered() {
        let shared = Shared::default();
        let mut asm = FrameAssembler::new();
        let (mut p, mut l) = (0u64, 0u64);
        let mut step = |asm: &mut FrameAssembler, dp: u64, dl: u64| {
            p += dp;
            l += dl;
            tick(&shared, asm, p, l);
        };
        // 頼んでいない間は、どれだけ落ちても触らない
        for _ in 0..5 {
            step(&mut asm, 10_000, 5_000);
        }
        assert!(!shared.jumbo_undelivered.load(Ordering::Relaxed));

        shared.jumbo_active.store(true, Ordering::Relaxed);
        // 2回落ちて、1回持ち直す → 数え直し
        step(&mut asm, 10_000, 5_000);
        step(&mut asm, 10_000, 5_000);
        step(&mut asm, 10_000, 10);
        step(&mut asm, 10_000, 5_000);
        step(&mut asm, 10_000, 5_000);
        assert!(!shared.jumbo_undelivered.load(Ordering::Relaxed), "続いていないのに警告した");
        // 3回続けて落ちる → 警告
        step(&mut asm, 10_000, 5_000);
        assert!(shared.jumbo_undelivered.load(Ordering::Relaxed), "届いていないのに警告しない");
        assert!(shared.jumbo_active.load(Ordering::Relaxed), "警告だけのはずが頼むのをやめた");
        // 大きなパケットが来たら消える。来ている間は、落ちていても警告しない
        for _ in 0..5 {
            shared.jumbo_got.store(1, Ordering::Relaxed);
            step(&mut asm, 10_000, 5_000);
            assert!(!shared.jumbo_undelivered.load(Ordering::Relaxed));
        }
    }

    /// ★**他の Viewer に奪われても、ジャンボを諦めない・lost に数えない。** 奪われた後も
    ///   設定の応答と ANNOUNCE は届き、そこには新しい相手への映像で進んだ seq が載る。
    ///   その飛びを数えて「届かない」と誤判定し、ジャンボがオフになった(2026-12-28 実機)
    #[test]
    fn takeover_does_not_look_like_jumbo_loss() {
        let shared = Shared::default();
        shared.jumbo_active.store(true, Ordering::Relaxed);
        let mut asm = FrameAssembler::new();
        let mut t = Instant::now();
        let mut seq = 0u16;
        for i in 0..2000u16 {
            let p = proto::testutil::pack_line(0, seq, i % 500, 0, proto::PIXFMT_RGB555, 1, 0, &[0; 8]);
            asm.feed_at(&p, t);
            seq = seq.wrapping_add(1);
            t += Duration::from_micros(32);
        }
        // 奪われた: 映像は止まり、約0.1秒ごとに応答だけが来る。seq は毎秒約3万進む
        for k in 0..30u32 {
            t += Duration::from_millis(100);
            seq = seq.wrapping_add(3_000);
            let mut p = proto::pack_config(seq, 0, 1, 9, 0, &proto::WILDCARD_MAC);
            p[3] = proto::CFG_FLAG_REPLY;
            asm.feed_at(&p, t);
            if k % 5 == 4 {
                let (pk, lo) = (asm.stats.packets, asm.stats.lost_packets);
                tick(&shared, &mut asm, pk, lo);
            }
        }
        assert_eq!(asm.stats.lost_packets, 0, "奪われた後の seq の飛びを lost に数えた");
        assert!(!shared.jumbo_undelivered.load(Ordering::Relaxed), "奪われただけで警告した");

        // 送り先のままで本当に落としたときは、応答が先に届いても次の映像で数える
        let mut asm = FrameAssembler::new();
        let line = |seq| proto::testutil::pack_line(0, seq, 0, 0, proto::PIXFMT_RGB555, 1, 0, &[0; 8]);
        asm.feed_at(&line(0), t);
        let mut p = proto::pack_config(500, 0, 1, 9, 0, &proto::WILDCARD_MAC);
        p[3] = proto::CFG_FLAG_REPLY;
        asm.feed_at(&p, t);
        asm.feed_at(&line(1000), t);
        asm.resync_seq();
        assert_eq!(asm.stats.lost_packets, 999);
    }

    /// まとめ送りが効いているかは、設定ではなく届いたもので決める
    #[test]
    fn bulk_ok_needs_both_jumbo_and_bundled_packets() {
        let shared = Shared::default();
        let mut asm = FrameAssembler::new();
        let mut p = 0;
        let mut step = |big: u32, multi: u32, n: u64| {
            shared.jumbo_got.store(big, Ordering::Relaxed);
            shared.bundle_got.store(multi, Ordering::Relaxed);
            p += n;
            tick(&shared, &mut asm, p, 0);
            (shared.bulk_ok.load(Ordering::Relaxed), shared.bulk_ticks.load(Ordering::Relaxed))
        };
        assert_eq!(step(0, 0, 10_000), (false, 1));
        assert_eq!(step(100, 0, 10_000), (false, 2), "ジャンボだけでは足りない");
        assert_eq!(step(0, 100, 10_000), (false, 3), "標準の大きさのまとめだけでは足りない");
        assert_eq!(step(100, 100, 10_000), (true, 4));
        assert_eq!(step(0, 0, 10), (true, 4), "映像が止まっている間は決め直さない");
        assert_eq!(step(0, 0, 10_000), (false, 5));
    }

    /// 映像が止まっている(数が少ない)集計では判断しない
    #[test]
    fn ignores_tiny_intervals() {
        let shared = Shared::default();
        shared.jumbo_active.store(true, Ordering::Relaxed);
        let mut asm = FrameAssembler::new();
        for k in 1..=10u64 {
            tick(&shared, &mut asm, 100 * k, 100 * k);
        }
        assert!(!shared.jumbo_undelivered.load(Ordering::Relaxed));
    }

    /// 頼むかどうか: 設定とボードの対応だけで決まる(届いていなくても頼み続ける)
    #[test]
    fn requests_jumbo_only_when_board_supports_it() {
        let shared = Shared::default();
        let mac = [2, 0x52, 0x43, 0x58, 0, 1];
        shared.boards.lock().unwrap().insert(mac, BoardInfo {
            addr: "192.168.10.50".into(), name: "test".into(), mac,
            fw_version: 0, caps: proto::CAP_JUMBO, last_seen: Instant::now(),
        });
        assert_eq!(jumbo_request(&shared, &mac), 0, "設定がオフなのに頼んだ");
        shared.jumbo_want.store(true, Ordering::Relaxed);
        assert_eq!(jumbo_request(&shared, &mac), proto::JUMBO_PAYLOAD);
        assert!(shared.jumbo_active.load(Ordering::Relaxed));
        shared.jumbo_undelivered.store(true, Ordering::Relaxed);
        assert_eq!(jumbo_request(&shared, &mac), proto::JUMBO_PAYLOAD, "勝手に頼むのをやめた");
        shared.boards.lock().unwrap().get_mut(&mac).unwrap().caps = 0;
        assert_eq!(jumbo_request(&shared, &mac), 0, "古いゲートウェアに頼んだ");
        assert!(!shared.jumbo_active.load(Ordering::Relaxed));
    }
}

#[cfg(test)]
mod meter_tests {
    use super::*;

    fn frame(w: usize, h: usize) -> Arc<CompletedFrame> {
        // 明るい縦じま。TuneMeter の外接矩形が画面いっぱいになる
        let rgba = (0..w * h).flat_map(|i| if i % w % 2 == 0 { [255; 4] } else { [200, 200, 200, 255] })
            .collect();
        Arc::new(CompletedFrame { rgba, width: w, height: h, ..Default::default() })
    }

    fn until(mut f: impl FnMut() -> bool) -> bool {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(10) {
            if f() { return true; }
            std::thread::sleep(Duration::from_millis(1));
        }
        false
    }

    /// 測定が別スレッドで進み、結果が統計とスキャン用の値の両方に出る
    #[test]
    fn readings_reach_stats_and_scan() {
        let shared = Arc::new(Shared::default());
        let m = MeterThread::spawn(shared.clone());
        let f = frame(256, 64);
        for _ in 0..8 {
            assert!(until(|| m.offer(&f)), "測定スレッドが受け取らない");
        }
        drop(m);    // 測り終えるまで待つ
        assert_eq!(Arc::strong_count(&f), 1, "フレームをつかんだままになっている");
        assert_eq!(shared.tune_live.lock().unwrap().0, 2);

        let mut asm = FrameAssembler::new();
        let mut last = Instant::now() - Duration::from_secs(1);
        tick_stats(&shared, &mut asm, &mut last, &mut 0, &mut FrameRate::default(),
                   &mut 0, &mut 0);
        let s = shared.stats.lock().unwrap();
        assert_eq!((s.tune_n, s.weave_n), (2, 4));
        assert_eq!((s.span_w, s.active_w, s.active_h), (256, 256, 64));
    }

    /// ★**測定が長引いても、渡す側は待たされない。** 測定の途中(結果を書くところ)で
    ///   止めておき、その間に渡そうとしたフレームが、溜まらずにすぐ断られることを見る
    #[test]
    fn busy_meter_refuses_without_blocking() {
        let shared = Arc::new(Shared::default());
        let m = MeterThread::spawn(shared.clone());
        let (a, b) = (frame(256, 64), frame(256, 64));
        let hold = shared.meters.lock().unwrap();
        assert!(until(|| m.offer(&a)));
        let t = Instant::now();
        for _ in 0..100 {
            assert!(!m.offer(&b), "測定中なのに受け取った");
        }
        assert!(t.elapsed() < Duration::from_secs(1), "渡す側が待たされた");
        assert_eq!(Arc::strong_count(&b), 1, "断ったフレームが溜まっている");
        drop(hold);
        assert!(until(|| m.offer(&b)), "測り終えたのに受け取らない");
    }

    /// 読まれているフレームは回収せず、空いているものは次のために1つだけ残す
    #[test]
    fn idle_frames_are_reused() {
        let busy = Arc::new(0);
        let mut v = vec![busy.clone()];
        assert_eq!(take_idle(&mut v), None);
        v.extend([Arc::new(1), Arc::new(2), Arc::new(3)]);
        assert_eq!(take_idle(&mut v), Some(1));
        assert_eq!(v.len(), 2);    // 読まれている1つ + 空き1つ
        assert!(take_idle(&mut v).is_some());
        assert_eq!(take_idle(&mut v), None);
        drop(busy);
        assert_eq!(take_idle(&mut v), Some(0));
    }
}
