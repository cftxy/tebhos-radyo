//! İstenmeden başlatılan indirmeler: bot kanala girerken ilk şarkı inmeye başlar, player bağlanınca devralır.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::body::Body;
use common::ApiError;
use tokio::task::JoinHandle;

/// Bu süre içinde istenmeyen indirme kapatılır.
const UNCLAIMED: Duration = if cfg!(test) { Duration::from_millis(100) } else { Duration::from_secs(20) };
const MAX_WAITING: usize = 8;

type Opening = JoinHandle<Result<Body, ApiError>>;

#[derive(Clone, Default)]
pub struct Early {
    waiting: Arc<Mutex<HashMap<String, Opening>>>,
}

impl Early {
    pub fn begin(&self, key: String, open: impl Future<Output = Result<Body, ApiError>> + Send + 'static) {
        let mut waiting = self.waiting.lock().unwrap();
        if waiting.contains_key(&key) || waiting.len() >= MAX_WAITING {
            return;
        }
        let opening = tokio::spawn(open);
        let id = opening.id();
        waiting.insert(key.clone(), opening);
        let all = self.waiting.clone();
        tokio::spawn(async move {
            tokio::time::sleep(UNCLAIMED).await;
            let mut waiting = all.lock().unwrap();
            if waiting.get(&key).is_some_and(|o| o.id() == id)
                && let Some(opening) = waiting.remove(&key)
            {
                // Bitmişse sonucu, sürüyorsa görevi düşer; ikisinde de yt-dlp kapanır.
                opening.abort();
            }
        });
    }

    /// Başlatılmış indirme varsa ilk verisini bekler ve devreder.
    pub async fn take(&self, key: &str) -> Option<Result<Body, ApiError>> {
        let opening = self.waiting.lock().unwrap().remove(key)?;
        opening.await.ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn handed_over_once_and_dropped_when_unclaimed() {
        let early = Early::default();
        early.begin("a".into(), async { Ok(Body::from("ses")) });
        early.begin("a".into(), async { panic!("ikinci kez başlamamalı") });
        assert!(early.take("a").await.unwrap().is_ok());
        assert!(early.take("a").await.is_none());
        let held = Arc::new(());
        let guard = held.clone();
        early.begin("b".into(), async move {
            let _guard = guard;
            std::future::pending().await
        });
        tokio::time::sleep(UNCLAIMED * 3).await;
        assert!(early.take("b").await.is_none());
        assert_eq!(Arc::strong_count(&held), 1);
    }
}
