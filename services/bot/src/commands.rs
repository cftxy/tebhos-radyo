//! Önekli komutlar. TEBHOS'ta slash komutu belgelenmediği için önek veya etiket kullanılır.

use std::time::{Duration, Instant};

use common::{
    ApiError, Effect, ErrorKind, ListInfo, LoopMode, MAX_PLAYLIST, MAX_QUEUE, PlayerCommand, PlayerState, Sound, TopCard, Track,
};
use serde_json::Value;

use crate::{
    App, cards, import, pages, panel, profile, ranking,
    services::Rest,
    settings::{FAVORITES, MAX_LISTS},
    stats::Scope,
    view::{self, clock, loop_name, sound_name},
    voice::Active,
};

const SEARCH_RESULTS: usize = 5;
/// Davetle istenen yetkiler: tepki ekle, kanalı gör, mesaj gönder, bağlantı yerleştir, dosya ekle, geçmişi oku,
/// dış emoji kullan, bağlan, konuş.
const PERMISSIONS: u64 = 1 << 6 | 1 << 10 | 1 << 11 | 1 << 14 | 1 << 15 | 1 << 16 | 1 << 18 | 1 << 20 | 1 << 21;
/// API yanıt vermediğinde Spotify sayfasından gelen en fazla şarkı sayısı.
const SPOTIFY_PAGE: usize = 30;
/// `top çal` en fazla bu kadar şarkı ekler.
const TOP_PLAYLIST: usize = 50;
const SEARCH_LIFETIME: Duration = Duration::from_secs(60);

/// Kullanıcının seçim yapması beklenen arama sonuçları.
pub struct PendingSearch {
    channel: String,
    tracks: Vec<Track>,
    at: Instant,
}

/// Sunucunun kendi önekinin yanında her zaman geçerlidir. Telefonlar ilk harfi büyütebilir.
const EXTRA_PREFIXES: [&str; 4] = ["r!", "r?", "R!", "R?"];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Command {
    Play, Search, Join, Leave, Skip, Previous, Pause, Resume, Stop, Seek, Queue, Now, Volume, Sound, Bass, Loop, Autoplay,
    Shuffle, Clear, Remove, Move, Duck, List, History, Profile, Top, Ranking, Hide, Help, Invite, Ping, Prefix, Dj, MusicChannel, OnlyChannel, SoundTest,
}

impl Command {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "çal" | "cal" | "play" | "p" => Self::Play,
            "ara" | "search" => Self::Search,
            "katıl" | "katil" | "join" => Self::Join,
            "ayrıl" | "ayril" | "leave" => Self::Leave,
            "atla" | "geç" | "gec" | "skip" | "s" => Self::Skip,
            "geri" | "önceki" | "onceki" | "previous" => Self::Previous,
            "duraklat" | "pause" => Self::Pause,
            "devam" | "resume" => Self::Resume,
            "durdur" | "stop" => Self::Stop,
            "sar" | "seek" => Self::Seek,
            "kuyruk" | "sıra" | "sira" | "queue" | "q" => Self::Queue,
            "şimdi" | "simdi" | "now" | "np" => Self::Now,
            "ses" | "volume" => Self::Volume,
            "efekt" | "efektler" | "effect" | "fx" => Self::Sound,
            "bass" | "bas" => Self::Bass,
            "tekrar" | "döngü" | "dongu" | "loop" => Self::Loop,
            "otoçal" | "otocal" | "autoplay" => Self::Autoplay,
            "karıştır" | "karistir" | "shuffle" => Self::Shuffle,
            "taşı" | "tasi" | "move" => Self::Move,
            "kısma" | "kisma" | "duck" => Self::Duck,
            "temizle" | "clear" => Self::Clear,
            "sil" | "remove" => Self::Remove,
            "liste" | "list" | "playlist" => Self::List,
            "geçmiş" | "gecmis" | "history" => Self::History,
            "profil" | "profile" | "istatistik" | "stats" => Self::Profile,
            "top" | "best" => Self::Top,
            "sıralama" | "siralama" | "sıralamalar" | "leaderboard" | "lb" => Self::Ranking,
            "gizli" => Self::Hide,
            "yardım" | "yardim" | "help" => Self::Help,
            "davet" | "invite" => Self::Invite,
            "ping" => Self::Ping,
            "önek" | "onek" | "prefix" => Self::Prefix,
            "dj" => Self::Dj,
            "müzik-kanalı" | "muzik-kanali" | "music-channel" => Self::MusicChannel,
            "komut-kanalı" | "komut-kanali" | "command-channel" => Self::OnlyChannel,
            "sestest" => Self::SoundTest,
            _ => return None,
        })
    }

    /// DJ rolü ayarlıysa bu komutlar o rolü ister.
    fn needs_dj(self) -> bool {
        use Command::*;
        !matches!(self, Play | Search | Join | Queue | Now | List | History | Profile | Top | Ranking | Hide | Help | Invite | Ping)
    }

    fn needs_manager(self) -> bool {
        matches!(self, Self::Prefix | Self::Dj | Self::MusicChannel | Self::OnlyChannel | Self::SoundTest)
    }
}

const NO_STATS: &str = "Henüz dinleme kaydı yok. Ses kanalında müzik dinledikçe burası dolar.";

enum Request {
    Query(String),
    Tracks(Vec<Track>),
}

struct Context<'a> {
    app: &'a App,
    guild: String,
    channel: String,
    message: String,
    user: String,
    args: String,
    prefix: String,
    /// Mesaja eklenen ilk dosyanın adresi ve boyutu.
    file: Option<(String, u64)>,
}

