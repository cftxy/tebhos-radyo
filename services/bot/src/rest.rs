//! TEBHOS HTTP API'si; yalnızca kullandığımız yollar.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use reqwest::{
    Method, RequestBuilder, StatusCode,
    multipart::{Form, Part},
};
use serde_json::{Value, json};

/// Sunucu ve üye bilgisi bu süre boyunca yeniden sorulmaz.
const INFO_LIFETIME: Duration = Duration::from_secs(300);

#[derive(Clone)]
pub struct Rest {
    http: reqwest::Client,
    base: String,
    auth: String,
    no_buttons: Arc<AtomicBool>,
    /// Yol -> alındığı an ve bilgi
    info: Arc<Mutex<HashMap<String, (Instant, Value)>>>,
}

impl Rest {
    pub fn new(base: String, token: &str) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder().timeout(Duration::from_secs(20)).build()?;
        Ok(Self { http, base, auth: format!("Bot {token}"), no_buttons: Arc::default(), info: Arc::default() })
    }

    pub async fn gateway_url(&self) -> anyhow::Result<String> {
        let info: Value = self.http.get(format!("{}/.well-known/tebhos", self.base)).send().await?.error_for_status()?.json().await?;
        let gateway = info["endpoints"]["gateway"].as_str().context("Gateway adresi bulunamadı")?;
        Ok(format!("{}/?v=1&encoding=json", gateway.trim_end_matches('/')))
    }

    /// Gönderilen mesajın ID'sini döner.
    pub async fn send(&self, channel: &str, mut body: Value, reply_to: Option<&str>) -> anyhow::Result<String> {
        if let Some(id) = reply_to {
            body["message_reference"] = json!({"message_id": id});
        }
        let sent = self.message(Method::POST, &format!("/channels/{channel}/messages"), body).await?;
        Ok(sent["id"].as_str().unwrap_or_default().to_owned())
    }

    /// Yazı ve altında resim; mesajın ID'sini döner. Dosya Ekle yetkisi gerekir.
    pub async fn send_image(&self, channel: &str, text: &str, name: &str, image: &[u8], reply_to: &str) -> anyhow::Result<String> {
        let body = json!({"content": text, "message_reference": {"message_id": reply_to}});
        let sent = self.image_message(Method::POST, &format!("/channels/{channel}/messages"), body, name, image).await?;
        Ok(sent["id"].as_str().unwrap_or_default().to_owned())
    }

    /// Mesajdaki resmin yerine yenisini koyar.
    pub async fn edit_image(&self, channel: &str, message: &str, name: &str, image: &[u8]) -> anyhow::Result<()> {
        let path = format!("/channels/{channel}/messages/{message}");
        self.image_message(Method::PATCH, &path, json!({"content": ""}), name, image).await.map(drop)
    }

    async fn image_message(&self, method: Method, path: &str, mut body: Value, name: &str, image: &[u8]) -> anyhow::Result<Value> {
        body["allowed_mentions"] = json!({"parse": []});
        body["attachments"] = json!([{"id": 0, "filename": name}]);
        let start = Instant::now();
        let add_form = |request: RequestBuilder| {
            let file = Part::bytes(image.to_vec()).file_name(name.to_owned()).mime_str("image/jpeg");
            request.multipart(Form::new().text("payload_json", body.to_string()).part("files[0]", file.expect("sabit tür")))
        };
        let sent = self.send_request(method, path, add_form).await;
        tracing::info!("{name}: {} KB, gönderim {} ms", image.len() / 1024, start.elapsed().as_millis());
        sent
    }

    pub async fn user(&self, user: &str) -> anyhow::Result<Value> {
        self.info(format!("/users/{user}")).await
    }

    pub async fn guild(&self, guild: &str) -> anyhow::Result<Value> {
        self.info(format!("/guilds/{guild}")).await
    }

    pub async fn member(&self, guild: &str, user: &str) -> anyhow::Result<Value> {
        self.info(format!("/guilds/{guild}/members/{user}")).await
    }

    async fn info(&self, path: String) -> anyhow::Result<Value> {
        if let Some((at, value)) = self.info.lock().unwrap().get(&path)
            && at.elapsed() < INFO_LIFETIME
        {
            return Ok(value.clone());
        }
        let value = self.call(Method::GET, &path, None).await?;
        let mut info = self.info.lock().unwrap();
        info.retain(|_, (at, _)| at.elapsed() < INFO_LIFETIME);
        info.insert(path, (Instant::now(), value.clone()));
        Ok(value)
    }

    pub async fn edit(&self, channel: &str, id: &str, body: Value) -> anyhow::Result<()> {
        self.message(Method::PATCH, &format!("/channels/{channel}/messages/{id}"), body).await.map(drop)
    }

    pub async fn delete(&self, channel: &str, id: &str) -> anyhow::Result<()> {
        self.call(Method::DELETE, &format!("/channels/{channel}/messages/{id}"), None).await.map(drop)
    }

    /// TEBHOS düğmeleri belgelemiyor. İlk düğmeli mesajda denenir, olmazsa bir daha gönderilmez.
    pub fn buttons_refused(&self) -> bool {
        self.no_buttons.load(Ordering::Relaxed)
    }

    async fn message(&self, method: Method, path: &str, mut body: Value) -> anyhow::Result<Value> {
        // Şarkı adındaki @everyone gibi metinler kimseye bildirim göndermesin.
        body["allowed_mentions"] = json!({"parse": []});
        let wants_buttons = body["components"].as_array().is_some_and(|c| !c.is_empty());
        if self.buttons_refused() || (method == Method::POST && !wants_buttons) {
            body.as_object_mut().map(|b| b.remove("components"));
        }
        let trying = wants_buttons && !self.buttons_refused();
        let result = self.call(method.clone(), path, Some(&body)).await;
        if !trying {
            return result;
        }
        match result {
            Ok(answer) => {
                if answer["components"].as_array().is_none_or(|c| c.is_empty()) {
                    tracing::warn!("TEBHOS düğmeleri yok saydı, tepkilere geçiliyor");
                    self.no_buttons.store(true, Ordering::Relaxed);
                }
                Ok(answer)
            }
            Err(e) if e.to_string().contains("400") => {
                body.as_object_mut().map(|b| b.remove("components"));
                let answer = self.call(method, path, Some(&body)).await?;
                tracing::warn!("TEBHOS düğmeleri reddetti ({e}), tepkilere geçiliyor");
                self.no_buttons.store(true, Ordering::Relaxed);
                Ok(answer)
            }
            Err(e) => Err(e),
        }
    }

    /// Kullanıcının mesaja eklediği dosya. Yalnızca TEBHOS'un kendi adresinden ve sınırlı boyutta indirilir.
    pub async fn attachment(&self, link: &str, max: usize) -> anyhow::Result<Vec<u8>> {
        let url = reqwest::Url::parse(link).context("ek adresi geçersiz")?;
        let host = url.host_str().unwrap_or_default();
        let ours = url.scheme() == "https" && (host == "tebhos.com" || host.ends_with(".tebhos.com"));
        // Denemede sahte sunucu kullanılır.
        if !ours && !link.starts_with(&format!("{}/", self.base)) {
            bail!("ek TEBHOS adresinde değil");
        }
        // İmzalı adres loga yazılmaz.
        let mut response = self.http.get(url).send().await.map_err(|e| e.without_url())?;
        if !response.status().is_success() {
            bail!("ek indirilemedi: {}", response.status());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| e.without_url())? {
            body.extend_from_slice(&chunk);
            if body.len() > max {
                bail!("ek çok büyük");
            }
        }
        Ok(body)
    }

    pub async fn react(&self, channel: &str, message: &str, emoji: &str) -> anyhow::Result<()> {
        let emoji: String = emoji.bytes().map(|b| format!("%{b:02X}")).collect();
        let path = format!("/channels/{channel}/messages/{message}/reactions/{emoji}/@me");
        self.call(Method::PUT, &path, None).await.map(drop)
    }

    /// Düğmeye basıldığını onaylar; `text` varsa yalnızca basan kişiye gösterilir.
    pub async fn answer_click(&self, id: &str, token: &str, text: Option<&str>) -> anyhow::Result<()> {
        let body = match text {
            Some(text) => json!({"type": 4, "data": {"content": text, "flags": 64}}),
            None => json!({"type": 6}),
        };
        self.call(Method::POST, &format!("/interactions/{id}/{token}/callback"), Some(&body)).await.map(drop)
    }

    async fn call(&self, method: Method, path: &str, body: Option<&Value>) -> anyhow::Result<Value> {
        let add_body = |request: RequestBuilder| match body {
            Some(body) => request.json(body),
            None => request,
        };
        self.send_request(method, path, add_body).await
    }

    /// `fill` her denemede yeniden çağrılır, çünkü dosyalı istek kopyalanamaz.
    async fn send_request(&self, method: Method, path: &str, fill: impl Fn(RequestBuilder) -> RequestBuilder) -> anyhow::Result<Value> {
        for _ in 0..4 {
            let request = self.http.request(method.clone(), format!("{}/v1{path}", self.base)).header("Authorization", &self.auth);
            let response = fill(request).send().await?;
            let status = response.status();
            let answer: Value = response.json().await.unwrap_or_default();
            if status == StatusCode::TOO_MANY_REQUESTS {
                // Gövdedeki süre kesirli olabilir ve başlıktan daha doğrudur.
                let wait = answer["retry_after"].as_f64().unwrap_or(1.0).clamp(0.1, 30.0);
                tokio::time::sleep(Duration::from_secs_f64(wait)).await;
                continue;
            }
            if !status.is_success() {
                bail!("{method} {path}: {status} {}", answer["code"].as_str().unwrap_or("?"));
            }
            return Ok(answer);
        }
        bail!("{method} {path}: hız sınırı aşılamadı")
    }
}
