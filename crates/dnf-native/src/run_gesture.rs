//! Shared DNF double-tap timing. Each driver confirms its own keyboard samples.
use std::time::{Duration, Instant};

pub const RUN_PRELUDE_LIMIT: Duration = Duration::from_millis(260);
const RUN_FIRST_HOLD: Duration = Duration::from_millis(65);
const RUN_RELEASE_GAP: Duration = Duration::from_millis(95);
const RUN_MAX_EDGE_SPACING: Duration = Duration::from_millis(215);

#[derive(Clone, Copy, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunEdges {
    frame: u32,
    first_down_frame: Option<u32>,
    up_frame: Option<u32>,
    second_down_frame: Option<u32>,
    first_hold_ms: Option<u64>,
    release_gap_ms: Option<u64>,
    #[serde(skip)]
    first_at: Option<Instant>,
    #[serde(skip)]
    up_at: Option<Instant>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RunFrame {
    Wait,
    FirstDown,
    KeepFirstDown,
    Up,
    Sustain,
}

impl RunEdges {
    pub fn advance(
        &mut self,
        now: Instant,
        copied: bool,
        previous_down: bool,
        eligible: bool,
        is_down: bool,
        secondary_eligible: bool,
    ) -> RunFrame {
        if self.second_down_frame.is_some() {
            return if eligible && secondary_eligible {
                RunFrame::Sustain
            } else {
                RunFrame::Wait
            };
        }
        if copied {
            self.frame = self.frame.saturating_add(1);
        }
        if !eligible {
            return RunFrame::Wait;
        }
        match (self.first_at, self.up_at) {
            (None, _) if copied && !previous_down && !is_down && secondary_eligible => {
                self.first_at = Some(now);
                self.first_down_frame = Some(self.frame);
                RunFrame::FirstDown
            }
            (Some(first), None) if now.duration_since(first) < RUN_FIRST_HOLD => {
                RunFrame::KeepFirstDown
            }
            (Some(_), None) if copied && previous_down => RunFrame::Up,
            (Some(first), Some(up))
                if copied
                    && !previous_down
                    && !is_down
                    && secondary_eligible
                    && now.duration_since(up) >= RUN_RELEASE_GAP
                    && now.duration_since(first) <= RUN_MAX_EDGE_SPACING =>
            {
                self.second_down_frame = Some(self.frame);
                self.release_gap_ms = u64::try_from(now.duration_since(up).as_millis()).ok();
                RunFrame::Sustain
            }
            _ => RunFrame::Wait,
        }
    }

    pub fn record_up(&mut self, now: Instant) {
        self.up_frame = Some(self.frame);
        self.up_at = Some(now);
        self.first_hold_ms = self
            .first_at
            .and_then(|first| u64::try_from(now.duration_since(first).as_millis()).ok());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_tap_requires_an_observed_native_up_frame_before_sustained_down() {
        let at = Instant::now();
        let time = |ms| at + Duration::from_millis(ms);
        let mut run = RunEdges::default();
        assert!(matches!(
            run.advance(time(0), false, false, true, false, true),
            RunFrame::Wait
        ));
        assert!(matches!(
            run.advance(time(1), true, false, true, false, true),
            RunFrame::FirstDown
        ));
        assert!(matches!(
            run.advance(time(18), true, true, true, true, true),
            RunFrame::KeepFirstDown
        ));
        assert!(matches!(
            run.advance(time(65), false, true, true, true, true),
            RunFrame::KeepFirstDown
        ));
        assert!(matches!(
            run.advance(time(66), true, true, true, true, true),
            RunFrame::Up
        ));
        run.record_up(time(66));
        assert!(matches!(
            run.advance(time(160), true, false, true, false, true),
            RunFrame::Wait
        ));
        assert!(matches!(
            run.advance(time(161), true, true, true, false, true),
            RunFrame::Wait
        ));
        let mut late = run;
        assert!(matches!(
            late.advance(time(217), true, false, true, false, true),
            RunFrame::Wait
        ));
        assert!(late.second_down_frame.is_none());
        assert!(matches!(
            run.advance(time(161), true, false, true, false, true),
            RunFrame::Sustain
        ));
        assert_eq!(run.first_hold_ms, Some(65));
        assert_eq!(run.release_gap_ms, Some(95));
    }
}
