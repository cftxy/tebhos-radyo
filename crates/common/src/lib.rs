//! Servislerin paylaştığı tipler, ayar okuma ve iç HTTP sunucusu.

use std::{fmt, net::SocketAddr, sync::Arc};

use anyhow::Context;
use axum::{
    Json, Router,
    extract::{Request, State},
    http::{StatusCode, header::AUTHORIZATION},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};

/// Bir kuyrukta en fazla bu kadar parça durur.
pub const MAX_QUEUE: usize = 500;
/// Tek listeden en fazla bu kadar parça alınır.
pub const MAX_PLAYLIST: usize = 500;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub title: String,
    pub url: String,
    pub duration_secs: Option<u64>,
    pub uploader: Option<String>,
    pub thumbnail: Option<String>,
    /// Parçayı isteyen kullanıcının ID'si; resolver boş bırakır, bot doldurur.
    #[serde(default)]
    pub requested_by: String,
}

/// Hatanın türü. Kullanıcıya "çalınamadı" yerine gerçek sebep söylenir.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// Kaynak sunucumuzu tanıyıp doğrulama istiyor ya da hız sınırı koyuyor.
    Blocked,
    /// Tek indirme reddedildi (403); çoğu zaman geçicidir.
    Refused,
    AgeRestricted,
    Unavailable,
    NotFound,
    Unsupported,
    Timeout,
    Busy,
    QueueFull,
    NotConnected,
    BadRequest,
    Internal,
}

impl ErrorKind {
    pub fn message(self) -> &'static str {
        match self {
            Self::Blocked => "Kaynak şu anda sunucumuzun isteklerini engelliyor.",
            Self::Refused => "Kaynak bu parçayı şu anda vermedi, birazdan tekrar dene.",
            Self::AgeRestricted => "Bu parça yaş sınırlı olduğu için çalınamıyor.",
            Self::Unavailable => "Bu parça kaldırılmış, gizli ya da canlı yayın.",
            Self::NotFound => "Sonuç bulunamadı.",
            Self::Unsupported => "Bu bağlantı desteklenmiyor. YouTube, Spotify veya SoundCloud bağlantısı kullan.",
            Self::Timeout => "Kaynak zamanında yanıt vermedi.",
            Self::Busy => "Şu anda çok fazla istek var, birazdan tekrar dene.",
            Self::QueueFull => "Kuyruk dolu.",
            Self::NotConnected => "Ses kanalında değilim.",
            Self::BadRequest => "İstek geçersiz.",
            Self::Internal => "Beklenmeyen bir sorun oluştu.",
        }
    }

    fn status(self) -> StatusCode {
        match self {
            Self::NotFound | Self::NotConnected => StatusCode::NOT_FOUND,
            Self::BadRequest | Self::Unsupported => StatusCode::BAD_REQUEST,
            Self::QueueFull => StatusCode::CONFLICT,
            Self::Busy => StatusCode::TOO_MANY_REQUESTS,
            Self::Timeout => StatusCode::GATEWAY_TIMEOUT,
            Self::Internal => StatusCode::INTERNAL_SERVER_ERROR,
            Self::Blocked | Self::Refused | Self::AgeRestricted | Self::Unavailable => StatusCode::BAD_GATEWAY,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiError {
    pub kind: ErrorKind,
    /// Yalnızca log içindir, kullanıcıya gösterilmez.
    #[serde(default)]
    pub detail: String,
}

impl ApiError {
    pub fn new(kind: ErrorKind, detail: impl fmt::Display) -> Self {
        Self { kind, detail: detail.to_string() }
    }
    pub fn internal(detail: impl fmt::Display) -> Self {
        Self::new(ErrorKind::Internal, detail)
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.detail)
    }
}
impl std::error::Error for ApiError {}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.kind.status(), Json(self)).into_response()
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ResolveRequest {
    /// Arama metni veya bağlantı.
    pub query: String,
    /// Aramada istenen sonuç sayısı.
    #[serde(default = "one")]
    pub limit: usize,
    /// İlk sonuç hemen çalacak.
    #[serde(default)]
    pub play_now: bool,
}

