//! Spotify bağlantıları: listeler anahtar varsa resmi API'den (`spotify_api`), yoksa herkese açık sayfanın önizleme bilgisinden (ad, sanatçı, süre) parça çıkarır
//! ve YouTube'daki karşılığını seçer. Spotify'dan ses alınmaz.

use std::{collections::HashMap, sync::Mutex, time::{Duration, Instant}};

use common::{ApiError, ErrorKind, Track};
use futures_util::StreamExt;
use reqwest::Client;
use url::Url;

use crate::spotify_api::Api;

/// Sayfa, liste ne kadar uzun olursa olsun ilk 30 şarkıyı verir.
const PARALLEL_PAGES: usize = 5;
const MAX_PAGE: usize = 4 * 1024 * 1024;
const MAX_REMEMBERED: usize = 2000;
/// Aynı liste bu süre içinde Spotify'a yeniden sorulmaz.
const LIST_LIFETIME: Duration = Duration::from_secs(600);
const MAX_LISTS: usize = 50;
/// Bunun altındaki aday yanlış şarkıdır.
const MIN_SCORE: i32 = 20;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Track,
    Album,
    Playlist,
}

pub struct Spotify {
    http: Client,
    api: Option<Api>,
    /// Liste kimliği -> alındığı an ve şarkıları
    lists: Mutex<HashMap<String, (Instant, Vec<Track>)>>,
    /// Şarkı kimliği -> parça bilgisi
    tracks: Mutex<HashMap<String, Track>>,
}

/// Spotify bağlantısı değilse `None`.
pub fn parse(text: &str) -> Option<(Kind, String)> {
    let url = Url::parse(text.trim()).ok()?;
    let parts: Vec<&str> = if url.scheme() == "spotify" {
        url.path().split(':').collect()
    } else if matches!(url.scheme(), "http" | "https") && url.host_str() == Some("open.spotify.com") {
        // Bazı bağlantılarda dil parçası olur: /intl-tr/track/...
        url.path_segments()?.filter(|p| !p.is_empty() && !p.starts_with("intl-")).collect()
    } else {
        return None;
    };
    let [kind, id] = parts[..] else { return None };
    let kind = match kind {
        "track" => Kind::Track,
        "album" => Kind::Album,
        "playlist" => Kind::Playlist,
        _ => return None,
    };
    (id.len() == 22 && id.bytes().all(|b| b.is_ascii_alphanumeric())).then(|| (kind, id.to_owned()))
}

impl Spotify {
    pub fn new() -> anyhow::Result<Self> {
        let http = Client::builder().timeout(Duration::from_secs(12)).user_agent("tebhos-muzik link preview").build()?;
        let api = Api::from_env(http.clone());
        tracing::info!("Spotify API {}", if api.is_some() { "açık" } else { "kapalı" });
        Ok(Self { http, api, lists: Mutex::default(), tracks: Mutex::default() })
    }

    pub async fn resolve(&self, kind: Kind, id: &str, on_first: &(dyn Fn(&Track) + Sync)) -> Result<Vec<Track>, ApiError> {
        if kind == Kind::Track {
            return Ok(vec![self.track(id).await?]);
        }
        if let Some(tracks) = self.full_list(kind, id, on_first).await {
            return Ok(tracks);
        }
        let folder = if kind == Kind::Album { "album" } else { "playlist" };
        let html = self.page(folder, id).await?;
        let ids: Vec<String> = meta(&html, "music:song")
            .iter()
            .filter_map(|link| parse(link))
            .filter(|(kind, _)| *kind == Kind::Track)
            .map(|(_, id)| id)
            .collect();
        let mut pages = futures_util::stream::iter(ids).map(|id| async move { self.track(&id).await }).buffered(PARALLEL_PAGES);
        let mut tracks = Vec::new();
        while let Some(page) = pages.next().await {
            // Birkaç şarkı okunamazsa liste yine çalar.
            let Ok(track) = page else { continue };
            if tracks.is_empty() {
                on_first(&track);
            }
            tracks.push(track);
        }
        if tracks.is_empty() {
            return Err(ApiError::new(ErrorKind::NotFound, "Spotify listesi boş veya okunamadı"));
        }
        Ok(tracks)
    }

    fn keep(&self, track: &Track) {
        if let Some((_, id)) = parse(&track.url) {
            remember(&self.tracks, &id, track.clone());
        }
    }

