//! One-shot RGB888 calibration for a discrete RGB source. All level labels and
//! coordinates are fixed before fine gain changes, including missing levels.
use super::ladder::{SignalScale, WHITE};
use super::{Depth, Gains, Measurement, Position};

type Level = (usize, Vec<Position>);

#[derive(Default)]
pub struct Search {
    pub point: Option<[usize; 2]>,
    depth: Depth,
    codes: [usize; 3],
    phase: Phase,
    previous: [u8; 3],
    done: [bool; 3],
    groups: [Vec<Level>; 3],
    centers: [i32; 3],
    candidates: [Vec<Candidate>; 3],
    retries: u8,
    white: Vec<Position>,
    quality: String,
    experiment: bool,
    missing: Option<(usize, usize)>,
}
#[derive(Default, PartialEq)]
enum Phase {
    #[default]
    Initial,
    Coarse,
    Anchor,
    Reference,
    Fine(i32),
    Verify,
    Preview,
}

fn median(v: &mut [u8]) -> u8 {
    let i = v.len() / 2;
    *v.select_nth_unstable(i).1
}

impl Measurement {
    pub(super) fn sample(&self, pos: Position, c: usize) -> Option<u8> {
        let p = self.pixels.get(&pos).filter(|p| p.count >= 3)?;
        let mut v = p.values.map(|x| x[c]);
        Some(median(&mut v[..p.count]))
    }
    pub(super) fn flat(&self) -> impl Iterator<Item = Position> + '_ {
        self.pixels
            .iter()
            .filter(|(_, p)| {
                if p.count < 6 || 3 * p.flat < 2 * p.count {
                    return false;
                }
                (0..3).all(|c| {
                    let mut values = p.values.map(|rgb| rgb[c]);
                    values[..p.count].sort_unstable();
                    values[p.count - 2] - values[1] <= 2
                })
            })
            .map(|(&pos, _)| pos)
    }
    fn tops(&self) -> Result<[u8; 3], String> {
        let mut hist = [[0usize; 256]; 3];
        let mut count = 0;
        for pos in self.flat() {
            count += 1;
            for (c, h) in hist.iter_mut().enumerate() {
                h[self.sample(pos, c).unwrap() as usize] += 1;
            }
        }
        if count < 128 {
            return Err("平坦な部分が不足しています".into());
        }
        let mut top = [0; 3];
        for (c, h) in hist.iter().enumerate() {
            // Find the brightest supported peak, rejecting isolated hot pixels.
            let mut n = 0;
            let edge = (0..256usize)
                .rev()
                .find(|&v| {
                    n += h[v];
                    n >= (count / 1000).max(5)
                })
                .unwrap();
            top[c] = (edge.saturating_sub(3)..=(edge + 1).min(255))
                .max_by_key(|&v| h[v])
                .unwrap() as u8;
        }
        Ok(top)
    }
}

struct Candidate {
    rank: f64,
    cost: f64,
    fine: u8,
}
enum Evaluation {
    Valid(Score),
    Rejected(String),
}
struct Score {
    white: u8,
    error: f64,
    miss: f64,
}
impl Score {
    // Penalize boundary crossings by half a quantization step.
    fn cost(&self, last: usize) -> f64 {
        self.error + SignalScale::rgb888(last).target(1) / 2. * self.miss
    }
}

