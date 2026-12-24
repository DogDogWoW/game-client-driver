//! Native holds may block waiting for a window frame. Keep the runtime free
//! for reads and stop requests. One lazy worker per client, never a polling loop.
use super::*;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
        Arc,
    },
    thread,
};

type Work = Box<dyn FnOnce() + Send>;
struct Active {
    stop: Arc<AtomicBool>,
    result: Receiver<DriverResult<ActionOutcome>>,
    epoch: u64,
    visit: Option<u64>,
}

pub(super) struct InputTask {
    worker: thread::JoinHandle<()>,
    jobs: SyncSender<Work>,
    active: Option<Active>,
}

impl InputTask {
    fn new() -> DriverResult<Self> {
        let (jobs, receiver) = mpsc::sync_channel::<Work>(1);
        let worker = thread::Builder::new()
            .name("s9a5-input".into())
            .spawn(move || {
                while let Ok(job) = receiver.recv() {
                    job();
                }
            })
            .map_err(|e| DriverError::new("worker_unavailable", e.to_string()))?;
        Ok(Self {
            worker,
            jobs,
            active: None,
        })
    }
}

impl Drop for S9a5Driver {
    fn drop(&mut self) {
        self.room.cancel();
        self.stop_input();
        if let Some(input) = self.input.take() {
            drop(input.jobs);
            let _ = input.worker.join();
        }
    }
}

impl S9a5Driver {
    fn active_input(&self) -> Option<&Active> {
        self.input.as_ref()?.active.as_ref()
    }

    pub(super) fn holding(&self) -> bool {
        self.active_input().is_some()
    }

    pub(crate) fn start_input(
        &mut self,
        run: impl FnOnce(Arc<AtomicBool>) -> DriverResult<ActionOutcome> + Send + 'static,
    ) -> DriverResult<()> {
        self.action_ready()?;
        if self.holding() || self.room.running() {
            return Err(DriverError::new(
                "ACTION_BUSY",
                "A native operation is still pending",
            ));
        }
        if self.input.is_none() {
            self.input = Some(InputTask::new()?);
        }
        self.client_log.refresh();
        let stop = Arc::new(AtomicBool::new(false));
        let signal = stop.clone();
        let wake = self.wake.clone();
        let (reply, result) = mpsc::sync_channel(1);
        let worker = self.input.as_mut().unwrap();
        worker
            .jobs
            .send(Box::new(move || {
                let outcome = if signal.load(Ordering::Acquire) {
                    Ok(cancelled_before_input())
                } else {
                    match run(signal) {
                        Err(e) if e.code == "ACTION_CANCELLED" => Ok(cancelled_before_input()),
                        result => result,
                    }
                };
                let _ = reply.send(outcome);
                if let Some(wake) = wake {
                    wake();
                }
            }))
            .map_err(|_| {
                DriverError::new("worker_unavailable", "The client input worker exited")
            })?;
        worker.active = Some(Active {
            stop,
            result,
            visit: self.client_log.room_visit(),
            epoch: self.client_log.control_epoch(),
        });
        Ok(())
    }

    pub(crate) fn stop_input(&mut self) -> bool {
        let Some(active) = self.active_input() else {
            return false;
        };
        active.stop.store(true, Ordering::Release);
        true
    }

    pub(super) fn check_input_context(&self) {
        if let Some(active) = self.active_input() {
            if self.client_log.control_epoch() != active.epoch
                || self.client_log.room_visit() != active.visit
            {
                active.stop.store(true, Ordering::Release);
            }
        }
    }

