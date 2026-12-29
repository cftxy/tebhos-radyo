//! announcer: `guncellemeler/` klasörüne eklenen her notu webhook ile kanala bir kez gönderir.

use std::{
    collections::{BTreeSet, HashSet},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, bail, ensure};
use axum::Router;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use url::Url;

const CHECK_EVERY: Duration = Duration::from_secs(20);

struct Announcer {
    http: Client,
    /// İçinde gizli anahtar var, loga yazılmaz.
    webhook: String,
    notes: PathBuf,
    sent_file: PathBuf,
    /// Kanalın reddettiği notlar; servis yeniden başlayana kadar tekrar denenmez.
    rejected: HashSet<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::init("announcer");
    let secret = common::internal_secret()?;
    let addr = common::env_or("ANNOUNCER_ADDR", "127.0.0.1:7103".to_owned())?;
    let api = common::env_or("TEBHOS_API", "https://api.tebhos.com".to_owned())?;
    let webhook = common::env_opt("UPDATES_WEBHOOK_URL").map(|w| webhook_address(&api, &w)).transpose()?;
    let work = async {
        let Some(webhook) = webhook else {
            tracing::warn!("UPDATES_WEBHOOK_URL boş, güncelleme notu gönderilmeyecek");
            return std::future::pending().await;
        };
        let data = PathBuf::from(common::env_or("DATA_DIR", "data".to_owned())?);
        let mut announcer = Announcer {
            http: Client::builder().timeout(Duration::from_secs(20)).build()?,
            webhook,
            notes: PathBuf::from(common::env_or("NOTES_DIR", "guncellemeler".to_owned())?),
            sent_file: data.join("gonderilen-notlar.json"),
            rejected: HashSet::new(),
        };
        loop {
            if let Err(e) = announcer.send_new().await {
                tracing::warn!("güncelleme notu gönderilemedi: {e:#}");
            }
            tokio::time::sleep(CHECK_EVERY).await;
        }
    };
    tokio::select! {
        result = work => result,
        result = common::serve(&addr, &secret, Router::new()) => result,
    }
}

/// Yapıştırılan bağlantıdan yalnızca kimlik ve anahtar alınır; istek hep TEBHOS API'sine gider.
fn webhook_address(api: &str, link: &str) -> anyhow::Result<String> {
    let url = Url::parse(link).ok().context("UPDATES_WEBHOOK_URL geçerli bir bağlantı değil")?;
    let host = url.host_str().unwrap_or_default();
    ensure!(host == "tebhos.com" || host.ends_with(".tebhos.com"), "UPDATES_WEBHOOK_URL bir TEBHOS bağlantısı değil");
    let parts: Vec<&str> = url.path().trim_end_matches('/').split('/').collect();
    let [.., "webhooks", id, token] = parts[..] else { bail!("UPDATES_WEBHOOK_URL webhook bağlantısı değil") };
    ensure!(!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) && !token.is_empty(), "UPDATES_WEBHOOK_URL eksik");
    Ok(format!("{api}/v1/webhooks/{id}/{token}?wait=true"))
}

impl Announcer {
    /// Gönderilmemiş notları dosya adı sırasıyla gönderir. Geçici hatada durur ki sıra bozulmasın.
    async fn send_new(&mut self) -> anyhow::Result<()> {
        let mut sent = read_sent(&self.sent_file)?;
        for name in note_names(&self.notes)? {
            if sent.contains(&name) || self.rejected.contains(&name) {
                continue;
            }
            let text = std::fs::read_to_string(self.notes.join(&name)).with_context(|| name.clone())?;
            if text.trim().is_empty() {
                continue;
            }
            if !self.post(text.trim()).await? {
                self.rejected.insert(name);
                continue;
            }
            tracing::info!("gönderildi: {name}");
            sent.insert(name);
            // Yazma yarıda kesilirse eski liste kalsın, notlar baştan gönderilmesin.
            let part = self.sent_file.with_extension("tmp");
            std::fs::write(&part, serde_json::to_vec_pretty(&sent)?)?;
            std::fs::rename(&part, &self.sent_file)?;
        }
        Ok(())
    }

