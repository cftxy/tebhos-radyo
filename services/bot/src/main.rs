//! bot: TEBHOS Gateway'i, komutlar, mesajlar ve sunucu ayarları. Ses verisine hiç dokunmaz.

mod cache;
mod cards;
mod commands;
mod gateway;
mod import;
mod listening;
mod pages;
mod panel;
mod profile;
mod ranking;
mod rest;
mod resume;
mod services;
mod settings;
mod stats;
mod view;
mod voice;

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::Router;
use cache::Cache;
use cards::Cards;
use commands::PendingSearch;
use common::{PlayerCommand, PlayerEvent, PlayerEventKind, Track};
use gateway::Event;
use pages::Pagers;
use panel::Panels;
use ranking::Boards;
use rest::Rest;
use serde_json::{Value, json};
use services::Services;
use settings::Settings;
use tokio::sync::mpsc;
use view::View;
use voice::Voice;

const COOLDOWN: Duration = Duration::from_millis(1200);

pub struct App {
    pub rest: Rest,
    pub services: Services,
    pub voice: Voice,
    pub settings: Settings,
    pub view: View,
    pub cache: Mutex<Cache>,
    pub cards: Cards,
    pub pagers: Pagers,
    pub boards: Boards,
    pub panels: Panels,
    pub searches: Mutex<HashMap<String, PendingSearch>>,
    pub invite_url: Option<String>,
    /// Banner ve avatarların adresi.
    pub media_url: String,
    /// Kapanırken çalanların yazıldığı dosya.
    sessions_file: PathBuf,
    last_command: Mutex<HashMap<String, Instant>>,
}

