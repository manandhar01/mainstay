//! Serving a router, and stopping cleanly.

use std::{
    io,
    net::SocketAddr,
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use axum::{Router, body::Body, extract::ConnectInfo};
use hyper::{body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::{
    net::{TcpListener, TcpStream},
    signal::unix::{SignalKind, signal},
    sync::watch,
    task::JoinSet,
};
use tower::ServiceExt;

/// Tells every part of an app that it is time to end. Clones share it.
#[derive(Debug, Clone)]
pub struct Stop(watch::Sender<bool>);

impl Stop {
    /// One that only [`Stop::stop`] sets off.
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self(watch::Sender::new(false))
    }

    /// One set off by SIGTERM, which Docker sends to stop a container, or by Ctrl-C.
    /// Needs a Tokio runtime.
    pub fn on_signal() -> io::Result<Self> {
        let mut term = signal(SignalKind::terminate())?;
        let mut int = signal(SignalKind::interrupt())?;
        let stop = Self::new();
        let on_signal = stop.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = term.recv() => {}
                _ = int.recv() => {}
            }
            tracing::info!("shutting down");
            on_signal.stop();
        });
        Ok(stop)
    }

    pub fn stop(&self) {
        self.0.send_replace(true);
    }

    pub fn is_stopped(&self) -> bool {
        *self.0.borrow()
    }

    /// Ends once stopped, at once if it already is.
    pub async fn stopped(&self) {
        // Can't fail: `self` holds the sender.
        let _ = self.0.subscribe().wait_for(|stopped| *stopped).await;
    }
}

/// Serves a router on a listener, as `axum::serve` does, with two limits that lacks: how
/// long a request's headers may take, and how many connections are open. Without them, a
/// client that opens connections and sends nothing holds them for ever.
///
/// It doesn't limit how long a request's body or its handler takes: add
/// `tower_http::timeout::TimeoutLayer` to the router for that, or slow clients can still use
/// up the connections.
///
/// HTTP/1 only, since the header limit doesn't cover HTTP/2. Handlers can extract
/// `ConnectInfo<SocketAddr>`.
pub struct Server {
    listener: TcpListener,
    router: Router,
    header_timeout: Duration,
    max_connections: usize,
    drain: Duration,
}

impl Server {
    pub fn new(listener: TcpListener, router: Router) -> Self {
        Self {
            listener,
            router,
            header_timeout: Duration::from_secs(10),
            max_connections: 512,
            drain: Duration::from_secs(5),
        }
    }

    /// How long a request's headers may take, from the connection opening or the
    /// previous answer. 10 seconds unless set.
    pub fn header_timeout(mut self, limit: Duration) -> Self {
        self.header_timeout = limit;
        self
    }

    /// Connections open at once; past it, new ones are closed. 512 unless set.
    pub fn max_connections(mut self, max: usize) -> Self {
        self.max_connections = max;
        self
    }

    /// How long open requests may take to finish after the stop. 5 seconds unless set;
    /// Docker ends the process 10 seconds after asking.
    ///
    /// A handler is cut off only where it awaits: one that computes for long without that
    /// goes on past the limit, and the stop waits for it.
    pub fn drain(mut self, limit: Duration) -> Self {
        self.drain = limit;
        self
    }

    /// Serves until `stop`, then lets open requests finish within the drain limit.
    pub async fn run(self, stop: Stop) -> io::Result<()> {
        let mut connections = JoinSet::new();
        let mut stopped = pin!(stop.stopped());
        loop {
            let (stream, peer) = tokio::select! {
                () = &mut stopped => break,
                Some(_) = connections.join_next() => continue,
                accepted = self.listener.accept() => match accepted {
                    Ok(connection) => connection,
                    Err(e) => {
                        // Out of file descriptors, or the like: wait, don't spin.
                        tracing::warn!(error = %e, "accepting a connection");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                },
            };
            if connections.len() < self.max_connections {
                let router = self.router.clone();
                let limit = self.header_timeout;
                connections.spawn(connection(stream, peer, router, limit, stop.clone()));
            }
        }
        // No new ones while the open ones finish.
        drop(self.listener);
        let all = async { while connections.join_next().await.is_some() {} };
        if tokio::time::timeout(self.drain, all).await.is_err() {
            tracing::warn!(open = connections.len(), "requests cut off by the shutdown");
            connections.shutdown().await;
        }
        Ok(())
    }
}

async fn connection(
    stream: TcpStream,
    peer: SocketAddr,
    router: Router,
    header_timeout: Duration,
    stop: Stop,
) {
    let _ = stream.set_nodelay(true);
    let asked = Arc::new(AtomicBool::new(false));
    let service = service_fn({
        let asked = asked.clone();
        move |mut req: hyper::Request<Incoming>| {
            asked.store(true, Ordering::Relaxed);
            req.extensions_mut().insert(ConnectInfo(peer));
            router.clone().oneshot(req.map(Body::new))
        }
    });
    let mut connection = pin!(
        http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(header_timeout)
            .serve_connection(TokioIo::new(stream), service)
    );
    // An error here is the client's: it went away, or sent no HTTP.
    tokio::select! {
        _ = connection.as_mut() => {}
        () = stop.stopped() => {
            // One opened ahead of need has nothing to finish; hyper would wait for it.
            if asked.load(Ordering::Relaxed) {
                connection.as_mut().graceful_shutdown();
                let _ = connection.await;
            }
        }
    }
}
