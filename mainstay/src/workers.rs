//! Background work that comes back after a crash.

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    time::Duration,
};

use tokio::{
    task::{JoinHandle, JoinSet},
    time::{Instant, sleep, sleep_until, timeout_at},
};

use crate::{cause, serve::Stop};

const FIRST_WAIT: Duration = Duration::from_secs(1);
const LONGEST_WAIT: Duration = Duration::from_secs(300);
/// A worker that ran this long was well: its next wait is the first one again.
const WELL_AFTER: Duration = Duration::from_secs(600);

/// An app's background workers. End them with [`Workers::stop`], after the servers.
///
/// An app built with `panic = "abort"` gets no restarts: there a panic ends the process.
pub struct Workers {
    stop: Stop,
    running: Vec<(&'static str, JoinHandle<()>)>,
}

impl Workers {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self {
            stop: Stop::new(),
            running: Vec::new(),
        }
    }

    /// Starts a worker that runs until its [`Stop`]. After an error or a panic, `work` is
    /// called again: in 1 second, then 2, up to 5 minutes. `Ok` ends it for good.
    ///
    /// An error is logged as one, by [`cause::of`]. A panic is logged as a warning, since the app's panic
    /// hook has already reported it.
    pub fn spawn<F, Fut>(&mut self, name: &'static str, mut work: F)
    where
        F: FnMut(Stop) -> Fut + Send + 'static,
        Fut: Future<Output = anyhow::Result<()>> + Send + 'static,
    {
        let stop = self.stop.clone();
        self.start(name, async move {
            let mut wait = FIRST_WAIT;
            loop {
                let started = Instant::now();
                if run(name, || work(stop.clone())).await {
                    return;
                }
                if started.elapsed() >= WELL_AFTER {
                    wait = FIRST_WAIT;
                }
                tokio::select! {
                    () = stop.stopped() => return,
                    () = sleep(wait) => {}
                }
                wait = (wait * 2).min(LONGEST_WAIT);
            }
        });
    }

    /// Runs `work` now and then once each `period`. Runs never overlap: turns missed
    /// during a long one are skipped. After an error or a panic it waits for its next
    /// turn.
    ///
    /// # Panics
    /// If `period` is zero.
    pub fn every<F, Fut>(&mut self, name: &'static str, period: Duration, mut work: F)
    where
        F: FnMut() -> Fut + Send + 'static,
        Fut: Future<Output = anyhow::Result<()>> + Send + 'static,
    {
        assert!(!period.is_zero(), "worker {name} needs a period");
        let stop = self.stop.clone();
        self.start(name, async move {
            // Not Tokio's interval: that runs a missed turn as soon as it can.
            let mut turn = Instant::now();
            loop {
                tokio::select! {
                    biased;
                    () = stop.stopped() => return,
                    () = sleep_until(turn) => {}
                }
                run(name, &mut work).await;
                while turn <= Instant::now() {
                    turn += period;
                }
            }
        });
    }

    fn start(&mut self, name: &'static str, supervisor: impl Future<Output = ()> + Send + 'static) {
        self.running.push((name, tokio::spawn(supervisor)));
    }

    /// Tells every worker to end and waits, up to `limit` in all. Those still running then
    /// are dropped, logged and named in the answer.
    pub async fn stop(self, limit: Duration) -> Vec<&'static str> {
        self.stop.stop();
        let deadline = Instant::now() + limit;
        let mut late = Vec::new();
        for (name, mut worker) in self.running {
            if timeout_at(deadline, &mut worker).await.is_err() {
                worker.abort();
                let _ = worker.await;
                late.push(name);
            }
        }
        if !late.is_empty() {
            tracing::warn!(workers = ?late, "workers cut off by the shutdown");
        }
        late
    }
}

/// One run, its failure logged. Whether it ended well.
async fn run<Fut>(name: &'static str, work: impl FnOnce() -> Fut) -> bool
where
    Fut: Future<Output = anyhow::Result<()>> + Send + 'static,
{
    // In a task of its own, so a panic ends that and not the supervisor; in a set, so it
    // goes when the supervisor is dropped.
    let mut task = JoinSet::new();
    // `work` itself can panic too, before there is a future.
    let outcome = match catch_unwind(AssertUnwindSafe(work)) {
        Ok(future) => {
            task.spawn(future);
            task.join_next().await
        }
        Err(_) => None,
    };
    // The name is in the message, as errors are grouped by it.
    match outcome {
        Some(Ok(Ok(()))) => return true,
        Some(Ok(Err(e))) => tracing::error!(error = %cause::of(&e), "worker {name} failed"),
        Some(Err(_)) | None => tracing::warn!("worker {name} panicked and will run again"),
    }
    false
}
