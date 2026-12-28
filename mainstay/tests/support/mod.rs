//! The log of a test.

use std::{
    io::Write,
    sync::{Arc, Mutex, Once},
};

#[derive(Clone, Default)]
pub struct Log(Arc<Mutex<Vec<u8>>>);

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
    pub fn start() -> (Self, tracing::subscriber::DefaultGuard) {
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
    pub fn lines(&self, level: &str) -> Vec<String> {
        let text = self.text();
        let lines = text.lines().filter(|l| l.contains(level));
        lines.map(str::to_string).collect()
    }
    pub fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}