impl Search {
    pub fn new(point: Option<[usize; 2]>) -> Self {
        Self {
            point,
            ..Default::default()
        }
    }
    pub fn at_depth(point: Option<[usize; 2]>, depth: Depth) -> Self {
        Self {
            depth,
            ..Self::new(point)
        }
    }
    pub fn experiment() -> Self {
        Self {
            experiment: true,
            ..Default::default()
        }
    }
    pub fn is_experiment(&self) -> bool {
        self.experiment
    }
    // Follow the same white patch across the sweep, including low gain.
    pub fn white_sample(m: &Measurement, positions: &mut Vec<Position>) -> Result<[u8; 3], String> {
        let top = m.tops()?;
        if positions.is_empty() {
            Self::check_marker(m, None)?;
            positions
                .extend(m.flat().filter(|&pos| {
                    (0..3).all(|c| m.sample(pos, c).unwrap().abs_diff(top[c]) <= 3)
                }));
        }
        let mut white = [0; 3];
        for c in 0..3 {
            let mut v: Vec<_> = positions.iter().filter_map(|&p| m.sample(p, c)).collect();
            if v.len() < 8 || v.len() * 4 < positions.len() * 3 {
                return Err("白を同じ位置で再測定できません".into());
            }
            white[c] = median(&mut v);
            if white[c].abs_diff(top[c]) > 5
                || v.iter().filter(|&&x| x.abs_diff(white[c]) <= 4).count() * 4 < v.len() * 3
            {
                return Err(
                    "白の位置または明るさが不安定です。白を含む静止画を使ってください".into(),
                );
            }
        }
        Ok(white)
    }
    // A clear incomplete ladder is evidence against white. A ladder is not required.
    pub fn check_marker(m: &Measurement, point: Option<[usize; 2]>) -> Result<(), String> {
        let q = m.quality(true, Depth::Five);
        if q.issue.is_none()
            && let Some(c) = q.highest.iter().position(|&k| k < 31)
        {
            return Err(format!(
                "{}は推定上限 {}/31。白を含む別の画像を使ってください",
                ["R", "G", "B"][c],
                q.highest[c]
            ));
        }
        Self::check_white(m, point)
    }
    // Separate channel maxima can come from three completely different colors.
    // Require a shared highlight at the same positions before any gain write.
    pub fn check_white(m: &Measurement, point: Option<[usize; 2]>) -> Result<(), String> {
        let top = m.tops()?;
        let is_white =
            |pos| (0..3).all(|c| m.sample(pos, c).is_some_and(|v| v.abs_diff(top[c]) <= 3));
        if let Some([x, y]) = point {
            if !is_white((x, y as u16)) {
                return Err(
                    "AがRGBすべての最上位と一致しません。白の内側を指定してください".into(),
                );
            }
        } else if m.flat().filter(|&pos| is_white(pos)).take(12).count() < 12 {
            return Err(
                "RGBが同時に最上位になる白を確認できません。白い面を含む静止画を使ってください"
                    .into(),
            );
        }
        Ok(())
    }
    pub fn preview(&self) -> bool {
        self.phase == Phase::Preview
    }
    fn reference(&mut self, m: &Measurement) -> Result<(), String> {
        let q = m.quality(false, self.depth);
        self.quality = q.summary;
        if let Some(reason) = q.issue {
            return Err(reason);
        }
        let mut top = m.tops()?;
        self.codes = q.codes;
        let inferred = q
            .highest
            .iter()
            .zip(q.codes)
            .position(|(&k, last)| k < last)
            .map(|c| (c, q.highest[c]));
        if inferred != self.missing {
            return Err("ゲイン変更前後で最大階調の推定が一致しません".into());
        }
        if let Some((c, k)) = self.missing {
            if (f64::from(top[c]) - q.steps[c] * k as f64).abs() > 3. {
                return Err("明部の山が推定した階調と一致しません".into());
            }
            top[c] = (q.steps[c] * 31.).round() as u8;
        }
        if let Some([x, y]) = self.point {
            for (c, t) in top.iter_mut().enumerate() {
                let a = m
                    .sample((x, y as u16), c)
                    .ok_or("Aの白を再測定できません")?;
                if a.abs_diff(*t) > 4 {
                    return Err("Aが画面の最上位の白と一致しません".into());
                }
                *t = a;
            }
        }
        if top.iter().any(|&v| v < 126) {
            return Err("白の振幅が不足しています。白を含む静止画で再測定してください".into());
        }
        let mut groups: [Vec<Vec<Position>>; 3] =
            std::array::from_fn(|_| vec![vec![]; self.depth.max_code() + 1]);
        for pos in m.flat() {
            let mut white = true;
            for c in 0..3 {
                let v = m.sample(pos, c).unwrap();
                let step = q.steps[c];
                let k = (f64::from(v) / step).round() as usize;
                let near = (f64::from(v) - step * k as f64).abs() <= step / 3.;
                white &= k == q.highest[c] && near;
                if near && (1..=q.highest[c]).contains(&k) {
                    groups[c][k].push(pos)
                }
            }
            if white {
                self.white.push(pos)
            }
        }
        if self.point.is_none() && self.white.len() < 12 {
            return Err(
                "白の候補が不足しています。白を含む静止画かルーペのAを使ってください".into(),
            );
        }
        for (c, bins) in groups.into_iter().enumerate() {
            self.groups[c] = bins
                .into_iter()
                .enumerate()
                .filter(|(_, v)| v.len() >= 6)
                .collect();
            let levels = &self.groups[c];
            let short_blue = self.depth == Depth::Three && c == 2 && levels.len() == 3;
            let channel = ["R", "G", "B"][c];
            let dark = levels.iter().any(|(k, _)| *k <= q.codes[c] / 2);
            let bright = levels
                .iter()
                .any(|(k, _)| (self.depth.bright()..q.codes[c]).contains(k));
            let last = levels.last().map(|l| l.0);
            if self.depth == Depth::Three {
                let observed = levels
                    .iter()
                    .map(|(k, _)| k.to_string())
                    .collect::<Vec<_>>()
                    .join("・");
                self.quality += &format!(
                    "\n{channel}　確認した階調（黒を除く） {observed} / 最大{}",
                    q.codes[c]
                );
            }
            // Three-bit game palettes may omit both codes 5 and 6, or all
            // dark colours. Require independent interior groups and a white
            // endpoint, then score only the measured groups across exposures.
            let missing = if last != Some(q.highest[c]) {
                Some("最上位の山を同じ画素で確認できません")
            } else if !short_blue && levels.len() < self.depth.minimum() {
                Some("安定して追跡できる階調が不足しています")
            } else if self.depth != Depth::Three && !dark {
                Some("暗い中間色が不足しています")
            } else if self.depth != Depth::Three && !bright {
                Some("白に近い中間色が不足しています")
            } else {
                None
            };
            if let Some(reason) = missing {
                return Err(format!(
                    "{channel}の{reason}。白と多くの色を含む静止画を使ってください"
                ));
            }
            if self.depth == Depth::Three && q.codes[c] == 7 && !bright {
                self.quality += "（5・6段目は未確認）";
            }
            self.centers[c] = ((f64::from(WHITE) / f64::from(top[c]) - 1.) * 256.).round() as i32;
        }
        Ok(())
    }
    // Extrapolate only the final few levels using several bright groups,
    // with equal weight per level. Never treat the last visible color as white.
    fn projected(&self, m: &Measurement, c: usize) -> Result<u8, String> {
        let mut estimates = Vec::new();
        for (k, positions) in self.groups[c].iter().filter(|(k, _)| *k >= 18) {
            let mut v: Vec<_> = positions.iter().filter_map(|&p| m.sample(p, c)).collect();
            if v.len() * 4 >= positions.len() * 3 {
                estimates.push((f64::from(median(&mut v)) * 31. / *k as f64).round() as u8);
            }
        }
        if estimates.len() < 3 {
            return Err("最上位の推定に必要な明部が不足しています".into());
        }
        Ok(median(&mut estimates))
    }
    fn score(&self, m: &Measurement, c: usize) -> Result<Evaluation, String> {
        let last = self.codes[c];
        let scale = SignalScale::rgb888(last);
        let half_step = scale.target(1) / 2.;
        let mut error = 0.;
        let mut miss = 0.;
        let mut previous: Option<(usize, u8)> = None;
        for (k, positions) in &self.groups[c] {
            let mut values: Vec<_> = positions.iter().filter_map(|&p| m.sample(p, c)).collect();
            if values.len() * 4 < positions.len() * 3 {
                return Err("同じ位置の画素が不足しています".into());
            }
            let mid = median(&mut values);
            let center = scale.target(*k);
            let (lo, hi) = scale.range(*k);
            if (f64::from(mid) - center).abs() > (half_step + 11.) {
                return Err("階調が大きく変化しました。同じ静止画を維持してください".into());
            }
            if let Some((low, v)) = previous
                && mid.saturating_sub(v) < half_step.round().min(3.) as u8
            {
                return Ok(Evaluation::Rejected(format!(
                    "階調{low}と{k}の差が不足（受信値 {v}・{mid}）"
                )));
            }
            if *k == last && !(self.depth.white_floor()..255).contains(&mid) {
                return Ok(Evaluation::Rejected(format!(
                    "白の山が{mid}（許容範囲 {}～254）",
                    self.depth.white_floor()
                )));
            }
            if *k >= self.depth.bright() && !(lo..=hi).contains(&(mid as usize)) {
                return Ok(Evaluation::Rejected(format!(
                    "階調{k}の山が範囲外（受信値 {mid}、期待 {}～{}）",
                    lo, hi
                )));
            }
            previous = Some((*k, mid));
            if *k == last {
                continue;
            }
            error += values
                .iter()
                .map(|&v| (f64::from(v) - center).abs())
                .sum::<f64>()
                / values.len() as f64;
            miss += values.iter().filter(|&&v| !(lo..=hi).contains(&(v as usize))).count() as f64
                / values.len() as f64;
        }
        let extrapolate = self.missing.is_some_and(|(i, _)| i == c);
        let white = if extrapolate {
            let projected = self.projected(m, c)?;
            if !(248..255).contains(&projected) {
                return Ok(Evaluation::Rejected(format!(
                    "推定白が{projected}（許容範囲 248～254）"
                )));
            }
            projected
        } else {
            previous.ok_or("白の山が不足しています")?.1
        };
        let n = (self.groups[c].len() - usize::from(!extrapolate)) as f64;
        Ok(Evaluation::Valid(Score {
            white,
            error: error / n,
            miss: miss / n,
        }))
    }
    fn retry(&mut self, g: &mut Gains, c: usize, reason: String) -> Result<String, String> {
        let name = ["R", "G", "B"][c];
        let why = format!(
            "{name}の再測定で{reason}。粗{}・細{}",
            g.coarse[c], g.fine[c]
        );
        if self.retries >= 3 || self.candidates[c].len() < 2 {
            return Err(format!("{why}。安定した候補を確認できません"));
        }
        self.retries += 1;
        self.candidates[c].remove(0);
        g.fine[c] = self.candidates[c][0].fine;
        Ok(format!(
            "{why}から細{}に変更してRGBを再確認（{}/3）",
            g.fine[c], self.retries
        ))
    }

