//! S7 / callback: a single-use `state` registry, which is what the application
//! has to add around `LoginContext::verify_callback` — the SDK checks the
//! state, it does not consume it.
//!
//! The consumption is a compare-and-delete under one lock, so concurrent
//! deliveries of the same callback cannot both win.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Accepted,
    Unknown,
    Expired,
    WrongOwnerOrJob,
}

struct Pending {
    owner: String,
    job: String,
    expires_at: Instant,
}

#[derive(Default)]
struct Registry {
    pending: Mutex<HashMap<String, Pending>>,
}

impl Registry {
    fn arm(&self, state: &str, owner: &str, job: &str, ttl: Duration, now: Instant) -> bool {
        match self.pending.lock() {
            Ok(mut pending) => {
                pending.insert(
                    state.to_string(),
                    Pending {
                        owner: owner.to_string(),
                        job: job.to_string(),
                        expires_at: now + ttl,
                    },
                );
                true
            }
            Err(_) => false,
        }
    }

    /// Consumes `state` if, and only if, it belongs to this owner and job and
    /// has not expired.
    fn consume(&self, state: &str, owner: &str, job: &str, now: Instant) -> Verdict {
        let Ok(mut pending) = self.pending.lock() else {
            return Verdict::Unknown;
        };
        let Some(entry) = pending.get(state) else {
            return Verdict::Unknown;
        };
        if entry.owner != owner || entry.job != job {
            return Verdict::WrongOwnerOrJob;
        }
        if entry.expires_at <= now {
            pending.remove(state);
            return Verdict::Expired;
        }
        pending.remove(state);
        Verdict::Accepted
    }

    fn len(&self) -> usize {
        self.pending
            .lock()
            .map(|pending| pending.len())
            .unwrap_or(0)
    }
}

fn main() {
    let mut failures = 0;
    let now = Instant::now();

    // 1. Eight concurrent deliveries of one callback: exactly one wins.
    {
        let registry = Arc::new(Registry::default());
        registry.arm(
            "state-race",
            "alice",
            "job-1",
            Duration::from_secs(300),
            now,
        );

        let accepted = Arc::new(Mutex::new(0usize));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let registry = Arc::clone(&registry);
            let accepted = Arc::clone(&accepted);
            handles.push(thread::spawn(move || {
                if registry.consume("state-race", "alice", "job-1", Instant::now())
                    == Verdict::Accepted
                    && let Ok(mut count) = accepted.lock()
                {
                    *count += 1;
                }
            }));
        }
        for handle in handles {
            let _ = handle.join();
        }
        let winners = accepted.lock().map(|count| *count).unwrap_or(0);
        report(
            "concurrent replay",
            winners == 1,
            &format!("accepted={winners}"),
        );
        failures += usize::from(winners != 1);
    }

    // 2. A state aimed at another owner or job is refused and stays armed.
    {
        let registry = Registry::default();
        registry.arm(
            "state-owner",
            "alice",
            "job-1",
            Duration::from_secs(300),
            now,
        );

        let wrong = registry.consume("state-owner", "bob", "job-1", now);
        report(
            "wrong owner refused",
            wrong == Verdict::WrongOwnerOrJob,
            &format!("{wrong:?}"),
        );
        failures += usize::from(wrong != Verdict::WrongOwnerOrJob);

        let still_armed = registry.len() == 1;
        report(
            "state survives a refused owner",
            still_armed,
            &format!("len={}", registry.len()),
        );
        failures += usize::from(!still_armed);

        let right = registry.consume("state-owner", "alice", "job-1", now);
        report(
            "rightful owner accepted",
            right == Verdict::Accepted,
            &format!("{right:?}"),
        );
        failures += usize::from(right != Verdict::Accepted);
    }

    // 3. Expiry is enforced, and an expired state cannot be retried.
    {
        let registry = Registry::default();
        registry.arm(
            "state-expired",
            "alice",
            "job-1",
            Duration::from_secs(60),
            now,
        );
        let later = now + Duration::from_secs(61);

        let expired = registry.consume("state-expired", "alice", "job-1", later);
        report(
            "expired refused",
            expired == Verdict::Expired,
            &format!("{expired:?}"),
        );
        failures += usize::from(expired != Verdict::Expired);

        let again = registry.consume("state-expired", "alice", "job-1", later);
        report(
            "expired state dropped",
            again == Verdict::Unknown,
            &format!("{again:?}"),
        );
        failures += usize::from(again != Verdict::Unknown);
    }

    // 4. An unknown state never succeeds.
    {
        let registry = Registry::default();
        let unknown = registry.consume("never-armed", "alice", "job-1", now);
        report(
            "unknown refused",
            unknown == Verdict::Unknown,
            &format!("{unknown:?}"),
        );
        failures += usize::from(unknown != Verdict::Unknown);
    }

    if failures == 0 {
        println!("all scenarios passed");
    } else {
        println!("{failures} scenario(s) failed");
        std::process::exit(1);
    }
}

fn report(name: &str, ok: bool, detail: &str) {
    println!("{} {name} ({detail})", if ok { "PASS" } else { "FAIL" });
}
