//! painter: profil ve en çok dinlenenler kartlarını resme çevirir. Müzik ve komutlar bu servise bağlı değildir.

mod draw;
mod fonts;
mod images;
mod recent;

use std::sync::Arc;

use axum::{Json, Router, extract::State, routing::post};
use common::{ApiError, CardItem, ErrorKind, ProfileCard, RankCard, TopCard};
use draw::{Base, Painter, TOP_COVER, profile_base, rank_avatar, rank_base, top_base};
use futures_util::future::join_all;
use images::Images;
use recent::Recent;
use resvg::tiny_skia::Pixmap;
use tokio::sync::Semaphore;

/// Aynı anda en fazla bu kadar kart çizilir; ses servislerine işlemci kalsın.
const MAX_DRAWS: usize = 2;
/// Hazır tutulan arka plan sayısı; her biri yaklaşık 3,5 MB.
const MAX_BASES: usize = 12;
const COLUMNS: usize = 4;
const ROWS: usize = 2;
/// İlk 10 ve kartı isteyenin kendisi
const MAX_RANKED: usize = 11;

struct Studio {
    images: Images,
    painter: Arc<Painter>,
    slots: Arc<Semaphore>,
    bases: Recent<Arc<Pixmap>>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::init("painter");
    let secret = common::internal_secret()?;
    let addr = common::env_or("PAINTER_ADDR", "127.0.0.1:7104".to_owned())?;
    let studio = Studio { images: Images::new()?, painter: Arc::new(Painter::new()?), slots: Arc::new(Semaphore::new(MAX_DRAWS)), bases: Recent::new(MAX_BASES) };
    let routes = Router::new().route("/profile", post(profile)).route("/top", post(top)).route("/ranking", post(ranking)).with_state(Arc::new(studio));
    common::serve(&addr, &secret, routes).await
}

impl Studio {
    /// Kartın değişmeyen kısmı: arka plan, camlar, ikonlar. Hazırsa yeniden çizilmez.
    async fn base(&self, wanted: Base) -> Result<Arc<Pixmap>, ApiError> {
        if let Some(ready) = self.bases.get(&wanted.key) {
            return Ok(ready);
        }
        let background = self.images.get(wanted.background.as_deref(), (draw::WIDTH, wanted.height)).await;
        // Banner bu sefer inmediyse bannersız hali saklanmaz.
        let complete = background.is_some() == wanted.background.is_some();
        let key = wanted.key.clone();
        let drawn = Arc::new(self.draw(move |p| p.base(&wanted, background.as_deref())).await?);
        if complete {
            self.bases.put(key, drawn.clone());
        }
        Ok(drawn)
    }

    /// Çizim işlemciyi doldurur; bu yüzden ayrı iş parçacığında yapılır.
    async fn draw<T: Send + 'static>(&self, job: impl FnOnce(&Painter) -> anyhow::Result<T> + Send + 'static) -> Result<T, ApiError> {
        let slot = self.slots.clone().acquire_owned().await.map_err(ApiError::internal)?;
        let painter = self.painter.clone();
        let done = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            job(&painter)
        });
        done.await.map_err(ApiError::internal)?.map_err(|e| {
            tracing::error!("kart çizilemedi: {e:#}");
            ApiError::internal(format!("{e:#}"))
        })
    }
}

async fn profile(State(studio): State<Arc<Studio>>, Json(card): Json<ProfileCard>) -> Result<Vec<u8>, ApiError> {
    let base = profile_base(&card);
    let (base, avatar) = tokio::join!(studio.base(base), studio.images.get(card.avatar.as_deref(), draw::AVATAR));
    let base = base?;
    studio.draw(move |p| p.profile(&card, &base, avatar.as_deref())).await
}

async fn top(State(studio): State<Arc<Studio>>, Json(card): Json<TopCard>) -> Result<Vec<u8>, ApiError> {
    if card.rows.is_empty() || card.rows.len() > ROWS || card.rows.iter().any(|r| r.is_empty() || r.len() > COLUMNS) {
        return Err(ApiError::new(ErrorKind::BadRequest, "satır ya da kapak sayısı uygun değil"));
    }
    let items: Vec<&CardItem> = card.rows.iter().flatten().collect();
    let covers = join_all(items.iter().map(|i| studio.images.get(i.image.as_deref(), TOP_COVER)));
    let (base, covers) = tokio::join!(studio.base(top_base(&card)), covers);
    let base = base?;
    studio.draw(move |p| p.top(&card, &base, &covers)).await
}

async fn ranking(State(studio): State<Arc<Studio>>, Json(card): Json<RankCard>) -> Result<Vec<u8>, ApiError> {
    if card.people.is_empty() || card.people.len() > MAX_RANKED {
        return Err(ApiError::new(ErrorKind::BadRequest, "kişi sayısı uygun değil"));
    }
    let avatars = join_all(card.people.iter().enumerate().map(|(i, p)| studio.images.get(p.avatar.as_deref(), rank_avatar(i))));
    let (base, avatars) = tokio::join!(studio.base(rank_base(&card)), avatars);
    let base = base?;
    studio.draw(move |p| p.ranking(&card, &base, &avatars)).await
}
