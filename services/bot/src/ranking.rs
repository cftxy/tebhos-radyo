//! `!sıralama`: en çok dinleyenler. Kartın altındaki tepkiler sunucu ve global sıralama arasında geçirir.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use common::{ApiError, CardIcon, RankCard, RankPerson};
use futures_util::future::join_all;

use crate::{
    App,
    pages::{self, Sign},
    profile,
    stats::Listener,
    view,
};

pub const LISTED: usize = 10;
const LIFETIME: Duration = Duration::from_secs(1800);
const HERE: Sign = ("house", "🏠");
const EVERYWHERE: Sign = ("globe", "🌍");
const FILE: &str = "siralama.jpg";

struct Board {
    guild: String,
    channel: String,
    owner: String,
    global: bool,
    at: Instant,
}

/// Gönderilen sıralama kartları: mesaj -> kart
#[derive(Default)]
pub struct Boards(Mutex<HashMap<String, Board>>);

impl Boards {
    pub fn owns(&self, message: &str) -> bool {
        self.0.lock().unwrap().contains_key(message)
    }

    fn put(&self, message: String, board: Board) {
        let mut boards = self.0.lock().unwrap();
        boards.retain(|_, b| b.at.elapsed() < LIFETIME);
        boards.insert(message, board);
    }

    /// Kartı açan kişi diğer sıralamayı istediyse sunucu ve kanalı döner.
    fn switch(&self, message: &str, user: &str, global: bool) -> Option<(String, String)> {
        let mut boards = self.0.lock().unwrap();
        let board = boards.get_mut(message).filter(|b| b.owner == user && b.global != global)?;
        (board.global, board.at) = (global, Instant::now());
        Some((board.guild.clone(), board.channel.clone()))
    }
}

/// Bir kişinin adı ve avatarı. Sunucuda takma ad geçerlidir; globalde gizlenenin kim olduğu görünmez.
async fn person(app: &App, guild: &str, global: bool, me: &str, listener: &Listener) -> RankPerson {
    let hidden = global && app.settings.hidden(&listener.user);
    let mut member = serde_json::Value::Null;
    if !hidden {
        if !global {
            member = app.rest.member(guild, &listener.user).await.unwrap_or_default();
        }
        if member["user"].is_null() {
            member = serde_json::json!({"user": app.rest.user(&listener.user).await.unwrap_or_default()});
        }
    }
    RankPerson {
        place: listener.place,
        name: if hidden { "Gizli dinleyici".into() } else { profile::name_of(&member) },
        avatar: profile::avatar(&app.media_url, &member),
        time: profile::time(listener.secs),
        detail: format!("{} şarkı", listener.plays),
        me: listener.user == me,
    }
}

/// Hiç dinleyen yoksa `None`.
async fn card(app: &App, guild: &str, user: &str, global: bool) -> Result<Option<RankCard>, ApiError> {
    let listeners = app.settings.ranking((!global).then_some(guild), user, LISTED).map_err(ApiError::internal)?;
    if listeners.is_empty() {
        return Ok(None);
    }
    let people = join_all(listeners.iter().map(|l| person(app, guild, global, user, l)));
    let (people, guild) = tokio::join!(people, app.rest.guild(guild));
    let background = guild.ok().and_then(|g| profile::banner(&app.media_url, &g));
    let (icon, title) = if global { (CardIcon::Globe, "Global sıralama") } else { (CardIcon::House, "Sunucu sıralaması") };
    Ok(Some(RankCard { background, icon, title: title.into(), people }))
}

fn in_words(card: &RankCard) -> String {
    let lines = card.people.iter().map(|p| format!("{}. **{}** · {} · {}", p.place, view::clean(&p.name), p.time, p.detail));
    format!("**{}**\n\n{}", card.title, lines.collect::<Vec<_>>().join("\n"))
}

/// Kayıt yoksa `false`.
pub async fn send(app: &App, guild: &str, channel: &str, reply_to: &str, user: &str, global: bool) -> Result<bool, ApiError> {
    let Some(card) = card(app, guild, user, global).await? else { return Ok(false) };
    let sent = match app.services.draw_ranking(&card).await {
        Ok(image) => app.rest.send_image(channel, "", FILE, &image, reply_to).await,
        Err(e) => Err(e.into()),
    };
    let message = match sent {
        Ok(message) => message,
        Err(e) => {
            tracing::warn!("sıralama kartı gönderilemedi: {e:#}");
            app.rest.send(channel, view::text(in_words(&card)), Some(reply_to)).await.map_err(ApiError::internal)?
        }
    };
    let board = Board { guild: guild.into(), channel: channel.into(), owner: user.into(), global, at: Instant::now() };
    app.boards.put(message.clone(), board);
    pages::add_signs(app, channel, &message, &[HERE, EVERYWHERE]).await;
    Ok(true)
}

pub async fn on_reaction(app: &App, message: &str, user: &str, emoji: &str) {
    let global = pages::is_sign(emoji, EVERYWHERE);
    if !global && !pages::is_sign(emoji, HERE) {
        return;
    }
    let Some((guild, channel)) = app.boards.switch(message, user, global) else { return };
    let card = match card(app, &guild, user, global).await {
        Ok(Some(card)) => card,
        Ok(None) => return,
        Err(e) => return tracing::warn!("sıralama alınamadı: {e}"),
    };
    let edited = match app.services.draw_ranking(&card).await {
        Ok(image) => app.rest.edit_image(&channel, message, FILE, &image).await,
        Err(e) => Err(e.into()),
    };
    if let Err(e) = edited {
        tracing::warn!("sıralama kartı değiştirilemedi: {e:#}");
        app.boards.switch(message, user, !global);
    }
}

#[test]
fn only_the_owner_switches() {
    let boards = Boards::default();
    let board = Board { guild: "g".into(), channel: "k".into(), owner: "u".into(), global: false, at: Instant::now() };
    boards.put("m".into(), board);
    assert!(boards.switch("m", "başkası", true).is_none());
    assert!(boards.switch("m", "u", false).is_none());
    assert_eq!(boards.switch("m", "u", true), Some(("g".into(), "k".into())));
    assert!(boards.switch("m", "u", true).is_none());
}