    pub fn step(&mut self, g: &mut Gains, m: &Measurement) -> Result<String, String> {
        let result = self.advance(g, m);
        if self.quality.is_empty() {
            return result;
        }
        let append = |label: String| {
            format!(
                "{label}\n{}\n山＝推定間隔に合う数 / 検出数（間隔は8bit値）",
                self.quality
            )
        };
        result.map(append).map_err(append)
    }
    fn advance(&mut self, g: &mut Gains, m: &Measurement) -> Result<String, String> {
        let label = match self.phase {
            Phase::Initial => {
                // Very low gain may merge adjacent peaks. Defer to the coarse pass.
                if m.tops()?.iter().all(|&v| v >= 126) {
                    let q = m.quality(true, self.depth);
                    self.quality = q.summary;
                    if let Some(c) = q
                        .highest
                        .iter()
                        .zip(q.codes)
                        .position(|(&k, last)| k < last)
                    {
                        if !self.experiment {
                            return Err(format!(
                                "{}は推定上限 {}/31。基準の白を確認できません。白を含む別の画像を使ってください",
                                ["R", "G", "B"][c],
                                q.highest[c]
                            ));
                        }
                        self.missing = Some((c, q.highest[c]));
                    }
                    if let Some(reason) = q.issue {
                        return Err(reason);
                    }
                }
                if !self.experiment {
                    Self::check_white(m, self.point)?;
                }
                *g = Gains::default();
                self.phase = Phase::Coarse;
                "細ゲイン0で粗ゲインを測定".into()
            }
            Phase::Coarse => {
                let top = m.tops()?;
                for c in 0..3 {
                    if self.done[c] {
                        continue;
                    }
                    let n = g.coarse[c];
                    if let Some((i, k)) = self.missing {
                        if c == i {
                            // Hold below saturation while measuring both anchor channels.
                            if usize::from(top[c]) * 31 >= 210 * k || n == 15 {
                                self.done[c] = true
                            } else {
                                g.coarse[c] += 1
                            }
                            continue;
                        }
                    }
                    let prev = self.previous[c];
                    // Linear gain is proportional to 5+N. A compressed rise
                    // precedes clipping, even if the ADC ceiling is below 255.
                    if n > 0
                        && (top[c] >= 254
                            || f64::from(top[c].saturating_sub(prev))
                                < 0.90 * f64::from(prev) / f64::from(4 + n))
                    {
                        if top[c].saturating_add(3) < prev {
                            return Err("明部が移動しました。静止画を使ってください".into());
                        }
                        g.coarse[c] -= 1;
                        self.done[c] = true;
                    } else if n == 15 {
                        self.done[c] = true
                    } else {
                        self.previous[c] = top[c];
                        g.coarse[c] += 1
                    }
                }
                if self.done.iter().all(|v| *v) {
                    self.phase = if self.missing.is_some() {
                        Phase::Anchor
                    } else {
                        Phase::Reference
                    };
                    format!("全画面の{}bit階調を推定", self.depth.bits())
                } else {
                    "細ゲイン0で粗ゲインを測定".into()
                }
            }
            Phase::Anchor => {
                let (c, k) = self.missing.unwrap();
                let top = m.tops()?;
                let q = m.quality(false, self.depth);
                self.quality = q.summary;
                if let Some(e) = q.issue {
                    return Err(e);
                }
                if q.highest[c] != k {
                    return Err("ゲイン変更で推定上限が変化しました".into());
                }
                let anchors: Vec<_> = (0..3)
                    .filter(|&i| i != c)
                    .map(|i| f64::from(top[i]))
                    .collect();
                if (anchors[0] - anchors[1]).abs() > 18. {
                    return Err("他の2色の明部に差がありすぎます".into());
                }
                let target = (anchors[0] + anchors[1]) / 2.;
                let n = (target / (31. * q.steps[c]) * f64::from(5 + g.coarse[c]) - 5.).round();
                if !(0.0..=15.).contains(&n) {
                    return Err("粗ゲインの推定範囲外です".into());
                }
                g.coarse[c] = n as u8;
                self.phase = Phase::Reference;
                "他の2色と山の間隔から粗ゲインを推定".into()
            }
            Phase::Reference => {
                self.reference(m)?;
                g.fine = self.centers.map(|v| (v - 6).clamp(0, 255) as u8);
                self.phase = Phase::Fine(-6);
                "細ゲインを比較 1/13".into()
            }
            Phase::Fine(offset) => {
                for c in 0..3 {
                    if let Evaluation::Valid(score) = self.score(m, c)? {
                        let cost = score.cost(self.codes[c]);
                        // Keep the white anchor stable even with a sparse palette.
                        let margin = f64::from(score.white.abs_diff(WHITE)) * 0.5;
                        let fine = g.fine[c];
                        if !self.candidates[c].iter().any(|v| v.fine == fine) {
                            self.candidates[c].push(Candidate {
                                fine,
                                cost,
                                rank: cost + margin,
                            });
                        }
                    }
                }
                if offset < 6 {
                    self.phase = Phase::Fine(offset + 1);
                    g.fine = self.centers.map(|v| (v + offset + 1).clamp(0, 255) as u8);
                    format!("細ゲインを比較 {}/13", offset + 8)
                } else {
                    for c in 0..3 {
                        self.candidates[c].sort_by(|a, b| a.rank.total_cmp(&b.rank));
                        g.fine[c] = self.candidates[c]
                            .first()
                            .ok_or_else(|| {
                                format!(
                                    "{}で白と明部の階調を保てる候補がありません",
                                    ["R", "G", "B"][c]
                                )
                            })?
                            .fine;
                    }
                    self.phase = Phase::Verify;
                    "RGBを組み合わせて再測定".into()
                }
            }
            Phase::Verify => {
                if let Some((c, k)) = self.missing {
                    let q = m.quality(false, self.depth);
                    self.quality = q.summary;
                    if let Some(reason) = q.issue {
                        return Err(reason);
                    }
                    if q.highest[c] != k {
                        return Err("再測定で推定上限が変化しました".into());
                    }
                }
                let mut white = [0; 3];
                let mut detail = String::new();
                let mut issues = Vec::new();
                for c in 0..3 {
                    let channel = ["R", "G", "B"][c];
                    let score = match self.score(m, c)? {
                        Evaluation::Valid(score) => score,
                        Evaluation::Rejected(reason) => return self.retry(g, c, reason),
                    };
                    let best = self.candidates[c][0].cost;
                    if score.miss > 0.15 {
                        issues.push(format!("{channel}の推定階調との一致率が85%未満"));
                    }
                    if score.cost(self.codes[c]) > best + 0.6 {
                        issues.push(format!(
                            "{channel}の再測定で誤差スコアが増加（{best:.2}→{:.2}）",
                            score.cost(self.codes[c])
                        ));
                    }
                    let mut w: Vec<_> = self.white.iter().filter_map(|&p| m.sample(p, c)).collect();
                    white[c] = if self.missing.is_some_and(|(i, _)| i == c) {
                        self.projected(m, c)?
                    } else if let Some([x, y]) = self.point {
                        m.sample((x, y as u16), c).ok_or("Aを再確認できません")?
                    } else {
                        if w.len() * 4 < self.white.len() * 3 {
                            return Err("白を再確認できません".into());
                        }
                        median(&mut w)
                    };
                    if !(self.depth.white_floor()..255).contains(&white[c]) {
                        return self.retry(
                            g,
                            c,
                            format!(
                                "基準の白が{}（許容範囲 {}～254）",
                                white[c],
                                self.depth.white_floor()
                            ),
                        );
                    }
                    detail += &format!(
                        "\n{}　{}段　理想値との平均誤差 {:.2}　一致率 {:.1}%",
                        ["R", "G", "B"][c],
                        self.groups[c].len()
                            - usize::from(!self.missing.is_some_and(|(i, _)| i == c)),
                        score.error,
                        100. * (1. - score.miss)
                    );
                }
                if let Some((c, k)) = self.missing {
                    detail += &format!(
                        "\n{}は{}/31まで観測。白は推定値です。白飛びは未確認です。",
                        ["R", "G", "B"][c],
                        k
                    );
                }
                if !issues.is_empty() {
                    return Err(format!(
                        "{}。推定白 {:?}{}\n候補 粗 {:?}　細 {:?}。",
                        issues.join("、"),
                        white,
                        detail,
                        g.coarse,
                        g.fine
                    ));
                }
                self.phase = Phase::Preview;
                format!(
                    "{} {} {:?}{}",
                    if self.experiment {
                        "実験結果（保存なし）"
                    } else {
                        "試し表示中（未保存）"
                    },
                    if self.point.is_some() {
                        "A"
                    } else {
                        "推定白"
                    },
                    white,
                    detail
                )
            }
            Phase::Preview => unreachable!(),
        };
        Ok(format!("{label}\n粗 {:?}　細 {:?}", g.coarse, g.fine))
    }
}

