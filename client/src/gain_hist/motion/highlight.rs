//! 階調の数や間隔を問わず、観測中に最も明るかった白を基準にゲインを合わせる。
//!
//! 白がいつ映るかわからないので、受信値の最大を観測の間ずっと覚えておく。
//! ゲインを変えた後に、白の映らない場面で暗く読み違えて上げすぎないよう、
//! 下げる補正はすぐに、上げる補正は十分に見てから行う。
use super::*;

/// 白とみなすまでに最低限観測する時間
const MINIMUM: Duration = Duration::from_secs(8);
/// より明るい色が出ないまま、この時間続いたら白を確定する
const STEADY: Duration = Duration::from_secs(5);
/// 調整後の白がこの範囲なら終える
const TARGET: std::ops::RangeInclusive<f64> = 249.5..=253.5;
/// 1升が受信値8の、RGBの同時分布
const SIDE: usize = 32;

/// 平坦部のRGBを組にして数える。色別の分布だけでは、赤・緑・青が別々に
/// 最大になった画面と、白が映った画面を区別できない。
pub struct Joint(Vec<u32>);

impl Default for Joint {
    fn default() -> Self {
        Self(vec![0; SIDE * SIDE * SIDE])
    }
}

impl Clone for Joint {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl Joint {
    pub fn add(&mut self, rgb: [usize; 3]) {
        let n = &mut self.0[(rgb[0] / 8 * SIDE + rgb[1] / 8) * SIDE + rgb[2] / 8];
        *n = n.saturating_add(1);
    }

    /// 3色とも `top` の近くにある画素の数
    fn white(&self, top: [f64; 3]) -> u64 {
        let from = top.map(|v| ((v - 6.).max(0.) as usize) / 8);
        let mut sum = 0;
        for r in from[0]..SIDE {
            for g in from[1]..SIDE {
                let row = (r * SIDE + g) * SIDE;
                sum += self.0[row + from[2]..row + SIDE].iter().map(|&n| u64::from(n)).sum::<u64>();
            }
        }
        sum
    }
}

/// 十分な画素がある、最も明るい山
fn brightest(h: &[u32; 256]) -> f64 {
    let least = floor(h);
    let mut sum = 0;
    let edge = (0..256usize)
        .rev()
        .find(|&v| {
            sum += u64::from(h[v]);
            sum >= least
        })
        .unwrap_or(0);
    (edge.saturating_sub(3)..=(edge + 1).min(255)).rev().max_by_key(|&v| h[v]).unwrap() as f64
}

pub struct Highlight {
    phase: Phase,
    top: [f64; 3],
    /// 今の最大値になってからの時刻
    since: Duration,
    /// 粗ゲインの上限。上げても白が伸びない段は使わない
    limit: [u8; 3],
    /// 飽和を避けて下げた色。上げ直すとまた飽和するので、そのまま受け入れる
    trimmed: [bool; 3],
    observed: Gains,
    initial: Option<Gains>,
    changes: u8,
    corrections: u8,
}

impl Highlight {
    pub fn new() -> Self {
        Self {
            phase: Phase::Observe,
            top: [0.; 3],
            since: Duration::ZERO,
            limit: [15; 3],
            trimmed: [false; 3],
            observed: Gains::default(),
            initial: None,
            changes: 0,
            corrections: 0,
        }
    }

    pub fn preview(&self) -> bool {
        self.phase == Phase::Preview
    }

    fn change(&mut self, message: &str) -> Step {
        self.top = [0.; 3];
        self.since = Duration::ZERO;
        Step::Change(message.into())
    }

    fn done(&mut self, g: Gains, confirmed: bool) -> Step {
        self.phase = Phase::Preview;
        let mut message = String::from("試し表示中（未保存）　観測中に最も明るかった白を基準に調整");
        if confirmed {
            message += &format!("\n調整後の白　R {:.0}　G {:.0}　B {:.0}", self.top[0], self.top[1], self.top[2]);
        } else {
            message += "\n調整後に白が映らなかったため、計算で求めたゲインです。白い場面で飛んでいないか確認してください。";
        }
        let before = self.initial.unwrap_or(g);
        if (0..3).any(|c| nominal(g, c) > nominal(before, c) * 1.3) {
            message += "\nゲインが開始時より大きく上がりました。暗い場面だけを観測した可能性があります。明るすぎる場合は元に戻し、白い場面を含めて測り直してください。";
        }
        Step::Done(message)
    }

