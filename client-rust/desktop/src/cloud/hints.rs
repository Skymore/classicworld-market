//! Navigation is advisory. Slow lookups must not block lease renewal, and
//! results from an old lease cannot be applied to a later join of the same run.
use super::{Transport, LIVE, TARGETS};
use crate::{buyer::Trade, Result};
use serde_json::Value;
use std::{
    sync::{Arc, Weak},
    thread::JoinHandle,
    time::{Duration, Instant},
};

struct Request {
    owner: Weak<Trade>,
    live: bool,
    job: JoinHandle<Result<Value>>,
}
#[derive(Default)]
pub(super) struct Hints {
    pending: Option<Request>,
    first: bool,
    due: Option<Instant>,
}
impl Hints {
    pub(super) fn begin(&mut self, trade: &Trade, initial: Option<Value>, now: Instant) {
        // A previous request may still be draining. Keep the single-flight
        // bound, and check its exact owner when it returns.
        self.first = trade.plan["scan"]["mode"] == "priority";
        self.due = Some(if trade.recent_only {
            now + Duration::from_secs(15)
        } else if self.first {
            now + Duration::from_secs(2)
        } else {
            now
        });
        if trade.recent_only || self.first {
            self.apply(trade, false, initial);
        }
    }
    fn apply(&mut self, trade: &Trade, live: bool, reply: Option<Value>) {
        if !trade.valid() {
            return;
        }
        let now = crate::now();
        if trade.recent_only {
            // A failed refresh revokes previous destinations. Do not fall
            // back to a full-market tour or expand the approved time range.
            trade.targets.lock().unwrap().refresh_recent(
                reply.as_ref(),
                &trade.run,
                trade.version,
                &trade.plan,
                now,
            );
        } else if let Some(data) = reply.filter(|data| {
            data["run"] == trade.run
                && data["plan_version"] == trade.version
                && data["live"] == live
                && data["listings"].is_array()
        }) {
            trade
                .targets
                .lock()
                .unwrap()
                .refresh(live, &data, &trade.plan, now);
            self.first = false;
        }
    }
    pub(super) fn tick(
        &mut self,
        trade: &Arc<Trade>,
        token: &str,
        send: Transport,
        now: Instant,
    ) -> Result<()> {
        if self.pending.as_ref().is_some_and(|p| p.job.is_finished()) {
            let p = self.pending.take().unwrap();
            let reply = p.job.join().unwrap_or_else(|_| Err("目标刷新中断".into()));
            if p.owner.ptr_eq(&Arc::downgrade(trade)) && trade.valid() {
                if reply.as_ref().is_err_and(|e| e.to_string() == "HTTP 401") {
                    return Err("HTTP 401".into());
                }
                self.apply(trade, p.live, reply.ok());
            }
        }
        if self.pending.is_some() || self.due.is_none_or(|due| now < due) || !trade.valid() {
            return Ok(());
        }
        let live = !self.first && !trade.recent_only;
        self.due = Some(
            now + Duration::from_secs(if trade.recent_only {
                15
            } else if live {
                5
            } else {
                2
            }),
        );
        let key = token.to_owned();
        let owner = Arc::downgrade(trade);
        let query = if live { LIVE } else { TARGETS };
        match std::thread::Builder::new()
            .name("sweep-targets".into())
            .spawn(move || send(query, Some(&key), None))
        {
            Ok(job) => self.pending = Some(Request { owner, live, job }),
            Err(_) => self.apply(trade, live, None),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn trade() -> Result<Arc<Trade>> {
        let account = crate::account::Record::parse(json!({
            "token":format!("cwd_{}","x".repeat(43)), "device":{"id":"local","name":"test"},
            "account":{"id":"abc","nickname":"test"}
        }))?;
        let plan = json!({"scan":{"mode":"priority"},"watches":[{"item_id":2000001,
            "limit":15,"groups":[{"id":"one","buy":true,"cap":50}]}]});
        let run = json!({"plan":plan,"plan_version":1,"plan_stale":false,"id":"run1",
            "participant":{"state":"invited"},"status":"running","started_by":"local",
            "budget":300,"remaining":300,"ends_at":"2030-01-01T00:00:00Z"});
        Ok(Arc::new(Trade::join(&run, &account, 300, |path, _, _| {
            assert_eq!(path, crate::buyer::JOIN);
            Ok(json!({"lease":"a".repeat(43),"expires_in":30}))
        })?))
    }
    fn initial() -> Value {
        json!({"run":"run1","plan_version":1,"live":false,
            "listings":[{"owner_name":"A","location":{"channel":2,"room":7},"observed":crate::now(),
            "item_id":2000001,"stock":1,"source":"packet","price":50,"bundle":1}]})
    }
    #[test]
    fn prefetch_precedes_navigation_and_scope_mismatch_keeps_retry() -> Result<()> {
        let t = trade()?;
        let mut hints = Hints::default();
        let start = Instant::now();
        for (key, bad) in [
            ("live", json!(true)),
            ("plan_version", json!(2)),
            ("run", json!("other")),
            ("listings", Value::Null),
        ] {
            let mut reply = initial();
            reply[key] = bad;
            hints.begin(&t, Some(reply), start);
            assert!(hints.first);
            assert!(!t.targets.lock().unwrap().has_recent(crate::now()));
        }
        hints.begin(&t, Some(initial()), start);
        assert!(!hints.first);
        let nav = crate::priority::Navigation::new(Default::default(), Some(&t));
        assert_eq!((nav.current.channel, nav.current.room), (2, 7));
        Ok(())
    }
    #[test]
    fn old_request_cannot_renew_clear_or_redirect_a_rejoin() -> Result<()> {
        let old = trade()?;
        let current = trade()?;
        let mut hints = Hints::default();
        let start = Instant::now();
        hints.begin(&old, None, start);
        let (tx, rx) = std::sync::mpsc::channel();
        hints.pending = Some(Request {
            owner: Arc::downgrade(&old),
            live: false,
            job: std::thread::spawn(move || rx.recv().unwrap()),
        });
        let no_call: Transport = |_, _, _| panic!("no new request while pending or before due");
        hints.tick(&old, "test", no_call, start + Duration::from_secs(10))?;
        assert!(hints.pending.is_some());
        hints.begin(&current, None, start);
        tx.send(Ok(initial())).unwrap();
        let limit = Instant::now() + Duration::from_secs(2);
        while hints.pending.is_some() && Instant::now() < limit {
            hints.tick(&current, "test", no_call, start)?;
            std::thread::yield_now();
        }
        assert!(hints.pending.is_none() && hints.first);
        assert!(!current.targets.lock().unwrap().has_recent(crate::now()));
        Ok(())
    }
}
