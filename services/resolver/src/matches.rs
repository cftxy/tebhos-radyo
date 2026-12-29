//! Parçaların bulunan YouTube karşılıkları. Diskte tutulur; aynı şarkı yeniden aranmaz.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Mutex,
};

use url::Url;

const MAX_MATCHES: usize = 10_000;

pub struct Matches {
    file: PathBuf,
    /// Parça adresi -> YouTube adresi
    known: Mutex<HashMap<String, String>>,
}

impl Matches {
    /// Dosya yoksa veya bozuksa boş başlar; en kötü durumda şarkılar yeniden aranır.
    pub fn open(folder: &Path) -> Self {
        let file = folder.join("eslesmeler.json");
        let known: HashMap<String, String> = match std::fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                tracing::warn!("eşleşmeler okunamadı: {e}");
                HashMap::new()
            }),
            Err(_) => HashMap::new(),
        };
        tracing::info!("{} eşleşme hatırlanıyor", known.len());
        Self { file, known: Mutex::new(known) }
    }

    pub fn get(&self, track: &str) -> Option<Url> {
        self.known.lock().unwrap().get(track).and_then(|url| Url::parse(url).ok())
    }

    pub fn insert(&self, track: &str, url: &Url) {
        let mut known = self.known.lock().unwrap();
        if known.len() >= MAX_MATCHES
            && let Some(any) = known.keys().next().cloned()
        {
            known.remove(&any);
        }
        known.insert(track.to_owned(), url.to_string());
        self.save(&known);
    }

    pub fn remove(&self, track: &str) {
        let mut known = self.known.lock().unwrap();
        known.remove(track);
        self.save(&known);
    }

    /// Kayıt yazılamazsa müzik durmaz, yalnızca hatırlama kaybolur.
    fn save(&self, known: &HashMap<String, String>) {
        let write = || -> std::io::Result<()> {
            if let Some(folder) = self.file.parent() {
                std::fs::create_dir_all(folder)?;
            }
            // Yazma yarıda kesilirse eski dosya kalsın.
            let part = self.file.with_extension("tmp");
            std::fs::write(&part, serde_json::to_vec(known)?)?;
            std::fs::rename(&part, &self.file)
        };
        if let Err(e) = write() {
            tracing::warn!("eşleşmeler yazılamadı: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn survives_restart_and_forgets() {
        let folder = std::env::temp_dir().join(format!("eslesme-{}", std::process::id()));
        let url = Url::parse("https://www.youtube.com/watch?v=aqz-KE-bpKQ").unwrap();
        let matches = Matches::open(&folder);
        matches.insert("a", &url);
        matches.insert("b", &url);
        matches.remove("b");
        let reopened = Matches::open(&folder);
        assert_eq!((reopened.get("a"), reopened.get("b")), (Some(url), None));
        std::fs::write(folder.join("eslesmeler.json"), "bozuk").unwrap();
        assert!(Matches::open(&folder).get("a").is_none());
        std::fs::remove_dir_all(folder).unwrap();
    }
}