#[cfg(test)]
mod tests {
    use super::super::Pixel;
    use super::*;

    fn frame(values: impl Iterator<Item = [u8; 3]>) -> Measurement {
        let mut m = Measurement::default();
        for (x, v) in values.enumerate() {
            m.pixels.insert(
                (x, 0),
                Pixel {
                    values: [v; 8],
                    count: 8,
                    flat: 8,
                    last: None,
                },
            );
        }
        m
    }

    #[test]
    fn gain_score_uses_signal_targets_and_midpoints() {
        let mut s = Search::at_depth(None, Depth::Three);
        s.codes[0] = 7;
        s.groups[0] = vec![(1, vec![(0, 0)]), (7, vec![(1, 0)])];
        let score = |v| {
            let m = frame([[v; 3], [251; 3]].into_iter());
            let Evaluation::Valid(result) = s.score(&m, 0).unwrap() else { panic!() };
            result
        };
        assert!(score(36).error < score(48).error);
        assert_eq!(score(18).miss, 0.);
        assert_eq!(score(53).miss, 0.);
        assert_eq!(score(54).miss, 1.);
        assert!(Depth::Six.white_floor() <= WHITE);
    }

    #[test]
    fn white_area_must_remain_at_the_same_coordinates() {
        let mut positions = Vec::new();
        let start = frame((0..320).map(|x| if x < 100 { [240; 3] } else { [100; 3] }));
        let moved = frame((0..320).map(|x| if x >= 200 { [240; 3] } else { [100; 3] }));
        assert_eq!(
            Search::white_sample(&start, &mut positions).unwrap(),
            [240; 3]
        );
        assert!(Search::white_sample(&moved, &mut positions).is_err());
        let disjoint = frame((0..320).map(|x| if x < 100 { [240, 0, 0] } else { [0, 240, 240] }));
        assert!(Search::white_sample(&disjoint, &mut Vec::new()).is_err());
    }

