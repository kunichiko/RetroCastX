//! テスト音の代わりに流す曲。FM 音源風の音色で、このために書いた曲を鳴らす。
//!
//! ★**サイン波の単音は聞き苦しい**(アプリ内デモで流しっぱなしになる)。
//!   曲はこのリポジトリのために書いたオリジナルで、既存の曲の引用や編曲ではない。
//!   イ短調・150BPM・20小節(32秒)で頭に戻る。
//! ★**系統ごとに主旋律の音色を変える。** どの端子の音を聞いているかが耳で分かる
//!   ように(系統 0 = FM ブラス、1 = FM エレピ、3 = 細いパルス)。伴奏は共通。
//! ★**音はサンプル番号だけで決まる**(フィルタやディレイの状態を持たない。
//!   やまびこは「少し前の時刻の主旋律」をもう一度計算して作る)。パケットの
//!   送り方が詰まっても曲の速さは変わらない。

use std::f64::consts::TAU;

/// 主旋律の音色
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Voice {
    /// FM ブラス(明るく太い)
    Brass,
    /// FM エレピ(撥いて減衰する)
    EPiano,
    /// 細いパルス(デューティ 25%。PSG 風)
    Pulse,
}

/// 休符
const R: i8 = -1;
// 音名(MIDI ノート番号)
const A4: i8 = 69;
const B4: i8 = 71;
const C5: i8 = 72;
const D5: i8 = 74;
const DS5: i8 = 75;
const E5: i8 = 76;
const F5: i8 = 77;
const G5: i8 = 79;
const GS5: i8 = 80;
const A5: i8 = 81;
const B5: i8 = 83;
const C6: i8 = 84;
const G4: i8 = 67;

/// 主旋律。1行 = 1小節、(音, 長さ[16分音符の数])
const LEAD: [&[(i8, u8)]; BARS] = [
    // 前奏(リフ)
    &[(A4, 2), (R, 1), (A4, 1), (C5, 2), (A4, 2), (D5, 2), (A4, 2), (DS5, 1), (D5, 1), (C5, 2)],
    &[(A4, 2), (R, 1), (A4, 1), (C5, 2), (A4, 2), (G5, 2), (E5, 2), (D5, 2), (C5, 2)],
    &[(A4, 2), (R, 1), (A4, 1), (C5, 2), (A4, 2), (D5, 2), (A4, 2), (DS5, 1), (D5, 1), (C5, 2)],
    &[(B4, 4), (E5, 4), (GS5, 4), (B5, 4)],
    // A
    &[(A4, 3), (C5, 3), (E5, 4), (D5, 2), (C5, 2), (D5, 2)],
    &[(C5, 6), (A4, 2), (C5, 2), (D5, 2), (E5, 4)],
    &[(D5, 3), (B4, 3), (G4, 4), (B4, 2), (D5, 2), (G5, 2)],
    &[(E5, 10), (R, 2), (D5, 2), (E5, 2)],
    &[(F5, 3), (E5, 3), (C5, 4), (A4, 2), (C5, 2), (F5, 2)],
    &[(G5, 3), (F5, 3), (D5, 4), (B4, 2), (D5, 2), (G5, 2)],
    &[(A5, 6), (G5, 2), (E5, 4), (C5, 2), (D5, 2)],
    &[(E5, 8), (GS5, 4), (B5, 4)],
    // B(サビ)
    &[(C6, 6), (B5, 2), (A5, 4), (F5, 4)],
    &[(B5, 6), (A5, 2), (G5, 4), (D5, 4)],
    &[(G5, 3), (A5, 3), (B5, 4), (G5, 2), (E5, 4)],
    &[(A5, 10), (R, 2), (E5, 2), (G5, 2)],
    &[(A5, 3), (A5, 3), (A5, 2), (G5, 2), (F5, 2), (E5, 2), (F5, 2)],
    &[(G5, 3), (G5, 3), (G5, 2), (F5, 2), (E5, 2), (D5, 2), (E5, 2)],
    &[(E5, 4), (A5, 4), (C6, 4), (B5, 2), (A5, 2)],
    &[(B5, 8), (GS5, 4), (E5, 4)],
];

/// 和音: ベースの根音と、伴奏の3音
type Chord = (i8, [i8; 3]);
const AM: Chord = (33, [57, 60, 64]);
const F: Chord = (29, [57, 60, 65]);
const G: Chord = (31, [59, 62, 67]);
const EM: Chord = (28, [55, 59, 64]);
const E7: Chord = (28, [56, 62, 64]);
const CHORDS: [Chord; BARS] = [
    AM, AM, F, E7, //
    AM, F, G, EM, F, G, AM, E7, //
    F, G, EM, AM, F, G, AM, E7,
];

