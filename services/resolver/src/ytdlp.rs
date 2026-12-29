use std::{
    path::PathBuf,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use axum::body::Body;
use common::{ApiError, ErrorKind, MAX_PLAYLIST, Track, env_opt, env_or};
use serde_json::Value;
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdout, Command},
    sync::{OwnedSemaphorePermit, Semaphore, SemaphorePermit},
    time::timeout,
};
use url::Url;

use crate::{
    early::Early,
    matches::Matches,
    prepared::{Prepared, trimmed},
    saved::{MAX_SONG, Saved},
    search::Search,
    spotify::{self, Kind, Spotify},
};

/// Sıra bu süreden uzun beklerse kullanıcıya "yoğun" denir.
const WAIT_FOR_SLOT: Duration = Duration::from_secs(5);
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(30);
const FIRST_BYTE_TIMEOUT: Duration = Duration::from_secs(40);

/// YouTube doğrudan dosyada birkaç saniye bekletiyor ve ara ara 403 veriyor; HLS'te ikisi de görülmedi.
const PREFERRED_FORMAT: &str = "ba[protocol^=m3u8]/ba/b";
const FALLBACK_FORMAT: &str = "ba[protocol^=http]/ba/b";
/// yt-dlp'nin varsayılan istemcilerinden en hızlısı; tek başına sorulunca süre yarıya iner.
/// Yanıt vermezse yedek denemede hepsi kullanılır.
const FAST_CLIENT: [&str; 2] = ["--extractor-args", "youtube:player_client=visionos"];
const INFO_FILE: &str = "bilgi.json";
/// yt-dlp videonun süresini buraya yazar; inen ses bununla karşılaştırılır.
const LENGTH_FILE: &str = "sure.txt";
const SAVE_LENGTH: [&str; 3] = ["--print-to-file", "before_dl:%(duration)s", LENGTH_FILE];
const COPY_FILE: &str = "kopya.ses";

/// yt-dlp, HLS parçalarını çalışma klasörüne hep aynı adla yazar. Klasör ayrı olmazsa
/// aynı anda inen şarkılar birbirine karışır.
struct WorkDir(PathBuf);

impl WorkDir {
    fn root() -> PathBuf {
        std::env::temp_dir().join("tebhos-muzik-resolver")
    }

    fn create() -> std::io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let dir = Self::root().join(name);
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

pub struct YtDlp {
    bin: String,
    proxy: Option<String>,
    spotify: Spotify,
    search: Search,
    matches: Matches,
    prepared: Prepared,
    early: Early,
    saved: Arc<Saved>,
    resolve_slots: Semaphore,
    stream_slots: Arc<Semaphore>,
}

impl YtDlp {
    pub fn web(&self) -> &reqwest::Client {
        self.search.web()
    }

    pub fn from_env() -> anyhow::Result<Self> {
        let proxy = env_opt("PROXY_URL");
        if let Some(p) = &proxy {
            let parsed = Url::parse(p).map_err(|_| anyhow::anyhow!("PROXY_URL geçersiz"))?;
            anyhow::ensure!(
                matches!(parsed.scheme(), "http" | "https" | "socks5" | "socks5h"),
                "PROXY_URL http, https veya socks5 ile başlamalı"
            );
        }
        // Önceki çalışmadan kalan geçici parçalar.
        std::fs::remove_dir_all(WorkDir::root()).ok();
        tracing::info!("proxy {}", if proxy.is_some() { "açık" } else { "kapalı" });
        let data = PathBuf::from(env_or("DATA_DIR", "data".to_owned())?);
        Ok(Self {
            bin: env_or("YTDLP_PATH", "yt-dlp".to_owned())?,
            search: Search::new(proxy.as_deref())?,
            proxy,
            spotify: Spotify::new()?,
            matches: Matches::open(&data),
            saved: Arc::new(Saved::from_env(&data)?),
            prepared: Prepared::default(),
            early: Early::default(),
            resolve_slots: Semaphore::new(env_or("MAX_RESOLVES", 4)?),
            stream_slots: Arc::new(Semaphore::new(env_or("MAX_STREAMS", 50)?)),
        })
    }

