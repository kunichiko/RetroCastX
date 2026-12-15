//! Use the existing scan lock but keep intermediate phases out of stored profiles.
use crate::{AutoMode, AutoPhase, AutoTune, Session, dots, protocol::CFG_KEY_PHASE};
use std::time::{Duration, Instant};

impl Session {
    pub(crate) fn dot_scanning(&self) -> bool {
        matches!(
            self.auto.as_ref().map(|a| &a.phase),
            Some(AutoPhase::Dots(_))
        )
    }

    pub(crate) fn start_dot_scan(&mut self, step: usize) {
        let Some(mac) = self.claimed() else { return };
        if self.auto.is_some() || self.gain_run.is_some() || !matches!(step, 2 | 4) {
            return;
        }
        let scan = dots::Scan::new(self.tune_phase, mac, self.dot_pll(), step);
        self.auto_done = None;
        self.auto = Some(AutoTune {
            mode: AutoMode::PhaseOnly,
            phase: AutoPhase::Dots(scan),
            wait_until: Instant::now() + Duration::from_millis(300),
            base_n: 0,
            note: format!("{step}倍復元　位相 1/32"),
            worst: 0.,
            attempt: 0,
            over: step as u32,
            report: String::new(),
        });
        self.send_cfg(CFG_KEY_PHASE, 0);
    }
    pub(crate) fn cancel_scan(&mut self) {
        if let Some(AutoTune {
            phase: AutoPhase::Dots(scan),
            ..
        }) = self.auto.take()
            && self.claimed() == Some(scan.board)
            && self.dot_pll() == scan.pll
        {
            self.tune_phase = scan.original;
            self.send_cfg(CFG_KEY_PHASE, scan.original as u32);
        }
        self.auto_done = Some("中止しました".into());
    }
    pub(crate) fn step_dot_scan(&mut self) {
        let board = self.claimed();
        let pll = self.dot_pll();
        let a = self.auto.as_mut().unwrap();
        let AutoPhase::Dots(scan) = &mut a.phase else {
            return;
        };
        let now = Instant::now();
        if board != Some(scan.board)
            || pll != scan.pll
            || now > a.wait_until + Duration::from_secs(3)
        {
            self.cancel_scan();
            self.auto_done =
                Some("復元スキャン中止。入力、同期、映像の細部を確認してください。".into());
            return;
        }
        if now < a.wait_until {
            return;
        }
        let Some(frame) = self.shared.latest_frame() else {
            return;
        };
        if scan.last == Some(frame.frame_idx) || frame.width != pll as usize {
            return;
        }
        let Some(scores) = frame.dot_scores else {
            return;
        };
        if self.shared.config_state.lock().unwrap().get(&CFG_KEY_PHASE)
            != Some(&(scan.phase as u32))
        {
            return;
        }
        if scores.detect(frame.width) != Some(scan.step) {
            return;
        }
        scan.last = Some(frame.frame_idx);
        let step = scan.step;
        if let Some((phase, pos)) = scan.push(scores) {
            self.auto = None;
            self.tune_phase = phase;
            self.send_cfg(CFG_KEY_PHASE, phase as u32);
            self.auto_done = Some(format!(
                "復元スキャン完了　{step}倍・位相 {phase}・採用位置 {pos}"
            ));
        } else if scan.waiting() {
            let phase = scan.phase;
            a.note = format!("{step}倍復元　位相 {}/32", phase + 1);
            a.wait_until = now + Duration::from_millis(200);
            self.send_cfg(CFG_KEY_PHASE, phase as u32);
        }
    }
}
