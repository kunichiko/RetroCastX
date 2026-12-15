//! RGB888 white-point search with matched highlight samples across the received picture.
use crate::gain_calib::Gains;
use crate::protocol as p;

use std::collections::HashMap;
const FRAMES: usize = 9;
// Below this point the sweep is still looking for the white range. Do not
// let a weak low-exposure reference lock the search at minimum gain.
const HIGHLIGHT_FLOOR: u8 = 210;

#[derive(Default)]
struct FlatPixel {
    sum: [u32; 3],
    count: u16,
    flat_count: u16,
    last: Option<u16>,
}

impl FlatPixel {
    fn mean(&self) -> [u8; 3] {
        self.sum
            .map(|v| ((v + u32::from(self.count) / 2) / u32::from(self.count)) as u8)
    }
}

pub struct Samples {
    point: Option<[usize; 2]>,
    values: Vec<[u8; 3]>,
    last: Option<u16>,
    pub(super) flat: FlatScreen,
}

#[derive(Default)]
pub(super) struct FlatScreen(HashMap<(usize, u16), FlatPixel>);

impl Samples {
    pub fn new(point: impl Into<Option<[usize; 2]>>) -> Self {
        Self {
            point: point.into(),
            values: Vec::new(),
            last: None,
            flat: FlatScreen::default(),
        }
    }

    pub fn feed(&mut self, line: &p::Line<'_>) {
        let off = usize::from(line.offset_px);
        if let Some(point) = self.point
            && point[1] == usize::from(line.line)
            && self
                .last
                .is_none_or(|f| matches!(line.frame.wrapping_sub(f), 1..=0x7fff))
        {
            if let Some(x) = point[0].checked_sub(off) {
                if let Some(px) = line.pixels.get(x * 3..x * 3 + 3) {
                    self.values.push([px[0], px[1], px[2]]);
                    self.last = Some(line.frame);
                }
            }
        }
        // Sample both field parities on an absolute grid so packet boundaries and
        // changing black margins do not move the sample between gain settings.
        if line.line % 8 > 1 {
            return;
        }
        let first = off.next_multiple_of(8) - off;
        let pixels = line.pixels;
        for x in (first..pixels.len() / 3).step_by(8) {
            let center = &pixels[x * 3..x * 3 + 3];
            // Select flat regions only when building a reference. Later exposures
            // must still measure their centers when contrast or packet boundaries change.
            let flat = x > 0
                && x + 1 < pixels.len() / 3
                && (0..3).all(|c| {
                    center[c].abs_diff(pixels[(x - 1) * 3 + c]) <= 4
                        && center[c].abs_diff(pixels[(x + 1) * 3 + c]) <= 4
                });
            let p = self.flat.0.entry((off + x, line.line)).or_default();
            if p.last == Some(line.frame) || p.count >= FRAMES as u16 {
                continue;
            }
            p.last = Some(line.frame);
            p.count += 1;
            p.flat_count += u16::from(flat);
            for c in 0..3 {
                p.sum[c] += u32::from(center[c]);
            }
        }
    }
    pub fn automatic(&self) -> bool {
        self.point.is_none()
    }
    pub fn ready(&self) -> bool {
        self.values.len() >= FRAMES
    }
    pub fn white(&self) -> Result<[u8; 3], &'static str> {
        let mut result = [0; 3];
        for c in 0..3 {
            let mut v: Vec<_> = self.values.iter().map(|px| px[c]).collect();
            v.sort_unstable();
            if v.len() != FRAMES || v[FRAMES - 2] - v[1] > 4 {
                return Err("白の測定値が安定しません。静止した白の内側を指定してください");
            }
            result[c] = v[FRAMES / 2];
        }
        Ok(result)
    }
}

struct Reference {
    pixels: HashMap<(usize, u16), [u8; 3]>,
    white: [u8; 3],
    // Reference-code pairs that have collapsed at any tested gain.
    collapsed: [std::collections::BTreeSet<(usize, usize)>; 3],
}

impl FlatScreen {
    fn reference(&self, white: [u8; 3]) -> Reference {
        Reference {
            pixels: self
                .0
                .iter()
                .filter(|(_, p)| p.flat_count >= 3 && 3 * p.flat_count >= 2 * p.count)
                .map(|(k, p)| (*k, p.mean()))
                .collect(),
            white,
            collapsed: Default::default(),
        }
    }

