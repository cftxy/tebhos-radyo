//! Tek parçanın ses hattı: resolver akışı -> ffmpeg -> 10 ms'lik PCM kareleri.

use std::process::Stdio;

use common::{ApiError, ErrorKind, PrepareRequest};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::mpsc,
    task::JoinHandle,
};

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: u32 = 2;
pub const SAMPLES_PER_CHANNEL: u32 = SAMPLE_RATE / 100;
const FRAME_BYTES: usize = (SAMPLES_PER_CHANNEL * CHANNELS) as usize * 2;
/// Kanal dolunca indirme kendiliğinden bekler (2 saniyelik ses).
const BUFFERED_FRAMES: usize = 200;
/// Kaynağa çıkmadan ses yolunu sınayan 10 saniyelik ton.
pub const TEST_TONE: &str = "test:tone";

pub enum Chunk {
    Frame(Vec<i16>),
    End(Result<(), ApiError>),
}

#[derive(Clone)]
pub struct Source {
    pub http: reqwest::Client,
    pub resolver_url: String,
    pub secret: String,
    pub ffmpeg: String,
}

impl Source {
    /// Hazırlık isteği; sonucu beklenmez, olmazsa parça yine çalar.
    pub fn prepare(&self, url: &str) {
        if url == TEST_TONE {
            return;
        }
        let request = self.http.post(format!("{}/prepare", self.resolver_url)).bearer_auth(&self.secret);
        let request = request.json(&PrepareRequest { url: url.to_owned() });
        tokio::spawn(async move { request.send().await.ok() });
    }
}

pub struct Pipeline {
    rx: mpsc::Receiver<Chunk>,
    task: JoinHandle<()>,
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        // Görev düşünce ffmpeg (kill_on_drop) ve HTTP akışı da kapanır.
        self.task.abort();
    }
}

impl Pipeline {
    pub fn start(source: Source, url: String, from_secs: u64) -> Self {
        let (tx, rx) = mpsc::channel(BUFFERED_FRAMES);
        let task = tokio::spawn(async move {
            let result = pump(&source, &url, from_secs, &tx).await;
            tx.send(Chunk::End(result)).await.ok();
        });
        Self { rx, task }
    }

    /// İptal edilmesi güvenli: beklerken kesilirse kare kaybolmaz.
    pub async fn next(&mut self) -> Chunk {
        self.rx.recv().await.unwrap_or_else(|| Chunk::End(Err(ApiError::internal("ses hattı kapandı"))))
    }
}

async fn pump(source: &Source, url: &str, from_secs: u64, tx: &mpsc::Sender<Chunk>) -> Result<(), ApiError> {
    let test = url == TEST_TONE;
    let mut cmd = Command::new(&source.ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error"]);
    if test {
        cmd.args(["-f", "lavfi", "-i", "sine=frequency=440:duration=10"]);
    } else {
        cmd.args(["-i", "pipe:0"]);
    }
    if from_secs > 0 {
        // Akış geri sarılamaz; ffmpeg baştan okuyup bu kadarını atar.
        cmd.args(["-ss", &from_secs.to_string()]);
    }
    cmd.args(["-vn", "-f", "s16le", "-ar", "48000", "-ac", "2", "pipe:1"]);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);

    let mut response = None;
    if !test {
        let r = source
            .http
            .get(format!("{}/stream", source.resolver_url))
            .query(&[("url", url)])
            .bearer_auth(&source.secret)
            .send()
            .await
            .map_err(|e| ApiError::internal(format!("resolver'a ulaşılamadı: {e}")))?;
        if !r.status().is_success() {
            return Err(r.json().await.unwrap_or_else(ApiError::internal));
        }
        response = Some(r);
    }

    let mut ffmpeg = cmd.spawn().map_err(|e| ApiError::internal(format!("ffmpeg açılamadı: {e}")))?;
    let mut stdin = ffmpeg.stdin.take().expect("stdin piped");
    let mut stdout = ffmpeg.stdout.take().expect("stdout piped");
    let mut stderr = ffmpeg.stderr.take().expect("stderr piped");

    let feed = async move {
        while let Some(r) = response.as_mut() {
            match r.chunk().await {
                Ok(Some(bytes)) if stdin.write_all(&bytes).await.is_ok() => {}
                Ok(_) => break,
                Err(e) => {
                    tracing::warn!("ses akışı yarıda kesildi: {e}");
                    break;
                }
            }
        }
        // stdin burada kapanır, ffmpeg parçanın bittiğini anlar.
    };
    let read = async {
        let mut frames = 0u64;
        let mut buf = vec![0u8; FRAME_BYTES];
        while stdout.read_exact(&mut buf).await.is_ok() {
            let pcm = buf.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect();
            if tx.send(Chunk::Frame(pcm)).await.is_err() {
                break;
            }
            frames += 1;
        }
        frames
    };
    let errors = async {
        let mut text = Vec::new();
        stderr.read_to_end(&mut text).await.ok();
        String::from_utf8_lossy(&text).chars().take(400).collect::<String>()
    };
    let (_, frames, errors) = tokio::join!(feed, read, errors);
    if frames == 0 {
        return Err(ApiError::new(ErrorKind::Unavailable, format!("ffmpeg ses üretmedi: {errors}")));
    }
    Ok(())
}