    /// Eksik yt-dlp ilk şarkıda değil, açılışta fark edilsin.
    pub async fn check(&self) {
        match Command::new(&self.bin).arg("--version").output().await {
            Ok(out) => tracing::info!("yt-dlp {}", String::from_utf8_lossy(&out.stdout).trim()),
            Err(e) => tracing::error!("yt-dlp çalıştırılamadı ({}): {e}", self.bin),
        }
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.bin);
        // Makinedeki kişisel yt-dlp ayarları bota karışmasın.
        cmd.args(["--ignore-config", "--no-warnings", "--no-progress", "--socket-timeout", "15"]);
        if let Some(proxy) = &self.proxy {
            cmd.args(["--proxy", proxy]);
        }
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        cmd
    }

    /// `play_now`: ilk parça hemen çalacak; uzun listenin sonu beklenmeden indirmesi başlar.
    /// `tell`: Spotify listesinin ilk parçası, listenin kalanı gelmeden bildirilir.
    pub async fn resolve(
        self: &Arc<Self>,
        query: &str,
        limit: usize,
        play_now: bool,
        tell: &(dyn Fn(&Track) + Sync),
    ) -> Result<Vec<Track>, ApiError> {
        if let Some((kind, id)) = spotify::parse(query) {
            let _slot = slot(&self.resolve_slots).await?;
            let on_first = |first: &Track| {
                if play_now {
                    self.clone().start_early(&first.url);
                }
                tell(first);
            };
            return self.spotify.resolve(kind, &id, &on_first).await;
        }
        if !looks_like_url(query) {
            return self.search(query, limit).await;
        }
        self.list(checked_url(query)?.as_str(), "--no-playlist", MAX_PLAYLIST).await
    }

    async fn search(&self, query: &str, limit: usize) -> Result<Vec<Track>, ApiError> {
        let turn = slot(&self.resolve_slots).await?;
        match self.search.find(query, limit).await {
            Ok(tracks) => return Ok(tracks),
            Err(e) if e.kind == ErrorKind::Blocked => return Err(e),
            Err(e) => tracing::info!("hızlı arama olmadı, yt-dlp deneniyor: {e}"),
        }
        drop(turn);
        self.list(&format!("ytsearch{limit}:{query}"), "--no-playlist", MAX_PLAYLIST).await
    }

    /// Sesin alınacağı adres. Yalnızca adı bilinen parçanın YouTube karşılığı ilk çalışta aranır, sonra hatırlanır.
    async fn playable(&self, url: &str) -> Result<Url, ApiError> {
        if let Some(known) = self.matches.get(url) {
            return Ok(known);
        }
        let wanted = if let Some((Kind::Track, id)) = spotify::parse(url) {
            self.spotify.track(&id).await?
        } else {
            let url = checked_url(url)?;
            match named_track(&url) {
                Some(track) => track,
                None => return Ok(url),
            }
        };
        let found = self.search(&wanted.title, 6).await?;
        let best = spotify::best_match(&wanted, &found)
            .ok_or_else(|| ApiError::new(ErrorKind::NotFound, format!("YouTube karşılığı yok: {}", wanted.title)))?;
        tracing::info!("eşleşti: {} -> {}", wanted.title, best.title);
        let found = checked_url(&best.url)?;
        self.matches.insert(url, &found);
        Ok(found)
    }

    /// YouTube'un bu parça için hazırladığı karışım listesi, parçanın kendisi hariç.
    pub async fn related(&self, url: &str) -> Result<Vec<Track>, ApiError> {
        let id = youtube_id(&self.playable(url).await?)
            .ok_or_else(|| ApiError::new(ErrorKind::Unsupported, "yalnızca YouTube parçaları için var"))?;
        let mix = format!("https://www.youtube.com/watch?v={id}&list=RD{id}");
        let mut tracks = self.list(&mix, "--yes-playlist", 25).await?;
        tracks.retain(|t| Url::parse(&t.url).ok().and_then(|u| youtube_id(&u)).as_deref() != Some(&id));
        Ok(tracks)
    }

