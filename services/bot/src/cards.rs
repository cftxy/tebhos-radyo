//! Canlı oynatıcı kartı: her ses oturumunun tek kartı vardır, durum değiştikçe aynı mesaj düzenlenir.
//! Altına mesaj birikince kart kanalın en altına taşınır.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use common::{LoopMode, PlayerCommand, PlayerState};
use tokio::sync::Mutex as AsyncMutex;

use crate::{
    App,
    pages::{self, Sign},
    panel,
    settings::{Added, FAVORITES},
    view,
    voice::Active,
};

/// Düğme kullanılamazsa karta konan tepkiler ve karşılıkları.
const REACTIONS: [Sign; 7] =
    [("previous", "⏮"), ("play_pause", "⏯"), ("skip", "⏭"), ("repeat", "🔁"), ("stop", "⏹"), ("star", "⭐"), panel::OPEN];
const ACTIONS: [&str; 7] = ["prev", "toggle", "skip", "loop", "stop", "save", "sound"];

pub const NEEDS_DJ: &str = "Bu işlem için DJ rolü gerekiyor. DJ değilsen yalnızca kendi eklediğin parçayı atlayabilir veya silebilirsin.";

/// Kartın altına bu kadar mesaj birikince kart en alta taşınır (yaklaşık iki komut ve yanıtı).
const BURIED: usize = 4;
/// Kalabalık sohbette kart en fazla bu sıklıkta taşınır.
const MOVE_EVERY: Duration = Duration::from_secs(8);

#[derive(Default)]
struct Card {
    channel: String,
    message: String,
    note: Option<String>,
    reacted: bool,
}

struct Spot {
    connection: String,
    channel: String,
    /// Karttan sonra kanala yazılan mesaj sayısı.
    below: usize,
}

#[derive(Default)]
pub struct Cards {
    by_connection: Mutex<HashMap<String, Arc<AsyncMutex<Option<Card>>>>>,
    /// mesaj -> kartın yeri
    by_message: Mutex<HashMap<String, Spot>>,
}

impl Cards {
    fn slot(&self, connection: &str) -> Arc<AsyncMutex<Option<Card>>> {
        self.by_connection.lock().unwrap().entry(connection.to_owned()).or_default().clone()
    }

    pub fn connection_of(&self, message: &str) -> Option<String> {
        self.by_message.lock().unwrap().get(message).map(|s| s.connection.clone())
    }

    /// Kanala yeni bir mesaj geldi (botun kendi mesajları dahil).
    pub fn on_message(&self, channel: &str, message: &str) {
        for (card, spot) in self.by_message.lock().unwrap().iter_mut() {
            if spot.channel == channel && card != message {
                spot.below += 1;
            }
        }
    }

    fn buried(&self) -> Vec<String> {
        self.by_message.lock().unwrap().values().filter(|s| s.below >= BURIED).map(|s| s.connection.clone()).collect()
    }

    fn track(&self, connection: &str, channel: &str, message: &str) {
        let mut map = self.by_message.lock().unwrap();
        map.retain(|_, s| s.connection != connection);
        map.insert(message.to_owned(), Spot { connection: connection.into(), channel: channel.into(), below: 0 });
    }

    /// Kartın kanalı ve mesajı.
    pub fn location(&self, connection: &str) -> Option<(String, String)> {
        let map = self.by_message.lock().unwrap();
        map.iter().find(|(_, s)| s.connection == connection).map(|(message, s)| (s.channel.clone(), message.clone()))
    }

    pub fn forget(&self, connection: &str) {
        self.by_connection.lock().unwrap().remove(connection);
        self.by_message.lock().unwrap().retain(|_, s| s.connection != connection);
    }
}

/// Bu mesaj artık oturumun kartıdır; eskisi silinir.
pub async fn adopt(app: &App, connection: &str, channel: &str, message: &str, note: Option<String>) {
    let slot = app.cards.slot(connection);
    let mut card = slot.lock().await;
    app.cards.track(connection, channel, message);
    let old = card.replace(Card { channel: channel.into(), message: message.into(), note, reacted: false });
    drop(card);
    if let Some(old) = old {
        discard(app, &old).await;
    }
}

/// Kartın altındaki notu değiştirir; kart bir sonraki yenilemede güncellenir.
pub async fn set_note(app: &App, connection: &str, note: String) {
    let slot = app.cards.slot(connection);
    if let Some(card) = slot.lock().await.as_mut() {
        card.note = Some(note);
    }
}

async fn discard(app: &App, card: &Card) {
    if let Err(e) = app.rest.delete(&card.channel, &card.message).await {
        tracing::warn!("eski kart silinemedi: {e:#}");
    }
}

