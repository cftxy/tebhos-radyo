//! Dışa aktarılmış liste dosyaları (CSV veya düz metin). Yalnızca şarkı adları alınır;
//! her parça sırası gelince resolver tarafından YouTube'da aranır.

use common::{MAX_PLAYLIST, Track};
use reqwest::Url;

pub const MAX_FILE: usize = 2 * 1024 * 1024;

/// Dosyadaki şarkılar; en fazla `MAX_PLAYLIST` tane.
pub fn parse(bytes: &[u8]) -> Vec<Track> {
    let text = decode(bytes);
    let first = text.lines().next().unwrap_or_default();
    let separator = [',', ';', '\t'].into_iter().max_by_key(|c| first.matches(*c).count()).unwrap_or(',');
    let rows = rows(&text, separator);
    let tracks: Vec<Track> = match rows.first().and_then(|head| Columns::find(head)) {
        Some(columns) => rows.iter().skip(1).filter_map(|row| columns.track(row)).take(MAX_PLAYLIST).collect(),
        None => text.lines().filter_map(|line| named(&without_number(line), None)).take(MAX_PLAYLIST).collect(),
    };
    tracks
}

/// Excel'den kaydedilen dosyalar UTF-16 olabilir.
fn decode(bytes: &[u8]) -> String {
    let wide = |rest: &[u8], unit: fn([u8; 2]) -> u16| {
        String::from_utf16_lossy(&rest.as_chunks::<2>().0.iter().map(|b| unit(*b)).collect::<Vec<_>>())
    };
    match bytes {
        [0xFF, 0xFE, rest @ ..] => wide(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => wide(rest, u16::from_be_bytes),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// CSV satırları. Tırnak içinde ayraç, satır sonu ve "" olabilir.
fn rows(text: &str, separator: char) -> Vec<Vec<String>> {
    let (mut rows, mut row, mut cell, mut quoted) = (Vec::new(), Vec::new(), String::new(), false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                cell.push('"');
            }
            '"' if quoted || cell.is_empty() => quoted = !quoted,
            c if c == separator && !quoted => row.push(std::mem::take(&mut cell)),
            '\n' if !quoted => {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
            }
            '\r' if !quoted => {}
            c => cell.push(c),
        }
    }
    if !cell.is_empty() || !row.is_empty() {
        row.push(cell);
        rows.push(row);
    }
    rows
}

struct Columns {
    title: usize,
    artist: usize,
    /// Sütun ve değerin milisaniye olup olmadığı.
    duration: Option<(usize, bool)>,
}

impl Columns {
    /// Exportify, TuneMyMusic ve Soundiiz başlıkları farklıdır; ilk satır başlık değilse `None`.
    fn find(head: &[String]) -> Option<Self> {
        let names: Vec<String> = head.iter().map(|h| h.trim().to_lowercase()).collect();
        let exact = |wanted: &[&str]| wanted.iter().find_map(|w| names.iter().position(|n| n == w));
        let title = exact(&["track name", "title", "track", "song", "song name", "name", "şarkı", "şarkı adı"])?;
        let artist = exact(&["artist name(s)", "artist name", "artist", "artists", "sanatçı", "sanatçı adı"])?;
        let duration = names.iter().position(|n| n.contains("duration")).map(|i| (i, names[i].contains("ms")));
        Some(Self { title, artist, duration })
    }

    fn track(&self, row: &[String]) -> Option<Track> {
        let cell = |i: usize| row.get(i).map(|c| c.trim()).filter(|c| !c.is_empty());
        let title = cell(self.title)?;
        // Exportify birden çok sanatçıyı ";" ile ayırır.
        let name = match cell(self.artist) {
            Some(artist) => format!("{} - {title}", artist.replace(';', ", ")),
            None => title.to_owned(),
        };
        let duration = self.duration.and_then(|(i, ms)| Some((cell(i)?.parse::<u64>().ok()?, ms)));
        named(&name, duration.map(|(value, ms)| if ms { value / 1000 } else { value }).filter(|s| *s > 0))
    }
}

/// "12. Tarkan - Kuzu Kuzu" -> "Tarkan - Kuzu Kuzu"
fn without_number(line: &str) -> String {
    let line = line.trim();
    let rest = line.trim_start_matches(|c: char| c.is_ascii_digit());
    let numbered = rest.len() < line.len();
    let cut = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") "));
    cut.filter(|_| numbered).unwrap_or(line).to_owned()
}

/// Yalnızca adı bilinen parça. Adresi, resolver'ın da tanıdığı YouTube arama bağlantısıdır.
fn named(name: &str, duration_secs: Option<u64>) -> Option<Track> {
    let name: String = name.chars().filter(|c| !c.is_control()).take(200).collect();
    if !name.chars().any(char::is_alphanumeric) {
        return None;
    }
    let mut query = vec![("search_query", name.clone())];
    query.extend(duration_secs.map(|s| ("sure", s.to_string())));
    let url = Url::parse_with_params("https://www.youtube.com/results", query).ok()?;
    let uploader = name.split_once(" - ").map(|(artist, _)| artist.to_owned());
    Some(Track { title: name, url: url.into(), duration_secs, uploader, thumbnail: None, requested_by: String::new() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(text: &str) -> Vec<String> {
        parse(text.as_bytes()).into_iter().map(|t| t.title).collect()
    }

    #[test]
    fn known_exports() {
        let exportify = "\u{feff}\"Track URI\",\"Track Name\",\"Album Name\",\"Artist Name(s)\",\"Duration (ms)\"\r\n\
            \"x\",\"Merhaba, \"\"Dünya\"\"\",\"A\",\"Can;Ece\",\"214573\"\r\n";
        let tracks = parse(exportify.as_bytes());
        assert_eq!((tracks[0].title.as_str(), tracks[0].duration_secs), ("Can, Ece - Merhaba, \"Dünya\"", Some(214)));
        assert_eq!(names("Track name,Artist name,Album,Playlist name\nKuzu Kuzu,Tarkan,Karma,Yol\n,,,\n"), ["Tarkan - Kuzu Kuzu"]);
        assert_eq!(names("title;artist;album\nKuzu Kuzu;Tarkan;Karma"), ["Tarkan - Kuzu Kuzu"]);
    }

    #[test]
    fn plain_text() {
        assert_eq!(names("1. Tarkan - Kuzu Kuzu\r\n\r\n2) Duman - Senden Daha Güzel\n99 Luftballons\n---"),
            ["Tarkan - Kuzu Kuzu", "Duman - Senden Daha Güzel", "99 Luftballons"]);
        let wide: Vec<u8> = [0xFF, 0xFE].into_iter().chain("Şarkı".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!(parse(&wide)[0].title, "Şarkı");
        assert_eq!(parse(&[0, 159, 146, 150]).len(), 0);
        assert_eq!(parse("a\n".repeat(MAX_PLAYLIST + 9).as_bytes()).len(), MAX_PLAYLIST);
    }

    #[test]
    fn address_carries_name_and_duration() {
        let t = named("Tarkan - Kuzu & Kuzu", Some(234)).unwrap();
        assert_eq!(t.url, "https://www.youtube.com/results?search_query=Tarkan+-+Kuzu+%26+Kuzu&sure=234");
    }
}
