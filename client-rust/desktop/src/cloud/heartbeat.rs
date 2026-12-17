//! Liveness only. No inventory, credentials or purchase instructions in the body.
//! State changes bypass the periodic delay, never the network retry delay.
use super::{Transport, STATE};
use crate::Result;
use serde_json::Value;
use std::{
    thread::JoinHandle,
    time::{Duration, Instant},
};

const PERIOD: Duration = Duration::from_secs(60);
const RETRY: Duration = Duration::from_secs(10);
#[derive(Default)]
pub(super) struct Report {
    previous: Option<(Value, Instant)>,
    retry: Option<Instant>,
    pending: Option<(Value, JoinHandle<Result<Value>>)>,
}
impl Report {
    fn due(&self, now: Instant, state: &Value) -> bool {
        self.pending.is_none()
            && self.retry.is_none_or(|t| now >= t)
            && self
                .previous
                .as_ref()
                .is_none_or(|(old, next)| old != state || now >= *next)
    }
    fn receive(&mut self, now: Instant, state: Value, answer: Result<Value>) -> Result<()> {
        match answer {
            Ok(data) if data["ok"] == true => {
                self.previous = Some((state, now + PERIOD));
                self.retry = None;
                Ok(())
            }
            other => {
                self.previous = None;
                let error = other.err().unwrap_or_else(|| "设备状态未确认".into());
                let wait = crate::sync::retry_delay(error.as_ref(), RETRY.as_secs())
                    .map(Duration::from_secs)
                    .unwrap_or(RETRY);
                self.retry = Some(now + wait);
                Err(error)
            }
        }
    }
    pub(super) fn tick(
        &mut self,
        now: Instant,
        state: Value,
        token: &str,
        send: Transport,
    ) -> Result<()> {
        if self.pending.as_ref().is_some_and(|(_, t)| t.is_finished()) {
            if let Some((body, job)) = self.pending.take() {
                let answer = job.join().unwrap_or_else(|_| Err("设备上报中断".into()));
                self.receive(now, body, answer)?;
            }
        }
        if !self.due(now, &state) {
            return Ok(());
        }
        // At most one short-lived request. Slow device reporting must not
        // block an active lease renewal or the browser callback loop.
        let key = token.to_owned();
        let payload = state.clone();
        let job = std::thread::Builder::new()
            .name("device-state".into())
            .spawn(move || send(STATE, Some(&key), Some(payload)));
        match job {
            Ok(job) => {
                self.pending = Some((state, job));
                Ok(())
            }
            Err(err) => {
                self.retry = Some(now + RETRY);
                Err(err.into())
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn changed_and_reconnected_states_do_not_wait_for_next_minute() -> Result<()> {
        let mut report = Report::default();
        let t = Instant::now();
        let after = |secs| t + Duration::from_secs(secs);
        let joined = json!({"connected":true});
        let left = json!({"connected":false});
        let ack = || Ok(json!({"ok":true}));
        assert!(report.due(t, &joined));
        report.receive(t, joined.clone(), ack())?;
        assert!(!report.due(after(59), &joined));
        assert!(report.due(after(60), &joined));
        assert!(report.due(after(1), &left));
        assert!(report
            .receive(after(1), left.clone(), Err("HTTP 503".into()))
            .is_err());
        assert!(!report.due(after(10), &left));
        assert!(report.due(after(11), &left));
        report.receive(after(11), left, ack())?;
        assert!(report.due(after(12), &joined));
        Ok(())
    }
    #[test]
    fn only_one_in_flight_and_revocation_returned() -> Result<()> {
        let t = Instant::now();
        let mut report = Report::default();
        report.tick(
            t,
            json!({"state":"first"}),
            "synthetic",
            |route, token, body| {
                assert_eq!(route, STATE);
                assert_eq!(token, Some("synthetic"));
                assert_eq!(body.unwrap()["state"], "first");
                Err("HTTP 401".into())
            },
        )?;
        assert!(!report.due(t, &Value::Null));
        let start = Instant::now();
        while !report.pending.as_ref().unwrap().1.is_finished() {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::yield_now();
        }
        let err = report
            .tick(t, Value::Null, "synthetic", |_, _, _| panic!())
            .unwrap_err();
        assert_eq!(err.to_string(), "HTTP 401");
        Ok(())
    }
}