/// Mesajların altında kalan kartları kanalın en altına taşır.
pub async fn keep_in_view(app: Arc<App>) {
    loop {
        tokio::time::sleep(MOVE_EVERY).await;
        for connection in app.cards.buried() {
            move_down(&app, &connection).await;
        }
    }
}

async fn move_down(app: &App, connection: &str) {
    let slot = app.cards.slot(connection);
    let mut card = slot.lock().await;
    let (Some(old), Some(active)) = (card.as_mut(), app.voice.by_connection(connection)) else { return };
    let Ok(state) = app.services.command(connection, PlayerCommand::State).await else { return };
    if state.current.is_none() {
        return;
    }
    let body = app.view.player(&state, &active.channel_id, old.note.as_deref());
    // Önce yenisi gönderilir; gönderilemezse eski kart çalışmaya devam eder.
    let message = match app.rest.send(&old.channel, body, None).await {
        Ok(message) => message,
        Err(e) => {
            tracing::warn!("kart taşınamadı: {e:#}");
            // Sayaç sıfırlanır ki her turda yeniden denenmesin.
            return app.cards.track(connection, &old.channel, &old.message);
        }
    };
    app.cards.track(connection, &old.channel, &message);
    let new = Card { channel: old.channel.clone(), message, note: old.note.take(), reacted: false };
    let old = std::mem::replace(old, new);
    discard(app, &old).await;
    if let Some(new) = card.as_mut() {
        add_controls(app, new).await;
    }
}

/// Düğmeler desteklenmiyorsa karta kontrol tepkilerini koyar.
async fn add_controls(app: &App, card: &mut Card) {
    if card.reacted || !app.rest.buttons_refused() {
        return;
    }
    card.reacted = true;
    pages::add_signs(app, &card.channel, &card.message, &REACTIONS).await;
}

/// Kartı güncel duruma getirir; yoksa ve bir şey çalıyorsa yeni kart açar.
pub async fn refresh(app: &App, connection: &str) {
    let slot = app.cards.slot(connection);
    let mut card = slot.lock().await;
    let Some(active) = app.voice.by_connection(connection) else {
        if let Some(c) = card.take() {
            app.rest.edit(&c.channel, &c.message, app.view.idle(None)).await.ok();
        }
        return app.cards.forget(connection);
    };
    let Ok(state) = app.services.command(connection, PlayerCommand::State).await else { return };
    let note = card.as_ref().and_then(|c| c.note.as_deref());
    let body = app.view.player(&state, &active.channel_id, note);
    if let Some(c) = card.as_ref()
        && let Err(e) = app.rest.edit(&c.channel, &c.message, body.clone()).await
    {
        tracing::warn!("kart düzenlenemedi: {e:#}");
        // Mesaj silindiyse yenisi açılır; geçici hatada eski kart kalır.
        if !e.to_string().contains("404") {
            return;
        }
        *card = None;
    }
    if card.is_none() && state.current.is_some() {
        match app.rest.send(&active.text_channel_id, body, None).await {
            Ok(message) => {
                app.cards.track(connection, &active.text_channel_id, &message);
                *card = Some(Card { channel: active.text_channel_id, message, note: None, reacted: false });
            }
            Err(e) => tracing::warn!("kart gönderilemedi: {e:#}"),
        }
    }
    if let Some(c) = card.as_mut()
        && state.current.is_some()
    {
        add_controls(app, c).await;
    }
}

pub fn action_of_reaction(emoji: &str) -> Option<&'static str> {
    REACTIONS.into_iter().zip(ACTIONS).find(|(sign, _)| pages::is_sign(emoji, *sign)).map(|(_, action)| action)
}

#[test]
fn own_and_plain_emojis_mean_the_same() {
    assert_eq!(["⏯\u{fe0f}", "muzik_play_pause", "⭐", "muzik_star"].map(action_of_reaction), ["toggle", "toggle", "save", "save"].map(Some));
    assert_eq!(["nonstop", "muzik_play", "🎉"].map(action_of_reaction), [None; 3]);
}

const GONE: &str = "Bu oynatıcı artık etkin değil.";

/// Kişi botla aynı kanalda değilse hata döner.
fn same_channel(app: &App, guild: &str, user: &str, connection: &str) -> Result<Active, String> {
    let active = app.voice.by_connection(connection).filter(|a| a.guild_id == guild).ok_or(GONE)?;
    if app.cache.lock().unwrap().voice_channel_of(guild, user).as_deref() != Some(&active.channel_id) {
        return Err("Bunun için benimle aynı ses kanalında olmalısın.".into());
    }
    Ok(active)
}

