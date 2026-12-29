//! TEBHOS Gateway bağlantısı: kimlik, kalp atışı, kopunca kaldığı yerden devam.

use std::time::Duration;

use anyhow::{Context, bail};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::{
    sync::mpsc,
    time::{Instant, interval_at, sleep, timeout},
};
use tokio_tungstenite::{connect_async, tungstenite::Message};

pub struct Event {
    pub name: String,
    pub data: Value,
}

enum Exit {
    /// Oturum duruyor, Resume denenir.
    Resume,
    /// Oturum bitti, yeniden Identify gerekir.
    Identify,
    /// Ayar değişmeden tekrar denemenin anlamı yok.
    Fatal(String),
}

#[derive(Default)]
struct Session {
    id: Option<String>,
    seq: Option<u64>,
    /// Son bağlantı hazır olduysa bekleme süresi sıfırlanır.
    was_ready: bool,
}

/// `commands` içindeki hazır yükleri Gateway'e yollar. Yalnızca kalıcı hatada döner.
pub async fn run(
    url: String,
    token: String,
    events: mpsc::Sender<Event>,
    mut commands: mpsc::Receiver<Value>,
) -> anyhow::Result<()> {
    let mut session = Session::default();
    let mut wait = 1;
    loop {
        session.was_ready = false;
        match connect(&url, &token, &mut session, &events, &mut commands).await {
            Ok(Exit::Fatal(reason)) => bail!("Gateway bağlantıyı reddetti: {reason}"),
            Ok(Exit::Resume) => {}
            Ok(Exit::Identify) => (session.id, session.seq) = (None, None),
            Err(e) => tracing::warn!("Gateway koptu: {e:#}"),
        }
        if events.is_closed() {
            return Ok(());
        }
        wait = if session.was_ready { 1 } else { (wait * 2).min(60) };
        tracing::info!("{wait} sn sonra yeniden bağlanılacak");
        sleep(Duration::from_secs(wait)).await;
    }
}

async fn connect(
    url: &str,
    token: &str,
    session: &mut Session,
    events: &mpsc::Sender<Event>,
    commands: &mut mpsc::Receiver<Value>,
) -> anyhow::Result<Exit> {
    let (socket, _) = timeout(Duration::from_secs(20), connect_async(url)).await.context("bağlantı uzadı")??;
    let (mut write, mut read) = socket.split();

    let hello = timeout(Duration::from_secs(20), read.next()).await.context("Hello gelmedi")?.context("soket kapandı")??;
    let hello: Value = serde_json::from_str(hello.to_text()?)?;
    let every = Duration::from_millis(hello["d"]["heartbeat_interval"].as_u64().context("Hello beklenirken başka veri geldi")?);

    let login = match (&session.id, session.seq) {
        (Some(id), Some(seq)) => json!({"op": 6, "d": {"token": token, "session_id": id, "seq": seq}}),
        _ => json!({"op": 2, "d": {
            "token": token,
            "properties": {"os": std::env::consts::OS, "browser": "tebhos-muzik", "device": "tebhos-muzik"},
            // Kullanmadığımız sık olaylar; TEBHOS'ta intent yerine bu liste var.
            "ignored_events": ["PRESENCE_UPDATE", "PRESENCE_UPDATE_BULK", "TYPING_START", "MESSAGE_UPDATE",
                               "MESSAGE_DELETE"],
        }}),
    };
    write.send(Message::text(login.to_string())).await?;

    let mut heartbeat = interval_at(Instant::now() + every / 2, every);
    let mut acked = true;
    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                if !acked {
                    // Yanıt gelmiyorsa bağlantı ölüdür, açık görünse bile.
                    tracing::warn!("kalp atışına yanıt yok");
                    return Ok(Exit::Resume);
                }
                acked = false;
                write.send(Message::text(json!({"op": 1, "d": session.seq}).to_string())).await?;
            }
            // Oturum hazır değilken gönderilen komut bağlantıyı kapattırır (4003).
            Some(command) = commands.recv(), if session.was_ready => {
                write.send(Message::text(command.to_string())).await?;
            }
            message = read.next() => {
                let text = match message.context("soket kapandı")?? {
                    Message::Text(text) => text,
                    Message::Close(frame) => return Ok(on_close(frame.map(|f| (f.code.into(), f.reason.to_string())))),
                    _ => continue,
                };
                let mut payload: Value = serde_json::from_str(&text)?;
                match payload["op"].as_u64() {
                    Some(0) => {
                        let name = payload["t"].as_str().unwrap_or_default().to_owned();
                        let data = payload["d"].take();
                        if name == "READY" {
                            session.id = data["session_id"].as_str().map(str::to_owned);
                            session.was_ready = true;
                        } else if name == "RESUMED" {
                            tracing::info!("oturum kaldığı yerden sürüyor");
                            session.was_ready = true;
                        }
                        let seq = payload["s"].as_u64();
                        if events.send(Event { name, data }).await.is_err() {
                            return Ok(Exit::Resume);
                        }
                        session.seq = seq.or(session.seq);
                    }
                    Some(1) => write.send(Message::text(json!({"op": 1, "d": session.seq}).to_string())).await?,
                    Some(7) => return Ok(Exit::Resume),
                    Some(9) => return Ok(Exit::Identify),
                    Some(11) => acked = true,
                    // Reddedilen ses katılımı; olay gibi iletilir.
                    Some(12) => {
                        events.send(Event { name: "GATEWAY_ERROR".into(), data: payload["d"].take() }).await.ok();
                    }
                    _ => {}
                }
            }
        }
    }
}

fn on_close(frame: Option<(u16, String)>) -> Exit {
    let Some((code, reason)) = frame else { return Exit::Resume };
    tracing::warn!("Gateway kapattı: {code} {reason}");
    match code {
        4004 => Exit::Fatal("token geçersiz, .env içindeki TEBHOS_BOT_TOKEN'ı yenile".into()),
        4010..=4012 => Exit::Fatal(format!("{code} {reason}")),
        4002 | 4005 | 4007 => Exit::Identify,
        _ => Exit::Resume,
    }
}
