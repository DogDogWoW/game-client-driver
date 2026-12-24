//! Bounded state samples gathered at native key publication. The driver owns
//! actor identity, coordinate providers and memory reads.
/// A confirmed inactive effect has no duration. Unreadable data must not be
/// collapsed into a false state or a zero reduction.
#[derive(Clone, Copy)]
pub struct HeldGuard {
    pub active: Option<bool>,
    pub duration_ms: Option<u32>,
    pub reduction: Option<[f32; 2]>,
}

#[derive(Clone, Copy)]
pub struct HeldActionSamples {
    data: [[u32; 2]; 64],
    poses: [Option<(Option<u32>, [f32; 3])>; 64],
    guards: [Option<HeldGuard>; 64],
    guard_hp: [Option<crate::Vital>; 64],
    pub air_before: Option<([f32; 2], Option<bool>)>,
    guard_seen: bool,
    len: usize,
}

impl Default for HeldActionSamples {
    fn default() -> Self {
        Self {
            data: [[0; 2]; 64],
            poses: [None; 64],
            guards: [None; 64],
            guard_hp: [None; 64],
            air_before: None,
            guard_seen: false,
            len: 0,
        }
    }
}

impl HeldActionSamples {
    /// One sample every 32 ms covers the full supported 2 s hold without allocation.
    pub fn observe(&mut self, elapsed: std::time::Duration, sample: impl FnOnce() -> Option<u32>) {
        self.observe_pose(elapsed, sample, |_| None);
    }

    pub fn observe_pose(
        &mut self,
        elapsed: std::time::Duration,
        sample: impl FnOnce() -> Option<u32>,
        pose: impl FnOnce(u32) -> Option<(Option<u32>, [f32; 3])>,
    ) {
        self.observe_combat(elapsed, sample, pose, |_| None);
    }

    pub fn observe_combat(
        &mut self,
        elapsed: std::time::Duration,
        sample: impl FnOnce() -> Option<u32>,
        pose: impl FnOnce(u32) -> Option<(Option<u32>, [f32; 3])>,
        guard: impl FnOnce(u32) -> Option<HeldGuard>,
    ) {
        self.observe_guard_hp(elapsed, sample, pose, guard, || None);
    }

    pub fn observe_guard_hp(
        &mut self,
        elapsed: std::time::Duration,
        sample: impl FnOnce() -> Option<u32>,
        pose: impl FnOnce(u32) -> Option<(Option<u32>, [f32; 3])>,
        guard: impl FnOnce(u32) -> Option<HeldGuard>,
        hp: impl FnOnce() -> Option<crate::Vital>,
    ) {
        let Ok(ms) = u32::try_from(elapsed.as_millis()) else {
            return;
        };
        if self.len == self.data.len()
            || self
                .samples()
                .last()
                .is_some_and(|last| ms.saturating_sub(last[0]) < 32)
        {
            return;
        }
        if let Some(state) = sample() {
            self.data[self.len] = [ms, state];
            self.poses[self.len] = pose(state);
            if self.poses[self.len].is_some() {
                self.guards[self.len] = guard(state);
            }
            // Once a held 111 has been identified, keep its HP timeline through interruption.
            self.guard_seen |= state == 139 && self.guards[self.len].is_some();
            if self.guard_seen {
                self.guard_hp[self.len] = hp();
            }
            self.len += 1;
        }
    }

    pub fn append_to(&self, detail: &mut serde_json::Value) {
        if let Some(([z, vz], spent)) = self.air_before {
            detail["airBefore"] = serde_json::json!({"state":6,"z":z,"vz":vz,"jumpSpent":spent});
        }
        if self.len == 0 {
            return;
        }
        detail["heldActionSamples"] = serde_json::json!(self.samples());
        let rows: Vec<_> = self
            .samples()
            .iter()
            .zip(&self.poses)
            .filter_map(|(&[ms, state], &pose)| {
                let (phase, [x, y, z]) = pose?;
                Some((ms, state, phase, x, y, z))
            })
            .collect();
        if !rows.is_empty() {
            detail["heldMovementSamples"] = serde_json::json!(rows);
        }
        if self.guard_seen {
            let health: Vec<_> = self
                .samples()
                .iter()
                .zip(&self.guard_hp)
                .filter_map(|(&[ms, state], &vital)| {
                    let hp = vital?;
                    Some((ms, state, hp.current, hp.max))
                })
                .collect();
            if !health.is_empty() {
                detail["heldHpSamples"] = serde_json::json!(health);
            }
        }
        let guards: Vec<_> = self
            .samples()
            .iter()
            .zip(&self.guards)
            .filter_map(|(&[ms, _], &guard)| {
                let row = guard?;
                Some((
                    ms,
                    row.active,
                    row.reduction.map(|r| r[0]),
                    row.reduction.map(|r| r[1]),
                    row.duration_ms,
                ))
            })
            .collect();
        if !guards.is_empty() {
            detail["heldGuardSamples"] = serde_json::json!(guards);
        }
    }