    fn merged(
        &self,
        reference: &mut Reference,
        verify: bool,
    ) -> Result<([bool; 3], usize), String> {
        let mut bins: [Vec<Vec<u8>>; 3] = std::array::from_fn(|_| vec![Vec::new(); 256]);
        let mut matched = 0;
        for (key, old) in &reference.pixels {
            if let Some(p) = self.0.get(key).filter(|p| p.count >= 3) {
                let now = p.mean();
                matched += 1;
                for c in 0..3 {
                    bins[c][usize::from(old[c])].push(now[c]);
                }
            }
        }
        if matched < 32 || matched * 2 < reference.pixels.len() {
            return Err("同じ位置の平坦な画素を十分に比較できません".into());
        }
        let mut lost = [false; 3];
        for (c, channel) in bins.iter_mut().enumerate() {
            let mut medians = [None; 256];
            // Select highlights in the reference exposure. They must remain
            // distinguishable even if their new plateau is well below 255.
            let floor = usize::from(reference.white[c]) * 2 / 3;
            for (code, values) in channel.iter_mut().enumerate().skip(floor) {
                if values.len() < 4 {
                    continue;
                }
                let mid = values.len() / 2;
                let v = *values.select_nth_unstable(mid).1;
                medians[code] = Some(v);
            }
            // Reducing gain naturally compresses all code distances. Clipping
            // is a collapse at the measured ceiling, not a one-code midtone gap.
            let ceiling = medians.iter().flatten().copied().max().unwrap_or(0);
            for (code, &value) in medians.iter().enumerate().skip(floor) {
                let Some(v) = value else { continue };
                if v.saturating_add(2) < ceiling {
                    continue;
                }
                for (low, prev) in medians[..code.saturating_sub(3)].iter().enumerate() {
                    // Require a gap of at least 3 expected codes at this exposure.
                    if (code - low) * usize::from(v) < 3 * code {
                        continue;
                    }
                    if prev.is_some_and(|p: u8| p.abs_diff(v) < 2) {
                        reference.collapsed[c].insert((low, code));
                        lost[c] = true;
                    }
                }
            }
            if verify {
                for &(lo, hi) in &reference.collapsed[c] {
                    let (Some(a), Some(b)) = (medians[lo], medians[hi]) else {
                        return Err(format!(
                            "{}の元の階調 {} と {} の再確認に必要な各4点が揃いません（受信 {}点・{}点）",
                            ["R", "G", "B"][c],
                            lo,
                            hi,
                            channel[lo].len(),
                            channel[hi].len()
                        ));
                    };
                    lost[c] |= b.saturating_add(2) >= ceiling
                        && (hi - lo) * usize::from(b) >= 3 * hi
                        && b.abs_diff(a) < 2;
                }
            }
        }
        Ok((lost, matched))
    }
}

#[derive(PartialEq)]
enum Phase {
    Original,
    Probe(Gains),
    Recheck(Gains),
    Minimum,
    Coarse,
    Fine,
    Verify,
    Preview,
}

pub struct Search {
    pub point: Option<[usize; 2]>,
    pub positions: Vec<(usize, u16)>,
    pub protect: bool,
    phase: Phase,
    references: Vec<Reference>,
    pub compared: usize,
    limited: [bool; 3],
    backoffs: u8,
    coarse_done: [bool; 3],
    previous_white: [u8; 3],
    minimum_white: [u8; 3],
    lo: [i16; 3],
    hi: [i16; 3],
}
impl Search {
    pub fn new(point: impl Into<Option<[usize; 2]>>) -> Self {
        Self {
            point: point.into(),
            positions: Vec::new(),
            protect: false,
            phase: Phase::Original,
            references: Vec::new(),
            compared: 0,
            limited: [false; 3],
            backoffs: 0,
            coarse_done: [false; 3],
            previous_white: [0; 3],
            minimum_white: [0; 3],
            lo: [0; 3],
            hi: [16; 3],
        }
    }
    pub fn preview(&self) -> bool {
        self.phase == Phase::Preview
    }
    pub fn highlight_limited(&self) -> bool {
        self.limited.contains(&true)
    }