    #[test]
    fn verification_retries_only_the_unstable_channel_and_stops_on_persistent_clipping() {
        let mut s = Search::at_depth(None, Depth::Three);
        let mut g = Gains {
            coarse: [9; 3],
            fine: [19; 3],
        };
        let image = |red: u8| {
            frame((0..640).map(|x| {
                let k = x % 8;
                if k == 7 {
                    [red, 251, 251]
                } else {
                    [k as u8 * 36; 3]
                }
            }))
        };
        s.reference(&image(251)).unwrap();
        s.phase = Phase::Verify;
        for choices in &mut s.candidates {
            *choices = (19..=23)
                .map(|fine| Candidate {
                    fine,
                    rank: 10.,
                    cost: 10.,
                })
                .collect();
        }
        let message = s.step(&mut g, &image(247)).unwrap();
        assert!(message.contains("Rの再測定") && message.contains("247"));
        assert_eq!(g.fine, [20, 19, 19]);
        assert!(!s.preview());
        for _ in 0..2 {
            s.step(&mut g, &image(255)).unwrap();
        }
        assert!(s.step(&mut g, &image(255)).unwrap_err().contains("255"));
        assert!(!s.preview());
        assert_eq!(s.retries, 3);
    }

    #[test]
    fn three_bit_rejects_missing_white_or_insufficient_intermediate_levels() {
        for blue in [[0, 1, 2, 3, 4, 5, 6, 6], [0, 0, 0, 0, 0, 0, 2, 7]] {
            let m = frame((0..640).map(|i| {
                let k = i % 8;
                [k as u8 * 32, k as u8 * 32, blue[k] * 32]
            }));
            let mut s = Search::at_depth(None, Depth::Three);
            assert!(s.reference(&m).is_err());
        }
    }