/// DJ rolü ayarlıysa ve kişide yoksa hata döner; `own` doğruysa rol aranmaz.
fn check_dj(app: &App, guild: &str, user: &str, roles: &[String], own: bool) -> Result<(), String> {
    let manager = app.cache.lock().unwrap().can_manage(guild, user, roles);
    let lacks = app.settings.get(guild).dj_role.is_some_and(|r| !roles.contains(&r));
    if lacks && !own && !manager { Err(NEEDS_DJ.into()) } else { Ok(()) }
}

fn failed(e: common::ApiError) -> String {
    e.kind.message().to_owned()
}

/// Ses panelindeki tepki.
pub async fn press_panel(app: &App, guild: &str, user: &str, roles: &[String], connection: &str, emoji: &str) -> Result<(), String> {
    same_channel(app, guild, user, connection)?;
    check_dj(app, guild, user, roles, false)?;
    let turn = app.panels.turn.lock().await;
    let PlayerState { sound: before, .. } = app.services.command(connection, PlayerCommand::State).await.map_err(failed)?;
    let Some(sound) = panel::change(before, emoji).filter(|s| *s != before) else { return Ok(()) };
    app.services.command(connection, PlayerCommand::Sound(sound)).await.map_err(failed)?;
    drop(turn);
    tokio::join!(panel::refresh(app, connection), refresh(app, connection));
    Ok(())
}

/// Kartın düğmesi veya tepkisi. Hata metni kullanıcıya gösterilir.
pub async fn press(app: &App, guild: &str, user: &str, roles: &[String], message: &str, action: &str) -> Result<(), String> {
    let connection = app.cards.connection_of(message).ok_or(GONE)?;
    let active = same_channel(app, guild, user, &connection)?;
    if action == "save" {
        return save(app, &connection, user, &app.settings.get(guild).prefix).await;
    }
    let state = app.services.command(&connection, PlayerCommand::State).await.map_err(failed)?;
    let own = action == "skip" && state.current.as_ref().is_some_and(|t| t.requested_by == user);
    check_dj(app, guild, user, roles, own)?;
    if action == "sound" {
        panel::open(app, &connection, &active.text_channel_id, state.sound).await;
        return Ok(());
    }
    let command = match action {
        "prev" => PlayerCommand::Previous,
        "toggle" if state.paused || state.current.is_none() => PlayerCommand::Resume,
        "toggle" => PlayerCommand::Pause,
        "skip" => PlayerCommand::Skip,
        "stop" => PlayerCommand::Stop,
        "loop" => PlayerCommand::Loop(match state.loop_mode {
            LoopMode::Off => LoopMode::Track,
            LoopMode::Track => LoopMode::Queue,
            LoopMode::Queue | LoopMode::Once => LoopMode::Off,
        }),
        _ => return Ok(()),
    };
    let result = app.services.command(&connection, command).await;
    if action == "prev" && result.is_err() {
        return Err("Önceki parça yok.".into());
    }
    if action == "toggle" && state.current.is_none() && result.is_err() {
        return Err("Devam edecek parça yok.".into());
    }
    result.map_err(failed)?;
    if action == "skip" {
        count_skip(app, guild, user, state.current);
    }
    refresh(app, &connection).await;
    Ok(())
}

/// Atlanan şarkıyı atlayanın istatistiğine yazar.
pub fn count_skip(app: &App, guild: &str, user: &str, track: Option<common::Track>) {
    if let Some(track) = track.filter(|t| t.url.starts_with("http"))
        && let Err(e) = app.settings.add_skip(guild, user, &track)
    {
        tracing::error!("atlama yazılamadı: {e:#}");
    }
}

/// Çalan parçayı basanın favoriler listesine ekler. Zaten listedeyse sessiz kalır.
async fn save(app: &App, connection: &str, user: &str, prefix: &str) -> Result<(), String> {
    let state = app.services.command(connection, PlayerCommand::State).await.map_err(|e| e.kind.message().to_owned())?;
    let Some(track) = state.current.filter(|t| t.url.starts_with("http")) else { return Ok(()) };
    let added = app.settings.add_favorite(user, &track).map_err(|e| {
        tracing::error!("favori kaydedilemedi: {e:#}");
        common::ErrorKind::Internal.message().to_owned()
    })?;
    let body = match added {
        Added::AlreadyThere => return Ok(()),
        Added::Yes => app.view.ok(format!(
            "<@{user}>, **{}** favorilerine eklendi. Çalmak için: `{prefix}liste çal {FAVORITES}`",
            view::clean(&track.title)
        )),
        Added::Full => app.view.error(format!("<@{user}>, listen dolu olduğu için parça eklenemedi.")),
    };
    if let Some((channel, _)) = app.cards.location(connection)
        && let Err(e) = app.rest.send(&channel, body, None).await
    {
        tracing::warn!("favori bilgisi gönderilemedi: {e:#}");
    }
    Ok(())
}