    pub fn samples(&self) -> &[[u32; 2]] {
        &self.data[..self.len]
    }
}

#[test]
fn held_action_samples_keep_first_air_snapshot_independent_of_held_rows() {
    let mut samples = HeldActionSamples::default();
    let mut detail = serde_json::json!({});
    samples.append_to(&mut detail);
    assert!(detail.get("airBefore").is_none());
    samples.air_before = Some(([142.0, -8.0], None));
    samples.append_to(&mut detail);
    assert_eq!(
        detail["airBefore"],
        serde_json::json!({"state":6,"z":142.0,"vz":-8.0,"jumpSpent":null})
    );
    assert!(detail.get("heldMovementSamples").is_none());
}

#[test]
fn held_action_samples_follow_guard_hp_after_interruption() {
    let mut samples = HeldActionSamples::default();
    for (ms, state, current) in [(0, 0, 100), (32, 139, 100), (64, 4, 90)] {
        samples.observe_guard_hp(
            std::time::Duration::from_millis(ms),
            || Some(state),
            |_| Some((None, [0.; 3])),
            |state| {
                (state == 139).then_some(HeldGuard {
                    active: Some(true),
                    duration_ms: None,
                    reduction: None,
                })
            },
            || {
                assert_ne!(ms, 0);
                Some(crate::Vital { current, max: 100 })
            },
        );
    }
    let mut detail = serde_json::json!({});
    samples.append_to(&mut detail);
    assert_eq!(
        detail["heldHpSamples"],
        serde_json::json!([[32, 139, 100, 100], [64, 4, 90, 100]])
    );
}

#[test]
fn held_action_samples_preserve_guard_timing_and_unknowns() {
    use std::time::Duration;
    let mut samples = HeldActionSamples::default();
    for (ms, active, duration_ms) in [
        (32, Some(true), Some(300)),
        (64, None, None),
        (352, Some(false), None),
    ] {
        samples.observe_combat(
            Duration::from_millis(ms),
            || Some(139),
            |_| Some((Some(0), [0.; 3])),
            |_| {
                Some(HeldGuard {
                    active,
                    duration_ms,
                    reduction: active.map(|_| [0.25, 0.5]),
                })
            },
        );
    }
    samples.observe_combat(
        Duration::from_millis(354),
        || unreachable!(),
        |_| unreachable!(),
        |_| unreachable!(),
    );
    samples.observe_combat(
        Duration::from_millis(400),
        || Some(139),
        |_| None,
        |_| unreachable!(),
    );
    let mut detail = serde_json::json!({});
    samples.append_to(&mut detail);
    assert_eq!(
        detail["heldGuardSamples"],
        serde_json::json!([
            [32, true, 0.25, 0.5, 300],
            [64, null, null, null, null],
            [352, false, 0.25, 0.5, null]
        ])
    );
}

#[test]
fn held_action_samples_keep_positions_on_the_same_tick_as_their_state() {
    use serde_json::json;
    use std::time::Duration;
    let mut samples = HeldActionSamples::default();
    samples.observe_pose(
        Duration::ZERO,
        || Some(142),
        |_| Some((Some(1), [624.5, 250., 0.])),
    );
    samples.observe_pose(Duration::from_millis(32), || Some(142), |_| None);
    samples.observe_pose(
        Duration::from_millis(64),
        || Some(0),
        |_| Some((None, [778., 250., 0.])),
    );
    let mut detail = json!({});
    samples.append_to(&mut detail);
    assert_eq!(
        detail["heldActionSamples"],
        json!([[0, 142], [32, 142], [64, 0]])
    );
    assert_eq!(
        detail["heldMovementSamples"],
        json!([
            [0, 142, 1, 624.5, 250.0, 0.0],
            [64, 0, null, 778.0, 250.0, 0.0]
        ])
    );
}

#[test]
fn held_action_samples_preserve_zero_skip_missing_and_bound_poll_frequency() {
    use std::time::Duration;
    let mut samples = HeldActionSamples::default();
    samples.observe(Duration::ZERO, || Some(0));
    samples.observe(Duration::from_millis(31), || unreachable!());
    samples.observe(Duration::from_millis(32), || None);
    samples.observe(Duration::from_millis(33), || Some(139));
    assert_eq!(samples.samples(), [[0, 0], [33, 139]]);
    for t in 34..3000 {
        samples.observe(Duration::from_millis(t), || Some(139));
    }
    assert_eq!(samples.samples().len(), 64);
    assert_eq!(samples.samples().last(), Some(&[2017, 139]));
}