    pub(super) fn step(
        &mut self,
        mut gains: Gains,
        a: [u8; 3],
        screen: &FlatScreen,
    ) -> Result<Gains, String> {
        let mut merged = [false; 3];
        if matches!(
            self.phase,
            Phase::Original | Phase::Minimum | Phase::Probe(_)
        ) {
            let reference = screen.reference(a);
            if reference.pixels.len() < 32 {
                return Err("全画面の平坦な画素が不足しています".into());
            }
            self.references.push(reference);
        } else {
            self.compared = usize::MAX;
            for reference in &mut self.references {
                let (lost, count) =
                    screen.merged(reference, matches!(self.phase, Phase::Verify))?;
                self.compared = self.compared.min(count);
                for c in 0..3 {
                    merged[c] |= lost[c];
                }
            }
        }
        match self.phase {
            Phase::Original => {
                if self.protect
                    && a.iter().all(|v| (250..=253).contains(v))
                    && gains.coarse.iter().all(|&n| n >= 1)
                {
                    self.phase = Phase::Probe(gains);
                    gains.coarse = gains.coarse.map(|n| n - 1);
                    gains.fine = gains.fine.map(|n| n.saturating_sub(36));
                    return Ok(gains);
                }
                self.phase = Phase::Minimum;
                return Ok(Gains::default());
            }
            Phase::Probe(initial) => {
                self.phase = Phase::Recheck(gains);
                return Ok(initial);
            }
            Phase::Recheck(probe) => {
                // The lower coarse gain should have reduced the white level
                // proportionally. A plateau below 255 can also indicate clipping.
                let lower = self.references[1].white;
                let linear = (0..3).all(|c| {
                    let product =
                        |g: Gains| f64::from(5 + g.coarse[c]) * (256. + f64::from(g.fine[c]));
                    let expected = f64::from(a[c]) * product(probe) / product(gains);
                    (f64::from(lower[c]) - expected).abs() <= 4.
                });
                if linear && !merged.contains(&true) && a.iter().all(|v| (250..=253).contains(v)) {
                    self.phase = Phase::Preview;
                    return Ok(gains);
                }
                self.references.truncate(1);
                self.phase = Phase::Minimum;
                return Ok(Gains::default());
            }
            Phase::Minimum => {
                if a.contains(&255) {
                    return Err("最小ゲインでも白が飽和しています".into());
                }
                self.phase = Phase::Coarse;
                self.minimum_white = a;
                self.previous_white = a;
                gains.coarse = [1; 3];
            }
            Phase::Coarse => {
                for c in 0..3 {
                    if self.coarse_done[c] {
                        continue;
                    }
                    // A coarse step increases nominal gain by 0.1 (from 0.5
                    // at minimum). Reject steps delivering under half that rise.
                    let minimum_rise = (self.minimum_white[c] / 10).max(2);
                    if (merged[c] && a[c] >= HIGHLIGHT_FLOOR)
                        || a[c] >= 252
                        || a[c].saturating_sub(self.previous_white[c]) < minimum_rise
                    {
                        gains.coarse[c] -= 1;
                        self.coarse_done[c] = true;
                    } else if gains.coarse[c] == 15 {
                        self.coarse_done[c] = true;
                    } else {
                        self.previous_white[c] = a[c];
                        gains.coarse[c] += 1;
                    }
                }
                if self.coarse_done.iter().all(|done| *done) {
                    self.phase = Phase::Fine;
                    self.lo = [-1; 3];
                    self.hi = [256; 3];
                    gains.fine = [127; 3];
                }
            }
            Phase::Fine => {
                for c in 0..3 {
                    if self.hi[c] - self.lo[c] > 1 {
                        if a[c] >= (if self.protect { 253 } else { 255 })
                            || (merged[c] && a[c] >= HIGHLIGHT_FLOOR)
                        {
                            self.hi[c] = i16::from(gains.fine[c]);
                            self.limited[c] = merged[c];
                        } else {
                            self.lo[c] = i16::from(gains.fine[c]);
                        }
                    }
                    gains.fine[c] = ((self.lo[c] + self.hi[c]) / 2).clamp(0, 255) as u8;
                }
                if (0..3).all(|c| self.hi[c] - self.lo[c] <= 1) {
                    gains.fine = self.hi.map(|v| v.min(255) as u8);
                    self.phase = Phase::Verify;
                }
            }
            Phase::Verify => {
                if self.protect && a.iter().any(|&v| v < HIGHLIGHT_FLOOR) {
                    return Err(format!(
                        "白の明るさが不足しています（最終候補 {a:?}、目標250～253）"
                    ));
                }
                let over = a.map(|v| self.protect && v > 253);
                if merged.contains(&true) || over.contains(&true) {
                    for c in 0..3 {
                        if merged[c] || over[c] {
                            if gains.fine[c] == 0 || self.backoffs >= 8 {
                                return Err(
                                    "白の目標範囲と明部の階調を両立できる設定が見つかりません"
                                        .into(),
                                );
                            }
                            self.limited[c] |= merged[c];
                            gains.fine[c] -= 1;
                        }
                    }
                    self.backoffs += 1;
                } else {
                    if (0..3)
                        .any(|c| a[c] < (if self.protect { 250 } else { 252 }) && !self.limited[c])
                    {
                        return Err("白を目標範囲に合わせられません".into());
                    }
                    self.phase = Phase::Preview;
                }
            }
            Phase::Preview => {}
        }
        Ok(gains)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene(levels: [u8; 3]) -> FlatScreen {
        let mut s = FlatScreen::default();
        for x in 0..96 {
            let v = u32::from(levels[x / 32]);
            s.0.insert(
                (x, 0),
                FlatPixel {
                    sum: [v * 3; 3],
                    count: 3,
                    flat_count: 3,
                    last: None,
                },
            );
        }
        s
    }

    #[test]
    fn lower_exposure_is_not_a_clipping_event() {
        let mut reference = scene([174, 178, 252]).reference([252; 3]);
        // Two bands four codes apart occupy adjacent codes at low gain.
        let reduced = scene([69, 70, 100]);
        assert_eq!(reduced.merged(&mut reference, false).unwrap().0, [false; 3]);
        assert!(reference.collapsed.iter().all(|s| s.is_empty()));
    }

    #[test]
    fn keep_calibrated_gains_after_checking_a_dimmer_reference() {
        let mut s = Search::new(None);
        s.protect = true;
        let initial = Gains {
            coarse: [8; 3],
            fine: [36, 34, 34],
        };
        let orig = scene([174, 244, 252]);
        let probe = s.step(initial, [252; 3], &orig).unwrap();
        assert!(probe.coarse.iter().all(|&v| v < 8));
        let restored = s.step(probe, [205; 3], &scene([141, 198, 205])).unwrap();
        assert_eq!(restored, initial);
        assert!(!s.preview());
        assert_eq!(s.step(restored, [252; 3], &orig).unwrap(), initial);
        assert!(s.preview());
    }

    #[test]
    fn in_range_white_still_checks_hidden_clipping() {
        let mut search = Search::new(None);
        search.protect = true;
        let initial = Gains {
            coarse: [8; 3],
            fine: [36; 3],
        };
        let clipped = scene([174, 252, 252]);
        let probe = search.step(initial, [252; 3], &clipped).unwrap();
        let original = search
            .step(probe, [204; 3], &scene([141, 198, 204]))
            .unwrap();
        assert_eq!(original, initial);
        let next = search.step(original, [252; 3], &clipped).unwrap();
        assert!(!search.preview());
        assert_eq!(next, Gains::default());
    }

    #[test]
    fn even_near_white_lowered_gain_does_not_imply_clipping() {
        let mut baseline = scene([174, 248, 252]).reference([252; 3]);
        assert_eq!(
            scene([69, 99, 100]).merged(&mut baseline, false).unwrap().0,
            [false; 3]
        );
        assert_eq!(
            scene([174, 251, 252])
                .merged(&mut baseline, true)
                .unwrap()
                .0,
            [true; 3]
        );
    }

    #[test]
    fn same_white_area_can_clip_without_collapsing_another_level() {
        let mut baseline = scene([100, 120, 128]).reference([128; 3]);
        assert_eq!(
            scene([200, 245, 255]).merged(&mut baseline, false),
            Ok(([false; 3], 96))
        );
        assert_eq!(
            scene([200, 254, 255]).merged(&mut baseline, false),
            Ok(([true; 3], 96))
        );
        assert_eq!(
            scene([199, 247, 247]).merged(&mut baseline, true),
            Ok(([true; 3], 96))
        );
        assert_eq!(
            scene([199, 240, 247]).merged(&mut baseline, true),
            Ok(([false; 3], 96))
        );
        let mut missing = scene([199, 240, 247]);
        missing.0.retain(|(x, _), _| *x < 64);
        assert!(missing.merged(&mut baseline, true).is_err());
    }

    #[test]
    fn remeasure_fixed_reference_centers_even_when_neighbours_or_fragments_change() {
        let collect = |levels: [u8; 3], jitter: u8, fragmented: bool| {
            let mut samples = Samples::new([8, 8]);
            for frame in 0..9 {
                let mut pixels = vec![0; 8 * 97 * 3];
                for (x, rgb) in pixels.chunks_exact_mut(3).enumerate() {
                    let level = levels[(x / 256).min(2)];
                    rgb.fill(if x % 8 == 1 {
                        level.saturating_sub(jitter)
                    } else {
                        level
                    });
                }
                let chunk = if fragmented { 8 * 3 } else { pixels.len() };
                for (i, part) in pixels.chunks(chunk).enumerate() {
                    samples.feed(&p::Line {
                        frame,
                        seq: 0,
                        line: 8,
                        offset_px: (i * chunk / 3) as u16,
                        count_px: (part.len() / 3) as u16,
                        pixfmt: p::PIXFMT_RGB888,
                        mode_id: 1,
                        flags: 0,
                        timestamp: 0,
                        pixels: part,
                    });
                }
            }
            samples.flat
        };
        let mut reference = collect([100, 120, 128], 2, false).reference([128; 3]);
        assert_eq!(
            collect([198, 247, 247], 8, true)
                .merged(&mut reference, false)
                .unwrap()
                .0,
            [true; 3]
        );
        assert_eq!(
            collect([198, 238, 247], 8, true)
                .merged(&mut reference, true)
                .unwrap()
                .0,
            [false; 3]
        );
        assert_eq!(
            collect([198, 247, 247], 8, true)
                .merged(&mut reference, true)
                .unwrap()
                .0,
            [true; 3]
        );
    }

    #[test]
    fn brighter_patch_limits_gain_before_white_clips() {
        for protect in [false, true] {
            let mut search = Search::new([10, 10]);
            let mut gains = Gains {
                coarse: [12; 3],
                fine: [150; 3],
            };
            let mut white = 0;
            for _ in 0..32 {
                let response = |v: f64| {
                    (v * (0.5 + f64::from(gains.coarse[0]) / 10.)
                        * (1. + f64::from(gains.fine[0]) / 256.))
                        .round() as u8
                };
                white = response(190.);
                let levels = if protect {
                    [160., 200., 224.]
                } else {
                    [160., 177., 190.]
                };
                gains = search
                    .step(gains, [white; 3], &scene(levels.map(response)))
                    .unwrap();
                if search.preview() {
                    break;
                }
            }
            assert!(search.preview());
            if protect {
                assert!(white < 252);
            } else {
                assert_eq!(white, 255);
            }
        }
    }

    #[test]
    fn coarse_plateau_below_full_scale_does_not_drive_gain_to_maximum() {
        let mut search = Search::new([0, 0]);
        let mut gains = Gains::default();
        for _ in 0..40 {
            let sample = |v: f64| {
                ((v * (0.5 + f64::from(gains.coarse[0]) / 10.)).min(232.)
                    * (1. + f64::from(gains.fine[0]) / 256.))
                    .round() as u8
            };
            gains = search
                .step(
                    gains,
                    [sample(199.); 3],
                    &scene([160., 189., 199.].map(sample)),
                )
                .unwrap();
            if search.preview() {
                break;
            }
        }
        assert!(search.preview());
        assert!(gains.coarse.iter().all(|&v| v <= 7));
    }

    #[test]
    fn sample_white_once_per_frame_and_match_flat_positions() {
        let mut samples = Samples::new([18, 8]);
        let px = [231; 96];
        for frame in 0..9 {
            let line = p::Line {
                frame,
                seq: 0,
                line: 8,
                offset_px: 7,
                count_px: 32,
                pixfmt: p::PIXFMT_RGB888,
                mode_id: 1,
                flags: 0,
                timestamp: 0,
                pixels: &px,
            };
            samples.feed(&line);
            samples.feed(&line);
        }
        assert!(samples.ready());
        assert_eq!(samples.white(), Ok([231; 3]));
        assert_eq!(samples.flat.0[&(16, 8)].count, 9);
    }
}
