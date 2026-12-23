//! X68000 の 31.5kHz で、分周 1104 のまま 512 ドットのモードを見分けて復元する。
//!
//! 768x512(htotal 1104)と 512x512(736)は fH も fV もライン数も同じで、同期からは
//! 区別できない。違うのはドットの細かさだけなので、画素から見分ける。
//!
//! ## 1104 で待つ理由
//!
//! 1104 で 512 を取ると1ドットが 1.5 サンプルで、3サンプルに2ドットが入る。式が1つ
//! 余るので「1.5 サンプルのドットとして説明できるか」を確かめられる。736 で 768 を
//! 取ると2サンプルに3ドットで、情報が欠けて何も確かめられない。だから分周は常に
//! 1104 にし、TVP は触らない(切り替えのたびに画面が乱れることもない)。
//!
//! ## 式
//!
//! 本体の出力は一次のなまりを持つ(1サンプルごとに a 倍残る)。にじみ軽減
//! `d[n] = (v[n] - a·v[n-1]) / (1-a)` を通すと、d[n] は**直前の1サンプル区間だけ**の
//! 重み付き平均になる。3サンプルを A の1つ目(n)・A の2つ目(n+1)・B(n+2)、A の頭から
//! n までの遅れを s サンプル(0 <= s < 0.5)とすると:
//!
//! ```text
//!   d[n]   = w(s)·B' + (1-w(s))·A        B' は1つ前の組の B
//!   d[n+1] = A                           区間がまるごと A の中
//!   d[n+2] = w(s+0.5)·A + (1-w(s+0.5))·B
//! ```
//!
//! 下の2つで A と B が決まり、1つ目が検算になる。`w(s)` は区間のうち境目より前の重み。
//! 検算の残差を輪郭の強さで割った値は、模擬(時定数 28ns、雑音あり、位相8通り)で
//! 512 が 0.07 以下、768 が 0.23 以上、384(1ドット2サンプル)が 0.14 以上だった。

/// 対象の分周(768 ドットの htotal)
pub const PLL: u32 = 1104;
/// s の刻みは 1/16 サンプル(0.5 サンプルぶん)
const S_STEPS: usize = 8;
/// 1104 で取ったときの1サンプルごとの残り(×1000)。
///
/// 分周 736 の実測は 0.20(`settings::default_dot_a`)。736 の1サンプルは 1.5 倍長いので
/// 1104 では 0.20^(2/3) = 0.342。768x512 の孤立1ドットが白の 64% という別の実測
/// (0.36)ともほぼ合う。
const A_MILLI: i32 = 342;
const A: f32 = A_MILLI as f32 / 1000.0;
const HYPS: usize = 3 * S_STEPS;
/// これ以下の残差なら 512、`OFF` 以上なら 512 ではない。間は前の判定を保つ
const ON: f32 = 0.10;
const OFF: f32 = 0.20;
/// 輪郭のある組(3サンプル幅の列)がこれより少ない絵では決めない。カーソルや枠線だけの
/// 画面は、768 でも 512 でも同じように説明できてしまう
const MIN_COLS: usize = 6;
/// 何フレーム続いたら変えるか
const REPEAT: u8 = 3;
/// これより小さい段差は雑音とみなす
const EDGE: i32 = 24;

/// 512 ドットの格子の位置
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grid {
    /// A の1つ目のサンプル(0..3)
    j: u8,
    /// A の頭からの遅れ(1/16 サンプル)
    s: u8,
}

impl Grid {
    fn hyp(i: usize) -> Self {
        Self { j: (i / S_STEPS) as u8, s: (i % S_STEPS) as u8 }
    }

    fn index(self) -> usize {
        self.j as usize * S_STEPS + self.s as usize
    }

    /// シェーダへ渡す値 [A の左端, A の代表サンプル](バッファの座標、周期3)。
    /// サンプル n の升 [n, n+1) は区間 (n-1, n] を表すので、時刻に 1 を足した位置になる
    pub fn uniform(self) -> [f32; 2] {
        [self.j as f32 + 1.0 - self.s as f32 / 16.0, self.j as f32 + 1.0]
    }

