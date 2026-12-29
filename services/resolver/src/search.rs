//! Hızlı YouTube araması: yt-dlp'nin attığı isteği süreç açmadan atar.
//! Yanıt beklenmedikse çağıran yt-dlp ile arar.

use std::time::Duration;

use anyhow::Context;
use common::{ApiError, ErrorKind, Track};
use reqwest::{Client, Proxy, StatusCode};
use serde_json::{Value, json};

const ADDRESS: &str = "https://www.youtube.com/youtubei/v1/search?prettyPrint=false";
const CLIENT_VERSION: &str = "2.20260708.00.00";
/// Yalnızca videolar.
const ONLY_VIDEOS: &str = "EgIQAfABAQ==";

pub struct Search {
    http: Client,
}

impl Search {
    pub fn new(proxy: Option<&str>) -> anyhow::Result<Self> {
        let mut http = Client::builder().timeout(Duration::from_secs(5)).pool_idle_timeout(Duration::from_secs(240));
        if let Some(proxy) = proxy {
            // Hata metninde adres, dolayısıyla parola olabilir.
            http = http.proxy(Proxy::all(proxy).ok().context("PROXY_URL geçersiz")?);
        }
        Ok(Self { http: http.build()? })
    }

    /// Proxy ayarlıysa oradan geçen istemci.
    pub fn web(&self) -> &Client {
        &self.http
    }

    pub async fn find(&self, query: &str, limit: usize) -> Result<Vec<Track>, ApiError> {
        let client = json!({ "clientName": "WEB", "clientVersion": CLIENT_VERSION, "hl": "en" });
        let body = json!({ "context": { "client": client }, "query": query, "params": ONLY_VIDEOS });
        let failed = |e: reqwest::Error| ApiError::internal(e.without_url());
        let response = self.http.post(ADDRESS).json(&body).send().await.map_err(failed)?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::TOO_MANY_REQUESTS => return Err(ApiError::new(ErrorKind::Blocked, "YouTube araması 429")),
            status => return Err(ApiError::internal(format!("YouTube araması {status}"))),
        }
        let json: Value = response.json().await.map_err(failed)?;
        let mut tracks = Vec::new();
        collect(&json, &mut tracks);
        tracks.truncate(limit);
        if tracks.is_empty() { Err(ApiError::new(ErrorKind::NotFound, "aramada video yok")) } else { Ok(tracks) }
    }
}

/// Sonuçlar iç içe bölümlerdedir; bölümlerin düzeni değişse de videolar bulunur.
fn collect(json: &Value, tracks: &mut Vec<Track>) {
    match json {
        Value::Object(fields) => {
            for (name, value) in fields {
                if name == "videoRenderer" { tracks.extend(parse(value)) } else { collect(value, tracks) }
            }
        }
        Value::Array(items) => items.iter().for_each(|item| collect(item, tracks)),
        _ => {}
    }
}

fn parse(video: &Value) -> Option<Track> {
    let id = video["videoId"].as_str()?;
    let title: String = video["title"]["runs"].as_array()?.iter().filter_map(|run| run["text"].as_str()).collect();
    // Süresi olmayanlar canlı yayındır, çalınamaz.
    let duration = seconds(video["lengthText"]["simpleText"].as_str()?)?;
    Some(Track {
        title,
        url: format!("https://www.youtube.com/watch?v={id}"),
        duration_secs: Some(duration),
        uploader: video["ownerText"]["runs"][0]["text"].as_str().map(str::to_owned),
        thumbnail: Some(format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg")),
        requested_by: String::new(),
    })
}

/// "1:02:03" -> 3723
fn seconds(text: &str) -> Option<u64> {
    text.split(':').try_fold(0u64, |total, part| total.checked_mul(60)?.checked_add(part.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn videos_are_found_in_any_section() {
        let video = |id: &str, length: Value| json!({ "videoRenderer": { "videoId": id, "lengthText": length,
            "title": { "runs": [{ "text": "Bu " }, { "text": "Akşam" }] }, "ownerText": { "runs": [{ "text": "Duman" }] } } });
        let page = json!({ "contents": [{ "reklam": {} }, { "bolum": { "items": [
            video("a", json!({ "simpleText": "2:55" })), video("canli", Value::Null), video("b", json!({ "simpleText": "1:02:03" }))] } }] });
        let mut tracks = Vec::new();
        collect(&page, &mut tracks);
        let found: Vec<_> = tracks.iter().map(|t| (t.url.as_str(), t.duration_secs)).collect();
        assert_eq!(found, [("https://www.youtube.com/watch?v=a", Some(175)), ("https://www.youtube.com/watch?v=b", Some(3723))]);
        assert_eq!((tracks[0].title.as_str(), tracks[0].uploader.as_deref()), ("Bu Akşam", Some("Duman")));
        assert_eq!(seconds("canlı"), None);
    }
}
