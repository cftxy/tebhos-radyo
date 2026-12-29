//! Spotify'ın resmi API'si: açık listenin ve albümün tamamı. Yalnızca anahtar tanımlıysa kullanılır.

use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use common::{MAX_PLAYLIST, Track, env_opt};
use reqwest::{Client, StatusCode};
use serde_json::Value;
use tokio::sync::Mutex;

use crate::spotify::Kind;

const TOKEN_URL: &str = "https://accounts.spotify.com/api/token";
const API: &str = "https://api.spotify.com/v1";
/// Spotify süre söylemeden "yavaşla" derse.
const DEFAULT_PAUSE: u64 = 30;

pub struct Api {
    http: Client,
    id: String,
    secret: String,
    /// Kilit liste bitene kadar tutulur: Spotify'a aynı anda tek istek gider.
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    token: Option<(String, Instant)>,
    paused_until: Option<Instant>,
}

impl Api {
    pub fn from_env(http: Client) -> Option<Self> {
        let (id, secret) = (env_opt("SPOTIFY_CLIENT_ID")?, env_opt("SPOTIFY_CLIENT_SECRET")?);
        Some(Self { http, id, secret, state: Mutex::default() })
    }

    /// En fazla `MAX_PLAYLIST` parça.
    /// `on_first`, ilk sayfa gelir gelmez ilk parçayla çağrılır.
    pub async fn list(&self, kind: Kind, id: &str, on_first: &(dyn Fn(&Track) + Sync)) -> anyhow::Result<Vec<Track>> {
        let mut state = self.state.lock().await;
        let (path, page) = match kind {
            Kind::Playlist => (format!("playlists/{id}/items"), 100),
            Kind::Album => (format!("albums/{id}/tracks"), 50),
            Kind::Track => bail!("tek şarkı liste değildir"),
        };
        let mut tracks = Vec::new();
        for offset in (0..MAX_PLAYLIST).step_by(page) {
            let body = self.get(&mut state, &format!("{API}/{path}?limit={page}&offset={offset}")).await?;
            let items = body["items"].as_array().context("yanıtta şarkı yok")?;
            tracks.extend(items.iter().filter_map(parse_item));
            if offset == 0 && let Some(first) = tracks.first() {
                on_first(first);
            }
            if body["next"].is_null() {
                break;
            }
        }
        tracks.truncate(MAX_PLAYLIST);
        Ok(tracks)
    }

    async fn get(&self, state: &mut State, url: &str) -> anyhow::Result<Value> {
        if let Some(until) = state.paused_until.filter(|t| *t > Instant::now()) {
            bail!("istek sınırı, {} saniye daha beklenecek", until.duration_since(Instant::now()).as_secs() + 1);
        }
        let token = self.token(state).await?;
        let response = self.http.get(url).bearer_auth(token).send().await?;
        match response.status() {
            StatusCode::TOO_MANY_REQUESTS => {
                let header = response.headers().get("retry-after").and_then(|v| v.to_str().ok());
                let seconds = header.and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_PAUSE);
                state.paused_until = Instant::now().checked_add(Duration::from_secs(seconds));
                bail!("istek sınırı, {seconds} saniye beklenecek");
            }
            StatusCode::UNAUTHORIZED => {
                state.token = None;
                bail!("401");
            }
            status if !status.is_success() => bail!("{status}"),
            _ => Ok(response.json().await?),
        }
    }

    async fn token(&self, state: &mut State) -> anyhow::Result<String> {
        if let Some((token, until)) = &state.token
            && *until > Instant::now()
        {
            return Ok(token.clone());
        }
        let request = self.http.post(TOKEN_URL).basic_auth(&self.id, Some(&self.secret));
        let response = request.form(&[("grant_type", "client_credentials")]).send().await?;
        if !response.status().is_success() {
            bail!("anahtar kabul edilmedi: {}", response.status());
        }
        let body: Value = response.json().await?;
        let token = body["access_token"].as_str().context("anahtar yanıtı boş")?.to_owned();
        let life = body["expires_in"].as_u64().unwrap_or(3600).saturating_sub(60);
        state.token = Some((token.clone(), Instant::now() + Duration::from_secs(life)));
        Ok(token)
    }
}

/// Liste öğesi `{"item": şarkı}` biçimindedir, albüm öğesi şarkının kendisidir.
/// Podcast bölümleri ve kullanıcının bilgisayarındaki dosyalar atlanır.
fn parse_item(entry: &Value) -> Option<Track> {
    let song = entry.get("item").or_else(|| entry.get("track").filter(|t| t.is_object())).unwrap_or(entry);
    if song["type"] != "track" {
        return None;
    }
    let id = song["id"].as_str()?;
    let name = song["name"].as_str().filter(|n| !n.is_empty())?;
    let artists: Vec<&str> = song["artists"].as_array().into_iter().flatten().filter_map(|a| a["name"].as_str()).collect();
    let artist = (!artists.is_empty()).then(|| artists.join(", "));
    Some(Track {
        title: artist.as_ref().map(|a| format!("{a} - {name}")).unwrap_or_else(|| name.to_owned()),
        url: format!("https://open.spotify.com/track/{id}"),
        duration_secs: song["duration_ms"].as_u64().map(|ms| ms / 1000),
        uploader: artist,
        thumbnail: song["album"]["images"][0]["url"].as_str().map(str::to_owned),
        requested_by: String::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn playlist_and_album_items() {
        let song = json!({ "type": "track", "id": "abc", "name": "Kuzu Kuzu", "duration_ms": 234_900,
            "artists": [{ "name": "Tarkan" }, { "name": "X" }], "album": { "images": [{ "url": "kapak" }] } });
        let t = parse_item(&json!({ "is_local": false, "item": song })).unwrap();
        assert_eq!((t.title.as_str(), t.duration_secs, t.thumbnail.as_deref()), ("Tarkan, X - Kuzu Kuzu", Some(234), Some("kapak")));
        assert_eq!(t.url, "https://open.spotify.com/track/abc");
        assert_eq!(parse_item(&song).unwrap().title, t.title);
        for skipped in [json!({ "item": null }), json!({ "item": { "type": "episode", "id": "a", "name": "b" } }),
            json!({ "is_local": true, "item": { "type": "track", "id": null, "name": "dosya" } })] {
            assert!(parse_item(&skipped).is_none(), "{skipped}");
        }
    }

    #[tokio::test]
    async fn no_request_while_paused() {
        let api = Api { http: Client::new(), id: String::new(), secret: String::new(), state: Mutex::default() };
        api.state.lock().await.paused_until = Some(Instant::now() + Duration::from_secs(60));
        let error = api.list(Kind::Playlist, "x", &|_| {}).await.unwrap_err().to_string();
        assert!(error.contains("istek sınırı"), "{error}");
    }
}