    /// 1フレーム(または帯)を復元する。幅は変えず、A を2サンプル・B を1サンプルに置く。
    /// ドットの幅はシェーダが 1.5 サンプルずつに直す(render.rs)
    pub fn restore(self, img: &mut [u8], width: usize) {
        if width < 8 {
            return;
        }
        let w1 = weight(self.s as f32 / 16.0 + 0.5);
        // 固定小数(1/1024)で B = (d - w1·A) / (1-w1)
        let k = (w1 / (1.0 - w1) * 1024.0).round() as i32;
        let (mut src, mut pre) = (vec![0u8; width * 4], vec![0u8; width * 4]);
        let mut done: Vec<u8> = Vec::new();
        for row in img.chunks_exact_mut(width * 4) {
            // プログレッシブは同じ行が2つ並ぶ。2つ目は写すだけ
            if !done.is_empty() && *row == src[..] {
                row.copy_from_slice(&done);
                continue;
            }
            src.copy_from_slice(row);
            correct_row(&src, &mut pre);
            let mut n = self.j as usize;
            while n + 2 < width {
                let (p, q) = ((n + 1) * 4, (n + 2) * 4);
                for c in 0..3 {
                    let (va, d) = (pre[p + c] as i32, pre[q + c] as i32);
                    // 平らな所では雑音を持ち上げない
                    let vb = if (d - va).abs() <= 4 { d } else {
                        (d + (d - va) * k / 1024).clamp(0, 255)
                    };
                    row[n * 4 + c] = va as u8;
                    row[p + c] = va as u8;
                    row[q + c] = vb as u8;
                }
                n += 3;
            }
            done.clear();
            done.extend_from_slice(row);
        }
    }
}

/// 1行のなまりを取る。渡すのは**補正前の**絵(assembler の `defer_native`)
fn correct_row(src: &[u8], out: &mut [u8]) {
    crate::tail::inverse_row(src, out, A_MILLI);
}

/// 絵の外接矩形の幅[サンプル]を 512 ドットのモードのドット数に直す。
///
/// 右端のなまりと端数のサンプルで、本来の 1.5 倍より 1〜3 サンプル広く測れる
/// (実機の 512 ドットが 768 でなく 770)。割るだけだと 513 になるので、CRTC の
/// 表示幅の単位(8ドット)を 2 ドットまで超えたぶんは広がりとみなす
pub fn dots_wide(samples: u32) -> u32 {
    let d = samples * 2 / 3;
    if d % 8 <= 2 { d - d % 8 } else { d }
}

/// 境目から t サンプル後(0..=1)の補正後の値に、境目より前が占める重み
fn weight(t: f32) -> f32 {
    (A.powf(t) - A) / (1.0 - A)
}

/// 1フレームの測定結果
#[derive(Clone, Copy, Debug)]
pub struct Verdict {
    scores: [f32; HYPS],
    best: usize,
    /// 輪郭のあった列(3サンプル幅)の数
    pub cols: usize,
}

impl Verdict {
    pub fn score(&self) -> f32 {
        self.scores[self.best]
    }
}

/// 1フレームを測る。組み立てスレッドで毎フレーム走るので、S の8通りをまとめて計算する
pub fn measure(rgba: &[u8], width: usize) -> Verdict {
    let w0: [f32; S_STEPS] = std::array::from_fn(|s| weight(s as f32 / 16.0));
    let w1: [f32; S_STEPS] = std::array::from_fn(|s| weight(s as f32 / 16.0 + 0.5));
    let k1 = w1.map(|w| 1.0 / (1.0 - w));
    let (mut err, mut energy) = ([[0f64; S_STEPS]; 3], [0f64; 3]);
    let mut active = vec![false; width / 3 + 1];
    let (mut pre, mut y) = (vec![0u8; width * 4], vec![0i32; width]);
    // 行は間引いてよいが、列は間引かない(位相が偏る)。3ラインに1つ
    for row in rgba.chunks_exact(width * 4).step_by(6) {
        correct_row(row, &mut pre);
        for (o, p) in y.iter_mut().zip(pre.chunks_exact(4)) {
            *o = (p[0] as i32 + 2 * p[1] as i32 + p[2] as i32) >> 2;
        }
        // 1行ぶんは f32 で足し、桁落ちしないよう行ごとに f64 へ移す
        let (mut row_err, mut row_energy) = ([[0f32; S_STEPS]; 3], [0f32; 3]);
        // x から4つ = [前の A, 前の B, A の1つ目, A の2つ目]。前の A が x なので j = x+2
        for (x, v) in y.windows(4).enumerate() {
            let lo = v[0].min(v[1]).min(v[2].min(v[3]));
            let hi = v[0].max(v[1]).max(v[2].max(v[3]));
            if hi - lo < EDGE {
                continue;
            }
            active[x / 3] = true;
            let [p, b, a0, a1] = [v[0] as f32, v[1] as f32, v[2] as f32, v[3] as f32];
            let j = (x + 2) % 3;
            row_energy[j] += ((a0 - b).powi(2) + (a1 - a0).powi(2)) / 2.0;
            let e = &mut row_err[j];
            for s in 0..S_STEPS {
                let b = ((b - w1[s] * p) * k1[s]).max(0.0).min(255.0);
                let r = a0 - (w0[s] * b + (1.0 - w0[s]) * a1);
                e[s] += r * r;
            }
        }
        for j in 0..3 {
            energy[j] += row_energy[j] as f64;
            for s in 0..S_STEPS {
                err[j][s] += row_err[j][s] as f64;
            }
        }
    }
    let scores = std::array::from_fn(|i| {
        let g = Grid::hyp(i);
        (err[g.j as usize][g.s as usize] / energy[g.j as usize].max(1.0)) as f32
    });
    let best = (0..HYPS).filter(|&i| energy[i / S_STEPS] > 0.0)
        .min_by(|&a, &b| f32::total_cmp(&scores[a], &scores[b])).unwrap_or(0);
    Verdict { scores, best, cols: active.iter().filter(|v| **v).count() }
}