const BARS: usize = 20;
/// 1小節の16分音符の数
const BAR: usize = 16;
const STEPS: usize = BARS * BAR;
/// 4分音符のテンポ(48kHz で16分音符がちょうど 4800 サンプル)
const BPM: f64 = 150.0;
/// 16分音符の長さ[秒]
const STEP_S: f64 = 60.0 / BPM / 4.0;

// 1小節の刻み。左端が1拍目
const KICK: &[u8; BAR] = b"x...x...x...x.x.";
const SNARE: &[u8; BAR] = b"....x.......x...";
/// 区切りの小節の、後半を連打するスネア
const FILL: &[u8; BAR] = b"....x...x.x.xxxx";
const HAT: &[u8; BAR] = b"o.x.o.x.o.x.o.xo";
/// ベース(x = 根音、o = 1オクターブ上)
const BASS: &[u8; BAR] = b"x.xox.oxx.xox.ox";

/// 1系統ぶんの演奏の状態
pub struct Tune {
    voice: Voice,
    /// 曲の頭からのサンプル数
    n: u64,
    /// 16分音符ごとの (音, 音の始まりの位置, 長さ)
    lead: Vec<(i8, usize, usize)>,
}

impl Tune {
    pub fn new(voice: Voice) -> Tune {
        let mut lead = Vec::with_capacity(STEPS);
        for &(note, d) in LEAD.iter().copied().flatten() {
            let start = lead.len();
            lead.extend(std::iter::repeat_n((note, start, d as usize), d as usize));
        }
        Tune { voice, n: 0, lead }
    }

