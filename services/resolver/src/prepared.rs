//! Yakında çalacak parçaların önceden bulunan ses adresleri.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use common::ApiError;
use serde_json::{Value, json};

/// YouTube adresleri birkaç saat geçerli; bundan eskisi kullanılmaz.
const LIFETIME: Duration = Duration::from_secs(3600);
const MAX_PREPARED: usize = 200;

struct Ready {
    at: Instant,
    info: Arc<str>,
}

type Slot = Arc<tokio::sync::Mutex<Option<Ready>>>;

#[derive(Default)]
pub struct Prepared {
    /// Parça adresi -> yt-dlp bilgisi. Hazırlık sürerken kilit tutulur.
    slots: Mutex<HashMap<String, Slot>>,
}

fn fresh(ready: &Option<Ready>) -> Option<&Ready> {
    ready.as_ref().filter(|r| r.at.elapsed() < LIFETIME)
}

impl Prepared {
    /// Hazırlık sürüyorsa bitmesini bekler.
    pub async fn get(&self, url: &str) -> Option<Arc<str>> {
        let slot = self.slots.lock().unwrap().get(url).cloned()?;
        let ready = slot.lock().await;
        fresh(&ready).map(|r| r.info.clone())
    }

    /// Aynı parça için aynı anda tek hazırlık yapılır.
    pub async fn fill(&self, url: &str, find: impl Future<Output = Result<String, ApiError>>) -> Result<(), ApiError> {
        let slot = {
            let mut slots = self.slots.lock().unwrap();
            // Kilitli olanlar hâlâ hazırlanıyor.
            slots.retain(|_, slot| slot.try_lock().map_or(true, |ready| fresh(&ready).is_some()));
            if slots.len() >= MAX_PREPARED {
                return Ok(());
            }
            slots.entry(url.to_owned()).or_default().clone()
        };
        let mut ready = slot.lock().await;
        if fresh(&ready).is_none() {
            *ready = Some(Ready { at: Instant::now(), info: find.await?.into() });
        }
        Ok(())
    }

    pub fn remove(&self, url: &str) {
        self.slots.lock().unwrap().remove(url);
    }
}

/// Yalnızca seçilen biçim kalır: tam bilgi parça başına yüzlerce KB tutar.
pub fn trimmed(mut info: Value) -> Option<String> {
    let chosen = info["format_id"].as_str()?.to_owned();
    let formats = info["formats"].as_array()?.iter().filter(|f| f["format_id"] == chosen.as_str()).cloned().collect::<Vec<_>>();
    if formats.is_empty() {
        return None;
    }
    let fields = info.as_object_mut()?;
    for unused in ["requested_formats", "requested_downloads", "automatic_captions", "subtitles", "thumbnails", "heatmap", "description"] {
        fields.remove(unused);
    }
    fields.insert("formats".into(), json!(formats));
    Some(info.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_chosen_format_stays() {
        let info = json!({ "id": "a", "format_id": "234", "thumbnails": [1], "formats": [{ "format_id": "1" }, { "format_id": "234", "url": "u" }] });
        let kept: Value = serde_json::from_str(&trimmed(info).unwrap()).unwrap();
        assert_eq!(kept, json!({ "id": "a", "format_id": "234", "formats": [{ "format_id": "234", "url": "u" }] }));
        // Canlı yayın elenince yt-dlp boş yanıt verir.
        assert!(trimmed(Value::Null).is_none());
    }

    #[tokio::test]
    async fn waits_for_running_work_and_does_it_once() {
        let prepared = Arc::new(Prepared::default());
        assert!(prepared.get("a").await.is_none());
        let other = prepared.clone();
        let work = tokio::spawn(async move {
            other.fill("a", async {
                tokio::time::sleep(Duration::from_millis(80)).await;
                Ok("bilgi".to_owned())
            }).await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(prepared.get("a").await.as_deref(), Some("bilgi"));
        work.await.unwrap().unwrap();
        prepared.fill("a", async { panic!("ikinci kez aranmamalı") }).await.unwrap();
        assert!(prepared.fill("b", async { Err(ApiError::internal("x")) }).await.is_err());
        assert!(prepared.get("b").await.is_none());
        prepared.remove("a");
        assert!(prepared.get("a").await.is_none());
    }
}