impl App {
    /// Kullanıcı çok hızlı komut yazıyorsa `false`.
    pub fn cooldown(&self, user: &str) -> bool {
        let mut last = self.last_command.lock().unwrap();
        if last.len() > 1000 {
            last.retain(|_, at| at.elapsed() < COOLDOWN);
        }
        let ready = last.get(user).is_none_or(|at| at.elapsed() >= COOLDOWN);
        if ready {
            last.insert(user.to_owned(), Instant::now());
        }
        ready
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::init("bot");
    #[allow(deprecated)] // Uyarı yalnızca kuantum sonrası algoritmalar için; ring burada yeterli.
    rustls::crypto::ring::default_provider().install_default().ok();
    let secret = common::internal_secret()?;
    let token = common::env_req("TEBHOS_BOT_TOKEN")?;
    let addr = common::env_or("BOT_ADDR", "127.0.0.1:7100".to_owned())?;
    let data = PathBuf::from(common::env_or("DATA_DIR", "data".to_owned())?);

    let rest = Rest::new(common::env_or("TEBHOS_API", "https://api.tebhos.com".to_owned())?, &token)?;
    let services = Services::from_env(secret.clone())?;
    let (command_tx, command_rx) = mpsc::channel(64);
    let status_tx = command_tx.clone();
    let app = Arc::new(App {
        voice: Voice::new(command_tx, services.clone()),
        settings: Settings::open(&data.join("bot.db"), common::env_or("PREFIX", "!".to_owned())?)?,
        view: View::load(&common::env_or("EMOJI_FILE", "emojis.json".to_owned())?)?,
        cache: Mutex::default(),
        cards: Cards::default(),
        pagers: Pagers::default(),
        boards: Boards::default(),
        panels: Panels::default(),
        searches: Mutex::default(),
        sessions_file: data.join("oturumlar.json"),
        invite_url: common::env_opt("INVITE_URL"),
        media_url: common::env_or("TEBHOS_MEDIA", "https://tebhos.com/media".to_owned())?,
        last_command: Mutex::default(),
        rest,
        services: services.clone(),
    });

    let (event_tx, mut events) = mpsc::channel::<Event>(1024);
    let (player_tx, mut player_events) = mpsc::channel::<PlayerEvent>(256);
    tokio::spawn(services.listen(player_tx));
    let gateway = gateway::run(app.rest.gateway_url().await?, token, event_tx, command_rx);
    tokio::spawn(leave_empty_channels(app.clone()));
    tokio::spawn(update_cards(app.clone()));
    tokio::spawn(listening::track(app.clone()));
    tokio::spawn(update_status(app.clone(), status_tx));
    tokio::spawn(cards::keep_in_view(app.clone()));
    tokio::spawn(back_up(app.clone(), data.join("yedek")));

    let work = async {
        loop {
            tokio::select! {
                Some(event) = events.recv() => on_event(&app, event).await,
                Some(event) = player_events.recv() => {
                    let app = app.clone();
                    tokio::spawn(async move { on_player_event(&app, event).await });
                }
                else => break,
            }
        }
    };
    tokio::select! {
        result = gateway => result?,
        result = common::serve(&addr, &secret, Router::new()) => result?,
        _ = work => {}
    }
    let playing = resume::snapshot(&app).await;
    if !playing.is_empty()
        && let Err(e) = resume::store(&app.sessions_file, &playing)
    {
        tracing::error!("çalanlar kaydedilemedi: {e:#}");
    }
    app.voice.reset().await;
    Ok(())
}

async fn on_event(app: &Arc<App>, Event { name, data }: Event) {
    app.cache.lock().unwrap().apply(&name, &data);
    match name.as_str() {
        "READY" => {
            tracing::info!("{} olarak bağlandı", data["user"]["username"].as_str().unwrap_or("?"));
            // Açılışta dosyadan, çalışırken düşen oturumda bellekten sürdürülür.
            let mut playing = resume::take(&app.sessions_file);
            playing.extend(resume::snapshot(app).await);
            app.voice.reset().await;
            for saved in playing {
                let app = app.clone();
                tokio::spawn(async move { resume::restore(&app, saved).await });
            }
        }
        "MESSAGE_CREATE" => {
            let id = |key: &str| data[key].as_str().unwrap_or_default();
            app.cards.on_message(id("channel_id"), id("id"));
            let app = app.clone();
            tokio::spawn(async move { commands::handle(&app, &data).await });
        }
        "INTERACTION_CREATE" => {
            let app = app.clone();
            tokio::spawn(async move { on_click(&app, &data).await });
        }
        // Tepkiyi geri almak da basmak sayılır; böylece aynı düğme tekrar kullanılabilir.
        "MESSAGE_REACTION_ADD" | "MESSAGE_REACTION_REMOVE" => {
            let app = app.clone();
            tokio::spawn(async move { on_reaction(&app, &data).await });
        }
        "VOICE_SERVER_UPDATE" => {
            let app = app.clone();
            tokio::spawn(async move { app.voice.on_grant(data).await });
        }
        "GATEWAY_ERROR" => {
            let code = data["code"].as_str().unwrap_or("?");
            tracing::warn!("ses reddi: {code}");
            app.voice.on_refused(code);
        }
        "VOICE_STATE_UPDATE" => {
            let mine = data["user_id"].as_str() == Some(app.cache.lock().unwrap().bot_id.as_str());
            if mine && data["channel_id"].is_null() {
                let id = data["connection_id"].as_str().unwrap_or_default().to_owned();
                app.voice.on_gone(&id).await;
                let app = app.clone();
                tokio::spawn(async move { cards::refresh(&app, &id).await });
            }
        }
        _ => {}
    }
}

fn roles_of(member: &Value) -> Vec<String> {
    member["roles"].as_array().into_iter().flatten().filter_map(|r| r.as_str().map(str::to_owned)).collect()
}

async fn on_click(app: &App, d: &Value) {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let user = d["member"]["user"]["id"].as_str().or(d["user"]["id"].as_str()).unwrap_or_default();
    let (guild, message, action) = (text(&d["guild_id"]), text(&d["message"]["id"]), text(&d["data"]["custom_id"]));
    let result = cards::press(app, &guild, user, &roles_of(&d["member"]), &message, &action).await;
    let answer = app.rest.answer_click(&text(&d["id"]), &text(&d["token"]), result.err().as_deref()).await;
    if answer.is_err() {
        // Token'ı içeren yol loga yazılmaz.
        tracing::warn!("düğme yanıtlanamadı");
    }
}

async fn on_reaction(app: &App, d: &Value) {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let (user, message) = (text(&d["user_id"]), text(&d["message_id"]));
    if user == app.cache.lock().unwrap().bot_id {
        return;
    }
    if app.pagers.owns(&message) {
        return pages::on_reaction(app, &message, &user, &text(&d["emoji"]["name"])).await;
    }
    if app.boards.owns(&message) {
        return ranking::on_reaction(app, &message, &user, &text(&d["emoji"]["name"])).await;
    }
    if let Some(connection) = app.panels.connection_of(&message) {
        let emoji = text(&d["emoji"]["name"]);
        if let Err(e) = cards::press_panel(app, &text(&d["guild_id"]), &user, &roles_of(&d["member"]), &connection, &emoji).await {
            tracing::info!("panel tepkisi uygulanmadı: {e}");
        }
        return;
    }
    if app.cards.connection_of(&message).is_none() {
        return;
    }
    // Düğmeler çalışıyorsa tepkiler yalnızca tepkidir.
    let Some(action) = cards::action_of_reaction(&text(&d["emoji"]["name"])) else { return };
    if !app.rest.buttons_refused() || !app.cooldown(&user) {
        return;
    }
    if let Err(e) = cards::press(app, &text(&d["guild_id"]), &user, &roles_of(&d["member"]), &message, action).await {
        tracing::info!("tepki uygulanmadı: {e}");
    }
}

async fn on_player_event(app: &App, event: PlayerEvent) {
    let id = &event.connection_id;
    let body = match event.kind {
        PlayerEventKind::TrackStarted { track } => {
            if track.url.starts_with("http")
                && let Err(e) = app.settings.remember(&event.guild_id, &track)
            {
                tracing::error!("geçmiş yazılamadı: {e:#}");
            }
            return cards::refresh(app, id).await;
        }
        PlayerEventKind::QueueEnded { last } => {
            if !autoplay(app, &event.guild_id, id, last).await {
                cards::refresh(app, id).await;
            }
            return;
        }
        PlayerEventKind::Disconnected => {
            app.voice.on_gone(id).await;
            return cards::refresh(app, id).await;
        }
        PlayerEventKind::TrackFailed { track, error } => app.view.failed(&track, error),
        PlayerEventKind::Idle => {
            let Some(active) = app.voice.by_connection(id) else { return };
            app.voice.leave(&active.channel_id).await;
            cards::refresh(app, id).await;
            app.view.ok("Bir süredir müzik çalmadığı için kanaldan ayrıldım.")
        }
    };
    if let Err(e) = app.rest.send(&event.text_channel_id, body, None).await {
        tracing::warn!("oynatıcı mesajı gönderilemedi: {e:#}");
    }
}

/// Kuyruk bitince son parçaya benzeyenleri ekler. Yakında çalınanlar tekrar seçilmez.
async fn autoplay(app: &App, guild: &str, connection: &str, last: Option<Track>) -> bool {
    let Some(last) = last.filter(|t| t.url.starts_with("http") && app.settings.get(guild).autoplay) else { return false };
    let Ok(mut tracks) = app.services.related(&last.url).await else { return false };
    let recent = app.settings.history(guild).unwrap_or_default();
    tracks.retain(|t| recent.iter().all(|r| r.url != t.url));
    tracks.truncate(5);
    // Benzerler aranırken biri kendi şarkısını eklediyse araya girilmez.
    let busy = app.services.command(connection, PlayerCommand::State).await.is_ok_and(|s| s.current.is_some());
    busy || (!tracks.is_empty() && app.services.command(connection, PlayerCommand::Enqueue(tracks)).await.is_ok())
}

async fn back_up(app: Arc<App>, dir: PathBuf) {
    loop {
        if let Err(e) = app.settings.backup(&dir) {
            tracing::error!("yedek alınamadı: {e:#}");
        }
        tokio::time::sleep(Duration::from_secs(3600)).await;
    }
}

/// Botun durumuna sunucu sayısını yazar. TEBHOS 20 saniyede en çok 5 durum kabul eder, bu yüzden aralıklı bakılır.
async fn update_status(app: Arc<App>, commands: mpsc::Sender<Value>) {
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let status = app.cache.lock().unwrap().take_status();
        if let Some(text) = status {
            tracing::info!("durum: {text}");
            commands.send(json!({"op": 3, "d": {"status": "online", "custom_status": {"text": text}}})).await.ok();
        }
    }
}

/// Karttaki "Konum" ilerlesin diye çalan kartlar 30 saniyede bir yenilenir.
async fn update_cards(app: Arc<App>) {
    loop {
        tokio::time::sleep(Duration::from_secs(30)).await;
        for active in app.voice.all() {
            let state = app.services.command(&active.connection_id, PlayerCommand::State).await;
            if state.is_ok_and(|s| s.current.is_some() && !s.paused) {
                cards::refresh(&app, &active.connection_id).await;
            }
        }
    }
}

/// Kanalda 30-60 saniye boyunca kimse kalmazsa çıkar.
async fn leave_empty_channels(app: Arc<App>) {
    let mut empty = HashSet::new();
    loop {
        tokio::time::sleep(Duration::from_secs(30)).await;
        let mut still_empty = HashSet::new();
        for active in app.voice.all() {
            if app.cache.lock().unwrap().listeners(&active.guild_id, &active.channel_id) > 0 {
                continue;
            }
            if empty.contains(&active.connection_id) {
                app.voice.leave(&active.channel_id).await;
                cards::refresh(&app, &active.connection_id).await;
            } else {
                still_empty.insert(active.connection_id);
            }
        }
        empty = still_empty;
    }
}
