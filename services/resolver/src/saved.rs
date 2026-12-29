//! Çalınan şarkıların sunucudaki kopyaları. Ad, YouTube video kimliğidir; aynı video iki kez saklanmaz.
//! Yer dolunca en uzun süredir çalınmayan silinir.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Mutex,
    time::SystemTime,
};

use axum::body::Body;
use common::{env_or, env_opt};
use tokio::process::Command;
use tokio_util::io::ReaderStream;

/// Bundan büyük dosya (yaklaşık bir saatten uzun yayın) saklanmaz.
pub const MAX_SONG: u64 = 64 * 1024 * 1024;
const DEFAULT_LIMIT_MB: u64 = 4096;
/// Ses, videonun yazan süresinden en çok bu kadar saniye farklı olabilir; fazlası eksik inmiştir.
const TOLERANCE: f64 = 3.0;

pub struct Saved {
    folder: PathBuf,
    limit: u64,
    ffmpeg: String,
    storing: Mutex<()>,
}

impl Saved {
    /// `SAVED_SONGS_MB=0` saklamayı kapatır.
    pub fn from_env(data: &Path) -> anyhow::Result<Self> {
        let megabytes = env_or("SAVED_SONGS_MB", DEFAULT_LIMIT_MB)?;
        let saved = Self::open(data.join("sarkilar"), megabytes * 1024 * 1024, env_opt("FFMPEG_PATH").unwrap_or_else(|| "ffmpeg".into()))?;
        let files = saved.files();
        tracing::info!("{} saklanan şarkı, {} MB / {megabytes} MB", files.len(), files.iter().map(|f| f.1).sum::<u64>() / 1024 / 1024);
        Ok(saved)
    }

    fn open(folder: PathBuf, limit: u64, ffmpeg: String) -> anyhow::Result<Self> {
        fs::create_dir_all(&folder)?;
        let saved = Self { folder, limit, ffmpeg, storing: Mutex::default() };
        // Sınır küçültüldüyse fazlası açılışta gider.
        saved.make_room(0);
        Ok(saved)
    }

    pub fn enabled(&self) -> bool {
        self.limit > 0
    }

    fn path(&self, id: &str) -> PathBuf {
        self.folder.join(format!("{id}.ses"))
    }

    pub fn has(&self, id: &str) -> bool {
        self.enabled() && self.path(id).exists()
    }

    pub async fn read(&self, id: &str) -> Option<Body> {
        if !self.has(id) {
            return None;
        }
        let file = fs::File::options().read(true).append(true).open(self.path(id)).ok()?;
        // Silme sırası son çalınma zamanına göredir.
        file.set_modified(SystemTime::now()).ok();
        Some(Body::from_stream(ReaderStream::with_capacity(tokio::fs::File::from_std(file), 16 * 1024)))
    }

    /// Dosya eksiksizse saklar.
    pub async fn store(&self, id: &str, file: &Path, expected_secs: f64) -> anyhow::Result<()> {
        let actual = self.seconds(file).await?;
        anyhow::ensure!((actual - expected_secs).abs() <= TOLERANCE, "eksik indi: {actual:.0}/{expected_secs:.0} sn");
        let _turn = self.storing.lock().unwrap();
        if self.has(id) {
            return Ok(());
        }
        let size = fs::metadata(file)?.len();
        anyhow::ensure!(size <= self.limit, "dosya sınırdan büyük");
        self.make_room(size);
        // Kopyalama yarıda kesilirse eksik dosya şarkı sanılmasın.
        let part = self.folder.join("yarim.tmp");
        fs::copy(file, &part)?;
        fs::rename(&part, self.path(id))?;
        Ok(())
    }

    /// Dosyayı baştan sona çözer; bozuksa hata verir.
    async fn seconds(&self, file: &Path) -> anyhow::Result<f64> {
        let mut cmd = Command::new(&self.ffmpeg);
        cmd.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"]).arg(file).args(["-vn", "-f", "null", "-progress", "pipe:1", "-"]);
        let out = cmd.stdin(Stdio::null()).kill_on_drop(true).output().await?;
        anyhow::ensure!(out.status.success(), "ffmpeg dosyayı okuyamadı");
        let text = String::from_utf8_lossy(&out.stdout);
        let micros = text.lines().filter_map(|l| l.strip_prefix("out_time_us=")?.trim().parse::<f64>().ok()).next_back();
        Ok(micros.ok_or_else(|| anyhow::anyhow!("süre okunamadı"))? / 1_000_000.0)
    }

    /// Şarkıların son çalınma zamanı, boyutu ve yolu.
    fn files(&self) -> Vec<(SystemTime, u64, PathBuf)> {
        let entries = fs::read_dir(&self.folder).into_iter().flatten().flatten();
        let songs = entries.filter(|e| e.path().extension().is_some_and(|x| x == "ses"));
        songs.filter_map(|e| e.metadata().ok().and_then(|m| Some((m.modified().ok()?, m.len(), e.path())))).collect()
    }

    fn make_room(&self, needed: u64) {
        let mut files = self.files();
        files.sort();
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        for (_, size, path) in files {
            if total + needed <= self.limit {
                break;
            }
            // Çalmakta olan dosya silinse de Linux'ta sonuna kadar okunur.
            match fs::remove_file(&path) {
                Ok(()) => total -= size,
                Err(e) => tracing::warn!("saklanan şarkı silinemedi: {e}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn oldest_goes_first_and_playing_renews() {
        let folder = std::env::temp_dir().join(format!("sarkilar-{}", std::process::id()));
        let saved = Saved::open(folder.clone(), 30, "ffmpeg".into()).unwrap();
        let add = |id: &str, age: u64| {
            fs::write(saved.path(id), [0; 10]).unwrap();
            let file = fs::File::options().append(true).open(saved.path(id)).unwrap();
            file.set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
        };
        add("a", 300);
        add("b", 200);
        add("c", 100);
        let body = axum::body::to_bytes(saved.read("a").await.unwrap(), 100).await.unwrap();
        assert_eq!(body.len(), 10);
        saved.make_room(10);
        assert!(saved.has("a") && !saved.has("b") && saved.has("c"));
        assert!(saved.read("yok").await.is_none());
        // Sınır sıfırsa saklama kapalıdır ve eskiler temizlenir.
        let off = Saved::open(folder.clone(), 0, "ffmpeg".into()).unwrap();
        assert!(!off.has("a") && off.files().is_empty());
        fs::remove_dir_all(folder).unwrap();
    }
}