    pub(crate) fn poll_input(&mut self) -> Option<DriverResult<ActionOutcome>> {
        let input = self.input.as_mut()?;
        let mut result = match input.active.as_ref()?.result.try_recv() {
            Ok(reply) => reply,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(modules::unknown("The input receipt was lost")),
        };
        let active = input.active.take()?;
        self.client_log.refresh();
        if let Ok(outcome) = &mut result {
            if !outcome.detail.is_object() {
                self.release_unconfirmed = true;
                return Some(Err(modules::unknown("Invalid native input receipt")));
            }
            let detail = &mut outcome.detail;
            if active.stop.load(Ordering::Acquire) {
                detail["stopRequested"] = json!(true);
            }
            // A gesture can outlive its actor or the room. Never attribute the
            // resulting samples to another actor after a late reply.
            let expired = self.client_log.room_visit() != active.visit
                || self.client_log.control_epoch() != active.epoch;
            if expired && detail.get("sourceRef").is_some() && detail["notExecuted"] != true {
                detail["observationExpired"] = json!(true);
                detail["partial"] = json!(true);
                detail["code"] = json!("OUTCOME_UNKNOWN");
                outcome.status = ActionPhase::Dispatched;
            }
            if let Some(visit) = active.visit.filter(|_| expired) {
                let mut archived = json!({"visitId":visit,"controlEpoch":active.epoch});
                for field in [
                    "heldActionSamples",
                    "heldMovementSamples",
                    "heldHpSamples",
                    "heldGuardSamples",
                    "airBefore",
                ] {
                    if let Some(sample) = detail.as_object_mut().unwrap().remove(field) {
                        archived[field] = sample;
                    }
                }
                detail["previousObservation"] = archived;
                detail["observationExpired"] = json!(true);
            }
            // A neutral or restored controller proves release only. A short
            // gesture may already have affected the world before cancellation.
            if detail["releaseInterrupted"] == true && detail["dispatched"] == true {
                detail["partial"] = json!(true);
                detail["code"] = json!("OUTCOME_UNKNOWN");
                outcome.status = ActionPhase::Dispatched;
            }
            if detail["released"] != true && detail["notExecuted"] != true {
                self.release_unconfirmed = true;
                detail["code"] = json!("OUTCOME_UNKNOWN");
                detail["partial"] = json!(true);
            }
        } else if let Err(error) = &mut result {
            if error.code.eq_ignore_ascii_case("outcome_unknown") {
                self.release_unconfirmed = true;
                error.code = "OUTCOME_UNKNOWN".into();
            }
        }
        Some(result)
    }
}