    #[test]
    fn three_bit_game_with_four_nonblack_blue_peaks() {
        // Same peak counts and spacing as the report. No blue near-white.
        for blue in [[1, 2, 3, 7], [1, 2, 4, 7], [4, 5, 6, 7]] {
            let mut s = Search::at_depth(None, Depth::Three);
            let mut g = Gains {
                coarse: [8; 3],
                fine: [0; 3],
            };
            for _ in 0..36 {
                let m = frame((0..600).map(|x| {
                    let k = if x < 120 {
                        [7; 3]
                    } else if x < 240 {
                        [0; 3]
                    } else {
                        [[1, 2, 3, 4, 6][x % 5], [1, 2, 5][x % 3], blue[x % 3]]
                    };
                    std::array::from_fn(|c| {
                        let peak = [236., 236., 218.][c];
                        let v = k[c] as f64 / 7. * peak * f64::from(5 + g.coarse[c]) / 13.;
                        (v.min(peak) * (1. + f64::from(g.fine[c]) / 256.)).round() as u8
                    })
                }));
                let result = s
                    .step(&mut g, &m)
                    .unwrap_or_else(|e| panic!("B {blue:?}: {e}"));
                if s.preview() {
                    assert!(result.contains("B") && result.contains("4/4"));
                    break;
                }
            }
            assert!(s.preview());
        }
    }