/// Komut değilse sessizce döner.
pub async fn handle(app: &App, m: &Value) {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let (guild, user, content) = (text(&m["guild_id"]), text(&m["author"]["id"]), text(&m["content"]));
    if guild.is_empty() || m["author"]["bot"] == true || !m["webhook_id"].is_null() {
        return;
    }
    let settings = app.settings.get(&guild);
    let bot_id = app.cache.lock().unwrap().bot_id.clone();
    let channel = text(&m["channel_id"]);
    let in_music_channel = settings.music_channel.as_deref() == Some(&channel);

    let picked = take_pick(app, &user, &channel, &content);
    let parsed = split(&content, &settings.prefix, &bot_id).and_then(|(name, args)| Some((Command::parse(&name)?, args)));
    let (command, args) = match parsed {
        Some(parsed) => parsed,
        None if picked.is_some() => (Command::Play, String::new()),
        None if in_music_channel && !content.trim().is_empty() => (Command::Play, content.trim().to_owned()),
        None => return,
    };
    if !app.cooldown(&user) {
        return;
    }
    let attached = &m["attachments"][0];
    let file = attached["url"].as_str().map(|url| (url.to_owned(), attached["size"].as_u64().unwrap_or(0)));
    let ctx = Context { app, guild, channel, message: text(&m["id"]), user, args, prefix: settings.prefix, file };

    let roles: Vec<String> = m["member"]["roles"].as_array().into_iter().flatten().map(text).collect();
    let manager = app.cache.lock().unwrap().can_manage(&ctx.guild, &ctx.user, &roles);
    if let Some(only) = settings.command_channel.filter(|c| *c != ctx.channel && !in_music_channel && !manager) {
        return ctx.fail(&format!("Komutları <#{only}> kanalında kullanabilirsin.")).await;
    }
    if command.needs_manager() && !manager {
        return ctx.fail("Bu komut için Sunucuyu Yönet yetkisi gerekiyor.").await;
    }
    let lacks_dj = !manager && settings.dj_role.is_some_and(|r| !roles.contains(&r));
    if command.needs_dj() && lacks_dj && !ctx.targets_own_track(command).await {
        return ctx.fail(cards::NEEDS_DJ).await;
    }
    let result = match picked {
        Some(track) if command == Command::Play && ctx.args.is_empty() => ctx.play(Request::Tracks(vec![track])).await.map(drop),
        _ => ctx.run(command).await,
    };
    match result {
        Ok(()) => {}
        Err(e) => {
            tracing::warn!("{command:?} başarısız: {e}");
            ctx.fail(e.kind.message()).await;
        }
    }
}

/// `ara` sonrası yazılan "1"-"5" seçimi.
fn take_pick(app: &App, user: &str, channel: &str, content: &str) -> Option<Track> {
    let number: usize = content.trim().parse().ok()?;
    let mut searches = app.searches.lock().unwrap();
    searches.retain(|_, s| s.at.elapsed() < SEARCH_LIFETIME);
    let track = searches.get(user).filter(|s| s.channel == channel)?.tracks.get(number.checked_sub(1)?)?.clone();
    searches.remove(user);
    Some(track)
}

fn split(content: &str, prefix: &str, bot_id: &str) -> Option<(String, String)> {
    let mention = format!("<@{bot_id}>");
    let content = content.trim();
    let mut prefixes = EXTRA_PREFIXES.into_iter().chain([prefix, &mention]);
    let rest = prefixes.find_map(|p| content.strip_prefix(p))?.trim_start();
    let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let name = lower(name);
    (!name.is_empty()).then(|| (name, args.trim().to_owned()))
}

/// Türkçe büyük "I" ve "İ" standart küçültmeyle bozulur.
fn lower(text: &str) -> String {
    text.replace('I', "ı").replace('İ', "i").to_lowercase()
}

/// "90", "1:30" veya "1:02:03"
fn parse_time(text: &str) -> Option<u64> {
    let parts: Vec<u64> = text.split(':').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let minutes_ok = parts.iter().skip(1).all(|p| *p < 60);
    ((1..=3).contains(&parts.len()) && minutes_ok && parts[0] < 100_000).then(|| parts.iter().fold(0, |t, p| t * 60 + p))
}

/// Ad yazılmadıysa kullanılacak liste. Yeni liste var olanın üzerine yazmaz; silmek için ad her zaman gerekir.
fn default_list(action: &str, lists: &[(String, usize)]) -> Option<String> {
    match action {
        "oluştur" | "olustur" | "yeni" | "kaydet" | "aktar" => {
            (1..).map(|n| format!("liste {n}")).find(|name| lists.iter().all(|(taken, _)| taken != name))
        }
        "ekle" => Some(FAVORITES.to_owned()),
        "çal" | "cal" | "döngü" | "dongu" | "göster" | "goster" if lists.len() == 1 => Some(lists[0].0.clone()),
        _ => None,
    }
}

fn is_spotify(text: &str) -> bool {
    let text = text.to_lowercase();
    ["open.spotify.com/", "spotify.link/", "spotify:"].iter().any(|part| text.contains(part))
}

/// TEBHOS'ta botun kullanıcı ID'si uygulamanın ID'siyle aynıdır.
fn invite_link(bot_id: &str) -> String {
    format!("https://api.tebhos.com/v1/oauth2/authorize?client_id={bot_id}&scope=bot&permissions={PERMISSIONS}")
}

fn is_off(text: &str) -> bool {
    matches!(lower(text).as_str(), "kapat" | "kapalı" | "kapali" | "off")
}