    pub fn step(&mut self, g: &mut Gains, s: &Snapshot) -> Step {
        self.initial.get_or_insert(*g);
        let verify = self.phase == Phase::Verify;
        // 飽和した白の高さは測れないので、収まるまで下げる
        let ceiling = if verify { 254 } else { CLIPPED };
        let over: Vec<_> = (0..3).filter(|&c| clipped(&s.bins[c], ceiling)).collect();
        if !over.is_empty() {
            self.changes += 1;
            if self.changes > 12 {
                return Step::Fail("明るさの変化が大きく、ゲインを決められません".into());
            }
            // 調整後のわずかな行き過ぎは少しずつ、それで足りなければ測り直す
            let slight = verify && self.corrections < 3;
            for c in over {
                let target = (nominal(*g, c) * if slight { 0.985 } else { 0.78 }).max(0.5);
                if !aim(g, c, target, slight, self.limit[c]) {
                    return Step::Fail(format!("{}が最小のゲインでも飽和しています", NAMES[c]));
                }
                self.trimmed[c] = slight;
            }
            if slight {
                self.corrections += 1;
                return self.change("白が飽和したため、ゲインを少し下げて確認します");
            }
            self.phase = Phase::Observe;
            self.corrections = 0;
            self.trimmed = [false; 3];
            return self.change("明るい部分が飽和しないゲインに下げて観測します");
        }
        for c in 0..3 {
            let now = brightest(&s.bins[c]);
            if now > self.top[c] {
                if now > self.top[c] + 1.5 {
                    self.since = s.elapsed;
                }
                self.top[c] = now;
            }
        }
        let least = floor(&s.bins[0]);
        let mut white = s.joint.as_ref().is_some_and(|j| j.white(self.top) >= least)
            && self.top.iter().all(|&v| v >= 24.);
        if verify {
            // 調整前に見た白が戻るまで、暗い場面の最大値を白と取り違えない
            white &= self.top.iter().all(|&v| v >= f64::from(WHITE) * 0.9);
        }
        let steady = s.elapsed.saturating_sub(self.since);
        let settled: [bool; 3] = std::array::from_fn(|c| {
            TARGET.contains(&self.top[c]) || (self.trimmed[c] && self.top[c] >= 240.)
        });
        let good = settled.iter().all(|&ok| ok);
        let ready = white
            && if verify && good {
                s.elapsed >= super::MINIMUM && steady >= SETTLED
            } else {
                s.elapsed >= MINIMUM && steady >= STEADY
            };
        if !ready {
            if s.elapsed >= LIMIT {
                return if verify {
                    self.done(*g, false)
                } else {
                    Step::Fail(format!(
                        "{}秒観測しても白を特定できませんでした。RGBが同時に最も明るくなる、白い部分のある場面を流してください",
                        LIMIT.as_secs()
                    ))
                };
            }
            return Step::Wait(format!(
                "{}　{:.0}秒\n最も明るい値　R {:.0}　G {:.0}　B {:.0}\n{}",
                if verify { "調整後の白を確認中" } else { "明るい部分を観測中" },
                s.elapsed.as_secs_f64(),
                self.top[0],
                self.top[1],
                self.top[2],
                if white { "白を検出。より明るい場面が出ないか確認中" } else { "白が映るのを待っています" }
            ));
        }
        if verify && (good || self.corrections >= 4) {
            if let Some(c) = (0..3).find(|&c| !settled[c] && !(246. ..254.).contains(&self.top[c])) {
                return Step::Fail(format!(
                    "{}の白が目標に収まりません（受信値 {:.0}、目標 {WHITE}）",
                    NAMES[c], self.top[c]
                ));
            }
            return self.done(*g, true);
        }
        let before = *g;
        for c in 0..3 {
            if verify && settled[c] {
                continue;
            }
            let mut keep = verify;
            let mut target = nominal(*g, c) * f64::from(WHITE) / self.top[c];
            if verify
                && self.top[c] < f64::from(WHITE) * 0.98
                && g.coarse[c] > self.observed.coarse[c]
                && self.limit[c] == 15
            {
                // 粗ゲインを上げたのに白が見込みほど伸びない。明部が詰まっている
                // おそれがあるので、1段下げて同じ倍率を細ゲインで作る。
                self.limit[c] = g.coarse[c] - 1;
                target = nominal(*g, c);
                keep = false;
            }
            if !aim(g, c, target, keep, self.limit[c]) && !(0.5..=4.).contains(&target) {
                return Step::Fail(format!("{}がゲインの調整範囲で目標に届きません", NAMES[c]));
            }
        }
        if verify {
            self.corrections += 1;
        } else {
            self.observed = before;
        }
        self.phase = Phase::Verify;
        if *g == before {
            self.corrections = 4;
            return Step::Wait("調整後の白を確認中".into());
        }
        self.change("白を基準にゲインを変更し、飽和しないか確認します")
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::Game;
    use super::*;

    /// 階調の数がわからないフルカラーの映像。white は白が映る周期(場面の数)
    fn film(seed: u64, white: usize) -> Game {
        let mut game = Game::new(256, seed);
        game.limit = 200;
        game.white_every = Some(white);
        game
    }
    fn assert_white(game: &mut Game) -> Gains {
        let g = game.play(Search::highlight()).unwrap();
        for v in game.white(g) {
            assert!((248. ..=254.5).contains(&v), "{:?} {g:?}", game.white(g));
        }
        g
    }

    #[test]
    fn full_color_motion_reaches_white() {
        for seed in 1..=3 {
            assert_white(&mut film(seed, 2));
        }
    }

    #[test]
    fn noisy_white_settles_below_the_ceiling() {
        for seed in 1..=4 {
            let mut game = film(seed, 3);
            game.noise = 2.;
            let g = game.play(Search::highlight()).unwrap();
            assert!(game.white(g).iter().all(|v| (243. ..=254.).contains(v)), "{:?}", game.white(g));
        }
    }

    #[test]
    fn dark_scenes_after_the_change_do_not_raise_the_gain() {
        // 白は6場面(3秒)に1度しか映らない
        for seed in 4..=6 {
            assert_white(&mut film(seed, 6));
        }
    }

    #[test]
    fn strong_and_weak_inputs_converge() {
        for amplitude in [90., 330.] {
            let mut game = film(7, 3);
            game.amplitude = [amplitude; 3];
            assert_white(&mut game);
        }
    }

    #[test]
    fn unevenly_spaced_levels_are_accepted() {
        let mut game = film(8, 3);
        game.gamma = 1.8;
        assert_white(&mut game);
    }

    #[test]
    fn compressed_highlights_lower_the_coarse_gain() {
        // 大きく詰まる場合と、2〜3%だけ詰まる場合
        for cap in [225., 236.] {
            let mut game = film(11, 2);
            game.amplitude = [184.; 3];
            game.cap = cap;
            let g = assert_white(&mut game);
            for c in 0..3 {
                assert!(game.white(g)[c] / (1. + f64::from(g.fine[c]) / 256.) <= cap + 1., "{g:?}");
            }
        }
    }

    #[test]
    fn separate_primaries_are_not_white() {
        let mut game = film(9, 3);
        game.primaries = true;
        assert!(game.play(Search::highlight()).unwrap_err().contains("白を特定"));
    }

    #[test]
    fn white_missing_after_the_change_is_reported() {
        let mut game = film(10, 1);
        game.white_until = Some(60 * 7);
        let (g, message) = game.play_message(Search::highlight()).unwrap();
        assert!(message.contains("白が映らなかった"), "{message}");
        for v in game.white(g) {
            assert!((v - 251.).abs() < 7., "{:?}", game.white(g));
        }
    }
}