fn one() -> usize {
    1
}

/// Bu parçaya benzeyenler istenir (otomatik çalma).
#[derive(Debug, Serialize, Deserialize)]
pub struct RelatedRequest {
    pub url: String,
}

/// Yakında çalacak parça; resolver ses adresini önceden bulur.
#[derive(Debug, Serialize, Deserialize)]
pub struct PrepareRequest {
    pub url: String,
}

/// Botun Gateway'den aldığı ses izni; player bununla LiveKit'e bağlanır.
#[derive(Clone, Serialize, Deserialize)]
pub struct ConnectRequest {
    pub endpoint: String,
    pub token: String,
    pub e2ee_key: Option<String>,
    pub guild_id: String,
    pub voice_channel_id: String,
    /// Oynatıcı bildirimlerinin yazılacağı kanal.
    pub text_channel_id: String,
    pub volume: u8,
    /// Biri konuşunca müzik kısılsın mı.
    #[serde(default)]
    pub duck: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopMode {
    #[default]
    Off,
    Track,
    Queue,
    /// Çalan parça bir kez daha çalar, sonra tekrar kapanır.
    Once,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type", content = "value")]
pub enum PlayerCommand {
    Enqueue(Vec<Track>),
    /// İlk parçası çalmaya başlamış listenin kalanı. O arada durdurulduysa çalmaz, durdurulan kuyruğa eklenir.
    EnqueueRest(Vec<Track>),
    Pause,
    Resume,
    Skip,
    /// Kuyruktaki bu sıraya atlar, 1'den başlar.
    SkipTo(usize),
    Previous,
    /// Çalanı keser, kuyruğu boşaltır.
    Stop,
    Clear,
    Shuffle,
    /// Kuyruktaki sıra, 1'den başlar.
    Remove(usize),
    /// Kuyruktaki parçayı bir sıradan başka sıraya taşır, 1'den başlar.
    Move(usize, usize),
    Volume(u8),
    Loop(LoopMode),
    /// Çalan parçada bu saniyeye gider.
    Seek(u64),
    /// Biri konuşunca müziği kısma açık/kapalı.
    Duck(bool),
    Sound(Sound),
    State,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    #[default]
    None,
    /// Hızlı ve ince
    Nightcore,
    /// Yavaş, kalın ve yankılı
    Slowed,
    /// 8D: ses çevrede döner
    Around,
}

/// Sesle oynama ayarı: bas kademesi ve onunla birlikte açılabilen tek efekt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sound {
    pub bass: u8,
    pub effect: Effect,
}

impl Sound {
    pub const MAX_BASS: u8 = 5;