    async fn list(&self, target: &str, playlist: &str, max: usize) -> Result<Vec<Track>, ApiError> {
        let _slot = slot(&self.resolve_slots).await?;
        let mut cmd = self.command();
        cmd.args(["--flat-playlist", playlist, "--dump-single-json", "--playlist-end"]);
        // "--" sonrası seçenek sayılmaz; kullanıcı metniyle komut satırı seçeneği verilemez.
        cmd.arg(max.to_string()).arg("--").arg(target);
        let json: Value = serde_json::from_slice(&self.output(cmd).await?).map_err(ApiError::internal)?;
        let tracks = parse_tracks(&json);
        if tracks.is_empty() { Err(ApiError::new(ErrorKind::NotFound, target)) } else { Ok(tracks) }
    }

    /// Kısa süren bir yt-dlp işinin çıktısı.
    async fn output(&self, mut cmd: Command) -> Result<Vec<u8>, ApiError> {
        let child = cmd.spawn().map_err(|e| ApiError::internal(format!("yt-dlp açılamadı: {e}")))?;
        let out = timeout(RESOLVE_TIMEOUT, child.wait_with_output())
            .await
            .map_err(|_| ApiError::new(ErrorKind::Timeout, "yt-dlp araması uzadı"))?
            .map_err(ApiError::internal)?;
        if !out.status.success() {
            return Err(self.failure(&String::from_utf8_lossy(&out.stderr)));
        }
        Ok(out.stdout)
    }

    /// Ses, yt-dlp'nin içinden akar. Adresi ffmpeg'e vermiyoruz: böylece proxy tek yerde kalır
    /// ve indirme, adresi alan IP'den yapılır.
    pub async fn stream(&self, url: &str) -> Result<Body, ApiError> {
        if let Some(started) = self.early.take(&canonical(url)).await {
            return started;
        }
        self.open(url).await
    }

    /// İndirmeyi istenmeden başlatır. Liste bağlantısında hangi parçanın çalacağı belli olmadığından bir şey yapmaz.
    pub fn start_early(self: Arc<Self>, url: &str) {
        let key = canonical(url);
        let list = match spotify::parse(&key) {
            Some((kind, _)) => kind != Kind::Track,
            None => checked_url(&key).map_or(true, |u| is_youtube(&u) && youtube_id(&u).is_none() && named_track(&u).is_none()),
        };
        if !list {
            let ytdlp = self.clone();
            self.early.begin(key.clone(), async move { ytdlp.open(&key).await });
        }
    }

    /// Parça saklandıysa video kimliği. Dışarı istek atmaz.
    fn saved_id(&self, url: &str) -> Option<String> {
        let video = self.matches.get(url).or_else(|| checked_url(url).ok().filter(is_youtube))?;
        youtube_id(&video).filter(|id| self.saved.has(id))
    }

    async fn open(&self, url: &str) -> Result<Body, ApiError> {
        if let Some(id) = self.saved_id(url)
            && let Some(body) = self.saved.read(&id).await
        {
            return Ok(body);
        }
        // Hazırlık sürüyorsa bitmesi beklenir; baştan başlamaktan kısadır.
        if let Some(info) = self.prepared.get(url).await {
            match self.stream_ready(&info).await {
                Ok(body) => return Ok(body),
                Err(e) if e.kind == ErrorKind::Blocked => return Err(e),
                Err(e) => {
                    tracing::info!("hazır adres çalışmadı, yeniden alınıyor: {e}");
                    self.prepared.remove(url);
                }
            }
        }
        let known = self.matches.get(url);
        let result = self.stream_from(&self.playable(url).await?).await;
        let gone = result.as_ref().is_err_and(|e| matches!(e.kind, ErrorKind::NotFound | ErrorKind::Unavailable));
        let Some(known) = known.filter(|_| gone) else { return result };
        // Hatırlanan video silinmiş olabilir: bir kez yeniden aranır.
        self.matches.remove(url);
        let again = self.playable(url).await?;
        if again == known { result } else { self.stream_from(&again).await }
    }