    /// Kanal içeriği kalıcı olarak reddederse `false`.
    async fn post(&self, text: &str) -> anyhow::Result<bool> {
        let body = json!({"content": text, "allowed_mentions": {"parse": []}});
        for _ in 0..4 {
            let response = self.http.post(&self.webhook).json(&body).send().await.map_err(|e| e.without_url())?;
            let status = response.status();
            if status.is_success() {
                return Ok(true);
            }
            let answer: Value = response.json().await.unwrap_or_default();
            if status == StatusCode::TOO_MANY_REQUESTS {
                let wait = answer["retry_after"].as_f64().unwrap_or(5.0).clamp(0.1, 60.0);
                tokio::time::sleep(Duration::from_secs_f64(wait)).await;
                continue;
            }
            let code = answer["code"].as_str().unwrap_or("?");
            if status == StatusCode::BAD_REQUEST {
                tracing::error!("not reddedildi, metin çok uzun olabilir: {code}");
                return Ok(false);
            }
            bail!("webhook {status} {code}");
        }
        bail!("hız sınırı aşılamadı")
    }
}

fn read_sent(path: &Path) -> anyhow::Result<BTreeSet<String>> {
    match std::fs::read(path) {
        Ok(text) => serde_json::from_slice(&text).context("gönderilen notlar listesi bozuk"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(e) => Err(e.into()),
    }
}

fn note_names(dir: &Path) -> anyhow::Result<BTreeSet<String>> {
    let files = std::fs::read_dir(dir).with_context(|| format!("{} açılamadı", dir.display()))?;
    let names = files.filter_map(|f| f.ok()?.file_name().into_string().ok());
    Ok(names.filter(|n| n.ends_with(".md")).collect())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{Json, extract::State, response::IntoResponse, routing::post};

    use super::*;

    type Seen = Arc<Mutex<Vec<String>>>;

    /// İlk istek hız sınırına takılır, "bozuk" reddedilir.
    async fn channel(State(seen): State<Seen>, Json(body): Json<Value>) -> impl IntoResponse {
        let text = body["content"].as_str().unwrap().to_owned();
        let mut seen = seen.lock().unwrap();
        seen.push(text.clone());
        match text.as_str() {
            _ if seen.len() == 1 => (StatusCode::TOO_MANY_REQUESTS.as_u16(), json!({"retry_after": 0.1})),
            "bozuk" => (400, json!({"code": "INVALID"})),
            _ => (200, json!({"id": "1"})),
        }
        .into_reply()
    }

    trait Reply {
        fn into_reply(self) -> axum::response::Response;
    }
    impl Reply for (u16, Value) {
        fn into_reply(self) -> axum::response::Response {
            (axum::http::StatusCode::from_u16(self.0).unwrap(), Json(self.1)).into_response()
        }
    }

    #[tokio::test]
    async fn each_note_is_sent_once_in_order() {
        let seen = Seen::default();
        let app = Router::new().route("/v1/webhooks/1/gizli", post(channel)).with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });

        let dir = std::env::temp_dir().join(format!("muzik-notlar-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        for (name, text) in [("2.md", "iki\n"), ("1.md", "bozuk"), ("0.md", "sıfır"), ("not.txt", "değil"), ("3.md", " ")] {
            std::fs::write(dir.join(name), text).unwrap();
        }
        let open = || Announcer {
            http: Client::new(),
            webhook: webhook_address(&api, "https://tebhos.com/api/webhooks/1/gizli").unwrap(),
            notes: dir.clone(),
            sent_file: dir.join("gonderilen.json"),
            rejected: HashSet::new(),
        };
        let mut announcer = open();
        announcer.send_new().await.unwrap();
        announcer.send_new().await.unwrap();
        assert_eq!(*seen.lock().unwrap(), ["sıfır", "sıfır", "bozuk", "iki"]);
        // Yeniden başlayınca gönderilenler tekrar gitmez.
        std::fs::remove_file(dir.join("1.md")).unwrap();
        std::fs::write(dir.join("4.md"), "dört").unwrap();
        open().send_new().await.unwrap();
        assert_eq!(seen.lock().unwrap()[4..], ["dört"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn only_tebhos_webhooks_are_accepted() {
        let address = |link: &str| webhook_address("https://api.tebhos.com", link);
        for ok in ["https://api.tebhos.com/v1/webhooks/12/abc", "https://tebhos.com/api/webhooks/12/abc/"] {
            assert_eq!(address(ok).unwrap(), "https://api.tebhos.com/v1/webhooks/12/abc?wait=true");
        }
        for bad in ["", "abc", "https://eviltebhos.com/webhooks/12/abc", "https://tebhos.com/channels/12/3", "https://tebhos.com/webhooks/x/abc"] {
            assert!(address(bad).is_err(), "{bad}");
        }
    }
}
