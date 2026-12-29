//! Profil ve en çok dinlenenler kartlarının içeriği; çizimi painter yapar.

use common::{CardIcon, CardItem, CardStat, ListInfo, ProfileCard, Track};
use serde_json::Value;

use crate::stats::Person;

const COLUMNS: usize = 4;
pub const ITEMS: usize = 8;
pub const MAX_LISTS: usize = 3;

fn image(media: &str, folder: &str, id: &str, hash: &Value) -> Option<String> {
    hash.as_str().map(|hash| format!("{media}/{folder}/{id}/{hash}.webp?size=1024"))
}

pub fn banner(media: &str, guild: &Value) -> Option<String> {
    image(media, "banners", guild["id"].as_str()?, &guild["banner"])
}

pub fn avatar(media: &str, member: &Value) -> Option<String> {
    image(media, "avatars", member["user"]["id"].as_str()?, &member["user"]["avatar"])
}

/// Sunucudaki takma ad, yoksa görünen ad.
pub fn name_of(member: &Value) -> String {
    let user = &member["user"];
    let names = [&member["nick"], &user["global_name"], &user["username"]];
    names.iter().find_map(|n| n.as_str().filter(|n| !n.is_empty())).unwrap_or("Bilinmeyen").to_owned()
}

pub fn time(secs: u64) -> String {
    match (secs / 3600, secs / 60 % 60) {
        (0, minutes) => format!("{minutes} dk"),
        (hours, _) if hours >= 100 => format!("{hours} saat"),
        (hours, 0) => format!("{hours} sa"),
        (hours, minutes) => format!("{hours} sa {minutes} dk"),
    }
}

/// Kişinin alışkanlığına uyan kısa söz; ilk uyan seçilir.
fn line(p: &Person) -> String {
    let hours = p.secs / 3600;
    match p {
        _ if p.secs < 1800 => "Kulaklığı yeni taktı".into(),
        _ if p.streak >= 7 => format!("{} gündür müziksiz kalmadı", p.streak),
        _ if p.plays >= 20 && p.favorite_plays * 10 >= p.plays * 3 => "Bir şarkıya takıldı, çıkamıyor".into(),
        Person { artist: Some((name, plays)), .. } if p.plays >= 20 && plays * 2 >= p.plays => format!("Tam bir {name} hayranı"),
        _ if p.rank == 1 && hours >= 5 => "Bu sunucunun bir numaralı dinleyicisi".into(),
        _ if p.plays >= 30 && p.asked * 10 >= p.plays * 6 => "Müziği hep o seçer".into(),
        _ if p.different >= 100 => "Her telden çalar".into(),
        _ if hours >= 100 => "Kulaklıkla doğmuş".into(),
        _ if hours >= 24 => "Müzik kanında var".into(),
        _ => "Kulağı hep müzikte".into(),
    }
}

pub fn card(p: &Person, media: &str, guild: &Value, member: &Value) -> ProfileCard {
    let stat = |icon, label: &str, value: String| CardStat { icon, label: label.into(), value };
    ProfileCard {
        background: banner(media, guild),
        avatar: avatar(media, member),
        name: name_of(member),
        line: line(p),
        stats: vec![
            stat(CardIcon::Clock, "Dinleme süresi", time(p.secs)),
            stat(CardIcon::Headphones, "Dinlediği şarkı", p.plays.to_string()),
            stat(CardIcon::Disc, "Açtığı şarkı", p.asked.to_string()),
            stat(CardIcon::Artist, "En sevdiği sanatçı", p.artist.as_ref().map_or("Henüz yok".into(), |(name, _)| name.clone())),
            stat(CardIcon::Trophy, "Sunucu sırası", format!("{}.", p.rank)),
            stat(CardIcon::Streak, "Üst üste dinleme", format!("{} gün", p.streak)),
        ],
    }
}

/// "Tarkan - Kuzu Kuzu (Official Video)" -> "Kuzu Kuzu". Kapakta dar yer var.
fn short_title(title: &str) -> &str {
    let name = title.split_once(" - ").map_or(title, |(_, name)| name);
    let name = name.split(['(', '[', '|']).next().unwrap_or(name).trim();
    if name.is_empty() { title } else { name }
}