    /// Parçanın ses adresini önceden bulur. Başarısızsa bir şey kaybolmaz: çalarken yeniden denenir.
    pub async fn prepare(&self, url: &str) {
        if self.saved_id(url).is_some() {
            return;
        }
        let find = async {
            let video = self.playable(url).await?;
            let _slot = slot(&self.resolve_slots).await?;
            let mut cmd = self.command();
            cmd.args(["--quiet", "--no-playlist", "--match-filters", "!is_live", "--dump-single-json"]).args(FAST_CLIENT);
            cmd.args(["-f", PREFERRED_FORMAT, "--"]).arg(video.as_str());
            let json: Value = serde_json::from_slice(&self.output(cmd).await?).map_err(ApiError::internal)?;
            trimmed(json).ok_or_else(|| ApiError::internal("yt-dlp ses adresi vermedi"))
        };
        if let Err(e) = self.prepared.fill(url, find).await {
            tracing::info!("önceden hazırlanamadı: {e}");
        }
    }

    async fn stream_ready(&self, info: &str) -> Result<Body, ApiError> {
        let slot = self.stream_slot().await?;
        let dir = WorkDir::create().map_err(|e| ApiError::internal(format!("geçici klasör açılamadı: {e}")))?;
        std::fs::write(dir.0.join(INFO_FILE), info).map_err(ApiError::internal)?;
        let mut cmd = self.command();
        cmd.args(["--quiet", "-o", "-", "-f", PREFERRED_FORMAT, "--load-info-json", INFO_FILE]).args(SAVE_LENGTH);
        let id = serde_json::from_str::<Value>(info).ok().and_then(|v| Some(v["id"].as_str()?.to_owned()));
        let id = id.filter(|id| valid_id(id));
        Ok(self.body(self.start(cmd, dir).await?, slot, id).await)
    }

    async fn stream_slot(&self) -> Result<OwnedSemaphorePermit, ApiError> {
        timeout(WAIT_FOR_SLOT, self.stream_slots.clone().acquire_owned())
            .await
            .map_err(|_| ApiError::new(ErrorKind::Busy, "akış sınırı dolu"))?
            .map_err(ApiError::internal)
    }

    async fn stream_from(&self, url: &Url) -> Result<Body, ApiError> {
        let slot = self.stream_slot().await?;
        let started = match self.download(url, PREFERRED_FORMAT, &FAST_CLIENT).await {
            // Öbür biçim ve bütün istemcilerle bir kez daha denenir.
            // "Bot musun" ve hız sınırı yanıtlarında ısrar edilmez.
            Err(e) if matches!(e.kind, ErrorKind::Refused | ErrorKind::Unavailable | ErrorKind::Internal) => {
                tracing::info!("ilk yol olmadı, öbürü deneniyor: {e}");
                self.download(url, FALLBACK_FORMAT, &[]).await
            }
            other => other,
        };
        Ok(self.body(started?, slot, youtube_id(url).filter(|_| is_youtube(url))).await)
    }

    async fn download(&self, url: &Url, format: &str, extra: &[&str]) -> Result<Started, ApiError> {
        let dir = WorkDir::create().map_err(|e| ApiError::internal(format!("geçici klasör açılamadı: {e}")))?;
        let mut cmd = self.command();
        cmd.args(["--quiet", "--no-playlist", "--match-filters", "!is_live", "-o", "-", "-f", format]).args(SAVE_LENGTH).args(extra);
        cmd.arg("--").arg(url.as_str());
        self.start(cmd, dir).await
    }

    /// İndirmeyi başlatır ve ilk veriyi bekler.
    async fn start(&self, mut cmd: Command, dir: WorkDir) -> Result<Started, ApiError> {
        cmd.current_dir(&dir.0);
        let mut child = cmd.spawn().map_err(|e| ApiError::internal(format!("yt-dlp açılamadı: {e}")))?;
        let mut stdout = child.stdout.take().expect("stdout piped");
        let stderr = tokio::spawn(read_tail(child.stderr.take().expect("stderr piped")));

        // İlk veri gelmeden 200 dönmüyoruz; yoksa hata sebebi kaybolur.
        let mut first = vec![0u8; 16 * 1024];
        let n = timeout(FIRST_BYTE_TIMEOUT, stdout.read(&mut first))
            .await
            .map_err(|_| ApiError::new(ErrorKind::Timeout, "ses başlamadı"))?
            .map_err(ApiError::internal)?;
        if n == 0 {
            return Err(self.failure(&stderr.await.unwrap_or_default()));
        }
        first.truncate(n);
        Ok((child, dir, stdout, first))
    }

