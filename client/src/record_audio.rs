//! 録画に入れる音声(record.rs)。
//!
//! ボードから届いたサンプルを、動画の時刻に並べ直して 48kHz ステレオにする。
//! 鳴らす系統と系統ごとの音量はパネルの設定(`MixCtl`)に従うが、**全体の音量と
//! ミュートは効かない**(手元を消音していても録画には音が入る)。再生器(audio.rs)
//! は通らないので、再生の溜めや途切れも録画には影響しない。
//!
//! ★**サンプルの時刻は、届いた時刻のうち早いものだけを信じて決める。** パケットは
//!   遅れて届くことはあっても、早く届くことはない。サンプル数から見込んだ時刻と
//!   届いた時刻の差を1秒分見て、その最小を「本当のずれ」とする。映像の `Clock` と
//!   同じく、PC が忙しくて一時的に遅れただけでは動かない。
//!
//! ★**ずれは早さを ±0.1% 変えて吸収する。** ボードと PC の水晶の差(実測 12.5ppm)
//!   だけでも2時間で 90ms になる。落ちたパケット(5ms)の分もここで戻る。

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::audio::N_SOURCES;
use crate::receiver::TapAudio;

/// 動画に書くレート
pub const RATE: u32 = 48_000;
/// 1回に作るフレーム数(約 5ms)
const BLOCK: usize = 240;
/// 早さを変えてよい割合
const SLEW: f64 = 0.001;
/// ずれの最小を取る幅[秒]
const WINDOW_S: f64 = 1.0;
/// これを超えるずれは、早さでは追わずに飛ぶ[秒]
const JUMP_S: f64 = 0.05;
/// 届き始めの、時刻をすぐに直すパケット数(約0.5秒)
const SETTLE: u32 = 100;
/// 補間の係数の段数(1サンプルを何分割するか)
const PHASES: usize = 256;

/// 間のサンプルを求める低域フィルタ(窓掛け sinc)。
///
/// ★**直線補間にしない。** 位置が2サンプルの中間に来ると高音が落ちる(10kHz で
///   約2割)。早さの補正で位置はゆっくり動くので、録音では音色が揺れて残る
struct Interp {
    half: usize,
    table: Vec<f32>,
}

impl Interp {
    fn new(rate: u32) -> Self {
        // 出力より高いレート(S/PDIF の 96kHz など)は、出力に入る帯域まで落とす
        let down = (rate as f64 / RATE as f64).max(1.0);
        let half = (16.0 * down).ceil() as usize;
        let cut = 0.95 / down;
        let mut table = Vec::with_capacity((PHASES + 1) * half * 2);
        for p in 0..=PHASES {
            let f = p as f64 / PHASES as f64;
            let row: Vec<f64> = (0..half * 2).map(|i| {
                let x = i as f64 - (half as f64 - 1.0) - f;
                let s = if x.abs() < 1e-9 { cut } else {
                    (std::f64::consts::PI * x * cut).sin() / (std::f64::consts::PI * x)
                };
                let w = (x / half as f64).clamp(-1.0, 1.0) * std::f64::consts::PI;
                s * (0.42 + 0.5 * w.cos() + 0.08 * (2.0 * w).cos())
            }).collect();
            // 位置によって音量が変わらないように、足して1にそろえる
            let sum: f64 = row.iter().sum();
            table.extend(row.iter().map(|v| (v / sum) as f32));
        }
        Self { half, table }
    }

    /// `buf` の位置 `p` の値。範囲の外は無音
    fn at(&self, buf: &VecDeque<[f32; 2]>, p: f64) -> [f32; 2] {
        let (i, n) = (p.floor(), self.half * 2);
        let ph = (p - i) * PHASES as f64;
        let (k, m) = (ph as usize, (ph - ph.floor()) as f32);
        let (a, b) = (&self.table[k * n..][..n], &self.table[(k + 1).min(PHASES) * n..][..n]);
        let first = i as i64 - (self.half as i64 - 1);
        let mut out = [0.0; 2];
        for j in 0..n {
            let Some(s) = usize::try_from(first + j as i64).ok().and_then(|q| buf.get(q)) else { continue };
            let c = a[j] + (b[j] - a[j]) * m;
            out[0] += s[0] * c;
            out[1] += s[1] * c;
        }
        out
    }
}

/// 1系統の入力
struct Src {
    rate: u32,
    interp: Interp,
    buf: VecDeque<[f32; 2]>,
    /// `buf` の末尾の次のサンプルの、動画の中の時刻[秒]
    end: f64,
    /// (届いた時刻, 見込みとのずれ)
    late: VecDeque<(f64, f64)>,
    /// 次に読む位置(`buf` の中)
    pos: Option<f64>,
    /// 受け取ったパケット数
    seen: u32,
}