    /// 次の1サンプル(左, 右)。-1.0..1.0 の範囲に収まる
    pub fn next(&mut self, rate: u32) -> (f64, f64) {
        let rate = rate as f64;
        let len = (STEPS as f64 * STEP_S * rate) as u64;
        let pos = self.n % len;
        self.n += 1;
        let t = pos as f64 / rate;
        let step = ((t / STEP_S) as usize).min(STEPS - 1);
        let bar = step / BAR;
        let (root, chord) = CHORDS[bar];

        // --- ドラム ---
        let mut mid = 0.0; // 中央に置く音
        // バスドラムの直後だけ伴奏を下げる(うねりが出て、低音も濁らない)
        let mut duck = 1.0;
        if let Some(k) = since(t, step, |_| KICK) {
            // 高い音から 48Hz へ落ちる正弦波
            let ph = 48.0 * k + 6.0 * (1.0 - (-k / 0.028).exp());
            mid += 0.62 * (TAU * ph).sin() * (-k / 0.13).exp() * edge(k, 0.001);
            duck = 1.0 - 0.55 * (-k / 0.09).exp();
        }
        let snare = |bar: usize| if matches!(bar, 3 | 11 | 19) { FILL } else { SNARE };
        if let Some(k) = since(t, step, snare) {
            let body = (TAU * (185.0 * k + 1.2 * (1.0 - (-k / 0.015).exp()))).sin();
            mid += (0.24 * noise(pos) + 0.26 * body * (-k / 0.05).exp()) * (-k / 0.075).exp();
        }
        // 隣との差を取った雑音 = 高い成分だけ
        let hiss = 0.5 * (noise(pos) - noise(pos + 1));
        let mut hat = 0.0;
        match HAT[step % BAR] {
            b'x' => hat = 0.17 * (-(t - step as f64 * STEP_S) / 0.045).exp(),
            b'o' => hat = 0.09 * (-(t - step as f64 * STEP_S) / 0.018).exp(),
            _ => {}
        }
        // 区切りの頭のシンバル
        let section = [0, 4, 12].into_iter().rfind(|&b| b <= bar).unwrap_or(0);
        let crash = 0.17 * (-(t - (section * BAR) as f64 * STEP_S) / 0.55).exp();
        mid += hiss * crash;

        // --- ベース ---
        let c = BASS[step % BAR];
        if c != b'.' {
            let k = t - step as f64 * STEP_S;
            let hz = hz(root + if c == b'o' { 12 } else { 0 });
            let ph = TAU * hz * k;
            let m = (0.5 + 2.2 * (-k / 0.05).exp()) * ph.sin();
            // 低音の出ないスピーカーでも聞こえるように、1オクターブ上を足す
            let v = (ph + m).sin() + 0.35 * (2.0 * ph + 0.7 * m).sin();
            mid += 0.27 * v * gate(k, STEP_S, 0.002, 0.012);
        }

        // --- 伴奏の和音(左右に広げる) ---
        let (mut l, mut r) = (0.0, 0.0);
        let bar_s = BAR as f64 * STEP_S;
        let k = t - bar as f64 * bar_s;
        let env = 0.05 * duck * gate(k, bar_s, 0.03, 0.03);
        for (i, &note) in chord.iter().enumerate() {
            let ph = TAU * hz(note) * k;
            let v = |det: f64| {
                let p = ph * det;
                (p + 1.1 * p.sin()).sin() * env
            };
            let (a, b) = (v(1.002), v(0.998));
            let pan = [0.35, 0.5, 0.65][i];
            l += a * (1.0 - pan) * 2.0;
            r += b * pan * 2.0;
        }

        // --- 分散和音(16分で左右に振る) ---
        for (back, gain) in [(0, 0.13), (1, 0.04)] {
            // 1つ前の音を薄く残して、つながりを良くする
            let Some(s) = step.checked_sub(back) else { continue };
            let k = t - s as f64 * STEP_S;
            let note = CHORDS[s / BAR].1[[0, 1, 2, 1][s % 4]] + if s % 8 < 4 { 12 } else { 24 };
            let ph = TAU * hz(note) * k;
            let v = (ph + 1.6 * (-k / 0.03).exp() * (2.0 * ph).sin()).sin();
            // 1つ前の音は、重ねる直前の大きさ(減衰した値)から続ける
            let env = if back == 0 { gate(k, STEP_S, 0.002, 0.006) } else { edge(k - STEP_S, 0.006) * edge(2.0 * STEP_S - k, 0.006) };
            let v = v * gain * duck * (-k / 0.12).exp() * env;
            let pan = if s % 2 == 0 { 0.25 } else { 0.75 };
            l += v * (1.0 - pan) * 1.5;
            r += v * pan * 1.5;
        }

        // --- 主旋律と、付点8分遅れのやまびこ(左右交互) ---
        let total = STEPS as f64 * STEP_S;
        let (a, b) = self.lead_at(t);
        l += 0.27 * a;
        r += 0.27 * b;
        let (a, b) = self.lead_at((t - 3.0 * STEP_S).rem_euclid(total));
        l += 0.085 * (a + b) * 0.8;
        r += 0.085 * (a + b) * 0.2;
        let (a, b) = self.lead_at((t - 6.0 * STEP_S).rem_euclid(total));
        l += 0.045 * (a + b) * 0.2;
        r += 0.045 * (a + b) * 0.8;

        // 重なった所だけ滑らかに潰して、範囲に収める
        ((l + mid + hiss * hat * 0.7).tanh(), (r + mid + hiss * hat * 1.3).tanh())
    }

    /// 曲の頭から t 秒の主旋律(左, 右)。左右でわずかに音程をずらして厚みを出す
    fn lead_at(&self, t: f64) -> (f64, f64) {
        let step = ((t / STEP_S) as usize).min(STEPS - 1);
        let (note, start, d) = self.lead[step];
        if note < 0 {
            return (0.0, 0.0);
        }
        let k = t - start as f64 * STEP_S;
        let env = gate(k, d as f64 * STEP_S, 0.004, 0.02);
        // 伸ばした音だけ、遅れてビブラートを掛ける
        let vib = 0.12 * ((k - 0.25) / 0.3).clamp(0.0, 1.0) * (TAU * 5.8 * k).sin();
        let base = hz(note) * k;
        let v = |det: f64| {
            let cyc = base * det + vib;
            let ph = TAU * cyc;
            match self.voice {
                Voice::Brass => {
                    let idx = 1.3 + 1.5 * edge(k, 0.02) * (-k / 0.12).exp();
                    let amp = 0.75 + 0.25 * (-k / 0.15).exp();
                    amp * (ph + idx * ph.sin()).sin()
                }
                Voice::EPiano => {
                    // 本体と、叩いた瞬間だけ鳴る高い金属音
                    let body = (ph + 1.5 * (-k / 0.25).exp() * ph.sin()).sin();
                    let tine = (ph + 1.2 * (-k / 0.04).exp() * (7.0 * ph).sin()).sin();
                    (0.75 * body + 0.45 * tine) * (-k / 0.7).exp()
                }
                Voice::Pulse => {
                    let dt = hz(note) * det / 48_000.0;
                    let amp = 0.6 + 0.2 * (-k / 0.1).exp();
                    amp * (saw(cyc, dt) - saw(cyc + 0.25, dt))
                }
            }
        };
        (env * v(1.0015), env * v(0.9985))
    }
}

