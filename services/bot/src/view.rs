//! Mesaj görünümleri. Kısa yanıtlar düz metin, oynatıcı ve listeler karttır.
//! Emojiler `emojis.json`'dan gelir; boş bırakılan emoji hiç yazılmaz.

use std::collections::HashMap;

use common::{Effect, ErrorKind, LoopMode, PlayerState, Sound, Track};
use serde_json::{Value, json};

use crate::{pages::Sign, panel};

/// Genel embed rengi: pastel açık mavi.
const BLUE: u32 = 0xA7D8F5;
const YELLOW: u32 = 0xFACC15;
const GREEN: u32 = 0x22C55E;
const PER_PAGE: usize = 10;

pub struct View {
    emojis: HashMap<String, String>,
}

pub fn text(content: impl Into<String>) -> Value {
    json!({"content": content.into(), "embeds": [], "components": []})
}

fn card(color: u32, title: &str, url: Option<&str>, description: String, buttons: Value) -> Value {
    let mut embed = json!({"color": color, "title": title, "description": description});
    if let Some(url) = url {
        embed["url"] = json!(url);
    }
    json!({"content": null, "embeds": [embed], "components": buttons})
}

impl View {
    pub fn load(path: &str) -> anyhow::Result<Self> {
        let emojis = match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| anyhow::anyhow!("{path} bozuk: {e}"))?,
            Err(_) => HashMap::new(),
        };
        Ok(Self { emojis })
    }

    fn e(&self, name: &str) -> String {
        self.emojis.get(name).filter(|v| !v.is_empty()).map(|v| format!("{v} ")).unwrap_or_default()
    }

    /// Tepki için emoji: özel emoji `ad:id` biçiminde, yoksa düz işaret.
    pub fn reaction_emoji(&self, name: &str, plain: &str) -> String {
        let custom = self.emojis.get(name).and_then(|v| v.trim_matches(['<', '>']).split_once(':'));
        custom.map(|(_, id)| id.to_owned()).unwrap_or_else(|| plain.to_owned())
    }

    pub fn ok(&self, message: impl AsRef<str>) -> Value {
        text(format!("{}{}", self.e("success"), message.as_ref()))
    }
    pub fn error(&self, message: impl AsRef<str>) -> Value {
        text(format!("{}{}", self.e("error"), message.as_ref()))
    }
    pub fn loading(&self, message: &str) -> Value {
        text(format!("{}{message}", self.e("loading")))
    }

    pub fn failed(&self, track: &Track, reason: ErrorKind) -> Value {
        text(format!("**{}** çalınamadı. {}{}", clean(&track.title), self.e("error"), reason.message()))
    }

    pub fn idle(&self, voice_channel: Option<&str>) -> Value {
        card(BLUE, "Oynatıcı", None, format!("{}Kuyruk boş.{}", self.e("warning"), self.channel(voice_channel)), json!([]))
    }

    fn sign(&self, (name, plain): Sign) -> &str {
        self.emojis.get(name).map_or(plain, String::as_str)
    }

    pub fn sound_panel(&self, sound: Sound) -> Value {
        let [down, up, fast, slow, around, reset] = panel::SIGNS.map(|sign| self.sign(sign));
        let bass = usize::from(sound.bass);
        let bar = "▰".repeat(bass) + &"▱".repeat(usize::from(Sound::MAX_BASS) - bass);
        let effect = |icon: &str, about: &str, effect: Effect| {
            let name = effect_name(effect);
            if sound.effect == effect { format!("{icon} **{name} · açık**") } else { format!("{icon} {name} · {about}") }
        };
        let lines = [
            format!("{down} {up} Bas: {bar} **{bass}**"),
            effect(fast, "hızlı ve ince", Effect::Nightcore),
            effect(slow, "yavaş ve yankılı", Effect::Slowed),
            effect(around, "ses etrafında döner, kulaklıkla dinle", Effect::Around),
            format!("{reset} Hepsini sıfırla"),
        ];
        card(BLUE, "Ses ayarları", None, lines.join("\n"), json!([]))
    }

    /// Canlı oynatıcı kartı. `note`, kartın üstündeki kısa yazıdır.
    pub fn player(&self, s: &PlayerState, voice_channel: &str, note: Option<&str>) -> Value {
        let Some(track) = &s.current else { return self.idle(Some(voice_channel)) };
        let requester =
            if track.requested_by.is_empty() { "Otomatik çalma".into() } else { format!("<@{}>", track.requested_by) };
        let repeat = match s.loop_mode {
            LoopMode::Off => String::new(),
            mode => format!(" · {}Tekrar: {}", self.e("repeat"), loop_name(mode)),
        };
        let sound = if s.sound == Sound::default() { String::new() } else { format!("\n{} {}", self.sign(panel::OPEN), sound_name(s.sound)) };
        let description = format!(
            "{}\n{}\nİsteyen: {requester}\n{}Konum: {} · {}Kuyruk: {} parça\n{}Ses: {}{repeat}{sound}{}",
            if s.paused { "Duraklatıldı" } else { "Çalıyor" },
            self.source(track),
            self.e("clock"), clock(s.position_secs),
            self.e("queue"), s.queue.len(),
            self.e("volume"), s.volume,
            self.channel(Some(voice_channel)),
        );
        let toggle = if s.paused { ("Devam et", "play") } else { ("Duraklat", "pause") };
        let buttons = json!([{"type": 1, "components": [
            self.button("prev", "Geri", "previous", 2),
            self.button("toggle", toggle.0, toggle.1, 1),
            self.button("skip", "Atla", "skip", 2),
            self.button("loop", &format!("Tekrar: {}", loop_name(s.loop_mode)), "repeat", 2),
            self.button("stop", "Durdur ve kuyruğu temizle", "", 4),
        ]}, {"type": 1, "components": [self.button("save", "Favorilere ekle", "", 2), self.button("sound", "Ses ayarları", "sliders", 2)]}]);
        let mut body = card(if s.paused { YELLOW } else { BLUE }, &clean(&track.title), web(track), description, buttons);
        if let Some(url) = &track.thumbnail {
            body["embeds"][0]["thumbnail"] = json!({"url": url});
        }
        if let Some(note) = note {
            body["content"] = json!(note);
        }
        body
    }

    pub fn queued(&self, track: &Track, position: usize) -> Value {
        let title = clean(&track.title);
        let description = format!(
            "{}{}**{title}** kuyruğa eklendi · sıra {position}\n{}",
            self.e("success"), self.e("queue"), self.source(track)
        );
        card(GREEN, &title, web(track), description, json!([]))
    }

    pub fn queued_many(&self, count: usize) -> String {
        format!("{}{}{count} parça kuyruğa eklendi.", self.e("success"), self.e("queue"))
    }

    pub fn queue(&self, s: &PlayerState) -> Vec<Value> {
        let Some(current) = &s.current else { return vec![self.idle(None)] };
        let total: u64 = s.queue.iter().filter_map(|t| t.duration_secs).sum();
        let head = format!("Çalıyor: {}\n", link(current));
        self.tracks("Kuyruk", &s.queue, &head, &format!(" · {} parça · {}", s.queue.len(), clock(total)))
    }

    /// Numaralı parça listesi, sayfalara bölünmüş. `tail` sayfa numarasının yanına yazılır.
    pub fn tracks(&self, title: &str, tracks: &[Track], head: &str, tail: &str) -> Vec<Value> {
        let count = tracks.len().div_ceil(PER_PAGE).max(1);
        let page = |page: usize| {
            let mut lines = head.to_owned();
            for (i, t) in tracks.iter().enumerate().skip(page * PER_PAGE).take(PER_PAGE) {
                let icon = self.e(site(t).0);
                lines += &format!("\n{}. {} · {icon}{}", i + 1, link(t), duration(t.duration_secs));
            }
            let mut body = card(BLUE, title, None, lines, json!([]));
            body["embeds"][0]["footer"] = json!({"text": format!("{} / {count}{tail}", page + 1)});
            body
        };
        (0..count).map(page).collect()
    }

    pub fn lists(&self, lists: &[(String, usize)], prefix: &str) -> Value {
        let mut lines: String =
            lists.iter().map(|(name, count)| format!("**{}** · {count} parça\n", clean(name))).collect();
        if lines.is_empty() {
            lines = "Henüz listen yok.\n".into();
        }
        lines += &format!(
            "\n`{prefix}liste oluştur ad` boş liste açar\n`{prefix}liste kaydet ad` çalanı ve kuyruğu kaydeder\n`{prefix}liste ekle ad` çalan parçayı ekler\n\
             `{prefix}liste çal ad` · `{prefix}liste döngü ad`\n`{prefix}liste göster ad` · `{prefix}liste sil ad`"
        );
        card(BLUE, "Listelerim", None, lines, json!([]))
    }

    pub fn help(&self, bot: &str, p: &str) -> Vec<Value> {
        // (ikon, başlık, satırlar); satır: komutlar ve açıklama
        type Section = (&'static str, &'static str, &'static [(&'static str, &'static str)]);
        const SECTIONS: [Section; 5] = [
            ("music", "Oynatma", &[
                ("çal <şarkı veya bağlantı>", "Şarkıyı bul ve çal"),
                ("çal", "Mesaja CSV veya TXT dosyası eklersen içindeki bütün şarkıları çal"),
                ("ara <şarkı>", "Şarkı ara, numarasını yazarak seç"),
                ("şimdi", "Çalan parçayı göster"),
                ("duraklat / devam", "Duraklat veya devam et"),
                ("atla / geri", "Sonraki veya önceki parça"),
                ("atla <sıra>", "Kuyruktaki o parçaya atla"),
            ]),
            ("queue", "Kuyruk", &[
                ("kuyruk [sayfa]", "Kuyruğu göster"),
                ("sil <sıra>", "Bekleyen parçayı sil"),
                ("taşı <sıra> <yeni sıra>", "Bekleyen parçanın yerini değiştir"),
                ("karıştır", "Bekleyenleri karıştır"),
                ("temizle", "Bekleyenleri temizle"),
                ("durdur", "Çalmayı durdur; `devam` yazınca kaldığı yerden sürer"),
            ]),
            ("volume", "Ses ve tekrar", &[
                ("ses <0-100>", "Ses seviyesini ayarla"),
                ("efekt", "Ses panelini aç: bas, nightcore, slowed, 8D; karttaki {sliders} de açar"),
                ("efekt <nightcore|slowed|8d|kapat>", "Efekti doğrudan aç veya hepsini kapat"),
                ("bass <0-5>", "Bası ayarla"),
                ("sar <süre>", "Parçada konuma git, örnek 1:30"),
                ("tekrar <kapalı|şarkı|kuyruk|birkez>", "Tekrar modunu ayarla"),
                ("otoçal <aç|kapat>", "Kuyruk bitince benzer şarkılar çal"),
                ("kısma <aç|kapat>", "Biri konuşunca müziği otomatik kıs (en az 2 kişi)"),
            ]),
            ("queue", "Listeler", &[
                ("liste", "Kayıtlı listelerin"),
                ("liste çal <ad>", "Listeyi kuyruğa ekle"),
                ("liste döngü <ad>", "Listeyi döngüde çal"),
                ("liste oluştur [ad]", "Boş liste oluştur"),
                ("liste kaydet [ad]", "Kuyruğu kaydet; ad yazmazsan \"liste 1\" gibi ad verilir, aynı adın üzerine yazar"),
                ("liste ekle [ad]", "Çalan parçayı listeye ekle; ad yazmazsan favorilere gider"),
                ("liste aktar [ad]", "Mesaja eklediğin CSV veya TXT dosyasındaki bütün şarkıları listeye al"),
                ("liste göster <ad>", "Listedeki parçaları göster"),
                ("liste sil <ad>", "Listeyi sil"),
                ("liste çal favoriler", "Karttaki {star} ile eklediklerini çal"),
            ]),
            ("headphones", "İstatistik, geçmiş ve bağlantı", &[
                ("profil [@üye]", "Dinleme süresi, sıralama ve en sevilen sanatçı kartı"),
                ("top [@üye|sunucu] [hafta|ay]", "En çok dinlenen şarkılar ve listeler"),
                ("sıralama [global]", "En çok dinleyenler; {house} sunucu, {globe} bütün sunucular"),
                ("gizli <aç|kapat>", "Global sıralamada adını gizle"),
                ("top çal", "En çok dinlediğin şarkıları çal"),
                ("geçmiş [sayfa]", "Sunucuda son çalınan 50 parça"),
                ("katıl / ayrıl", "Ses kanalına katıl veya ayrıl"),
                ("yardım", "Bu menü"),
                ("ping", "Bot gecikmesini göster"),
                ("davet", "Botu sunucuna davet et"),
            ]),
        ];
        let mut names: Vec<&str> = Vec::new();
        for (commands, _) in SECTIONS.iter().flat_map(|(_, _, lines)| *lines) {
            for name in commands.split(" / ").filter_map(|c| c.split(' ').next()) {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        let all: Vec<String> = names.iter().map(|n| format!("`{p}{n}`")).collect();
        let mut pages = vec![format!(
            "## {}Kullanıcı komutları\nTüm komutlar `{p}`, `r!` veya `r?` ile ya da beni etiketleyerek kullanılır.\n{}\n\n\
             Yönetim komutları: `{p}yardım yönetim`",
            self.e("help"),
            all.join(" ")
        )];
        let signs = |text: String| {
            [("house", "🏠"), ("globe", "🌍"), ("star", "⭐"), panel::OPEN]
                .into_iter()
                .fold(text, |text, sign| text.replace(&format!("{{{}}}", sign.0), self.sign(sign)))
        };
        pages.extend(SECTIONS.iter().map(|(icon, name, lines)| format!("## {}{name}\n{}", self.e(icon), signs(help_lines(p, lines)))));
        pages.push(format!(
            "## Örnek\n`{p}çal Tarkan Kuzu Kuzu` → ilk sonuç çalar.\n`{p}ara Tarkan` → 5 sonuçtan numarasını yazarak seç.\n\
             YouTube, Spotify ve SoundCloud bağlantısı da verebilirsin. YouTube listesinden ve herkese açık \
             Spotify listesinden en fazla 500 parça eklenir. Gizli listeyi dosyaya çevirip mesajına ekle ve `{p}çal` yaz. Spotify şarkılarının sesi YouTube'dan gelir.\n\n\
             Kontrol için botla aynı ses kanalında olmalısın. Oynatıcı kartındaki tepkiler de aynı işi yapar.\n\
             Yardım ve geçmiş ses kanalına katılmayı gerektirmez."
        ));
        numbered(&format!("{} · Komutlar", clean(bot)), pages)
    }

    pub fn admin_help(&self, bot: &str, p: &str) -> Vec<Value> {
        let page = |name: &str, lines: &[(&str, &str)]| format!("## {name}\n{}", help_lines(p, lines));
        let all: Vec<String> =
            ["müzik-kanalı", "komut-kanalı", "önek", "dj", "sestest"].iter().map(|n| format!("`{p}{n}`")).collect();
        let pages = vec![
            format!("## Yönetim komutları\n{}\n\nSunucuyu Yönet yetkisi gerekir.", all.join(" ")),
            page("Müzik kanalı", &[
                ("müzik-kanalı ayarla #kanal", "Komutsuz müzik isteklerini aç"),
                ("müzik-kanalı kapat", "Kapat"),
            ]),
            page("Komut kanalı", &[
                ("komut-kanalı ayarla #kanal", "Komutları tek kanala sınırla"),
                ("komut-kanalı kapat", "Kapat"),
            ]),
            page("Önek", &[("önek <yeni önek>", "Komut önekini değiştir (1-5 karakter)")]),
            page("DJ", &[("dj @rol", "Kontrolleri bir role sınırla; herkes kendi eklediğini yine atlar ve siler"), ("dj kapat", "Herkese aç")]),
            page("Ses testi", &[("sestest", "10 saniyelik deneme sesi çal")]),
        ];
        numbered(&format!("{} · Yönetim komutları", clean(bot)), pages)
    }

    /// "YouTube · kanal · 3:06"
    fn source(&self, track: &Track) -> String {
        let (icon, name) = site(track);
        let uploader = track.uploader.as_deref().map(|u| format!(" · {}", clean(u))).unwrap_or_default();
        format!("{}{name}{uploader} · {}", self.e(icon), duration(track.duration_secs))
    }

    fn channel(&self, id: Option<&str>) -> String {
        id.map(|id| format!("\n\n{}Ses kanalı: <#{id}>", self.e("headphones"))).unwrap_or_default()
    }

    fn button(&self, id: &str, label: &str, emoji: &str, style: u8) -> Value {
        let mut button = json!({"type": 2, "style": style, "label": label, "custom_id": id});
        // <a:ad:id> veya <:ad:id>
        let raw = self.emojis.get(emoji).map(|v| v.trim_matches(['<', '>'])).unwrap_or_default();
        if let [animated, name, id] = raw.split(':').collect::<Vec<_>>()[..] {
            button["emoji"] = json!({"name": name, "id": id, "animated": animated == "a"});
        }
        button
    }
}

/// "`!atla` / `!geri` — Sonraki veya önceki parça"
fn help_lines(p: &str, lines: &[(&str, &str)]) -> String {
    let line = |(commands, about): &(&str, &str)| {
        let commands: Vec<String> = commands.split(" / ").map(|c| format!("`{p}{c}`")).collect();
        format!("{} — {about}", commands.join(" / "))
    };
    lines.iter().map(line).collect::<Vec<_>>().join("\n")
}

/// Metinleri aynı başlıklı, "1 / 7" altlıklı kartlara çevirir.
fn numbered(title: &str, texts: Vec<String>) -> Vec<Value> {
    let count = texts.len();
    let page = |(i, text)| {
        let mut body = card(BLUE, title, None, text, json!([]));
        body["embeds"][0]["footer"] = json!({"text": format!("{} / {count}", i + 1)});
        body
    };
    texts.into_iter().enumerate().map(page).collect()
}

fn effect_name(effect: Effect) -> &'static str {
    match effect {
        Effect::None => "",
        Effect::Nightcore => "Nightcore",
        Effect::Slowed => "Slowed",
        Effect::Around => "8D",
    }
}

/// "Bas 3 · Slowed"
pub fn sound_name(sound: Sound) -> String {
    let bass = if sound.bass > 0 { format!("Bas {}", sound.bass) } else { String::new() };
    let parts: Vec<&str> = [bass.as_str(), effect_name(sound.effect)].into_iter().filter(|p| !p.is_empty()).collect();
    if parts.is_empty() { "Efekt yok".into() } else { parts.join(" · ") }
}

pub fn loop_name(mode: LoopMode) -> &'static str {
    match mode {
        LoopMode::Off => "kapalı",
        LoopMode::Track => "şarkı",
        LoopMode::Queue => "kuyruk",
        LoopMode::Once => "bir kez",
    }
}

