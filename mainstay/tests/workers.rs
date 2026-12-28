//! Workers, on paused time.

use std::{
    io::Write,
    sync::{Arc, Mutex, Once},
    time::Duration,
};

use mainstay::workers::Workers;
use tokio::time::{Instant, sleep};

const SECOND: Duration = Duration::from_secs(1);

/// The seconds, from the start, at which something happened.
#[derive(Clone)]
struct Times(Instant, Arc<Mutex<Vec<u64>>>);

impl Times {
    fn new() -> Self {
        Self(Instant::now(), Arc::default())
    }
    fn note(&self) -> usize {
        let mut times = self.1.lock().unwrap();
        times.push(self.0.elapsed().as_secs());
        times.len()
    }
    fn seen(&self) -> Vec<u64> {
        self.1.lock().unwrap().clone()
    }
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Log {
    /// Collects this thread's log until the guard is dropped.
    fn start() -> (Self, tracing::subscriber::DefaultGuard) {
        // For the threads of the other tests: if one of them logs a line first and nobody
        // listens there, `tracing` can leave that line out here too.
        static ELSEWHERE: Once = Once::new();
        ELSEWHERE.call_once(|| {
            let nowhere = tracing_subscriber::fmt().with_writer(std::io::sink);
            tracing::subscriber::set_global_default(nowhere.finish()).unwrap();
        });
        let log = Self::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        (log, tracing::subscriber::set_default(subscriber))
    }
    fn lines(&self, level: &str) -> Vec<String> {
        let text = String::from_utf8(self.0.lock().unwrap().clone()).unwrap();
        let lines = text.lines().filter(|l| l.contains(level));
        lines.map(str::to_string).collect()
    }
}

#[tokio::test(start_paused = true)]
async fn a_panicking_worker_comes_back_later_each_time() {
    let (log, _guard) = Log::start();
    let times = Times::new();
    let mut workers = Workers::new();
    let t = times.clone();
    workers.spawn("outbox", move |_| {
        let t = t.clone();
        async move {
            t.note();
            panic!("on purpose")
        }
    });
    sleep(SECOND * 1200).await;
    // Waits of 1, 2, 4 … 256, then 300.
    assert_eq!(
        times.seen(),
        [0, 1, 3, 7, 15, 31, 63, 127, 255, 511, 811, 1111]
    );
    // The app's panic hook has reported the panic; an error here would report it twice.
    assert!(log.lines("ERROR").is_empty());
    assert_eq!(log.lines("WARN").len(), 12);
    assert!(log.lines("WARN")[0].contains("outbox"));
}

#[tokio::test(start_paused = true)]
async fn an_error_is_logged_and_retried() {
    let (log, _guard) = Log::start();
    let times = Times::new();
    let mut workers = Workers::new();
    let t = times.clone();
    workers.spawn("outbox", move |_| {
        let t = t.clone();
        async move {
            t.note();
            anyhow::bail!("no database")
        }
    });
    sleep(SECOND * 5).await;
    assert_eq!(times.seen(), [0, 1, 3]);
    assert_eq!(log.lines("ERROR").len(), 3);
    let line = &log.lines("ERROR")[0];
    assert!(
        line.contains("outbox") && line.contains("no database"),
        "{line}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_long_run_starts_the_waits_again() {
    let times = Times::new();
    let mut workers = Workers::new();
    let t = times.clone();
    workers.spawn("reader", move |_| {
        let t = t.clone();
        async move {
            if t.note() == 4 {
                sleep(SECOND * 600).await;
            }
            anyhow::bail!("ended")
        }
    });
    sleep(SECOND * 620).await;
    // The fourth run, from 7 to 607, was long enough: 1 s, then 2 s.
    assert_eq!(times.seen(), [0, 1, 3, 7, 608, 610, 614]);
}

#[tokio::test(start_paused = true)]
async fn a_closure_that_panics_is_retried_too() {
    let times = Times::new();
    let mut workers = Workers::new();
    let t = times.clone();
    workers.spawn("early", move |_| {
        if t.note() < 3 {
            panic!("before there is a future");
        }
        async { Ok(()) }
    });
    sleep(SECOND * 60).await;
    assert_eq!(times.seen(), [0, 1, 3]);
}

#[tokio::test(start_paused = true)]
async fn a_finished_worker_stays_finished() {
    let times = Times::new();
    let mut workers = Workers::new();
    let t = times.clone();
    workers.spawn("once", move |_| {
        t.note();
        async { Ok(()) }
    });
    sleep(SECOND * 60).await;
    assert_eq!(times.seen(), [0]);
    assert!(workers.stop(SECOND).await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn every_keeps_its_turns() {
    let (log, _guard) = Log::start();
    let times = Times::new();
    let mut workers = Workers::new();
    let t = times.clone();
    workers.every("tidy", SECOND * 10, move || {
        let t = t.clone();
        async move {
            match t.note() {
                // Past two turns: they are skipped, not made up for.
                2 => sleep(SECOND * 25).await,
                3 => anyhow::bail!("no database"),
                4 => panic!("on purpose"),
                _ => {}
            }
            Ok(())
        }
    });
    sleep(SECOND * 65).await;
    assert_eq!(times.seen(), [0, 10, 40, 50, 60]);
    assert_eq!(log.lines("ERROR").len(), 1);
    assert_eq!(log.lines("WARN").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn every_retries_a_closure_that_panics() {
    let times = Times::new();
    let mut workers = Workers::new();
    let t = times.clone();
    workers.every("early", SECOND * 10, move || {
        if t.note() == 1 {
            panic!("before there is a future");
        }
        async { Ok(()) }
    });
    sleep(SECOND * 15).await;
    assert_eq!(times.seen(), [0, 10]);
}

#[tokio::test(start_paused = true)]
async fn stop_waits_then_drops_and_names_the_rest() {
    let (log, _guard) = Log::start();
    let saved = Times::new();
    let mut workers = Workers::new();
    let s = saved.clone();
    workers.spawn("polite", move |stop| {
        let s = s.clone();
        async move {
            stop.stopped().await;
            sleep(SECOND).await;
            s.note();
            Ok(())
        }
    });
    let alive = Arc::new(());
    let held = alive.clone();
    workers.spawn("deaf", move |_| {
        let held = held.clone();
        async move {
            std::future::pending::<()>().await;
            drop(held);
            Ok(())
        }
    });
    workers.spawn("waiting", |_| async { anyhow::bail!("retries later") });
    workers.every("idle", SECOND * 3600, || async { Ok(()) });
    sleep(SECOND * 100).await;

    let before = Instant::now();
    assert_eq!(workers.stop(SECOND * 3).await, ["deaf"]);
    assert_eq!(before.elapsed(), SECOND * 3);
    assert_eq!(saved.seen(), [101]);
    assert!(log.lines("WARN").iter().any(|l| l.contains("deaf")));
    tokio::task::yield_now().await;
    assert_eq!(
        Arc::strong_count(&alive),
        1,
        "the dropped worker still runs"
    );
}

#[tokio::test(start_paused = true)]
async fn stop_is_quick_when_nothing_holds_it() {
    let mut workers = Workers::new();
    workers.spawn("failing", |_| async { anyhow::bail!("retries later") });
    workers.every("idle", SECOND * 3600, || async { Ok(()) });
    sleep(SECOND * 100).await;
    let before = Instant::now();
    assert!(workers.stop(SECOND * 3).await.is_empty());
    assert_eq!(before.elapsed(), Duration::ZERO);
}