/// Şarkılar ve listeler karışık dizilir; hangisi olduğu kapaktaki etiketten anlaşılır.
pub fn rows(songs: &[(Track, u64)], lists: &[(ListInfo, u64)]) -> Vec<Vec<CardItem>> {
    let song = |(track, plays): &(Track, u64)| CardItem {
        icon: CardIcon::Song,
        image: track.thumbnail.clone(),
        title: short_title(&track.title).to_owned(),
        detail: format!("{plays} kez dinlendi"),
    };
    let list = |(list, plays): &(ListInfo, u64)| CardItem {
        icon: CardIcon::List,
        image: list.image.clone(),
        title: list.title.clone(),
        detail: format!("{plays} kez açıldı"),
    };
    let lists = &lists[..lists.len().min(MAX_LISTS)];
    let songs = &songs[..songs.len().min(ITEMS - lists.len())];
    let count = songs.len() + lists.len();
    let (mut songs, mut lists, share) = (songs.iter().map(song), lists.iter().map(list), lists.len());
    // Listeler şarkıların arasına eşit aralıkla girer, ilk sıra şarkınındır.
    let pick = |i: usize| if (i + 1) * share / count > i * share / count { lists.next() } else { songs.next() };
    let items: Vec<CardItem> = (0..count).filter_map(pick).collect();
    items.chunks(COLUMNS).map(<[CardItem]>::to_vec).collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn times_and_titles_are_short() {
        assert_eq!([time(59), time(3600), time(5400), time(400_000)], ["0 dk", "1 sa", "1 sa 30 dk", "111 saat"]);
        assert_eq!(short_title("Tarkan - Kuzu Kuzu (Official Video)"), "Kuzu Kuzu");
        assert_eq!(short_title("(Karışık)"), "(Karışık)");
    }

    #[test]
    fn line_follows_the_habit() {
        let p = Person { secs: 36_000, plays: 100, asked: 10, different: 40, rank: 2, ..Default::default() };
        assert_eq!(line(&Person::default()), "Kulaklığı yeni taktı");
        assert_eq!(line(&p), "Kulağı hep müzikte");
        assert_eq!(line(&Person { rank: 1, ..p }), "Bu sunucunun bir numaralı dinleyicisi");
        let p = Person { secs: 36_000, plays: 100, artist: Some(("Tarkan".into(), 60)), ..Default::default() };
        assert_eq!(line(&p), "Tam bir Tarkan hayranı");
    }

    #[test]
    fn card_uses_the_server_banner_and_nickname() {
        let guild = json!({"id": "1", "banner": "b"});
        let member = json!({"nick": "Takma", "user": {"id": "2", "username": "ad", "avatar": null}});
        let c = card(&Person::default(), "https://m", &guild, &member);
        assert_eq!((c.background.as_deref(), c.avatar, c.name.as_str()), (Some("https://m/banners/1/b.webp?size=1024"), None, "Takma"));
        assert_eq!(banner("https://m", &json!({"id": "1", "banner": null})), None);
    }

    #[test]
    fn songs_and_lists_are_mixed() {
        let track = Track { title: "p".into(), url: "u".into(), duration_secs: None, uploader: None, thumbnail: None, requested_by: String::new() };
        let songs = vec![(track, 1); 9];
        let lists = vec![(ListInfo { url: "x".into(), title: "l".into(), image: None }, 1); 5];
        let shape = |count: usize, some: usize| -> Vec<String> {
            let letter = |i: &CardItem| if i.icon == CardIcon::List { 'L' } else { 's' };
            rows(&songs[..count], &lists[..some]).iter().map(|r| r.iter().map(letter).collect()).collect()
        };
        assert_eq!(shape(9, 5), ["ssLs", "sLsL"]);
        assert_eq!(shape(9, 0), ["ssss", "ssss"]);
        assert_eq!(shape(2, 1), ["ssL"]);
    }
}