/// MIDI ノート番号の周波数
fn hz(note: i8) -> f64 {
    440.0 * 2f64.powf((note as f64 - 69.0) / 12.0)
}

/// 0 → 1 の立ち上がり(切れ目のプチ音を消す)
fn edge(k: f64, s: f64) -> f64 {
    (k / s).clamp(0.0, 1.0)
}

/// 長さ dur の音の立ち上がりと切れ目
fn gate(k: f64, dur: f64, attack: f64, release: f64) -> f64 {
    edge(k, attack) * edge(dur - k, release)
}

/// 刻みの中で、最後に叩いてからの秒数(1小節より前は無しとする)
fn since(t: f64, step: usize, pattern: impl Fn(usize) -> &'static [u8; BAR]) -> Option<f64> {
    (0..BAR.min(step + 1))
        .map(|back| step - back)
        .find(|&s| pattern(s / BAR)[s % BAR] == b'x')
        .map(|s| t - s as f64 * STEP_S)
}

/// サンプル番号だけで決まる雑音(-1..1)
fn noise(n: u64) -> f64 {
    let mut x = n.wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    (x >> 40) as f64 / (1u64 << 23) as f64 - 1.0
}

/// のこぎり波。段の所を1サンプル分なだらかにして、折り返し雑音を抑える(polyBLEP)
fn saw(cyc: f64, dt: f64) -> f64 {
    let p = cyc.rem_euclid(1.0);
    let blep = if p < dt {
        let x = p / dt;
        2.0 * x - x * x - 1.0
    } else if p > 1.0 - dt {
        let x = (p - 1.0) / dt;
        x * x + 2.0 * x + 1.0
    } else {
        0.0
    };
    2.0 * p - 1.0 - blep
}

#[cfg(test)]
mod tests {
    use super::*;

    const VOICES: [Voice; 3] = [Voice::Brass, Voice::EPiano, Voice::Pulse];
    const RATE: u32 = 48_000;
    const LEN: u64 = (STEPS as u64) * 4800;

    /// どの音色も1周通して範囲に収まり、途切れず、音色どうしの大きさも揃っている
    #[test]
    fn plays_whole_loop() {
        let mut rms = Vec::new();
        for v in VOICES {
            let mut t = Tune::new(v);
            let (mut peak, mut energy) = (0.0f64, 0.0);
            for _ in 0..BARS {
                let mut bar = 0.0;
                for _ in 0..LEN / BARS as u64 {
                    let (l, r) = t.next(RATE);
                    assert!(l.abs() <= 1.0 && r.abs() <= 1.0, "範囲外 {l} {r}");
                    peak = peak.max(l.abs()).max(r.abs());
                    bar += (l * l + r * r) / 2.0;
                }
                let n = (LEN / BARS as u64) as f64;
                assert!((bar / n).sqrt() > 0.05, "{v:?}: 静かすぎる小節がある");
                energy += bar;
            }
            assert!(peak > 0.5, "{v:?}: 音が小さすぎる ({peak})");
            rms.push((energy / LEN as f64).sqrt());
        }
        let (lo, hi) = rms.iter().fold((f64::MAX, 0.0f64), |(a, b), &x| (a.min(x), b.max(x)));
        assert!(hi / lo < 1.4, "音色で大きさが違いすぎる {rms:?}");
    }

    /// 1周で頭に戻る(位置だけで決まる)
    #[test]
    fn loops() {
        let mut a = Tune::new(Voice::Pulse);
        let mut b = Tune::new(Voice::Pulse);
        b.n = LEN;
        for _ in 0..1000 {
            assert_eq!(a.next(RATE), b.next(RATE));
        }
    }

    /// どの小節も16分音符16個ちょうど(拍がずれると伴奏と合わなくなる)
    #[test]
    fn bars_are_whole() {
        for (i, bar) in LEAD.iter().enumerate() {
            let n: usize = bar.iter().map(|&(_, d)| d as usize).sum();
            assert_eq!(n, BAR, "{} 小節目の長さが合わない", i + 1);
        }
        assert_eq!(Tune::new(Voice::Brass).lead.len(), STEPS);
    }
}
