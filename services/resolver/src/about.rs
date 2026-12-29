//! Liste ve albüm bağlantısının adı ile kapağı; sitelerin herkese açık önizleme (oEmbed) adresinden gelir.

use common::ListInfo;
use reqwest::Client;
use serde::Deserialize;
use url::Url;

use crate::spotify::{self, Kind};

#[derive(Deserialize)]
struct Preview {
    title: String,
    thumbnail_url: Option<String>,
}

/// Listenin sade adresi ve önizleme adresi. Tek şarkıysa ya da tanınmıyorsa `None`.
fn addresses(link: &str) -> Option<(String, Url)> {
    if let Some((kind, id)) = spotify::parse(link) {
        let folder = match kind {
            Kind::Track => return None,
            Kind::Album => "album",
            Kind::Playlist => "playlist",
        };
        let list = format!("https://open.spotify.com/{folder}/{id}");
        let preview = Url::parse_with_params("https://open.spotify.com/oembed", [("url", &list)]).ok()?;
        return Some((list, preview));
    }
    let url = Url::parse(link.trim()).ok()?;
    let host = url.host_str()?;
    if host != "youtu.be" && host != "youtube.com" && !host.ends_with(".youtube.com") {
        return None;
    }
    let id = url.query_pairs().find(|(name, _)| name == "list")?.1;
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return None;
    }
    let list = format!("https://www.youtube.com/playlist?list={id}");
    let preview = Url::parse_with_params("https://www.youtube.com/oembed", [("format", "json"), ("url", &list)]).ok()?;
    Some((list, preview))
}

pub async fn list(http: &Client, link: &str) -> anyhow::Result<Option<ListInfo>> {
    let Some((url, preview)) = addresses(link) else { return Ok(None) };
    let found: Preview = http.get(preview).send().await?.error_for_status()?.json().await?;
    Ok(Some(ListInfo { url, title: found.title, image: found.thumbnail_url }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_lists_have_an_address() {
        let list = |link: &str| addresses(link).map(|(list, _)| list);
        let spotify = "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M";
        assert_eq!(list(&format!("{spotify}?si=x")).as_deref(), Some(spotify));
        let youtube = "https://www.youtube.com/playlist?list=PLabc-1";
        assert_eq!(list("https://youtu.be/abc?list=PLabc-1").as_deref(), Some(youtube));
        for none in ["https://open.spotify.com/track/37i9dQZF1DXcBWIGoYBM5M", "https://www.youtube.com/watch?v=abc", "https://eviltube.com/?list=a", "https://youtube.com/?list=a%26b", "tarkan"] {
            assert_eq!(list(none), None, "{none}");
        }
    }
}