    /// Listenin tamamı. API yoksa veya yanıt vermezse `None`: ilk 30 şarkılık sayfaya dönülür.
    async fn full_list(&self, kind: Kind, id: &str, on_first: &(dyn Fn(&Track) + Sync)) -> Option<Vec<Track>> {
        let api = self.api.as_ref()?;
        if let Some((at, tracks)) = self.lists.lock().unwrap().get(id)
            && at.elapsed() < LIST_LIFETIME
        {
            return Some(tracks.clone());
        }
        let known_first = |track: &Track| {
            self.keep(track);
            on_first(track);
        };
        let tracks = match api.list(kind, id, &known_first).await {
            Ok(tracks) if !tracks.is_empty() => tracks,
            Ok(_) => return None,
            Err(e) => {
                tracing::warn!("Spotify API: {e:#}");
                return None;
            }
        };
        // Şarkı sırası gelince sayfası ayrıca açılmasın.
        tracks.iter().for_each(|track| self.keep(track));
        let mut lists = self.lists.lock().unwrap();
        lists.retain(|_, (at, _)| at.elapsed() < LIST_LIFETIME);
        if lists.len() < MAX_LISTS {
            lists.insert(id.to_owned(), (Instant::now(), tracks.clone()));
        }
        Some(tracks)
    }

    pub async fn track(&self, id: &str) -> Result<Track, ApiError> {
        if let Some(track) = self.tracks.lock().unwrap().get(id) {
            return Ok(track.clone());
        }
        let html = self.page("track", id).await?;
        let track = parse_track(&html, id).ok_or_else(|| ApiError::new(ErrorKind::NotFound, "Spotify sayfasında şarkı bilgisi yok"))?;
        remember(&self.tracks, id, track.clone());
        Ok(track)
    }

    async fn page(&self, folder: &str, id: &str) -> Result<String, ApiError> {
        let failed = |e: reqwest::Error| {
            ApiError::new(if e.is_timeout() { ErrorKind::Timeout } else { ErrorKind::Internal }, format!("Spotify: {e}"))
        };
        let mut response = self.http.get(format!("https://open.spotify.com/{folder}/{id}")).send().await.map_err(failed)?;
        let status = response.status().as_u16();
        match status {
            200 => {}
            404 => return Err(ApiError::new(ErrorKind::NotFound, "Spotify sayfası yok")),
            403 | 429 => return Err(ApiError::new(ErrorKind::Blocked, format!("Spotify {status}"))),
            _ => return Err(ApiError::internal(format!("Spotify {status}"))),
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(failed)? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_PAGE {
                return Err(ApiError::internal("Spotify sayfası beklenenden büyük"));
            }
        }
        Ok(String::from_utf8_lossy(&body).into_owned())
    }
}

fn remember<T>(map: &Mutex<HashMap<String, T>>, id: &str, value: T) {
    let mut map = map.lock().unwrap();
    if map.len() >= MAX_REMEMBERED {
        map.clear();
    }
    map.insert(id.to_owned(), value);
}

fn parse_track(html: &str, id: &str) -> Option<Track> {
    let first = |key: &str| meta(html, key).into_iter().find(|v| !v.is_empty());
    let title = first("og:title")?;
    let artist = first("music:musician_description")
        .or_else(|| first("og:description")?.split(" · ").next().map(str::to_owned));
    Some(Track {
        title: artist.as_ref().map(|a| format!("{a} - {title}")).unwrap_or(title),
        url: format!("https://open.spotify.com/track/{id}"),
        duration_secs: first("music:duration").and_then(|d| d.parse().ok()),
        uploader: artist,
        thumbnail: first("og:image"),
        requested_by: String::new(),
    })
}

/// `<meta name="KEY" content="...">` değerleri.
fn meta(html: &str, key: &str) -> Vec<String> {
    let starts = [format!("name=\"{key}\" content=\""), format!("property=\"{key}\" content=\"")];
    let values = html.split("<meta ").skip(1).filter_map(|tag| {
        let rest = starts.iter().find_map(|s| tag.strip_prefix(s.as_str()))?;
        Some(unescape(rest.split('"').next()?))
    });
    values.collect()
}

fn unescape(text: &str) -> String {
    let mut out = text.to_owned();
    for (code, plain) in [("&quot;", "\""), ("&#x27;", "'"), ("&#39;", "'"), ("&lt;", "<"), ("&gt;", ">"), ("&amp;", "&")] {
        out = out.replace(code, plain);
    }
    out
}

/// Küçük harfli kelimeler; Türkçe "I/İ/ı" farkı eşleşmeyi bozmasın.
fn words(text: &str) -> Vec<String> {
    let text = text.to_lowercase().replace("i\u{307}", "i").replace('ı', "i");
    text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_owned).collect()
}