pub(crate) fn cancelled_before_input() -> ActionOutcome {
    ActionOutcome {
        status: ActionPhase::Rejected,
        detail: json!({
            "code":"ACTION_CANCELLED","notExecuted":true,"released":true,"dispatched":false
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    const BUDGET: Duration = Duration::from_secs(3);

    #[test]
    fn s9a5_input_worker_reuses_one_thread_cancels_and_locks_on_missing_release() {
        let mut d = S9a5Driver::new(Default::default(), None);
        let (wake, ready) = mpsc::channel();
        d.set_action_waker(Arc::new(move || {
            let _ = wake.send(());
        }));
        assert!(d.input.is_none());
        let (started, waiting) = mpsc::channel();
        let (go, release) = mpsc::channel();
        d.start_input(move |stop| {
            started.send(thread::current().id()).unwrap();
            release.recv_timeout(BUDGET).unwrap();
            assert!(stop.load(Ordering::Acquire));
            Err(DriverError::new(
                "ACTION_CANCELLED",
                "cancelled before arming",
            ))
        })
        .unwrap();
        let first = waiting.recv_timeout(BUDGET).unwrap();
        assert!(d.poll_input().is_none());
        assert_eq!(
            d.start_input(|_| panic!("second writer")).unwrap_err().code,
            "ACTION_BUSY"
        );
        assert!(d.stop_input());
        go.send(()).unwrap();
        ready.recv_timeout(BUDGET).unwrap();
        let result = d.poll_input().unwrap().unwrap();
        assert_eq!(result.detail["stopRequested"], true);
        assert_eq!(result.detail["notExecuted"], true);
        assert!(d.poll_input().is_none());
        assert!(!d.stop_input());
        d.start_input(move |_| {
            assert_eq!(thread::current().id(), first);
            Ok(ActionOutcome {
                status: ActionPhase::Dispatched,
                detail: json!({"released":false,"dispatched":true}),
            })
        })
        .unwrap();
        ready.recv_timeout(BUDGET).unwrap();
        let late = d.poll_input().unwrap().unwrap();
        assert_eq!(late.detail["code"], "OUTCOME_UNKNOWN");
        assert_eq!(late.detail["partial"], true);
        assert_eq!(
            d.action_ready().unwrap_err().code,
            "INPUT_RELEASE_UNCONFIRMED"
        );
        assert!(d.start_input(|_| panic!("unconfirmed release")).is_err());
        let mut driver = modules::assemble(d);
        let close = json!({"kind":modules::CLOSE.kind,"contractVersion":"1.0",
            "args":{"pid":std::process::id(),"confirm":true}});
        assert_eq!(
            driver.act(close).unwrap_err().code,
            "INPUT_RELEASE_UNCONFIRMED"
        );
        assert!(driver.extension("dnf.contracts", json!({})).is_ok());
    }

    #[test]
    fn s9a5_short_walk_keeps_its_frame_count_even_after_confirmed_release() {
        let mut d = S9a5Driver::new(Default::default(), None);
        let (wake, ready) = mpsc::channel();
        d.set_action_waker(Arc::new(move || {
            let _ = wake.send(());
        }));
        d.start_input(|_| {
            Ok(ActionOutcome {
                status: ActionPhase::Dispatched,
                detail: json!({"dispatched":true,"released":true,"appliedFrames":4,
                "releaseInterrupted":true,"heldMs":70}),
            })
        })
        .unwrap();
        ready.recv_timeout(BUDGET).unwrap();
        let receipt = d.poll_input().unwrap().unwrap().detail;
        assert_eq!(receipt["released"], true);
        assert_eq!(receipt["partial"], true);
        assert_eq!(receipt["appliedFrames"], 4);
        assert_eq!(receipt["code"], "OUTCOME_UNKNOWN");
        assert!(d.action_ready().is_ok());
    }

    #[test]
    fn s9a5_context_change_keeps_old_samples_scoped_and_expires_drag_evidence() {
        let mut d = S9a5Driver::new(Default::default(), None);
        let (wake, ready) = mpsc::channel();
        d.set_action_waker(Arc::new(move || {
            let _ = wake.send(());
        }));
        d.start_input(|_|Ok(ActionOutcome{status:ActionPhase::Observed,
            detail:json!({"released":true,"sourceRef":"old","heldHpSamples":[[10,139,80,100]]})})).unwrap();
        ready.recv_timeout(BUDGET).unwrap();
        d.input.as_mut().unwrap().active.as_mut().unwrap().visit = Some(5);
        d.check_input_context();
        let result = d.poll_input().unwrap().unwrap();
        assert_eq!(result.status, ActionPhase::Dispatched);
        assert_eq!(result.detail["code"], "OUTCOME_UNKNOWN");
        assert_eq!(result.detail["observationExpired"], true);
        assert_eq!(result.detail["released"], true);
        assert!(result.detail.get("heldHpSamples").is_none());
        assert_eq!(result.detail["previousObservation"]["visitId"], 5);
        assert_eq!(
            result.detail["previousObservation"]["heldHpSamples"][0][2],
            80
        );
        d.action_ready().unwrap();
    }

    #[test]
    fn s9a5_drop_stops_and_joins_a_live_input_worker() {
        let mut d = S9a5Driver::new(Default::default(), None);
        let (notify, started) = mpsc::channel();
        let (done, completed) = mpsc::channel();
        d.start_input(move |stop| {
            notify.send(()).unwrap();
            let deadline = Instant::now() + BUDGET;
            while !stop.load(Ordering::Acquire) && Instant::now() < deadline {
                thread::park_timeout(Duration::from_millis(1));
            }
            done.send(stop.load(Ordering::Acquire)).unwrap();
            Ok(cancelled_before_input())
        })
        .unwrap();
        started.recv_timeout(BUDGET).unwrap();
        drop(d);
        assert!(completed.try_recv().unwrap());
    }
}
