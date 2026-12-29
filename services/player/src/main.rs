//! player: kuyrukları tutar ve sesi LiveKit'e yayınlar. TEBHOS Gateway'ini bilmez; izni bot getirir.

mod duck;
mod effects;
mod pipeline;
mod queue;
mod session;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json, Router,
    body::Body,
    extract::{Path, State},
    http::StatusCode,
    routing::{delete, get, post, put},
};
use common::{ApiError, ConnectRequest, ErrorKind, PlayerCommand, PlayerEvent, PlayerState};
use futures_util::StreamExt;
use pipeline::Source;
use session::{Connection, Message, Session};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_stream::wrappers::BroadcastStream;

#[derive(Clone)]
struct App {
    sessions: Arc<Mutex<HashMap<String, mpsc::Sender<Message>>>>,
    events: broadcast::Sender<PlayerEvent>,
    source: Source,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::init("player");
    #[allow(deprecated)] // Uyarı yalnızca kuantum sonrası algoritmalar için; ring burada yeterli.
    rustls::crypto::ring::default_provider().install_default().ok();
    let secret = common::internal_secret()?;
    let addr = common::env_or("PLAYER_ADDR", "127.0.0.1:7101".to_owned())?;
    let app = App {
        sessions: Arc::default(),
        events: broadcast::channel(256).0,
        source: Source {
            http: reqwest::Client::builder().no_proxy().connect_timeout(Duration::from_secs(5)).build()?,
            resolver_url: common::env_or("RESOLVER_URL", "http://127.0.0.1:7102".to_owned())?,
            secret: secret.clone(),
            ffmpeg: common::env_or("FFMPEG_PATH", "ffmpeg".to_owned())?,
        },
    };
    let routes = Router::new()
        .route("/events", get(events))
        .route("/sessions", delete(close_all))
        .route("/sessions/{id}", put(connect).delete(close))
        .route("/sessions/{id}/command", post(command))
        .with_state(app.clone());
    common::serve(&addr, &secret, routes).await?;
    // Odalardan düzgün çıkılsın diye oturumlara kısa süre tanınır.
    close_all(State(app)).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    Ok(())
}

async fn connect(
    State(app): State<App>,
    Path(id): Path<String>,
    Json(req): Json<ConnectRequest>,
) -> Result<StatusCode, ApiError> {
    let connection = Connection::open(&req).await.inspect_err(|e| tracing::warn!("bağlanılamadı: {e}"))?;
    let existing = app.sessions.lock().unwrap().get(&id).cloned();
    if let Some(tx) = existing {
        let sent = tx.send(Message::Reconnect(req, connection)).await;
        return sent.map(|_| StatusCode::NO_CONTENT).map_err(|_| ApiError::internal("oturum o sırada kapandı"));
    }
    let (tx, rx) = mpsc::channel(32);
    let session = Session::new(id.clone(), req, connection, app.source.clone(), app.events.clone());
    app.sessions.lock().unwrap().insert(id.clone(), tx.clone());
    let sessions = app.sessions.clone();
    // Zayıf uç: haritadan silinince kanal kapansın ve oturum bitsin.
    let weak = tx.downgrade();
    drop(tx);
    tokio::spawn(async move {
        session.run(rx).await;
        let mut sessions = sessions.lock().unwrap();
        // Aynı kimlikle yeni oturum açıldıysa ona dokunma.
        if weak.upgrade().is_some_and(|own| sessions.get(&id).is_some_and(|s| s.same_channel(&own))) {
            sessions.remove(&id);
        }
    });
    Ok(StatusCode::NO_CONTENT)
}

async fn command(
    State(app): State<App>,
    Path(id): Path<String>,
    Json(command): Json<PlayerCommand>,
) -> Result<Json<PlayerState>, ApiError> {
    let gone = || ApiError::new(ErrorKind::NotConnected, "oturum yok");
    let tx = app.sessions.lock().unwrap().get(&id).cloned().ok_or_else(gone)?;
    let (reply, answer) = oneshot::channel();
    tx.send(Message::Command(command, reply)).await.map_err(|_| gone())?;
    answer.await.map_err(|_| gone())?.map(Json)
}

async fn close(State(app): State<App>, Path(id): Path<String>) -> StatusCode {
    app.sessions.lock().unwrap().remove(&id);
    StatusCode::NO_CONTENT
}

async fn close_all(State(app): State<App>) -> StatusCode {
    app.sessions.lock().unwrap().clear();
    StatusCode::NO_CONTENT
}

/// Satır başına bir JSON olay. Boş satır, bağlantının yaşadığını gösterir.
async fn events(State(app): State<App>) -> Body {
    let events = BroadcastStream::new(app.events.subscribe()).filter_map(|e| async move { e.ok() }).map(|e| {
        let mut line = serde_json::to_string(&e).unwrap_or_default();
        line.push('\n');
        line
    });
    let ticks = futures_util::stream::unfold((), |()| async {
        tokio::time::sleep(Duration::from_secs(15)).await;
        Some(("\n".to_owned(), ()))
    });
    let first = futures_util::stream::once(async { "\n".to_owned() });
    let lines = first.chain(futures_util::stream::select(events, ticks));
    Body::from_stream(lines.map(Ok::<_, std::convert::Infallible>))
}