/// フレームをまたいで判定を保つ
#[derive(Default)]
pub struct Tracker {
    current: Option<Grid>,
    votes: u8,
}

impl Tracker {
    pub fn current(&self) -> Option<Grid> {
        self.current
    }

    pub fn update(&mut self, v: &Verdict) -> Option<Grid> {
        if v.cols < MIN_COLS {
            return self.current;
        }
        let best = Grid::hyp(v.best);
        let next = match self.current {
            None if v.score() < ON => Some(best),
            Some(_) if v.score() > OFF => None,
            // 位相は、いまの格子が明らかに合わなくなったときだけ動かす
            Some(g) if v.score() < ON && v.scores[g.index()] > v.score() * 2.0 + 0.02 => Some(best),
            _ => {
                self.votes = 0;
                return self.current;
            }
        };
        self.votes += 1;
        if self.votes >= REPEAT {
            self.votes = 0;
            self.current = next;
        }
        self.current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = PLL as usize;
    const ROWS: usize = 96;

    /// 8ドットの字を並べた画面(字形は擬似乱数の縦横の線)。`chars` 文字だけ書く
    fn page(dots: usize, chars: usize) -> Vec<Vec<u8>> {
        let mut seed = 0x1234_5678u32;
        let mut rnd = || { seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5; seed };
        let mut rows = vec![vec![0u8; dots]; ROWS / 2];
        for ch in 0..chars.min(dots / 8) {
            let glyph: Vec<u32> = (0..8).map(|_| rnd() & rnd() | 0x10 << (rnd() % 3)).collect();
            for (y, row) in rows.iter_mut().enumerate() {
                for x in 0..7 {
                    if glyph[y / 2 % 8] >> x & 1 != 0 {
                        row[ch * 8 + x] = 230;
                    }
                }
            }
        }
        rows
    }

    /// `htotal` のモードを分周 1104 で取り込む。一次のなまり(時定数 28ns)と雑音つき。
    /// プログレッシブなので同じ行を2つ並べる
    fn capture(rows: &[Vec<u8>], htotal: usize, phase: f64) -> Vec<u8> {
        let line = 1.0 / 31_500.0;
        let (dot, tau) = (line / htotal as f64, 28e-9);
        let start = htotal * 264 / W;
        let mut seed = 99u32;
        let mut out = Vec::new();
        for row in rows {
            // 各ドットの頭でのなまった値
            let (mut v, mut heads) = (0.0f64, vec![0.0; htotal + 1]);
            let at = |k: usize| k.checked_sub(start).and_then(|k| row.get(k)).map_or(0.0, |v| *v as f64);
            for k in 0..htotal {
                heads[k] = v;
                v = at(k) + (v - at(k)) * (-dot / tau).exp();
            }
            let mut o = Vec::with_capacity(W * 4);
            for n in 0..W {
                let t = (n as f64 + phase) * line / W as f64;
                let k = ((t / dot) as usize).min(htotal - 1);
                let v = at(k) + (heads[k] - at(k)) * (-(t - k as f64 * dot) / tau).exp();
                seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5;
                let v = (v + (seed % 5) as f64 - 2.0).round().clamp(0.0, 255.0) as u8;
                o.extend([v, v, v, 255]);
            }
            out.extend_from_slice(&o);
            out.extend_from_slice(&o);
        }
        out
    }

    #[test]
    fn tells_512_from_other_modes_at_every_phase() {
        for i in 0..16 {
            let p = i as f64 / 16.0;
            for chars in [2, 6, 200] {
                let img = |h: usize, dots: usize| capture(&page(dots, chars), h, p);
                let (on, off, two) = (img(736, 512), img(1104, 768), img(552, 384));
                let v = |i: &[u8]| measure(i, W).score();
                let (on, off, two) = (v(&on), v(&off), v(&two));
                println!("位相{p} {chars}字 512 {on:.3} 768 {off:.3} 384 {two:.3}");
                assert!(on < ON && off > OFF && two > ON, "位相{p} {chars}字 {on} {off} {two}");
            }
        }
    }

    #[test]
    fn width_is_shown_in_dots() {
        for w in 768..=771 {
            assert_eq!(dots_wide(w), 512, "{w}");
        }
        // 絵が画面いっぱいでないときは、測れた幅のまま
        assert_eq!(dots_wide(600), 400);
        assert_eq!(dots_wide(609), 406);
    }

    #[test]
    fn follows_both_directions_and_holds_on_empty_screens() {
        let mut t = Tracker::default();
        let m = |h, d, c| measure(&capture(&page(d, c), h, 0.3), W);
        let (s512, s768, blank) = (m(736, 512, 80), m(1104, 768, 80), m(736, 512, 0));
        for _ in 0..2 {
            for i in 1..=3 {
                assert_eq!(t.update(&s512).is_some(), i == 3);
            }
            let g = t.current();
            for _ in 0..10 {
                assert_eq!(t.update(&blank), g, "何も無い画面で変えない");
                assert_eq!(t.update(&s512), g, "格子が揺れない");
            }
            // 512 → 768 に戻る
            for i in 1..=3 {
                assert_eq!(t.update(&s768).is_none(), i == 3);
            }
        }
        // 1枚だけの混ざった絵では変えない
        t.update(&s512);
        t.update(&s512);
        t.update(&s768);
        assert!(t.update(&s512).is_none());
    }

    /// 復元した A・B が元のドットに戻ること。何もしないときより十分に小さい誤差になる
    #[test]
    fn restores_the_original_dots() {
        let rows = page(512, 200);
        for i in 0..16 {
            let p = i as f64 / 16.0;
            let raw = capture(&rows, 736, p);
            let err = |img: &[u8], g: Grid| {
                let [left, rep] = g.uniform();
                let (mut sum, mut n) = (0.0f64, 0);
                for (y, row) in rows.iter().enumerate() {
                    for (x, want) in row.iter().enumerate().skip(2).take(500) {
                        // ドットの中央が来る升から、シェーダと同じ式で代表サンプルを引く。
                        // 升の座標は時刻 + 1(サンプルの位相ぶんは差し引く)
                        let c = (176 + x) as f32 * 1.5 + 0.75 - p as f32 + 1.0;
                        let k = ((c - left) / 1.5).floor() as i32;
                        let s = (rep as i32 + 3 * k.div_euclid(2) + k.rem_euclid(2)) as usize;
                        let e = img[(y * 2 * W + s) * 4] as f64 - *want as f64;
                        sum += e * e;
                        n += 1;
                    }
                }
                (sum / n as f64).sqrt()
            };
            let mut img = raw.clone();
            let g = Grid::hyp(measure(&img, W).best);
            g.restore(&mut img, W);
            let (before, after) = (err(&raw, g), err(&img, g));
            println!("位相{p} {g:?} {before:.1}→{after:.1}");
            assert!(after < 9.0 && after < before * 0.3, "位相{p} {g:?} {before:.1}→{after:.1}");
        }
    }

    /// 取り込んだ絵(`--headless --dump-frame` の PPM)の判定値と処理時間を出す(調査用)。
    /// `RCX_PPM=a.ppm cargo test --release measure_ppm -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn measure_ppm() {
        for path in std::env::var("RCX_PPM").unwrap().split(',') {
            let b = std::fs::read(path).unwrap();
            let w: usize = std::str::from_utf8(&b[3..12]).unwrap()
                .split_whitespace().next().unwrap().parse().unwrap();
            let at = b.iter().enumerate().filter(|(_, c)| **c == b'\n').nth(2).unwrap().0 + 1;
            let mut img: Vec<u8> = b[at..].chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect();
            let t = std::time::Instant::now();
            let s = crate::dots::Scores::measure(&img, w);
            println!("{path} 幅 {w} ドット幅 {:?} {:.2?}", s.detect(w), t.elapsed());
            if w != W { continue; }
            let t = std::time::Instant::now();
            let v = measure(&img, W);
            println!("{path} 判定値 {:.3} 輪郭 {} 列 {:?} {:.2?}", v.score(), v.cols, v.scores, t.elapsed());
            let t = std::time::Instant::now();
            Grid::hyp(3).restore(&mut img, W);
            println!("復元 {:.2?}", t.elapsed());
        }
    }
}
