//! Bot yeniden başlayınca ya da Gateway oturumu düşünce müzik kaldığı yerden sürer.

use std::{path::Path, time::Duration};

use common::{ApiError, LoopMode, PlayerCommand, PlayerState, Sound};
use serde::{Deserialize, Serialize};

use crate::{App, cards};

/// Bundan eski kayıt geri yüklenmez; kimse saatler sonra müziğin kendiliğinden başlamasını beklemez.
const MAX_AGE: Duration = Duration::from_secs(600);
/// Sunucu bilgisinin gelmesi için beklenen saniye.
const WAIT_FOR_GUILD: u32 = 15;

#[derive(Debug, Serialize, Deserialize)]
pub struct Saved {
    guild: String,
    channel: String,
    text_channel: String,
    state: PlayerState,
    /// Oynatıcı kartının kanalı ve mesajı.
    card: Option<(String, String)>,
}

/// Şu an çalan oturumlar.
pub async fn snapshot(app: &App) -> Vec<Saved> {
    let mut saved = Vec::new();
    for active in app.voice.all() {
        let Ok(state) = app.services.command(&active.connection_id, PlayerCommand::State).await else { continue };
        let card = app.cards.location(&active.connection_id);
        app.cards.forget(&active.connection_id);
        if state.current.is_some() {
            saved.push(Saved {
                guild: active.guild_id, channel: active.channel_id, text_channel: active.text_channel_id, state, card,
            });
        }
    }
    saved
}

pub fn store(path: &Path, saved: &[Saved]) -> anyhow::Result<()> {
    Ok(std::fs::write(path, serde_json::to_vec(saved)?)?)
}

/// Kaydı okur ve siler; bozuk kayıt yüzünden bot açılışta takılıp kalmasın.
pub fn take(path: &Path) -> Vec<Saved> {
    let age = std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
    let text = std::fs::read(path).unwrap_or_default();
    std::fs::remove_file(path).ok();
    if age.is_none_or(|a| a > MAX_AGE) {
        return Vec::new();
    }
    serde_json::from_slice(&text).unwrap_or_else(|e| {
        tracing::warn!("oturum kaydı okunamadı: {e}");
        Vec::new()
    })
}

pub async fn restore(app: &App, saved: Saved) {
    let mut waited = 0;
    while app.cache.lock().unwrap().listeners(&saved.guild, &saved.channel) == 0 && waited < WAIT_FOR_GUILD {
        tokio::time::sleep(Duration::from_secs(1)).await;
        waited += 1;
    }
    let card = saved.card.clone();
    let result = if waited < WAIT_FOR_GUILD { resume(app, saved).await } else { Ok(false) };
    match result {
        Ok(true) => tracing::info!("müzik kaldığı yerden sürüyor"),
        other => {
            if let Err(e) = other {
                tracing::warn!("müzik sürdürülemedi: {e}");
            }
            if let Some((channel, message)) = card {
                app.rest.edit(&channel, &message, app.view.idle(None)).await.ok();
            }
        }
    }
}

/// Bu sırada biri botu yeniden kullanmaya başladıysa karışmaz ve `false` döner.
async fn resume(app: &App, saved: Saved) -> Result<bool, ApiError> {
    let Saved { guild, channel, text_channel, state, card } = saved;
    let Some(current) = state.current else { return Ok(false) };
    if app.voice.get(&channel).is_some() {
        return Ok(false);
    }
    let duck = app.settings.get(&guild).duck;
    let id = app.voice.join(&guild, &channel, &text_channel, state.volume, duck).await?.connection_id;
    if let Some((channel, message)) = card {
        cards::adopt(app, &id, &channel, &message, None).await;
    }
    let send = |command| app.services.command(&id, command);
    let known = current.duration_secs.is_some_and(|total| state.position_secs < total);
    if state.sound != Sound::default() {
        send(PlayerCommand::Sound(state.sound)).await?;
    }
    send(PlayerCommand::Enqueue(vec![current])).await?;
    if !state.queue.is_empty() {
        send(PlayerCommand::Enqueue(state.queue)).await?;
    }
    if state.loop_mode != LoopMode::Off {
        send(PlayerCommand::Loop(state.loop_mode)).await?;
    }
    if known && state.position_secs > 3 {
        send(PlayerCommand::Seek(state.position_secs)).await?;
    }
    if state.paused {
        send(PlayerCommand::Pause).await?;
    }
    cards::refresh(app, &id).await;
    Ok(true)
}

#[test]
fn saved_sessions_are_read_once() {
    let path = std::env::temp_dir().join(format!("muzik-oturum-{}.json", std::process::id()));
    let one = Saved {
        guild: "g".into(), channel: "s".into(), text_channel: "y".into(), card: Some(("y".into(), "1".into())),
        state: PlayerState { position_secs: 42, ..Default::default() },
    };
    store(&path, &[one]).unwrap();
    let back = take(&path);
    assert_eq!((back.len(), back[0].state.position_secs), (1, 42));
    assert!(take(&path).is_empty());
    std::fs::write(&path, "bozuk").unwrap();
    assert!(take(&path).is_empty() && !path.exists());
}