    #[test]
    fn calibrates_each_depth_and_four_blue_levels() {
        for (depth, blue) in [
            (Depth::Three, 7),
            (Depth::Three, 3),
            (Depth::Four, 15),
            (Depth::Five, 31),
            (Depth::Six, 63),
        ] {
            let mut search = Search::at_depth(None, depth);
            let mut g = Gains {
                coarse: [8; 3],
                fine: [20; 3],
            };
            for _ in 0..36 {
                let m = frame((0..(depth.max_code() + 1) * 24).map(|x| {
                    std::array::from_fn(|c| {
                        let last = if c == 2 { blue } else { depth.max_code() };
                        let code = (x / 24) * (last + 1) / (depth.max_code() + 1);
                        let raw = code as f64 / last as f64 * 18. * f64::from(5 + g.coarse[c]);
                        (raw.min(242.) * (1. + f64::from(g.fine[c]) / 256.)).round() as u8
                    })
                }));
                search
                    .step(&mut g, &m)
                    .unwrap_or_else(|e| panic!("{depth:?} {blue} {g:?} {e}"));
                if search.preview() {
                    break;
                }
            }
            assert!(search.preview());
            assert_eq!(search.codes[2], blue);
        }
    }
    #[test]
    fn finds_independent_plateaus_and_rechecks_without_white_marker() {
        for point in [None, Some([620, 0])] {
            let mut search = Search::new(point);
            let mut g = Gains::default();
            for _ in 0..35 {
                let m = frame((0..640).map(|x| {
                    std::array::from_fn(|c| {
                        let raw =
                            (x / 20) as f64 / 31. * [16., 18., 20.][c] * f64::from(5 + g.coarse[c]);
                        (raw.min(232.) * (1. + f64::from(g.fine[c]) / 256.)).round() as u8
                    })
                }));
                search.step(&mut g, &m).unwrap();
                if search.preview() {
                    break;
                }
            }
            assert!(search.preview());
            assert_eq!(g.coarse, [9, 7, 6]);
        }
    }
    #[test]
    fn rejects_missing_shades_and_wrong_marker() {
        let m = frame((0..640).map(|_| [221; 3]));
        assert!(Search::default().reference(&m).is_err());
        let m = frame((0..640).map(|x| [(x / 20 * 7) as u8; 3]));
        assert!(Search::new(Some([100, 0])).reference(&m).is_err());
    }