/// Arama sonuçlarından aynı kaydı seçer: ad, sanatçı ve süre tutmalı; konser, cover gibi sürümler istenmedikçe elenir.
pub fn best_match<'a>(wanted: &Track, found: &'a [Track]) -> Option<&'a Track> {
    const OTHER_VERSIONS: [&str; 16] = [
        "live", "canli", "konser", "concert", "cover", "karaoke", "remix", "slowed", "sped", "speed", "nightcore", "8d",
        "instrumental", "enstrumantal", "reaction", "hour",
    ];
    let artist = words(wanted.uploader.as_deref().unwrap_or_default());
    let title = wanted.title.split_once(" - ").map(|(_, t)| t).unwrap_or(&wanted.title);
    // " - Remastered 2009" ve "(feat. X)" YouTube adında çoğu zaman bulunmaz.
    let core = words(title.split(" - ").next().unwrap_or(title).split(" (").next().unwrap_or(title));
    let all = words(&wanted.title);
    let score = |(place, track): (usize, &Track)| {
        let name = words(&track.title);
        let near = words(&format!("{} {}", track.title, track.uploader.as_deref().unwrap_or_default()));
        let share = |part: &[String], of: &[String]| {
            if part.is_empty() { 0 } else { (part.iter().filter(|w| of.contains(w)).count() * 100 / part.len()) as i32 }
        };
        let length = match (wanted.duration_secs, track.duration_secs) {
            (Some(a), Some(b)) => match a.abs_diff(b) {
                0..=3 => 40,
                4..=10 => 30,
                11..=25 => 10,
                far => -(far.min(160) as i32) / 2,
            },
            _ => 0,
        };
        let other = OTHER_VERSIONS.iter().any(|w| name.iter().any(|n| n == w) && !all.iter().any(|a| a == w));
        share(&core, &name) * 3 / 10 + share(&artist, &near) / 4 + length - if other { 40 } else { 0 } - place as i32 * 2
    };
    let best = found.iter().enumerate().map(|c| (score(c), c.1)).max_by_key(|(s, _)| *s)?;
    (best.0 >= MIN_SCORE).then_some(best.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "4uLU6hMCjMI75M1A2tKUQC";

    fn track(title: &str, uploader: &str, secs: u64) -> Track {
        Track {
            title: title.into(), url: title.into(), duration_secs: Some(secs), uploader: Some(uploader.into()),
            thumbnail: None, requested_by: String::new(),
        }
    }

    #[test]
    fn links() {
        for ok in ["https://open.spotify.com/track/ID?si=x", "https://open.spotify.com/intl-tr/track/ID", "spotify:track:ID"] {
            assert_eq!(parse(&ok.replace("ID", ID)), Some((Kind::Track, ID.into())), "{ok}");
        }
        assert_eq!(parse(&format!("https://open.spotify.com/playlist/{ID}")).unwrap().0, Kind::Playlist);
        for bad in ["https://open.spotify.com/artist/ID", "https://evil.com/track/ID", "https://open.spotify.com.evil.net/track/ID",
            "https://open.spotify.com/track/../x", "https://youtu.be/abc", "tarkan"] {
            assert_eq!(parse(&bad.replace("ID", ID)), None, "{bad}");
        }
    }

    #[test]
    fn preview_becomes_a_track() {
        let html = r#"<meta property="og:title" content="Rock &amp; Roll"/><meta name="music:duration" content="214"/>
            <meta name="music:musician_description" content="Led Zeppelin"/><meta property="og:image" content="resim"/>"#;
        let t = parse_track(html, ID).unwrap();
        assert_eq!((t.title.as_str(), t.duration_secs), ("Led Zeppelin - Rock & Roll", Some(214)));
        assert!(parse_track("<html></html>", ID).is_none());
    }

    #[test]
    fn right_recording_wins() {
        let wanted = track("Tarkan - Kuzu Kuzu", "Tarkan", 234);
        let found = [
            track("Tarkan - Kuzu Kuzu (Canlı)", "Tarkan", 236), track("KUZU KUZU karaoke", "Karaoke TR", 234),
            track("TARKAN - Kuzu Kuzu (Official Video)", "Tarkan", 240), track("Kuzu Kuzu 1 hour", "x", 3600),
        ];
        assert_eq!(best_match(&wanted, &found).unwrap().url, found[2].url);
        assert!(best_match(&wanted, &[track("Yemek tarifi", "Mutfak", 600)]).is_none());
        assert!(best_match(&wanted, &[]).is_none());
        // Konser kaydı istenmişse elenmez.
        let live = track("Queen - Radio Ga Ga (Live Aid)", "Queen", 245);
        assert!(best_match(&live, &[track("Queen - Radio Ga Ga (Live Aid 1985)", "Queen Official", 250)]).is_some());
    }
}
