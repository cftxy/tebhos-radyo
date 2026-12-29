//! Diğer servislere (resolver, player, painter) giden iç istekler.

use std::time::Duration;

use common::{
    ApiError, ConnectRequest, ListInfo, PlayerCommand, PlayerEvent, PlayerState, PrepareRequest, ProfileCard, RankCard, RelatedRequest,
    ResolveRequest, TopCard, Track,
};
use reqwest::{Client, RequestBuilder, Response};
use tokio::sync::mpsc;

#[derive(Clone)]
pub struct Services {
    http: Client,
    resolver: String,
    player: String,
    painter: String,
    secret: String,
}

/// Listenin henüz gelmemiş satırları.
pub struct Rest {
    response: Response,
    buffer: Vec<u8>,
}

impl Rest {
    pub async fn next(&mut self) -> Result<Option<Vec<Track>>, ApiError> {
        loop {
            if let Some(end) = self.buffer.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.buffer.drain(..=end).collect();
                return serde_json::from_slice(&line).map(Some).map_err(ApiError::internal);
            }
            match self.response.chunk().await.map_err(ApiError::internal)? {
                Some(chunk) => self.buffer.extend_from_slice(&chunk),
                None => return Ok(None),
            }
        }
    }
}

impl Services {
    pub fn from_env(secret: String) -> anyhow::Result<Self> {
        Ok(Self {
            http: Client::builder().no_proxy().connect_timeout(Duration::from_secs(5)).build()?,
            resolver: common::env_or("RESOLVER_URL", "http://127.0.0.1:7102".to_owned())?,
            player: common::env_or("PLAYER_URL", "http://127.0.0.1:7101".to_owned())?,
            painter: common::env_or("PAINTER_URL", "http://127.0.0.1:7104".to_owned())?,
            secret,
        })
    }

    async fn call(&self, request: RequestBuilder) -> Result<Response, ApiError> {
        let response = request.bearer_auth(&self.secret).timeout(Duration::from_secs(45)).send().await;
        let response = response.map_err(|e| ApiError::internal(format!("iç servise ulaşılamadı: {e}")))?;
        if response.status().is_success() {
            return Ok(response);
        }
        let status = response.status();
        Err(response.json().await.unwrap_or_else(|_| ApiError::internal(format!("iç servis {status} döndü"))))
    }

    pub async fn related(&self, url: &str) -> Result<Vec<Track>, ApiError> {
        let body = RelatedRequest { url: url.to_owned() };
        let response = self.call(self.http.post(format!("{}/related", self.resolver)).json(&body)).await?;
        response.json().await.map_err(ApiError::internal)
    }

    /// Bağlantı bir listeyse adı ve kapağı.
    pub async fn about(&self, url: &str) -> Result<Option<ListInfo>, ApiError> {
        let body = PrepareRequest { url: url.to_owned() };
        let response = self.call(self.http.post(format!("{}/about", self.resolver)).json(&body)).await?;
        response.json().await.map_err(ApiError::internal)
    }

    pub async fn draw_profile(&self, card: &ProfileCard) -> Result<Vec<u8>, ApiError> {
        self.draw(self.http.post(format!("{}/profile", self.painter)).json(card)).await
    }

    pub async fn draw_top(&self, card: &TopCard) -> Result<Vec<u8>, ApiError> {
        self.draw(self.http.post(format!("{}/top", self.painter)).json(card)).await
    }

    pub async fn draw_ranking(&self, card: &RankCard) -> Result<Vec<u8>, ApiError> {
        self.draw(self.http.post(format!("{}/ranking", self.painter)).json(card)).await
    }

    async fn draw(&self, request: RequestBuilder) -> Result<Vec<u8>, ApiError> {
        Ok(self.call(request).await?.bytes().await.map_err(ApiError::internal)?.to_vec())
    }

    /// Hemen çalacak parçanın indirmesini arkada başlatır; olmazsa parça yine çalar.
    pub fn start_early(&self, url: &str) {
        let (services, body) = (self.clone(), PrepareRequest { url: url.to_owned() });
        tokio::spawn(async move { services.call(services.http.post(format!("{}/start", services.resolver)).json(&body)).await.ok() });
    }

    pub async fn resolve(&self, query: &str, limit: usize, play_now: bool) -> Result<Vec<Track>, ApiError> {
        let body = ResolveRequest { query: query.to_owned(), limit, play_now };
        let response = self.call(self.http.post(format!("{}/resolve", self.resolver)).json(&body)).await?;
        response.json().await.map_err(ApiError::internal)
    }

    /// Hemen çalacak liste: ilk satır ilk parçadır (ya da hazırsa hepsi), kalanı `Rest` ile gelir.
    pub async fn list(&self, query: &str) -> Result<(Vec<Track>, Rest), ApiError> {
        let body = ResolveRequest { query: query.to_owned(), limit: 1, play_now: true };
        let response = self.call(self.http.post(format!("{}/list", self.resolver)).json(&body)).await?;
        let mut rest = Rest { response, buffer: Vec::new() };
        let first = rest.next().await?.ok_or_else(|| ApiError::internal("liste yanıtı boş"))?;
        Ok((first, rest))
    }

    pub async fn connect(&self, id: &str, req: &ConnectRequest) -> Result<(), ApiError> {
        self.call(self.http.put(format!("{}/sessions/{id}", self.player)).json(req)).await.map(drop)
    }

    pub async fn command(&self, id: &str, command: PlayerCommand) -> Result<PlayerState, ApiError> {
        let url = format!("{}/sessions/{id}/command", self.player);
        self.call(self.http.post(url).json(&command)).await?.json().await.map_err(ApiError::internal)
    }

    pub async fn close(&self, id: &str) {
        self.call(self.http.delete(format!("{}/sessions/{id}", self.player))).await.ok();
    }

    pub async fn close_all(&self) {
        self.call(self.http.delete(format!("{}/sessions", self.player))).await.ok();
    }

    /// Player olaylarını dinler; bağlantı koparsa yeniden kurar.
    pub async fn listen(self, tx: mpsc::Sender<PlayerEvent>) {
        while !tx.is_closed() {
            if let Err(e) = self.listen_once(&tx).await {
                tracing::warn!("player olayları kesildi: {e}");
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    async fn listen_once(&self, tx: &mpsc::Sender<PlayerEvent>) -> anyhow::Result<()> {
        let request = self.http.get(format!("{}/events", self.player)).bearer_auth(&self.secret);
        let mut response = request.send().await?.error_for_status()?;
        let mut buffer = Vec::new();
        // Player 15 saniyede bir boş satır yollar; 40 saniye sessizlik kopma sayılır.
        while let Some(chunk) = tokio::time::timeout(Duration::from_secs(40), response.chunk()).await?? {
            buffer.extend_from_slice(&chunk);
            while let Some(end) = buffer.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = buffer.drain(..=end).collect();
                if line.len() > 1 {
                    tx.send(serde_json::from_slice(&line)?).await?;
                }
            }
        }
        anyhow::bail!("akış bitti")
    }
}