fn site(track: &Track) -> (&'static str, &'static str) {
    match &track.url {
        u if u.contains("open.spotify.com") => ("spotify", "Spotify"),
        u if u.contains("soundcloud.com") => ("soundcloud", "SoundCloud"),
        u if u.starts_with("http") => ("youtube", "YouTube"),
        _ => ("", "Deneme sesi"),
    }
}

fn web(track: &Track) -> Option<&str> {
    track.url.starts_with("http").then_some(track.url.as_str())
}

/// Biçim işaretleri kartı ve bağlantı yazımını bozar.
pub fn clean(text: &str) -> String {
    text.chars().filter(|c| !matches!(c, '[' | ']' | '`' | '*' | '\\' | '\n' | '<' | '>')).take(100).collect()
}

fn link(track: &Track) -> String {
    let title = clean(&track.title);
    web(track).map(|url| format!("[{title}]({url})")).unwrap_or(title)
}

fn duration(secs: Option<u64>) -> String {
    secs.map(clock).unwrap_or_else(|| "süre bilinmiyor".into())
}

pub fn clock(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

#[test]
fn clock_is_readable() {
    assert_eq!(clock(65), "1:05");
    assert_eq!(clock(3661), "1:01:01");
}

#[test]
fn custom_emoji_becomes_a_reaction() {
    let view = View { emojis: HashMap::from([("success".into(), "<a:tik:12>".into())]) };
    assert_eq!(view.reaction_emoji("success", "✅"), "tik:12");
    assert_eq!(view.reaction_emoji("error", "❌"), "❌");
}