    #[test]
    fn incomplete_red_recognizes_missing_levels() {
        let r = [
            7, 24, 40, 56, 73, 89, 105, 121, 138, 154, 169, 185, 201, 217,
        ];
        let m = frame((0..640).map(|i| [r[i % 14], (i % 32 * 8) as u8, (i % 32 * 8) as u8]));
        let mut g = Gains {
            coarse: [8; 3],
            fine: [36, 34, 34],
        };
        let original = g;
        for mut s in [Search::default(), Search::new(Some([639, 0]))] {
            assert!(s.step(&mut g, &m).unwrap_err().contains("27/31"));
            assert_eq!(g.coarse, original.coarse);
            assert_eq!(g.fine, original.fine);
        }
        let mut search = Search::experiment();
        let msg = search.step(&mut g, &m).unwrap();
        assert!(msg.contains("一段おき"));
        assert_eq!(search.missing, Some((0, 27)));
    }

    #[test]
    fn extrapolates_one_channel_and_rejects_two() {
        // Independent of channel order. The brightest available color is
        // (27,31,31) up to permutation. Full scale is never sent on one channel.
        for missing in 0..3 {
            let mut s = Search::experiment();
            let mut g = Gains {
                coarse: [7; 3],
                fine: [32; 3],
            };
            for _ in 0..36 {
                let m = frame((0..640).map(|x| {
                    std::array::from_fn(|c| {
                        let k = if c == missing {
                            ((x / 20).min(27) | 1) as f64
                        } else {
                            (x / 20) as f64
                        };
                        let raw = k / 31. * 17. * f64::from(5 + g.coarse[c]);
                        (raw.min(232.) * (1. + f64::from(g.fine[c]) / 256.)).round() as u8
                    })
                }));
                let message = s.step(&mut g, &m).unwrap();
                if s.preview() {
                    assert!(message.contains("27/31"));
                    break;
                }
            }
            assert!(s.preview());
            assert_eq!(g.coarse, [8; 3]);
            assert_eq!(s.missing, Some((missing, 27)));
        }
        let m = frame((0..640).map(|x| {
            let k = (x / 20) as u8;
            [k.min(27) * 8, k.min(28) * 8, k * 8]
        }));
        assert!(
            Search::experiment()
                .step(&mut Gains::default(), &m)
                .is_err()
        );
    }
    #[test]
    fn separate_rgb_maxima_are_not_white() {
        let m = frame((0..640).map(|x| {
            let v = (x / 20) as u8;
            [v * 8, (31 - v) * 8, v * 8]
        }));
        let mut g = Gains {
            coarse: [7; 3],
            fine: [22; 3],
        };
        assert!(
            Search::default()
                .step(&mut g, &m)
                .unwrap_err()
                .contains("同時")
        );
        assert_eq!(g.coarse, [7; 3]);
    }
    #[test]
    fn reject_transients_and_left_edge() {
        let mut m = Measurement::default();
        m.calibration = true;
        for frame in 0..10 {
            let mut pixels = [120u8; 60];
            pixels[0] = 60;
            if frame % 2 == 0 {
                pixels[36] = 140
            }
            m.feed(&crate::protocol::Line {
                frame,
                seq: 0,
                line: 0,
                offset_px: 0,
                count_px: 20,
                pixfmt: 0,
                mode_id: 1,
                flags: 0,
                timestamp: 0,
                pixels: &pixels,
            });
        }
        let good: Vec<_> = m.flat().collect();
        assert!(good.contains(&(6, 0)));
        assert!(!good.contains(&(4, 0)) && !good.contains(&(12, 0)) && !good.contains(&(18, 0)));
        let mut flicker = frame((0..10).map(|_| [30; 3]));
        for p in flicker.pixels.values_mut() {
            p.values[..4].fill([35; 3]);
        }
        assert_eq!(flicker.flat().count(), 0);
    }
}