    /// Sesi akıtır. `id` varsa bir yandan kopyalar; parça sonuna kadar çalarsa kopya saklanır.
    async fn body(&self, (child, dir, stdout, first): Started, slot: OwnedSemaphorePermit, id: Option<String>) -> Body {
        let copy = match id.filter(|id| self.saved.enabled() && !self.saved.has(id)) {
            Some(id) => File::create(dir.0.join(COPY_FILE)).await.ok().map(|file| Copy { id, file, size: 0 }),
            None => None,
        };
        // Süreç ve sıra hakkı akışla yaşar: dinleyen bırakınca yt-dlp ve yarım kopya da gider.
        let state = (Some(first), copy, child, dir, stdout, slot, self.saved.clone());
        Body::from_stream(futures_util::stream::unfold(state, |(head, mut copy, child, dir, mut stdout, slot, saved)| async move {
            let chunk = match head {
                Some(first) => first,
                None => {
                    let mut buf = vec![0u8; 16 * 1024];
                    match stdout.read(&mut buf).await {
                        Ok(n) => buf.truncate(n),
                        Err(e) => return Some((Err(e), (Some(Vec::new()), None, child, dir, stdout, slot, saved))),
                    }
                    buf
                }
            };
            if chunk.is_empty() {
                if let Some(copy) = copy {
                    tokio::spawn(keep(copy, child, dir, saved));
                }
                return None;
            }
            if let Some(c) = &mut copy {
                c.size += chunk.len() as u64;
                if c.size > MAX_SONG || c.file.write_all(&chunk).await.is_err() {
                    copy = None;
                }
            }
            Some((Ok(chunk), (None, copy, child, dir, stdout, slot, saved)))
        }))
    }

    fn failure(&self, stderr: &str) -> ApiError {
        let mut detail = stderr.trim().chars().take(600).collect::<String>();
        if let Some(proxy) = &self.proxy {
            // Proxy adresinde parola var, loga düşmesin.
            detail = detail.replace(proxy.as_str(), "<proxy>");
        }
        ApiError::new(classify(stderr), detail)
    }
}

/// Çalışan indirme ve ilk verisi.
type Started = (Child, WorkDir, ChildStdout, Vec<u8>);

/// Çalarken yazılan kopya.
struct Copy {
    id: String,
    file: File,
    size: u64,
}

/// Biten indirmenin kopyasını denetleyip saklar. Olmazsa şarkı bir dahaki sefere yeniden iner.
async fn keep(mut copy: Copy, mut child: Child, dir: WorkDir, saved: Arc<Saved>) {
    let work = async {
        copy.file.flush().await?;
        let status = timeout(Duration::from_secs(10), child.wait()).await??;
        anyhow::ensure!(status.success(), "yt-dlp hatayla bitti");
        let length = tokio::fs::read_to_string(dir.0.join(LENGTH_FILE)).await?;
        let length = length.lines().last().unwrap_or_default().trim().parse()?;
        saved.store(&copy.id, &dir.0.join(COPY_FILE), length).await
    };
    match work.await {
        Ok(()) => tracing::info!("şarkı saklandı: {}", copy.id),
        Err(e) => tracing::info!("şarkı saklanmadı ({}): {e:#}", copy.id),
    }
}

async fn slot(slots: &Semaphore) -> Result<SemaphorePermit<'_>, ApiError> {
    timeout(WAIT_FOR_SLOT, slots.acquire())
        .await
        .map_err(|_| ApiError::new(ErrorKind::Busy, "arama sınırı dolu"))?
        .map_err(ApiError::internal)
}

/// stderr boşaltılmazsa süreç kilitlenir; yalnızca son kısmı saklanır.
async fn read_tail(mut reader: impl AsyncRead + Unpin) -> String {
    let mut tail = Vec::new();
    let mut buf = [0u8; 2048];
    while let Ok(n) = reader.read(&mut buf).await {
        if n == 0 {
            break;
        }
        tail.extend_from_slice(&buf[..n]);
        let extra = tail.len().saturating_sub(4096);
        tail.drain(..extra);
    }
    String::from_utf8_lossy(&tail).into_owned()
}