impl Src {
    fn push(&mut self, samples: &[u8], gain: f32, arrived: f64) {
        let dur = (samples.len() / 4) as f64 / self.rate as f64;
        let err = arrived - (self.end + dur);
        self.late.push_back((arrived, err));
        while self.late.front().is_some_and(|l| arrived - l.0 > WINDOW_S) {
            self.late.pop_front();
        }
        let min = self.late.iter().map(|l| l.1).fold(f64::INFINITY, f64::min);
        self.end += dur;
        // 早く届くことは無いので、見込みより早ければ見込みの方が遅れている
        let full = arrived - self.late[0].0 > WINDOW_S * 0.9;
        self.seen += 1;
        let shift = if self.seen < SETTLE {
            // 届き始めは、最初のパケットが遅れていただけかもしれない。早さでは追わない
            min.min(0.0)
        } else if min.abs() > JUMP_S && (full || min < 0.0 || err > 0.5) {
            if err > 0.5 { err } else { min }
        } else if full || min < 0.0 {
            min.clamp(-SLEW * dur, SLEW * dur)
        } else {
            0.0
        };
        self.end += shift;
        for l in &mut self.late {
            l.1 -= shift;
        }
        self.buf.extend(samples.chunks_exact(4).map(|c| {
            let v = |i: usize| i16::from_le_bytes([c[i], c[i + 1]]) as f32 / 32768.0 * gain;
            [v(0), v(2)]
        }));
        // 録画が始まる前など、読まれないまま溜めない
        while self.buf.len() > self.rate as usize * 4 {
            self.buf.pop_front();
            self.pos = self.pos.map(|p| p - 1.0);
        }
    }

    /// 時刻 `t` から1ブロック読んで足す
    fn mix(&mut self, t: f64, out: &mut [[f32; 2]; BLOCK]) {
        let at = |t: f64| self.buf.len() as f64 - (self.end - t) * self.rate as f64;
        let step = self.rate as f64 / RATE as f64;
        let len = BLOCK as f64 * step;
        let p1 = at(t + BLOCK as f64 / RATE as f64);
        // 前のブロックの続きから読む。離れていれば飛ぶ(信号が切れていた、など)
        let p0 = self.pos.filter(|p| (p1 - p - len).abs() < len * 0.02).unwrap_or(p1 - len);
        for (i, o) in out.iter_mut().enumerate() {
            let s = self.interp.at(&self.buf, p0 + (p1 - p0) * i as f64 / BLOCK as f64);
            o[0] += s[0];
            o[1] += s[1];
        }
        let done = ((p1 - self.interp.half as f64).floor().max(0.0) as usize).min(self.buf.len());
        self.buf.drain(..done);
        self.pos = Some(p1 - done as f64);
    }
}

pub struct Track {
    origin: Option<Instant>,
    srcs: [Option<Src>; N_SOURCES],
    /// 書いたブロック数
    blocks: u64,
}

impl Track {
    pub fn new() -> Self {
        Self { origin: None, srcs: Default::default(), blocks: 0 }
    }

    /// 動画の 0 秒を決める。それより前に届いた音声は捨てる
    pub fn start(&mut self, origin: Instant) {
        self.origin = Some(origin);
        self.srcs = Default::default();
    }

    /// 動画の 0 秒を `by` 秒後ろへずらす(書き始める前だけ)
    pub fn rebase(&mut self, by: f64) {
        self.origin = self.origin.map(|o| o + Duration::from_secs_f64(by));
        for s in self.srcs.iter_mut().flatten() {
            s.end -= by;
            s.late.iter_mut().for_each(|l| l.0 -= by);
        }
    }

    pub fn push(&mut self, a: &TapAudio) {
        let Some(o) = self.origin else { return };
        let arrived = match a.at.checked_duration_since(o) {
            Some(d) => d.as_secs_f64(),
            None => -o.duration_since(a.at).as_secs_f64(),
        };
        let Some(slot) = self.srcs.get_mut(a.source as usize) else { return };
        // ロックした直後の S/PDIF は途中までの値が来る(audio.rs)。信じない
        if !(32_000..=192_000).contains(&a.rate) {
            return;
        }
        // S/PDIF のレートは数えた値で ±1Hz 揺れる。その差は早さの補正に任せる
        if slot.as_ref().is_none_or(|s| s.rate.abs_diff(a.rate) > a.rate / 200) {
            let dur = (a.samples.len() / 4) as f64 / a.rate as f64;
            *slot = Some(Src {
                rate: a.rate, interp: Interp::new(a.rate), buf: VecDeque::new(),
                end: arrived - dur, late: VecDeque::new(), pos: None, seen: 0,
            });
        }
        let s = slot.as_mut().unwrap();
        s.push(&a.samples, a.gain, arrived);
    }