    /// Parçanın çalma hızı, yüzde.
    pub fn speed_percent(self) -> u64 {
        match self.effect {
            Effect::Nightcore => 120,
            Effect::Slowed => 85,
            Effect::None | Effect::Around => 100,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlayerState {
    pub current: Option<Track>,
    pub position_secs: u64,
    pub paused: bool,
    pub volume: u8,
    pub loop_mode: LoopMode,
    pub queue: Vec<Track>,
    #[serde(default)]
    pub sound: Sound,
}

/// Player'ın bota gönderdiği olay.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlayerEvent {
    pub connection_id: String,
    pub guild_id: String,
    pub text_channel_id: String,
    pub kind: PlayerEventKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum PlayerEventKind {
    TrackStarted { track: Track },
    TrackFailed { track: Track, error: ErrorKind },
    QueueEnded { last: Option<Track> },
    /// Uzun süre bir şey çalmadı; bot kanaldan çıkmalı.
    Idle,
    /// LiveKit bağlantısı koptu, oturum silindi.
    Disconnected,
}

/// Çalma listesi ya da albüm.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListInfo {
    /// Aynı listenin farklı bağlantıları tek adreste toplanır.
    pub url: String,
    pub title: String,
    pub image: Option<String>,
}

/// Resim kartlarındaki ikonlar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardIcon {
    Clock,
    Disc,
    Headphones,
    Artist,
    Trophy,
    Streak,
    Song,
    List,
    House,
    Globe,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CardStat {
    pub icon: CardIcon,
    pub label: String,
    pub value: String,
}

/// `!profil` kartı. Arka plan ve avatar yoksa yerleri boş kalmaz, çizilir.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProfileCard {
    pub background: Option<String>,
    pub avatar: Option<String>,
    pub name: String,
    /// İsmin altındaki kısa söz.
    pub line: String,
    /// En fazla altı kutu.
    pub stats: Vec<CardStat>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CardItem {
    pub icon: CardIcon,
    pub image: Option<String>,
    pub title: String,
    pub detail: String,
}

/// `!top` kartı: her satırda en fazla dört kapak, iki satır.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TopCard {
    pub background: Option<String>,
    pub rows: Vec<Vec<CardItem>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RankPerson {
    /// Sırası, 1'den başlar.
    pub place: u64,
    pub name: String,
    pub avatar: Option<String>,
    pub time: String,
    pub detail: String,
    /// Kartı isteyen kişi.
    pub me: bool,
}

/// `!sıralama` kartı: ilk üç kişi büyük, en fazla sekiz kişi altta satır halinde.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RankCard {
    pub background: Option<String>,
    pub icon: CardIcon,
    pub title: String,
    pub people: Vec<RankPerson>,
}

/// Çalışma klasöründeki `.env`'i yükler ve logu açar.
pub fn init(service: &str) {
    dotenvy::dotenv().ok();
    let filter = tracing_subscriber::EnvFilter::try_from_env("LOG")
        .unwrap_or_else(|_| "info,livekit=warn,libwebrtc=warn,webrtc_sys=warn".into());
    tracing_subscriber::fmt().with_env_filter(filter).with_target(false).init();
    tracing::info!("{service} başlıyor");
}

/// Boş bırakılan ayar, hiç yazılmamış sayılır.
pub fn env_opt(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

pub fn env_req(name: &str) -> anyhow::Result<String> {
    env_opt(name).with_context(|| format!(".env dosyasında {name} boş"))
}

pub fn env_or<T: std::str::FromStr>(name: &str, default: T) -> anyhow::Result<T> {
    match env_opt(name) {
        Some(v) => v.parse().map_err(|_| anyhow::anyhow!("{name} değeri geçersiz: {v}")),
        None => Ok(default),
    }
}

/// Servisler arası anahtar. Kısa anahtar kabul edilmez.
pub fn internal_secret() -> anyhow::Result<String> {
    let secret = env_req("INTERNAL_SECRET")?;
    anyhow::ensure!(secret.len() >= 32, "INTERNAL_SECRET en az 32 karakter olmalı");
    Ok(secret)
}

async fn require_secret(State(secret): State<Arc<str>>, req: Request, next: Next) -> Response {
    let given = req.headers().get(AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or("");
    let given = given.strip_prefix("Bearer ").unwrap_or("").as_bytes();
    let expected = secret.as_bytes();
    // Süre farkından anahtar tahmin edilemesin diye bütün baytlar karşılaştırılır.
    let same = given.len() == expected.len()
        && given.iter().zip(expected).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0;
    if same { next.run(req).await } else { StatusCode::UNAUTHORIZED.into_response() }
}

/// `/health` herkese açık, geri kalan yollar anahtar ister. Kapanma sinyalinde açık istekler biter.
pub async fn serve(addr: &str, secret: &str, routes: Router) -> anyhow::Result<()> {
    let addr: SocketAddr = addr.parse().with_context(|| format!("adres geçersiz: {addr}"))?;
    let app = routes
        .layer(middleware::from_fn_with_state(Arc::<str>::from(secret), require_secret))
        .route("/health", get(|| async { "ok" }));
    let listener = tokio::net::TcpListener::bind(addr).await.with_context(|| format!("{addr} açılamadı"))?;
    tracing::info!("dinleniyor: {addr}");
    // Uzun süren ses akışları kapanışı sonsuza dek bekletmesin.
    tokio::select! {
        r = axum::serve(listener, app).into_future() => r?,
        _ = shutdown_signal() => tracing::info!("kapanıyor"),
    }
    Ok(())
}

pub async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).expect("SIGTERM dinlenemedi");
        tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await.ok();
    }
}