impl Context<'_> {
    async fn reply(&self, body: Value) -> Option<String> {
        let sent = self.app.rest.send(&self.channel, body, Some(&self.message)).await;
        sent.inspect_err(|e| tracing::warn!("yanıt gönderilemedi: {e:#}")).ok().filter(|id| !id.is_empty())
    }

    async fn ok(&self, text: impl AsRef<str>) {
        self.reply(self.app.view.ok(text)).await;
    }

    async fn fail(&self, text: &str) {
        self.reply(self.app.view.error(text)).await;
    }

    async fn reply_pages(&self, pages: Vec<Value>, start: usize) {
        pages::send(self.app, &self.channel, &self.message, &self.user, pages, start).await;
    }

    /// Komutun alındığını kullanıcının mesajında gösterir. Yetki yoksa önemsizdir.
    async fn acknowledge(&self) {
        let emoji = self.app.view.reaction_emoji("success", "✅");
        if let Err(e) = self.app.rest.react(&self.channel, &self.message, &emoji).await {
            tracing::debug!("tepki eklenemedi: {e:#}");
        }
    }

    fn voice_channel(&self) -> Option<String> {
        self.app.cache.lock().unwrap().voice_channel_of(&self.guild, &self.user)
    }

    /// Kullanıcının bulunduğu kanaldaki oturum. Yoksa kullanıcıya nedenini söyler.
    async fn session(&self) -> Option<Active> {
        let found = self.voice_channel().and_then(|c| self.app.voice.get(&c));
        if found.is_none() {
            self.fail("Bunun için benimle aynı ses kanalında olmalısın.").await;
        }
        found
    }

    async fn player(&self, session: &Active, command: PlayerCommand) -> Result<PlayerState, ApiError> {
        self.app.services.command(&session.connection_id, command).await
    }

    /// Çalan parçayı atlamak veya bekleyeni silmek, onu ekleyene DJ rolü olmadan da açıktır.
    async fn targets_own_track(&self, command: Command) -> bool {
        let Some(session) = self.voice_channel().and_then(|c| self.app.voice.get(&c)) else { return false };
        let Ok(state) = self.player(&session, PlayerCommand::State).await else { return false };
        let track = match command {
            Command::Skip if self.args.is_empty() => state.current.as_ref(),
            Command::Remove => self.args.parse::<usize>().ok().and_then(|n| state.queue.get(n.checked_sub(1)?)),
            _ => None,
        };
        track.is_some_and(|t| t.requested_by == self.user)
    }

    async fn run(&self, command: Command) -> Result<(), ApiError> {
        let view = &self.app.view;
        let page = self.args.parse().unwrap_or(1);
        match command {
            Command::Help => {
                let name = self.app.cache.lock().unwrap().bot_name.clone();
                let admin = matches!(lower(&self.args).as_str(), "yönetim" | "yonetim" | "admin");
                let pages = if admin { view.admin_help(&name, &self.prefix) } else { view.help(&name, &self.prefix) };
                self.acknowledge().await;
                self.reply_pages(pages, page).await;
            }
            Command::Ping => {
                let start = Instant::now();
                if let Some(id) = self.reply(view::text("Ölçülüyor...")).await {
                    let text = view.ok(format!("Buradayım. API: {} ms", start.elapsed().as_millis()));
                    self.app.rest.edit(&self.channel, &id, text).await.ok();
                }
            }
            Command::Invite => {
                let url = self.app.invite_url.clone().unwrap_or_else(|| invite_link(&self.app.cache.lock().unwrap().bot_id));
                self.ok(format!("Beni sunucuna ekle: {url}")).await;
            }
            Command::Prefix => self.set_prefix().await?,
            Command::Dj => self.set_dj().await?,
            Command::MusicChannel | Command::OnlyChannel => self.set_channel(command).await?,
            Command::Play => {
                if self.args.is_empty() && self.file.is_some() {
                    if let Some(tracks) = self.attached_tracks().await {
                        self.play(Request::Tracks(tracks)).await?;
                    }
                    return Ok(());
                }
                if self.args.is_empty() {
                    let example = format!("Şarkı adı veya bağlantı yaz. Örnek: `{}çal şarkı adı`", self.prefix);
                    self.fail(&example).await;
                    return Ok(());
                }
                if self.play(Request::Query(self.args.clone())).await? {
                    self.count_link(&self.args).await;
                }
            }
            Command::Search => self.search().await?,
            Command::SoundTest => {
                let tone = Track {
                    title: "Ses testi".into(),
                    url: "test:tone".into(),
                    duration_secs: Some(10),
                    uploader: None,
                    thumbnail: None,
                    requested_by: String::new(),
                };
                self.play(Request::Tracks(vec![tone])).await?;
            }
            Command::Join => {
                if self.join().await?.is_some() {
                    self.ok("Kanala katıldım.").await;
                }
            }
            Command::Leave => {
                if let Some(s) = self.session().await {
                    self.app.voice.leave(&s.channel_id).await;
                    self.ok("Kanaldan ayrıldım.").await;
                    cards::refresh(self.app, &s.connection_id).await;
                }
            }
            Command::Now => {
                let Some(s) = self.session().await else { return Ok(()) };
                let state = self.player(&s, PlayerCommand::State).await?;
                if state.current.is_none() {
                    self.reply(view.idle(Some(&s.channel_id))).await;
                } else if let Some(id) = self.reply(view.player(&state, &s.channel_id, None)).await {
                    cards::adopt(self.app, &s.connection_id, &self.channel, &id, None).await;
                    cards::refresh(self.app, &s.connection_id).await;
                }
            }
            Command::Queue => {
                let Some(s) = self.session().await else { return Ok(()) };
                let state = self.player(&s, PlayerCommand::State).await?;
                self.reply_pages(view.queue(&state), page).await;
            }
            Command::History => {
                let tracks = self.app.settings.history(&self.guild).map_err(ApiError::internal)?;
                if tracks.is_empty() {
                    self.fail("Bu sunucuda henüz bir şey çalınmadı.").await;
                } else {
                    self.reply_pages(view.tracks("Son çalınanlar", &tracks, "", ""), page).await;
                }
            }
            Command::List => self.list().await?,
            Command::Profile => self.profile().await?,
            Command::Top => self.top().await?,
            Command::Ranking => {
                let global = matches!(lower(&self.args).as_str(), "global" | "genel" | "dünya");
                let sent = ranking::send(self.app, &self.guild, &self.channel, &self.message, &self.user, global);
                match tokio::join!(sent, self.acknowledge()).0? {
                    true => {}
                    false => self.fail(NO_STATS).await,
                }
            }
            Command::Hide => {
                let db = &self.app.settings;
                let on = !is_off(&self.args) && !(self.args.is_empty() && db.hidden(&self.user));
                db.set_hidden(&self.user, on).map_err(ApiError::internal)?;
                let text = if on {
                    format!("Global sıralamada artık **Gizli dinleyici** olarak görünürsün. Geri almak için: `{}gizli kapat`", self.prefix)
                } else {
                    "Global sıralamada adın yeniden görünür.".to_owned()
                };
                self.ok(text).await;
            }
            Command::Autoplay => {
                let on = !is_off(&self.args) && !(self.args.is_empty() && self.app.settings.get(&self.guild).autoplay);
                self.app.settings.update(&self.guild, |s| s.autoplay = on).map_err(ApiError::internal)?;
                let text = if on { "Otomatik çalma açık. Kuyruk bitince benzer şarkılar çalınır." } else { "Otomatik çalma kapalı." };
                self.ok(text).await;
            }
            Command::Duck => {
                let on = !is_off(&self.args) && !(self.args.is_empty() && self.app.settings.get(&self.guild).duck);
                self.app.settings.update(&self.guild, |s| s.duck = on).map_err(ApiError::internal)?;
                self.app.voice.set_duck(&self.guild, on).await;
                let text = if on {
                    "Kısma açık. Kanalda en az 2 kişi varken biri konuşunca müzik kısılır. \
                     Bunun için konuşan olup olmadığına bakarım, ses kaydetmem."
                } else {
                    "Kısma kapalı."
                };
                self.ok(text).await;
            }
            _ => self.control(command).await?,
        }
        Ok(())
    }

    async fn control(&self, command: Command) -> Result<(), ApiError> {
        let Some(session) = self.session().await else { return Ok(()) };
        let number = self.args.parse::<usize>().ok();
        let (action, done) = match command {
            Command::Skip if !self.args.is_empty() => match number {
                Some(n) if n > 0 => (PlayerCommand::SkipTo(n), format!("Kuyruktaki {n}. parçaya atlandı.")),
                _ => {
                    self.fail("Kuyruktaki sıra numarasını yaz.").await;
                    return Ok(());
                }
            },
            Command::Skip => (PlayerCommand::Skip, "Parça atlandı.".to_owned()),
            Command::Previous => (PlayerCommand::Previous, "Önceki parçaya dönüldü.".into()),
            Command::Pause => (PlayerCommand::Pause, "Duraklatıldı.".into()),
            Command::Resume => (PlayerCommand::Resume, "Devam ediyor.".into()),
            Command::Stop => (PlayerCommand::Stop, format!("Durduruldu. Kaldığı yerden sürdürmek için: `{}devam`", self.prefix)),
            Command::Shuffle => (PlayerCommand::Shuffle, "Kuyruk karıştırıldı.".into()),
            Command::Clear => (PlayerCommand::Clear, "Kuyruk temizlendi.".into()),
            Command::Seek => match parse_time(&self.args) {
                Some(secs) => (PlayerCommand::Seek(secs), format!("{} konumuna gidildi.", clock(secs))),
                None => {
                    self.fail(&format!("Gideceğin süreyi yaz. Örnek: `{}sar 1:30`", self.prefix)).await;
                    return Ok(());
                }
            },
            Command::Volume => match number {
                Some(v @ 0..=100) => {
                    let saved = self.app.settings.update(&self.guild, |s| s.volume = v as u8);
                    saved.map_err(ApiError::internal)?;
                    (PlayerCommand::Volume(v as u8), format!("Ses: {v}"))
                }
                _ => {
                    self.fail("0 ile 100 arasında bir sayı yaz.").await;
                    return Ok(());
                }
            },
            Command::Sound if self.args.is_empty() => {
                let state = self.player(&session, PlayerCommand::State).await?;
                panel::open(self.app, &session.connection_id, &self.channel, state.sound).await;
                self.acknowledge().await;
                return Ok(());
            }
            Command::Sound | Command::Bass => {
                let sound = self.player(&session, PlayerCommand::State).await?.sound;
                let wanted = match (command, lower(&self.args).as_str()) {
                    (_, "kapat" | "kapalı" | "kapali" | "off") if command == Command::Bass => Some(Sound { bass: 0, ..sound }),
                    (Command::Bass, _) => number.filter(|n| *n <= Sound::MAX_BASS.into()).map(|n| Sound { bass: n as u8, ..sound }),
                    (_, "kapat" | "kapalı" | "kapali" | "off" | "sıfırla") => Some(Sound::default()),
                    (_, "nightcore" | "nc") => Some(Sound { effect: Effect::Nightcore, ..sound }),
                    (_, "slowed" | "yavaş" | "yavas") => Some(Sound { effect: Effect::Slowed, ..sound }),
                    (_, "8d") => Some(Sound { effect: Effect::Around, ..sound }),
                    _ => None,
                };
                let Some(sound) = wanted else {
                    let text = match command {
                        Command::Bass => "0 ile 5 arasında bir sayı yaz.",
                        _ => "Şunlardan birini yaz: `nightcore`, `slowed`, `8d`, `kapat`",
                    };
                    self.fail(text).await;
                    return Ok(());
                };
                (PlayerCommand::Sound(sound), format!("Ses ayarı: {}", sound_name(sound)))
            }
            Command::Remove => match number {
                Some(n) if n > 0 => (PlayerCommand::Remove(n), format!("{n}. parça kuyruktan çıkarıldı.")),
                _ => {
                    self.fail("Kuyruktaki sıra numarasını yaz.").await;
                    return Ok(());
                }
            },
            Command::Move => {
                let numbers: Option<Vec<usize>> = self.args.split_whitespace().map(|n| n.parse().ok()).collect();
                match numbers.as_deref() {
                    Some([from, to]) => (PlayerCommand::Move(*from, *to), format!("{from}. parça {to}. sıraya taşındı.")),
                    _ => {
                        self.fail(&format!("İki sıra numarası yaz. Örnek: `{}taşı 5 1`", self.prefix)).await;
                        return Ok(());
                    }
                }
            }
            Command::Loop => {
                let mode = match lower(&self.args).as_str() {
                    "kapalı" | "kapali" | "kapat" | "off" => LoopMode::Off,
                    "şarkı" | "sarki" | "track" => LoopMode::Track,
                    "kuyruk" | "queue" => LoopMode::Queue,
                    "birkez" | "bir kez" | "once" => LoopMode::Once,
                    _ => {
                        self.fail("Şunlardan birini yaz: `kapalı`, `şarkı`, `kuyruk`, `birkez`").await;
                        return Ok(());
                    }
                };
                (PlayerCommand::Loop(mode), format!("Tekrar: {}", loop_name(mode)))
            }
            other => return Err(ApiError::internal(format!("{other:?} burada işlenmez"))),
        };
        let before = match command {
            Command::Skip => self.player(&session, PlayerCommand::State).await.ok().and_then(|s| s.current),
            _ => None,
        };
        match self.player(&session, action).await {
            Ok(_) => {
                cards::count_skip(self.app, &self.guild, &self.user, before);
                self.acknowledge().await;
                self.ok(done).await;
                cards::refresh(self.app, &session.connection_id).await;
                if matches!(command, Command::Sound | Command::Bass) {
                    panel::refresh(self.app, &session.connection_id).await;
                }
            }
            Err(e) if e.kind == ErrorKind::BadRequest => {
                let text = match command {
                    Command::Previous => "Önceki parça yok.",
                    Command::Resume => "Devam edecek parça yok.",
                    Command::Seek => "Bu süre çalan parçanın dışında.",
                    _ => "Bu sırada parça yok.",
                };
                self.fail(text).await;
            }
            Err(e) => return Err(e),
        }
        Ok(())
    }

    async fn join(&self) -> Result<Option<Active>, ApiError> {
        let Some(channel) = self.voice_channel() else {
            self.fail("Önce bir ses kanalına gir.").await;
            return Ok(None);
        };
        let settings = self.app.settings.get(&self.guild);
        match self.app.voice.join(&self.guild, &channel, &self.channel, settings.volume, settings.duck).await {
            Ok(active) => Ok(Some(active)),
            Err(e) if e.kind == ErrorKind::Busy => Err(e),
            Err(e) => {
                tracing::warn!("kanala girilemedi: {e}");
                self.fail("Ses kanalına giremedim. Kanalı görme, bağlanma ve konuşma yetkilerimi kontrol et.").await;
                Ok(None)
            }
        }
    }

    /// Bir şey çaldıysa ya da kuyruğa eklendiyse `true`.
    async fn play(&self, request: Request) -> Result<bool, ApiError> {
        if self.voice_channel().is_none() {
            self.fail("Önce bir ses kanalına gir.").await;
            return Ok(false);
        }
        let (spotify, playlist) = match &request {
            Request::Query(q) => (is_spotify(q), is_spotify(q) && q.contains("playlist")),
            Request::Tracks(_) => (false, false),
        };
        // Arama, bekleme mesajının gitmesini beklemez.
        let notice = async {
            self.acknowledge().await;
            self.reply(self.app.view.loading("Parça hazırlanıyor...")).await
        };
        let (found, notice) = tokio::join!(self.find(request), notice);
        let Some(notice) = notice else { return Ok(false) };
        let queued = match found {
            Ok((tracks, None)) => self.enqueue(tracks, spotify, &notice).await,
            Ok((tracks, Some(rest))) => {
                let count = tracks.len();
                let queued = self.enqueue(tracks, spotify, &notice).await;
                if queued.as_ref().is_ok_and(|body| body.is_none()) {
                    self.enqueue_rest(count, rest).await;
                }
                queued
            }
            Err(e) => Err(e),
        };
        let played = queued.is_ok();
        let body = match queued {
            Ok(Some(body)) => body,
            // Bekleme mesajı oynatıcı kartına dönüştü.
            Ok(None) => return Ok(true),
            Err(e) => {
                tracing::warn!("çalınamadı: {e}");
                let text = match e.kind {
                    // Spotify gizli listeye de "sayfa yok" der.
                    ErrorKind::NotFound if playlist => {
                        "Bu Spotify listesi gizli görünüyor. Spotify'da listenin ⋯ menüsünden **Herkese açık yap**'ı seç, sonra tekrar dene."
                    }
                    ErrorKind::Unsupported | ErrorKind::NotFound if spotify => {
                        "Bu Spotify bağlantısını açamadım. Şarkı, albüm veya herkese açık liste bağlantısı at ya da şarkının adını yaz."
                    }
                    kind => kind.message(),
                };
                self.app.view.error(text)
            }
        };
        if let Err(e) = self.app.rest.edit(&self.channel, &notice, body).await {
            tracing::warn!("mesaj düzenlenemedi: {e:#}");
        }
        Ok(played)
    }

    /// İlk parça çalarken listenin kalanını bekler ve ekler.
    async fn enqueue_rest(&self, first: usize, mut rest: Rest) {
        let mut tracks = match rest.next().await {
            Ok(Some(tracks)) if !tracks.is_empty() => tracks,
            Ok(_) => return,
            Err(e) => return tracing::warn!("listenin kalanı gelmedi: {e}"),
        };
        tracks.iter_mut().for_each(|t| t.requested_by = self.user.clone());
        let count = first + tracks.len();
        // Kullanıcı bu arada botu çıkardıysa kalan parçalar düşer.
        let Some(session) = self.voice_channel().and_then(|c| self.app.voice.get(&c)) else { return };
        if let Err(e) = self.player(&session, PlayerCommand::EnqueueRest(tracks)).await {
            return tracing::warn!("listenin kalanı eklenemedi: {e}");
        }
        let note = self.app.view.queued_many(count) + &self.page_hint(count);
        cards::set_note(self.app, &session.connection_id, note).await;
        cards::refresh(self.app, &session.connection_id).await;
    }

    /// Tam bu sayıda şarkı geldiyse liste kesilmiş olabilir; kullanıcı eksik sanmasın.
    fn page_hint(&self, count: usize) -> String {
        if count != SPOTIFY_PAGE {
            return String::new();
        }
        format!("\nListen {SPOTIFY_PAGE} şarkıdan uzunsa kalanını şu an alamadım; biraz sonra tekrar dene ya da listeni CSV veya TXT dosyası olarak ekleyip `{}çal` yaz.", self.prefix)
    }

    /// Kanalda şu an bir şey çalmıyorsa istenen ilk parça hemen çalacaktır.
    async fn nothing_playing(&self) -> bool {
        let Some(channel) = self.voice_channel() else { return false };
        let Some(session) = self.app.voice.get(&channel) else { return true };
        self.player(&session, PlayerCommand::State).await.is_ok_and(|s| s.current.is_none())
    }

    /// İstenen parçalar ve varsa listenin sonradan gelecek kalanı. İlki hemen çalacaksa indirmesi de burada başlar.
    async fn find(&self, request: Request) -> Result<(Vec<Track>, Option<Rest>), ApiError> {
        let services = &self.app.services;
        let first_here = self.nothing_playing().await;
        let mut rest = None;
        let tracks = match request {
            Request::Tracks(tracks) => tracks,
            Request::Query(query) if first_here && is_spotify(&query) && (query.contains("playlist") || query.contains("album")) => {
                let (first, more) = services.list(&query).await?;
                rest = Some(more);
                first
            }
            Request::Query(query) => {
                if first_here && (is_spotify(&query) || query.contains("youtu")) {
                    services.start_early(&query);
                }
                services.resolve(&query, 1, first_here).await?
            }
        };
        if first_here && let Some(first) = tracks.first() {
            services.start_early(&first.url);
        }
        Ok((tracks, rest))
    }

    async fn enqueue(&self, mut tracks: Vec<Track>, from_spotify: bool, notice: &str) -> Result<Option<Value>, ApiError> {
        let view = &self.app.view;
        tracks.iter_mut().for_each(|t| t.requested_by = self.user.clone());
        let hint = if from_spotify { self.page_hint(tracks.len()) } else { String::new() };
        let Some(session) = self.join().await? else {
            return Ok(Some(view.error("Kanala giremediğim için çalamadım.")));
        };
        let before = self.player(&session, PlayerCommand::State).await?;
        let idle = before.current.is_none();
        // Sığmayanlar eklendi sayılmasın; kuyruk tamamen doluysa hatayı player verir.
        tracks.truncate(MAX_QUEUE.saturating_sub(before.queue.len()).max(1));
        if idle {
            let note = (tracks.len() > 1).then(|| view.queued_many(tracks.len()) + &hint);
            cards::adopt(self.app, &session.connection_id, &self.channel, notice, note).await;
        }
        let state = self.player(&session, PlayerCommand::Enqueue(tracks.clone())).await?;
        if idle {
            cards::refresh(self.app, &session.connection_id).await;
            return Ok(None);
        }
        cards::refresh(self.app, &session.connection_id).await;
        Ok(Some(match tracks.as_slice() {
            [one] => view.queued(one, state.queue.len()),
            many => view::text(view.queued_many(many.len()) + &hint),
        }))
    }

    /// Açılan liste bağlantısı istatistiğe adıyla yazılır; ad alınamazsa sayılmaz.
    async fn count_link(&self, link: &str) {
        if !link.starts_with("http") && !link.starts_with("spotify:") {
            return;
        }
        if let Ok(Some(list)) = self.app.services.about(link).await {
            self.count_list(&list);
        }
    }

    fn count_list(&self, list: &ListInfo) {
        if let Err(e) = self.app.settings.add_list_play(&self.guild, &self.user, list) {
            tracing::error!("liste sayılamadı: {e:#}");
        }
    }

    /// Etiketlenen kişi, yoksa komutu yazan.
    fn target(&self) -> String {
        let mentioned = self.args.split_whitespace().find_map(|w| w.strip_prefix("<@")?.strip_suffix('>'));
        let id = mentioned.map(|id| id.trim_start_matches('!')).filter(|id| !id.is_empty() && !id.starts_with('&'));
        id.unwrap_or(&self.user).to_owned()
    }

    async fn profile(&self) -> Result<(), ApiError> {
        let user = self.target();
        let Some(person) = self.app.settings.person(&self.guild, &user).map_err(ApiError::internal)? else {
            self.fail(NO_STATS).await;
            return Ok(());
        };
        let rest = &self.app.rest;
        let (guild, member) = tokio::join!(rest.guild(&self.guild), rest.member(&self.guild, &user));
        let Ok(member) = member else {
            self.fail("Bu üyeyi sunucuda bulamadım.").await;
            return Ok(());
        };
        let card = profile::card(&person, &self.app.media_url, &guild.unwrap_or_default(), &member);
        let drawn = self.app.services.draw_profile(&card).await;
        let lines: Vec<String> = card.stats.iter().map(|s| format!("{}: **{}**", s.label, view::clean(&s.value))).collect();
        let instead = format!("**{}**\n{}\n\n{}", view::clean(&card.name), view::clean(&card.line), lines.join("\n"));
        // Kart, onay tepkisinin gitmesini beklemez.
        tokio::join!(self.send_card(drawn, "profil.jpg", "", instead), self.acknowledge());
        Ok(())
    }

    async fn top(&self) -> Result<(), ApiError> {
        let words: Vec<String> = self.args.split_whitespace().map(lower).collect();
        let has = |names: &[&str]| words.iter().any(|w| names.contains(&w.as_str()));
        let user = (!has(&["sunucu", "server"])).then(|| self.target());
        let days = if has(&["hafta", "week"]) {
            Some(7)
        } else if has(&["ay", "month"]) {
            Some(30)
        } else {
            None
        };
        let scope = Scope { guild: &self.guild, user: user.as_deref(), days };
        let play = has(&["çal", "cal", "play"]);
        let songs = self.app.settings.songs(&scope, if play { TOP_PLAYLIST } else { profile::ITEMS }).map_err(ApiError::internal)?;
        if songs.is_empty() {
            self.fail(NO_STATS).await;
            return Ok(());
        }
        if play {
            return self.play(Request::Tracks(songs.into_iter().map(|(track, _)| track).collect())).await.map(drop);
        }
        let lists = self.app.settings.top_lists(&scope, profile::MAX_LISTS).map_err(ApiError::internal)?;
        let background = self.app.rest.guild(&self.guild).await.ok().and_then(|g| profile::banner(&self.app.media_url, &g));
        let card = TopCard { background, rows: profile::rows(&songs, &lists) };
        let drawn = self.app.services.draw_top(&card).await;
        let whose = user.map_or("Sunucunun".into(), |id| format!("<@{id}>"));
        let when = days.map_or(String::new(), |d| format!(" · son {d} gün"));
        let text = format!("{whose} en çok dinledikleri{when}");
        let lines: Vec<String> = card.rows.iter().flatten().map(|i| format!("**{}** · {}", view::clean(&i.title), i.detail)).collect();
        let instead = format!("{text}\n\n{}", lines.join("\n"));
        tokio::join!(self.send_card(drawn, "top.jpg", &text, instead), self.acknowledge());
        Ok(())
    }

    /// Kart çizilemez ya da gönderilemezse aynı bilgi yazıyla gider.
    async fn send_card(&self, drawn: Result<Vec<u8>, ApiError>, name: &str, text: &str, instead: String) {
        let sent = match drawn {
            Ok(image) => self.app.rest.send_image(&self.channel, text, name, &image, &self.message).await,
            Err(e) => Err(e.into()),
        };
        if let Err(e) = sent {
            tracing::warn!("kart gönderilemedi: {e:#}");
            self.reply(view::text(instead)).await;
        }
    }

    async fn search(&self) -> Result<(), ApiError> {
        if self.args.is_empty() {
            self.fail(&format!("Aranacak adı yaz. Örnek: `{}ara şarkı adı`", self.prefix)).await;
            return Ok(());
        }
        self.acknowledge().await;
        let mut tracks = self.app.services.resolve(&self.args, SEARCH_RESULTS, false).await?;
        tracks.truncate(SEARCH_RESULTS);
        let head = format!("Çalmak için 60 saniye içinde numarasını yaz (1-{}).\n", tracks.len());
        self.reply_pages(self.app.view.tracks("Arama sonuçları", &tracks, &head, ""), 1).await;
        let search = PendingSearch { channel: self.channel.clone(), tracks, at: Instant::now() };
        self.app.searches.lock().unwrap().insert(self.user.clone(), search);
        Ok(())
    }

    async fn list(&self) -> Result<(), ApiError> {
        let db = &self.app.settings;
        let (action, name) = self.args.split_once(char::is_whitespace).unwrap_or((&self.args, ""));
        let (action, name) = (lower(action), lower(name.trim()));
        if action.is_empty() {
            let lists = db.lists(&self.user).map_err(ApiError::internal)?;
            self.reply(self.app.view.lists(&lists, &self.prefix)).await;
            return Ok(());
        }
        let name = if name.is_empty() {
            let lists = db.lists(&self.user).map_err(ApiError::internal)?;
            match default_list(&action, &lists) {
                Some(name) => name,
                None => {
                    self.fail(&format!("Hangi liste? Adını da yaz. Listelerin: `{}liste`", self.prefix)).await;
                    return Ok(());
                }
            }
        } else {
            name
        };
        if name.chars().count() > 32 {
            self.fail("Liste adı en fazla 32 karakter olabilir.").await;
            return Ok(());
        }
        let saved = db.list(&self.user, &name).map_err(ApiError::internal)?;
        match action.as_str() {
            "oluştur" | "olustur" | "yeni" => {
                if saved.is_some() {
                    self.fail("Bu adda bir listen zaten var.").await;
                } else if db.lists(&self.user).map_err(ApiError::internal)?.len() >= MAX_LISTS {
                    self.fail(&format!("En fazla {MAX_LISTS} listen olabilir.")).await;
                } else {
                    db.save_list(&self.user, &name, &[]).map_err(ApiError::internal)?;
                    let name = view::clean(&name);
                    self.ok(format!("**{name}** oluşturuldu. Çalan parçayı eklemek için: `{}liste ekle {name}`", self.prefix)).await;
                }
            }
            "aktar" => {
                if saved.is_none() && db.lists(&self.user).map_err(ApiError::internal)?.len() >= MAX_LISTS {
                    self.fail(&format!("En fazla {MAX_LISTS} listen olabilir.")).await;
                    return Ok(());
                }
                self.import(&name).await?;
            }
            "kaydet" | "ekle" => {
                let Some(session) = self.session().await else { return Ok(()) };
                let state = self.player(&session, PlayerCommand::State).await?;
                let Some(current) = state.current else {
                    self.fail("Şu anda bir şey çalmıyor.").await;
                    return Ok(());
                };
                if saved.is_none() && db.lists(&self.user).map_err(ApiError::internal)?.len() >= MAX_LISTS {
                    self.fail(&format!("En fazla {MAX_LISTS} listen olabilir.")).await;
                    return Ok(());
                }
                let mut tracks = if action == "ekle" { saved.unwrap_or_default() } else { Vec::new() };
                tracks.push(current);
                if action == "kaydet" {
                    tracks.extend(state.queue);
                }
                if action == "ekle" && tracks.len() > MAX_PLAYLIST {
                    self.fail(&format!("Bir listede en fazla {MAX_PLAYLIST} parça olabilir.")).await;
                    return Ok(());
                }
                tracks.truncate(MAX_PLAYLIST);
                tracks.retain(|t| t.url.starts_with("http"));
                db.save_list(&self.user, &name, &tracks).map_err(ApiError::internal)?;
                self.ok(format!("Liste kaydedildi: **{}** · {} parça.", view::clean(&name), tracks.len())).await;
            }
            "çal" | "cal" | "döngü" | "dongu" | "göster" | "goster" | "sil" => {
                let Some(tracks) = saved else {
                    self.fail("Bu adda bir listen yok.").await;
                    return Ok(());
                };
                match action.as_str() {
                    "sil" => {
                        db.delete_list(&self.user, &name).map_err(ApiError::internal)?;
                        self.ok("Liste silindi.").await;
                    }
                    "göster" | "goster" => {
                        self.reply_pages(self.app.view.tracks("Liste", &tracks, "", ""), 1).await;
                    }
                    _ if tracks.is_empty() => self.fail("Bu liste boş.").await,
                    _ => {
                        let info = ListInfo {
                            url: format!("liste:{}:{name}", self.user),
                            title: name.clone(),
                            image: tracks.iter().find_map(|t| t.thumbnail.clone()),
                        };
                        if self.play(Request::Tracks(tracks)).await? {
                            self.count_list(&info);
                        }
                        if matches!(action.as_str(), "döngü" | "dongu")
                            && let Some(session) = self.voice_channel().and_then(|c| self.app.voice.get(&c))
                        {
                            self.player(&session, PlayerCommand::Loop(LoopMode::Queue)).await?;
                            cards::refresh(self.app, &session.connection_id).await;
                        }
                    }
                }
            }
            _ => self.fail("Şunlardan birini yaz: `oluştur`, `kaydet`, `ekle`, `aktar`, `çal`, `döngü`, `göster`, `sil`").await,
        }
        Ok(())
    }

    /// Mesaja eklenen dosyadaki şarkılar. Okunamazsa nedenini söyler ve `None` döner.
    async fn attached_tracks(&self) -> Option<Vec<Track>> {
        let (url, size) = self.file.as_ref()?;
        if *size > import::MAX_FILE as u64 {
            self.fail("Dosya en fazla 2 MB olabilir.").await;
            return None;
        }
        let bytes = match self.app.rest.attachment(url, import::MAX_FILE).await {
            Ok(bytes) => bytes,
            Err(e) => {
                tracing::warn!("liste dosyası alınamadı: {e:#}");
                self.fail("Dosyayı indiremedim, tekrar göndermeyi dene.").await;
                return None;
            }
        };
        let tracks = import::parse(&bytes);
        if tracks.is_empty() {
            self.fail("Dosyada şarkı bulamadım. CSV ya da her satırında `sanatçı - şarkı` yazan bir TXT dosyası gönder.").await;
            return None;
        }
        Some(tracks)
    }

    /// Mesaja eklenen dosyadaki şarkıları listeye kaydeder.
    async fn import(&self, name: &str) -> Result<(), ApiError> {
        if self.file.is_none() {
            self.fail(&format!(
                "Listeni dosya olarak ekleyip mesajına `{}liste aktar {}` yaz.\n\
                 Spotify listeni TuneMyMusic veya Exportify ile CSV ya da TXT dosyasına çevirebilirsin.",
                self.prefix,
                view::clean(name)
            ))
            .await;
            return Ok(());
        }
        let Some(tracks) = self.attached_tracks().await else { return Ok(()) };
        self.acknowledge().await;
        self.app.settings.save_list(&self.user, name, &tracks).map_err(ApiError::internal)?;
        let limit = if tracks.len() == MAX_PLAYLIST { format!(" (en fazla {MAX_PLAYLIST})") } else { String::new() };
        let name = view::clean(name);
        self.ok(format!("**{name}** listene {} şarkı aktarıldı{limit}. Çalmak için: `{}liste çal {name}`", tracks.len(), self.prefix)).await;
        Ok(())
    }

    async fn set_prefix(&self) -> Result<(), ApiError> {
        let count = self.args.chars().count();
        if !(1..=5).contains(&count) || self.args.contains(char::is_whitespace) {
            self.fail("Önek 1-5 karakter olmalı ve boşluk içermemeli.").await;
            return Ok(());
        }
        self.app.settings.update(&self.guild, |s| s.prefix = self.args.clone()).map_err(ApiError::internal)?;
        self.ok(format!("Yeni önek: `{}`", self.args.replace('`', "'"))).await;
        Ok(())
    }

    async fn set_dj(&self) -> Result<(), ApiError> {
        let role = if is_off(&self.args) {
            None
        } else {
            let id = self.args.trim_start_matches("<@&").trim_end_matches('>').to_owned();
            if !self.app.cache.lock().unwrap().has_role(&self.guild, &id) {
                self.fail("Bir rol etiketle ya da `kapat` yaz.").await;
                return Ok(());
            }
            Some(id)
        };
        let text = match &role {
            Some(id) => format!("DJ rolü: <@&{id}>"),
            None => "DJ rolü kapatıldı, herkes kullanabilir.".into(),
        };
        self.app.settings.update(&self.guild, |s| s.dj_role = role).map_err(ApiError::internal)?;
        self.ok(text).await;
        Ok(())
    }

    /// Boş bırakılırsa komutun yazıldığı kanal seçilir.
    async fn set_channel(&self, command: Command) -> Result<(), ApiError> {
        let args = self.args.strip_prefix("ayarla").unwrap_or(&self.args).trim_start();
        let id = match args.trim_start_matches("<#").trim_end_matches('>') {
            "" => Some(self.channel.clone()),
            off if is_off(off) => None,
            id if id.bytes().all(|b| b.is_ascii_digit()) => Some(id.to_owned()),
            _ => {
                self.fail("Bir kanal etiketle ya da `kapat` yaz.").await;
                return Ok(());
            }
        };
        let text = match (command == Command::MusicChannel, &id) {
            (true, Some(id)) => format!("Müzik kanalı: <#{id}>. Oraya yazılan her mesaj şarkı isteği sayılır."),
            (true, None) => "Müzik kanalı kapatıldı.".into(),
            (false, Some(id)) => format!("Komutlar yalnızca <#{id}> kanalında çalışacak."),
            (false, None) => "Komutlar her kanalda çalışacak.".into(),
        };
        let change = self.app.settings.update(&self.guild, |s| {
            if command == Command::MusicChannel { s.music_channel = id } else { s.command_channel = id }
        });
        change.map_err(ApiError::internal)?;
        self.ok(text).await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_mention_and_turkish_case() {
        let s = |c: &str| split(c, "!", "9").map(|(n, a)| (Command::parse(&n), a));
        assert_eq!(s("!çal  Tarkan Kuzu"), Some((Some(Command::Play), "Tarkan Kuzu".into())));
        assert_eq!(s("<@9> atla"), Some((Some(Command::Skip), String::new())));
        assert_eq!(s("!AYRIL"), Some((Some(Command::Leave), String::new())));
        assert_eq!(s("!ŞİMDİ"), Some((Some(Command::Now), String::new())));
        assert_eq!(s("r!çal a"), Some((Some(Command::Play), "a".into())));
        assert_eq!(s("R? devam"), Some((Some(Command::Resume), String::new())));
        assert_eq!(s("r?"), None);
        assert_eq!(s("merhaba"), None);
        assert_eq!(s("!"), None);
    }

    #[test]
    fn unnamed_lists_never_overwrite() {
        let lists = |names: &[&str]| names.iter().map(|n| (n.to_string(), 1)).collect::<Vec<_>>();
        let pick = |action: &str, names: &[&str]| default_list(action, &lists(names));
        assert_eq!(pick("kaydet", &["liste 1", "yol"]).as_deref(), Some("liste 2"));
        assert_eq!(pick("oluştur", &[]).as_deref(), Some("liste 1"));
        assert_eq!(pick("çal", &["yol"]).as_deref(), Some("yol"));
        assert_eq!(pick("çal", &["a", "b"]), None);
        assert_eq!(pick("sil", &["yol"]), None);
    }

    #[test]
    fn times() {
        assert_eq!(parse_time("90"), Some(90));
        assert_eq!(parse_time("1:30"), Some(90));
        assert_eq!(parse_time("1:02:03"), Some(3723));
        for bad in ["", "a", "1:75", "1:2:3:4", "-5"] {
            assert_eq!(parse_time(bad), None, "{bad}");
        }
    }
}