fn looks_like_url(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// Yalnızca bilinen siteler. Yoksa biri bota iç ağdaki bir adresi açtırabilir.
fn checked_url(text: &str) -> Result<Url, ApiError> {
    const HOSTS: [&str; 3] = ["youtube.com", "youtu.be", "soundcloud.com"];
    let unsupported = || ApiError::new(ErrorKind::Unsupported, "izin verilmeyen adres");
    let url = Url::parse(text).map_err(|_| unsupported())?;
    let host = url.host_str().ok_or_else(unsupported)?;
    let known = HOSTS.iter().any(|h| host == *h || host.strip_suffix(h).is_some_and(|p| p.ends_with('.')));
    let plain = url.username().is_empty() && url.password().is_none() && url.port().is_none();
    if known && plain && matches!(url.scheme(), "http" | "https") { Ok(url) } else { Err(unsupported()) }
}

fn is_youtube(url: &Url) -> bool {
    url.host_str().is_some_and(|host| host.ends_with("youtube.com") || host.ends_with("youtu.be"))
}

/// Aynı parçanın farklı yazılmış bağlantıları tek adrese iner.
fn canonical(url: &str) -> String {
    if let Some((Kind::Track, id)) = spotify::parse(url) {
        return format!("https://open.spotify.com/track/{id}");
    }
    let video = Url::parse(url).ok().filter(is_youtube).and_then(|u| youtube_id(&u));
    video.map(|id| format!("https://www.youtube.com/watch?v={id}")).unwrap_or_else(|| url.to_owned())
}

/// Dosyadan aktarılan parçanın yalnızca adı bellidir; adresi YouTube arama bağlantısıdır.
fn named_track(url: &Url) -> Option<Track> {
    let value = |key: &str| url.query_pairs().find(|(k, _)| k == key).map(|(_, v)| v.into_owned());
    if url.host_str() != Some("www.youtube.com") || url.path() != "/results" {
        return None;
    }
    let title = value("search_query").filter(|t| !t.trim().is_empty())?;
    Some(Track {
        uploader: title.split_once(" - ").map(|(artist, _)| artist.to_owned()),
        title,
        url: url.to_string(),
        duration_secs: value("sure").and_then(|s| s.parse().ok()),
        thumbnail: None,
        requested_by: String::new(),
    })
}

fn youtube_id(url: &Url) -> Option<String> {
    let id = if url.host_str()?.ends_with("youtu.be") {
        url.path().trim_start_matches('/').to_owned()
    } else {
        url.query_pairs().find(|(k, _)| k == "v")?.1.into_owned()
    };
    valid_id(&id).then_some(id)
}

/// Kimlik dosya adı da olur; başka karakter geçmemeli.
fn valid_id(id: &str) -> bool {
    id.len() == 11 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn classify(stderr: &str) -> ErrorKind {
    let s = stderr.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| s.contains(w));
    // Yaş uyarısı da "sign in to confirm" ile başlar, bu yüzden önce ona bakılır.
    if has(&["confirm your age", "age-restricted", "age restricted"]) {
        ErrorKind::AgeRestricted
    } else if has(&["not a bot", "http error 429", "too many requests"]) {
        ErrorKind::Blocked
    } else if has(&["http error 403"]) {
        ErrorKind::Refused
    } else if has(&["timed out", "timeout"]) {
        ErrorKind::Timeout
    } else if has(&["unsupported url"]) {
        ErrorKind::Unsupported
    } else if s.trim().is_empty() || has(&["unavailable", "private video", "removed", "not available", "http error 404", "does not pass filter"]) {
        ErrorKind::Unavailable
    } else {
        ErrorKind::Internal
    }
}

fn parse_tracks(json: &Value) -> Vec<Track> {
    match json["entries"].as_array() {
        Some(entries) => entries.iter().filter_map(parse_track).take(MAX_PLAYLIST).collect(),
        None => parse_track(json).into_iter().collect(),
    }
}

fn parse_track(v: &Value) -> Option<Track> {
    let text = |key: &str| v[key].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    let url = text("webpage_url").or_else(|| text("url"))?;
    checked_url(&url).ok()?;
    Some(Track {
        title: text("title").unwrap_or_else(|| "İsimsiz parça".into()),
        url,
        duration_secs: v["duration"].as_f64().map(|d| d as u64),
        uploader: text("uploader").or_else(|| text("channel")),
        thumbnail: text("thumbnail")
            .or_else(|| v["thumbnails"].as_array()?.last()?["url"].as_str().map(str::to_owned)),
        requested_by: String::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_known_hosts_pass() {
        for ok in ["https://youtu.be/abc", "https://music.youtube.com/watch?v=a", "https://soundcloud.com/a/b"] {
            assert!(checked_url(ok).is_ok(), "{ok}");
        }
        for bad in [
            "http://127.0.0.1:7101/", "http://169.254.169.254/", "https://evilyoutube.com/", "file:///etc/passwd",
            "https://youtube.com.evil.net/", "https://youtube.com@evil.net/", "https://youtube.com:8080/",
        ] {
            assert!(checked_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn work_dirs_are_separate_and_cleaned() {
        let (a, b) = (WorkDir::create().unwrap(), WorkDir::create().unwrap());
        let path = a.0.clone();
        assert_ne!(a.0, b.0);
        drop(a);
        assert!(!path.exists() && b.0.exists());
    }

    #[test]
    fn named_tracks_come_from_search_links() {
        let named = |u: &str| named_track(&Url::parse(u).unwrap());
        let t = named("https://www.youtube.com/results?search_query=Tarkan+-+Kuzu+%26+Kuzu&sure=234").unwrap();
        assert_eq!((t.title.as_str(), t.uploader.as_deref(), t.duration_secs), ("Tarkan - Kuzu & Kuzu", Some("Tarkan"), Some(234)));
        assert!(named("https://www.youtube.com/watch?v=aqz-KE-bpKQ").is_none());
        assert!(named("https://www.youtube.com/results").is_none());
    }

    #[test]
    fn same_track_same_address() {
        let video = "https://www.youtube.com/watch?v=aqz-KE-bpKQ";
        for link in ["https://youtu.be/aqz-KE-bpKQ?si=x", "https://m.youtube.com/watch?v=aqz-KE-bpKQ&list=RD1", video] {
            assert_eq!(canonical(link), video, "{link}");
        }
        assert_eq!(canonical("https://open.spotify.com/intl-tr/track/4uLU6hMCjMI75M1A2tKUQC?si=1"), "https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC");
        for same in ["https://www.youtube.com/playlist?list=PL1", "https://www.youtube.com/results?search_query=a", "https://soundcloud.com/a/b"] {
            assert_eq!(canonical(same), same);
        }
    }

    #[test]
    fn youtube_ids() {
        let id = |u: &str| youtube_id(&Url::parse(u).unwrap());
        assert_eq!(id("https://www.youtube.com/watch?v=aqz-KE-bpKQ&t=3").as_deref(), Some("aqz-KE-bpKQ"));
        assert_eq!(id("https://youtu.be/aqz-KE-bpKQ").as_deref(), Some("aqz-KE-bpKQ"));
        assert_eq!(id("https://youtube.com/watch?v=kisa"), None);
    }

    #[test]
    fn errors_get_the_right_reason() {
        assert_eq!(classify("ERROR: Sign in to confirm you're not a bot"), ErrorKind::Blocked);
        assert_eq!(classify("ERROR: Sign in to confirm your age"), ErrorKind::AgeRestricted);
        assert_eq!(classify("ERROR: [youtube] x: Video unavailable"), ErrorKind::Unavailable);
        assert_eq!(classify("Read timed out."), ErrorKind::Timeout);
        assert_eq!(classify("ERROR: unable to download video data: HTTP Error 403: Forbidden"), ErrorKind::Refused);
        assert_eq!(classify("Traceback"), ErrorKind::Internal);
    }

    #[test]
    fn playlist_skips_broken_entries() {
        let json = json!({"entries": [
            {"title": "A", "url": "https://www.youtube.com/watch?v=a", "duration": 61.0, "channel": "K",
             "thumbnails": [{"url": "kucuk"}, {"url": "buyuk"}]},
            {"title": "adresi yok"}, null
        ]});
        let tracks = parse_tracks(&json);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].duration_secs, Some(61));
        assert_eq!(tracks[0].thumbnail.as_deref(), Some("buyuk"));
    }
}
