//! A small app that uses each part, to show how they fit together.
//!
//! `cargo run -p mainstay --example app --all-features`, with `DATABASE_URL` and
//! `APP_PASSWORD` set, and `WEB_DIR` for a built web app. `PORT` is 8080 unless set.

use std::{
    collections::HashSet,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    extract::{ConnectInfo, Query, State},
    http::{HeaderMap, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use mainstay::{
    client_ip, config,
    cookie::{Cookie, SameSite},
    csrf,
    error::{self, Error as AppError, FormErrors, Result as AppResult},
    health::{self, Health},
    json::Json,
    limit::{Limiter, visitor},
    list::{Page, Paginated},
    password::{self, Verdict},
    secret::Secret,
    serve::{Server, Stop},
    token,
    web::{self, Headers},
    workers::Workers,
};
use serde::Deserialize;
use sqlx::PgPool;
use tower_http::{catch_panic::CatchPanicLayer, timeout::TimeoutLayer};

#[derive(Deserialize)]
struct Settings {
    database_url: Secret,
    app_password: Secret,
    #[serde(default = "default_port")]
    port: u16,
    web_dir: Option<PathBuf>,
}

fn default_port() -> u16 {
    8080
}

#[derive(Clone)]
struct AppState {
    db: PgPool,
    password_hash: String,
    sign_ins: Arc<Limiter>,
    /// Hashes of the tokens given out. A real app keeps them in a table.
    sessions: Arc<Mutex<HashSet<[u8; 32]>>>,
}

const MONTH: Duration = Duration::from_secs(30 * 24 * 3600);

const COOKIE: Cookie = Cookie {
    name: "example_session",
    path: "/api",
    same_site: SameSite::Strict,
    // Only because this example runs over plain HTTP.
    secure: false,
};

/// The proxies whose `X-Forwarded-For` is believed.
const PROXIES: [IpAddr; 1] = [IpAddr::V4(Ipv4Addr::LOCALHOST)];

#[derive(Deserialize)]
struct SignIn {
    password: String,
}

async fn sign_in(
    State(app): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(form): Json<SignIn>,
) -> AppResult<Response> {
    let caller = client_ip::resolve(&headers, Some(peer.ip()), &PROXIES).unwrap_or(peer.ip());
    let key = visitor(caller).to_string();
    app.sign_ins.hit(&key)?;
    match password::verify(&form.password, Some(&app.password_hash)).await? {
        Verdict::Wrong => return Err(FormErrors::single("password", "is wrong")),
        // For `RightRehash`, an app with a users table saves a new hash here.
        Verdict::Right | Verdict::RightRehash => {}
    }
    app.sign_ins.undo(&key);
    let session = token::generate();
    app.sessions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(token::hash(&session));
    let cookie = COOKIE
        .set(&session, MONTH)
        .map_err(|e| AppError::Internal(e.into()))?;
    Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response())
}

#[derive(Deserialize)]
struct Paging {
    page: Option<i64>,
    limit: Option<i64>,
}

async fn numbers(
    State(app): State<AppState>,
    headers: HeaderMap,
    Query(paging): Query<Paging>,
) -> AppResult<Json<Paginated<i64>>> {
    let session = COOKIE.read(&headers).ok_or(AppError::Unauthorized)?;
    let known = app
        .sessions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&token::hash(&session));
    if !known {
        return Err(AppError::Unauthorized);
    }
    let page = Page::new(paging.page, paging.limit);
    let records = sqlx::query_scalar(
        "SELECT n::int8 FROM generate_series(1, 95) n ORDER BY n LIMIT $1 OFFSET $2",
    )
    .bind(page.limit)
    .bind(page.offset())
    .fetch_all(&app.db)
    .await?;
    Ok(Json(Paginated {
        records,
        stats: page.stats(95),
    }))
}

async fn health(State(app): State<AppState>) -> Health {
    health::check(&app.db).await
}

fn router(state: AppState, web_dir: Option<PathBuf>) -> anyhow::Result<Router> {
    let api = Router::new()
        .route("/health", get(health))
        .route("/sign-in", post(sign_in))
        .route("/numbers", get(numbers))
        // An unknown address under /api is JSON too, not the web app's page.
        .fallback(error::no_such_address)
        .method_not_allowed_fallback(error::wrong_method)
        .layer(middleware::from_fn(csrf::json_only))
        .with_state(state);
    let mut app = Router::new().nest("/api", api);
    let mut headers = Headers::new();
    if let Some(dir) = web_dir {
        let spa = web::spa(&dir)?;
        headers = headers.script_hashes(&spa.script_hashes);
        app = app.fallback_service(spa.router);
    }
    Ok(headers
        .apply(app)
        // A handler that panics answers 500 instead of dropping the connection.
        .layer(CatchPanicLayer::new())
        // The server limits only headers; this covers a body that never ends, too.
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_secs(30),
        )))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().init();
    let settings: Settings = config::from_vars(std::env::vars())?;
    config::min_length("APP_PASSWORD", &settings.app_password, 8)?;
    let state = AppState {
        db: PgPool::connect_lazy(settings.database_url.expose())
            .map_err(|_| anyhow::anyhow!("DATABASE_URL isn't a Postgres address"))?,
        password_hash: password::hash(settings.app_password.expose()).await?,
        sign_ins: Arc::new(Limiter::new(10, Duration::from_secs(15 * 60))),
        sessions: Arc::default(),
    };

    let stop = Stop::on_signal()?;
    let mut workers = Workers::new();
    workers.every("greeter", Duration::from_secs(60), || async {
        tracing::info!("still here");
        Ok(())
    });
    workers.spawn("waiter", |stop| async move {
        stop.stopped().await;
        tracing::info!("waiter has finished its work");
        Ok(())
    });

    let address = (Ipv4Addr::LOCALHOST, settings.port);
    let listener = tokio::net::TcpListener::bind(address).await?;
    tracing::info!(address = %listener.local_addr()?, "listening");
    Server::new(listener, router(state, settings.web_dir)?)
        .run(stop)
        .await?;
    // After the servers, so work a last request started is still picked up. With their 5
    // seconds this stays within the 10 that Docker allows.
    workers.stop(Duration::from_secs(3)).await;
    Ok(())
}
