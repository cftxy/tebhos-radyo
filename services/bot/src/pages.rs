//! Sayfalı kartlar. TEBHOS düğme göstermediği için sayfalar ok tepkileriyle çevrilir.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use serde_json::Value;

use crate::App;

const LIFETIME: Duration = Duration::from_secs(600);
/// Özel emojinin adı ve o kullanılamazsa yerine geçen düz emoji
pub type Sign = (&'static str, &'static str);
const BACK: Sign = ("chevron_left", "◀");
const NEXT: Sign = ("chevron_right", "▶");

struct Pager {
    channel: String,
    owner: String,
    pages: Vec<Value>,
    current: usize,
    at: Instant,
}

#[derive(Default)]
pub struct Pagers(Mutex<HashMap<String, Pager>>);

impl Pagers {
    /// Çevrilen sayfayı ve kanalını döner. Uçlarda ve başkasının tepkisinde bir şey olmaz.
    fn turn(&self, message: &str, user: &str, forward: bool) -> Option<(String, Value)> {
        let mut pagers = self.0.lock().unwrap();
        let p = pagers.get_mut(message).filter(|p| p.owner == user)?;
        let target = if forward { p.current + 1 } else { p.current.checked_sub(1)? };
        let body = p.pages.get(target)?.clone();
        (p.current, p.at) = (target, Instant::now());
        Some((p.channel.clone(), body))
    }

    pub fn owns(&self, message: &str) -> bool {
        self.0.lock().unwrap().contains_key(message)
    }
}

/// `start` 1'den başlar; sınır dışındaysa en yakın sayfa açılır.
pub async fn send(app: &App, channel: &str, reply_to: &str, owner: &str, pages: Vec<Value>, start: usize) {
    let current = start.clamp(1, pages.len().max(1)) - 1;
    let Some(body) = pages.get(current).cloned() else { return };
    let message = match app.rest.send(channel, body, Some(reply_to)).await {
        Ok(id) if !id.is_empty() => id,
        Ok(_) => return,
        Err(e) => return tracing::warn!("yanıt gönderilemedi: {e:#}"),
    };
    if pages.len() < 2 {
        return;
    }
    {
        let mut pagers = app.pagers.0.lock().unwrap();
        pagers.retain(|_, p| p.at.elapsed() < LIFETIME);
        let pager = Pager { channel: channel.into(), owner: owner.into(), pages, current, at: Instant::now() };
        pagers.insert(message.clone(), pager);
    }
    add_signs(app, channel, &message, &[BACK, NEXT]).await;
}

pub async fn add_signs(app: &App, channel: &str, message: &str, signs: &[Sign]) {
    for &(name, plain) in signs {
        let custom = app.view.reaction_emoji(name, plain);
        // Harici emoji yetkisi yoksa düz emoji kullanılır.
        if app.rest.react(channel, message, &custom).await.is_err()
            && let Err(e) = app.rest.react(channel, message, plain).await
        {
            return tracing::warn!("tepki eklenemedi: {e:#}");
        }
    }
}

/// Bazı istemciler emojinin sonuna görünmez biçim işareti (FE0F) ekler; özel emojiler `muzik_` ile başlar.
pub fn is_sign(emoji: &str, (name, plain): Sign) -> bool {
    emoji.trim_end_matches('\u{fe0f}') == plain || emoji.trim_start_matches("muzik_") == name
}

pub async fn on_reaction(app: &App, message: &str, user: &str, emoji: &str) {
    let forward = is_sign(emoji, NEXT);
    if !forward && !is_sign(emoji, BACK) {
        return;
    }
    let Some((channel, body)) = app.pagers.turn(message, user, forward) else { return };
    if let Err(e) = app.rest.edit(&channel, message, body).await {
        tracing::warn!("sayfa çevrilemedi: {e:#}");
    }
}

#[test]
fn only_the_owner_turns_and_ends_are_safe() {
    let pager = Pager {
        channel: "k".into(),
        owner: "u".into(),
        pages: vec![Value::from(1), Value::from(2)],
        current: 0,
        at: Instant::now(),
    };
    let pagers = Pagers(Mutex::new(HashMap::from([("m".to_owned(), pager)])));
    assert!(pagers.turn("m", "u", false).is_none());
    assert!(pagers.turn("m", "başkası", true).is_none());
    assert_eq!(pagers.turn("m", "u", true).unwrap().1, 2);
    assert!(pagers.turn("m", "u", true).is_none());
    assert_eq!(pagers.turn("m", "u", false).unwrap().1, 1);
}
