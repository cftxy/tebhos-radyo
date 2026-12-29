//! Ses paneli: altındaki tepkilerle bas ve efektler değişir. Her oturumun en fazla bir paneli vardır.

use std::{collections::HashMap, sync::Mutex};

use common::{Effect, PlayerCommand, Sound};
use tokio::sync::Mutex as AsyncMutex;

use crate::{
    App,
    pages::{self, Sign},
};

/// Oynatıcı kartında paneli açan tepki
pub const OPEN: Sign = ("sliders", "🎚");
pub const SIGNS: [Sign; 6] =
    [("bass_down", "➖"), ("bass_up", "➕"), ("nightcore", "🐇"), ("slowed", "🐢"), ("effect_8d", "🌀"), ("reset", "❌")];

struct Panel {
    connection: String,
    channel: String,
}

#[derive(Default)]
pub struct Panels {
    /// mesaj -> panel
    by_message: Mutex<HashMap<String, Panel>>,
    /// Art arda basışlar sırayla işlenir; yoksa ikisi de aynı kademeden hesaplar.
    pub turn: AsyncMutex<()>,
}

impl Panels {
    pub fn connection_of(&self, message: &str) -> Option<String> {
        self.by_message.lock().unwrap().get(message).map(|p| p.connection.clone())
    }

    fn of(&self, connection: &str) -> Option<(String, String)> {
        let panels = self.by_message.lock().unwrap();
        panels.iter().find(|(_, p)| p.connection == connection).map(|(message, p)| (p.channel.clone(), message.clone()))
    }
}

/// Paneldeki tepkinin yeni ayarı. Açık efektin tepkisi onu kapatır.
pub fn change(sound: Sound, emoji: &str) -> Option<Sound> {
    let toggle = |effect| Sound { effect: if sound.effect == effect { Effect::None } else { effect }, ..sound };
    Some(match SIGNS.iter().find(|sign| pages::is_sign(emoji, **sign))?.0 {
        "bass_down" => Sound { bass: sound.bass.saturating_sub(1), ..sound },
        "bass_up" => Sound { bass: (sound.bass + 1).min(Sound::MAX_BASS), ..sound },
        "nightcore" => toggle(Effect::Nightcore),
        "slowed" => toggle(Effect::Slowed),
        "effect_8d" => toggle(Effect::Around),
        _ => Sound::default(),
    })
}

/// Paneli kanalın sonunda açar; öncekini siler.
pub async fn open(app: &App, connection: &str, channel: &str, sound: Sound) {
    let old = app.panels.of(connection);
    let message = match app.rest.send(channel, app.view.sound_panel(sound), None).await {
        Ok(message) if !message.is_empty() => message,
        Ok(_) => return,
        Err(e) => return tracing::warn!("ses paneli gönderilemedi: {e:#}"),
    };
    {
        let mut panels = app.panels.by_message.lock().unwrap();
        panels.retain(|_, p| p.connection != connection && app.voice.by_connection(&p.connection).is_some());
        panels.insert(message.clone(), Panel { connection: connection.into(), channel: channel.into() });
    }
    if let Some((channel, message)) = old {
        app.rest.delete(&channel, &message).await.ok();
    }
    pages::add_signs(app, channel, &message, &SIGNS).await;
}

/// Açık panel varsa güncel ayarı gösterir.
pub async fn refresh(app: &App, connection: &str) {
    let Some((channel, message)) = app.panels.of(connection) else { return };
    let Ok(state) = app.services.command(connection, PlayerCommand::State).await else { return };
    if let Err(e) = app.rest.edit(&channel, &message, app.view.sound_panel(state.sound)).await {
        tracing::warn!("ses paneli düzenlenemedi: {e:#}");
    }
}

#[test]
fn bass_has_limits_and_effects_toggle() {
    let after = |sound, emojis: &[&str]| emojis.iter().fold(sound, |s, e| change(s, e).unwrap());
    let off = Sound::default();
    assert_eq!(after(off, &["➖"]), off);
    assert_eq!(after(off, &["muzik_bass_up"; 7]).bass, Sound::MAX_BASS);
    let slowed = after(off, &["➕", "🐇", "🐢"]);
    assert_eq!(slowed, Sound { bass: 1, effect: Effect::Slowed });
    assert_eq!(after(slowed, &["muzik_slowed"]), Sound { bass: 1, effect: Effect::None });
    assert_eq!(after(slowed, &["❌"]), off);
    assert!(change(off, "🎉").is_none());
}
