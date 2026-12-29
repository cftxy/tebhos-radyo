//! resolver: arama yapar, bağlantıyı parçaya çevirir ve ham sesi akıtır.
//! Dış kaynaklara yalnızca bu servis çıkar; proxy ayarı da bu yüzden yalnızca burada.

mod about;
mod early;
mod matches;
mod prepared;
mod saved;
mod search;
mod spotify;
mod spotify_api;
mod ytdlp;

use std::sync::{Arc, OnceLock};

use axum::{
    Json, Router,
    body::Body,
    extract::{Query, State},
    routing::{get, post},
};
use common::{ApiError, ErrorKind, ListInfo, PrepareRequest, RelatedRequest, ResolveRequest, Track};
use serde::Deserialize;
use tokio::sync::mpsc;
use ytdlp::YtDlp;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::init("resolver");
    let secret = common::internal_secret()?;
    let addr = common::env_or("RESOLVER_ADDR", "127.0.0.1:7102".to_owned())?;
    let ytdlp = Arc::new(YtDlp::from_env()?);
    ytdlp.check().await;
    let routes = Router::new()
        .route("/resolve", post(resolve))
        .route("/list", post(list))
        .route("/about", post(about))
        .route("/related", post(related))
        .route("/prepare", post(prepare))
        .route("/start", post(start))
        .route("/stream", get(stream))
        .with_state(ytdlp);
    common::serve(&addr, &secret, routes).await
}

async fn resolve(
    State(ytdlp): State<Arc<YtDlp>>,
    Json(req): Json<ResolveRequest>,
) -> Result<Json<Vec<Track>>, ApiError> {
    let query = checked_query(&req)?;
    let tracks = ytdlp.resolve(query, req.limit.clamp(1, 10), req.play_now, &|_| {}).await;
    tracks.map(Json).inspect_err(|e| tracing::warn!("çözülemedi: {e}"))
}

fn checked_query(req: &ResolveRequest) -> Result<&str, ApiError> {
    let query = req.query.trim();
    if query.is_empty() || query.chars().count() > 500 {
        return Err(ApiError::new(ErrorKind::BadRequest, "arama metni boş veya çok uzun"));
    }
    Ok(query)
}

/// Hemen çalacak liste. Satır başına bir JSON dizi: önce bulunur bulunmaz ilk parça, sonra kalanı.
/// Liste zaten biliniyorsa tek satırda hepsi.
async fn list(State(ytdlp): State<Arc<YtDlp>>, Json(req): Json<ResolveRequest>) -> Result<Body, ApiError> {
    checked_query(&req)?;
    let (tx, mut rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let first = OnceLock::<Track>::new();
        let on_first = |track: &Track| {
            if first.set(track.clone()).is_ok() {
                tx.send(Ok(vec![track.clone()])).ok();
            }
        };
        let mut result = ytdlp.resolve(req.query.trim(), 1, true, &on_first).await.inspect_err(|e| tracing::warn!("liste çözülemedi: {e}"));
        if let (Ok(tracks), Some(first)) = (&mut result, first.get())
            && let Some(at) = tracks.iter().position(|t| t.url == first.url)
        {
            tracks.remove(at);
        }
        tx.send(result).ok();
    });
    let head = rx.recv().await.unwrap_or_else(|| Err(ApiError::internal("liste işi yarıda kaldı")))?;
    let lines = futures_util::stream::unfold((Some(head), rx), |(head, mut rx)| async move {
        let tracks = match head {
            Some(tracks) => tracks,
            None => rx.recv().await?.ok()?,
        };
        let line = serde_json::to_string(&tracks).unwrap_or_default() + "\n";
        Some((Ok::<_, std::convert::Infallible>(line), (None, rx)))
    });
    Ok(Body::from_stream(lines))
}

/// Liste değilse boş yanıt.
async fn about(State(ytdlp): State<Arc<YtDlp>>, Json(req): Json<PrepareRequest>) -> Result<Json<Option<ListInfo>>, ApiError> {
    let found = about::list(ytdlp.web(), &req.url).await;
    found.map(Json).map_err(ApiError::internal).inspect_err(|e| tracing::warn!("liste adı alınamadı: {e}"))
}

async fn related(
    State(ytdlp): State<Arc<YtDlp>>,
    Json(req): Json<RelatedRequest>,
) -> Result<Json<Vec<Track>>, ApiError> {
    ytdlp.related(&req.url).await.map(Json).inspect_err(|e| tracing::warn!("benzerler alınamadı: {e}"))
}

/// Hemen döner; hazırlık arkada sürer.
async fn prepare(State(ytdlp): State<Arc<YtDlp>>, Json(req): Json<PrepareRequest>) {
    tokio::spawn(async move { ytdlp.prepare(&req.url).await });
}

/// Hemen çalacak parçanın indirmesini başlatır; `/stream` onu devralır.
async fn start(State(ytdlp): State<Arc<YtDlp>>, Json(req): Json<PrepareRequest>) {
    ytdlp.start_early(&req.url);
}

#[derive(Deserialize)]
struct StreamQuery {
    url: String,
}

async fn stream(State(ytdlp): State<Arc<YtDlp>>, Query(q): Query<StreamQuery>) -> Result<Body, ApiError> {
    ytdlp.stream(&q.url).await.inspect_err(|e| tracing::warn!("ses alınamadı: {e}"))
}