    /// 次のブロックの終わりが `t` 秒以前なら作って返す。(始まりのフレーム番号, 音)
    pub fn next(&mut self, t: f64) -> Option<(u64, Vec<[i16; 2]>)> {
        let from = self.blocks * BLOCK as u64;
        self.origin?;
        if (from + BLOCK as u64) as f64 / RATE as f64 > t {
            return None;
        }
        self.blocks += 1;
        let mut out = [[0.0f32; 2]; BLOCK];
        for s in self.srcs.iter_mut().flatten() {
            s.mix(from as f64 / RATE as f64, &mut out);
        }
        // 混ぜてから飽和させる(audio.rs と同じ)
        Some((from, out.iter().map(|o| o.map(|v| (v * 32768.0).round().clamp(-32768.0, 32767.0) as i16))
            .collect()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 正弦波を `rate` のパケット(5ms)にして流し、`secs` 秒分を書き出す。
    /// `late(i)` は i 個目の遅れ[ms](None なら落とす)、`ppm` はボードの時計の進み
    fn run(rate: u32, secs: f64, hz: f64, ppm: f64, late: impl Fn(usize) -> Option<f64>) -> Vec<f32> {
        let t0 = Instant::now() + Duration::from_secs(1);
        let mut tr = Track::new();
        tr.start(t0);
        let n = rate as usize / 200;
        let mut out = Vec::new();
        for i in 0..(secs * 200.0) as usize {
            // 波はボードの時計の時刻で鳴っている
            let samples: Vec<u8> = (i * n..(i + 1) * n).flat_map(|k| {
                let t = k as f64 / rate as f64 / (1.0 + ppm * 1e-6);
                let v = ((std::f64::consts::TAU * hz * t).sin() * 16384.0) as i16;
                [v.to_le_bytes(), v.to_le_bytes()].concat()
            }).collect();
            let end = (i + 1) as f64 * n as f64 / rate as f64 / (1.0 + ppm * 1e-6);
            if let Some(l) = late(i) {
                tr.push(&TapAudio { source: 0, rate, gain: 1.0, samples,
                                    at: t0 + Duration::from_secs_f64(end + l / 1000.0) });
            }
            while let Some((_, b)) = tr.next(end - 0.2) {
                out.extend(b.iter().map(|s| s[0] as f32 / 16384.0));
            }
        }
        out
    }

    /// 出した音の、元の波からのずれ[ms](同じ周波数の sin/cos との積で位相を取る)
    fn shift_ms(out: &[f32], from: usize, hz: f64) -> f64 {
        let (mut s, mut c) = (0.0, 0.0);
        for k in from..from + 4800 {
            let w = std::f64::consts::TAU * hz * k as f64 / RATE as f64;
            s += out[k] as f64 * w.sin();
            c += out[k] as f64 * w.cos();
        }
        -c.atan2(s) / (std::f64::consts::TAU * hz) * 1000.0
    }

    fn level(out: &[f32], from: usize) -> f32 {
        out[from..from + 4800].iter().fold(0.0, |a, v| a.max(v.abs()))
    }

    /// どのレートでも、音の位置も大きさも変わらない
    #[test]
    fn keeps_time_and_level_at_every_rate() {
        for rate in [44_100, 48_000, 96_000] {
            let out = run(rate, 3.0, 100.0, 0.0, |_| Some(0.0));
            assert!(shift_ms(&out, 48_000, 100.0).abs() < 0.05, "{rate}");
            assert!((level(&out, 48_000) - 1.0).abs() < 0.01, "{rate}");
        }
        // 高い音も落ちない(直線補間なら2割落ちる)
        let out = run(44_100, 2.0, 10_000.0, 0.0, |_| Some(0.0));
        assert!((level(&out, 48_000) - 1.0).abs() < 0.03, "{}", level(&out, 48_000));
    }

    /// 遅れて届いても、本当の位置は動かない
    #[test]
    fn ignores_late_packets() {
        let out = run(48_000, 6.0, 20.0, 0.0,
                      |i| Some(if (400..430).contains(&i) { 150.0 } else { (i * 7 % 5) as f64 }));
        for s in 1..5 {
            assert!(shift_ms(&out, s * 48_000, 20.0).abs() < 0.3, "{s}秒: {}", shift_ms(&out, s * 48_000, 20.0));
        }
    }

    /// 最初のパケットだけ遅れていても、その分ずれたままにならない
    #[test]
    fn first_packet_may_be_late() {
        let out = run(48_000, 3.0, 20.0, 0.0, |i| Some(if i < 8 { 40.0 } else { 0.0 }));
        assert!(shift_ms(&out, 48_000, 20.0).abs() < 0.3, "{}", shift_ms(&out, 48_000, 20.0));
    }

    /// 時計の差(大きめの 200ppm)を追い続ける
    #[test]
    fn follows_clock_drift() {
        let out = run(48_000, 60.0, 20.0, 200.0, |_| Some(0.0));
        assert!(shift_ms(&out, 58 * 48_000, 20.0).abs() < 1.0, "{}", shift_ms(&out, 58 * 48_000, 20.0));
    }

    /// パケットが4つ落ちたら(20ms)、その分のずれは追いついて消える
    #[test]
    fn recovers_from_lost_packets() {
        let out = run(48_000, 30.0, 20.0, 0.0, |i| (!(400..404).contains(&i)).then_some(0.0));
        assert!(shift_ms(&out, 28 * 48_000, 20.0).abs() < 0.5, "{}", shift_ms(&out, 28 * 48_000, 20.0));
    }
}
