//! Dinleme istatistikleri: kim, hangi şarkıyı, hangi gün, kaç saniye dinledi.

use std::collections::HashMap;

use common::{ListInfo, Track};
use rusqlite::{Row, named_params, params};

use crate::settings::Settings;

/// Günler Türkiye saatine göre değişir.
const TODAY: &str = "date('now', '+3 hours')";

#[derive(Debug, Default, PartialEq)]
pub struct Person {
    pub secs: u64,
    /// Dinlediği şarkı; aynı şarkı her çalışında yeniden sayılır.
    pub plays: u64,
    /// Kendisinin açtığı şarkı.
    pub asked: u64,
    pub different: u64,
    /// Sunucuda dinleme süresine göre yeri, 1'den başlar.
    pub rank: u64,
    /// Bugüne ya da düne kadar aralıksız kaç gün dinledi.
    pub streak: u64,
    pub artist: Option<(String, u64)>,
    /// En çok dinlediği şarkıyı kaç kez dinledi.
    pub favorite_plays: u64,
}

/// Sıralamadaki bir kişi.
#[derive(Debug, PartialEq)]
pub struct Listener {
    pub place: u64,
    pub user: String,
    pub secs: u64,
    pub plays: u64,
}

/// Hangi kayıtlar sayılacak.
pub struct Scope<'a> {
    pub guild: &'a str,
    /// Boşsa sunucudaki herkes.
    pub user: Option<&'a str>,
    /// Boşsa baştan beri.
    pub days: Option<u32>,
}

/// Bir anda yazılacak dinleme kaydı.
pub struct Heard<'a> {
    pub user: &'a str,
    pub secs: u64,
    pub play: bool,
    pub asked: bool,
    /// Şarkıyı sonuna kadar dinledi.
    pub finished: bool,
}

pub const TABLES: &str = "
    CREATE TABLE songs (url TEXT PRIMARY KEY, track TEXT NOT NULL);
    CREATE TABLE listens (
        guild_id TEXT NOT NULL, user_id TEXT NOT NULL, day TEXT NOT NULL, url TEXT NOT NULL,
        secs INTEGER NOT NULL, plays INTEGER NOT NULL, asked INTEGER NOT NULL,
        PRIMARY KEY (guild_id, user_id, day, url)) WITHOUT ROWID;
    CREATE TABLE list_plays (
        guild_id TEXT NOT NULL, user_id TEXT NOT NULL, day TEXT NOT NULL, url TEXT NOT NULL,
        title TEXT NOT NULL, image TEXT, plays INTEGER NOT NULL,
        PRIMARY KEY (guild_id, user_id, day, url)) WITHOUT ROWID;";

/// Ayrıntılı dinleme kayıtları: günün saati, birlikte dinleme, atlama ve oturum süreleri.
/// `alone`: kanalda tek başına dinlenen saniye. `companions` içinde küçük kimlik önce gelir.
pub const MOMENT_TABLES: &str = "
    ALTER TABLE listens ADD COLUMN finished INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE listens ADD COLUMN skipped INTEGER NOT NULL DEFAULT 0;
    CREATE TABLE hours (
        guild_id TEXT NOT NULL, user_id TEXT NOT NULL, day TEXT NOT NULL, hour INTEGER NOT NULL,
        secs INTEGER NOT NULL, alone INTEGER NOT NULL,
        PRIMARY KEY (guild_id, user_id, day, hour)) WITHOUT ROWID;
    CREATE TABLE companions (
        guild_id TEXT NOT NULL, user_id TEXT NOT NULL, other_id TEXT NOT NULL, month TEXT NOT NULL,
        secs INTEGER NOT NULL, PRIMARY KEY (guild_id, user_id, other_id, month)) WITHOUT ROWID;
    CREATE TABLE sessions (
        guild_id TEXT NOT NULL, user_id TEXT NOT NULL, started INTEGER NOT NULL, secs INTEGER NOT NULL,
        PRIMARY KEY (guild_id, user_id, started)) WITHOUT ROWID;";

/// Şarkının ilk dinlendiği ve favorilere ilk eklendiği an (Unix saniyesi), bir de globalde adını gizleyenler.
/// Önceki kayıtların saati bilinmediği için ilk günlerinin öğleni yazılır.
pub const FIRST_TABLES: &str = "
    CREATE TABLE firsts (
        guild_id TEXT NOT NULL, user_id TEXT NOT NULL, url TEXT NOT NULL, at INTEGER NOT NULL,
        PRIMARY KEY (guild_id, user_id, url)) WITHOUT ROWID;
    INSERT INTO firsts SELECT guild_id, user_id, url, CAST(strftime('%s', min(day), '+9 hours') AS INTEGER)
        FROM listens WHERE plays > 0 GROUP BY guild_id, user_id, url;
    CREATE TABLE favorites (
        user_id TEXT NOT NULL, url TEXT NOT NULL, added INTEGER NOT NULL, PRIMARY KEY (user_id, url)) WITHOUT ROWID;
    CREATE TABLE hidden (user_id TEXT PRIMARY KEY) WITHOUT ROWID;";

/// Bu kadar kalabalık kanalda kimin kiminle dinlediği yazılmaz; çift sayısı çok hızlı büyür.
const MAX_TOGETHER: usize = 25;

/// Kanal adındaki "Tarkan - Topic" ve "TarkanVEVO" eklerini atar.
fn artist_name(uploader: &str) -> &str {
    uploader.trim_end_matches(" - Topic").trim_end_matches("VEVO").trim()
}

impl Settings {
    pub fn add_listening(&self, guild: &str, track: &Track, heard: &[Heard]) -> anyhow::Result<()> {
        let mut db = self.db.lock().unwrap();
        let change = db.transaction()?;
        let song = Track { requested_by: String::new(), ..track.clone() };
        change.execute(
            "INSERT INTO songs (url, track) VALUES (?1, ?2) ON CONFLICT(url) DO UPDATE SET track = ?2 WHERE track <> ?2",
            params![track.url, serde_json::to_string(&song)?],
        )?;
        for h in heard {
            change.execute(
                &format!(
                    "INSERT INTO listens (guild_id, user_id, day, url, secs, plays, asked, finished) VALUES (?1, ?2, {TODAY}, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT DO UPDATE SET secs = secs + ?4, plays = plays + ?5, asked = asked + ?6, finished = finished + ?7"
                ),
                params![guild, h.user, track.url, h.secs as i64, h.play, h.asked, h.finished],
            )?;
            if h.play {
                change.execute(
                    "INSERT OR IGNORE INTO firsts (guild_id, user_id, url, at)
                     VALUES (?1, ?2, ?3, CAST(strftime('%s', 'now') AS INTEGER))",
                    params![guild, h.user, track.url],
                )?;
            }
        }
        Ok(change.commit()?)
    }

    /// Kanaldakilerin birlikte dinlediği an. `sessions`: kişi ve oturumunun başladığı an (Unix saniyesi).
    pub fn add_moment(&self, guild: &str, secs: u64, sessions: &[(String, i64)]) -> anyhow::Result<()> {
        let mut db = self.db.lock().unwrap();
        let change = db.transaction()?;
        let secs = secs as i64;
        let alone = if sessions.len() == 1 { secs } else { 0 };
        for (user, started) in sessions {
            change.execute(
                &format!(
                    "INSERT INTO hours (guild_id, user_id, day, hour, secs, alone)
                     VALUES (?1, ?2, {TODAY}, CAST(strftime('%H', 'now', '+3 hours') AS INTEGER), ?3, ?4)
                     ON CONFLICT DO UPDATE SET secs = secs + ?3, alone = alone + ?4"
                ),
                params![guild, user, secs, alone],
            )?;
            change.execute(
                "INSERT INTO sessions (guild_id, user_id, started, secs) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT DO UPDATE SET secs = secs + ?4",
                params![guild, user, started, secs],
            )?;
        }
        if sessions.len() <= MAX_TOGETHER {
            for (i, (a, _)) in sessions.iter().enumerate() {
                for (b, _) in &sessions[i + 1..] {
                    change.execute(
                        "INSERT INTO companions (guild_id, user_id, other_id, month, secs)
                         VALUES (?1, ?2, ?3, strftime('%Y-%m', 'now', '+3 hours'), ?4)
                         ON CONFLICT DO UPDATE SET secs = secs + ?4",
                        params![guild, a.min(b), a.max(b), secs],
                    )?;
                }
            }
        }
        Ok(change.commit()?)
    }

    /// Kişi çalan şarkıyı atladı.
    pub fn add_skip(&self, guild: &str, user: &str, track: &Track) -> anyhow::Result<()> {
        self.add_listening(guild, track, &[Heard { user, secs: 0, play: false, asked: false, finished: false }])?;
        self.db.lock().unwrap().execute(
            &format!("UPDATE listens SET skipped = skipped + 1 WHERE guild_id = ?1 AND user_id = ?2 AND day = {TODAY} AND url = ?3"),
            params![guild, user, track.url],
        )?;
        Ok(())
    }

    pub fn add_list_play(&self, guild: &str, user: &str, list: &ListInfo) -> anyhow::Result<()> {
        self.db.lock().unwrap().execute(
            &format!(
                "INSERT INTO list_plays (guild_id, user_id, day, url, title, image, plays) VALUES (?1, ?2, {TODAY}, ?3, ?4, ?5, 1)
                 ON CONFLICT DO UPDATE SET plays = plays + 1, title = ?4, image = ?5"
            ),
            params![guild, user, list.url, list.title, list.image],
        )?;
        Ok(())
    }

    /// Hiç kaydı yoksa `None`.
    pub fn person(&self, guild: &str, user: &str) -> anyhow::Result<Option<Person>> {
        let songs = self.songs(&Scope { guild, user: Some(user), days: None }, usize::MAX)?;
        let db = self.db.lock().unwrap();
        let (secs, plays, asked, different) = db.query_row(
            "SELECT coalesce(sum(secs), 0), coalesce(sum(plays), 0), coalesce(sum(asked), 0), count(DISTINCT CASE WHEN secs > 0 THEN url END)
             FROM listens WHERE guild_id = ?1 AND user_id = ?2",
            [guild, user],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?)),
        )?;
        if different == 0 && asked == 0 {
            return Ok(None);
        }
        let ahead: i64 = db.query_row(
            "SELECT count(*) FROM (SELECT 1 FROM listens WHERE guild_id = ?1 GROUP BY user_id HAVING sum(secs) > ?2)",
            params![guild, secs],
            |r| r.get(0),
        )?;
        let mut days = db.prepare(&format!(
            "SELECT DISTINCT CAST(julianday({TODAY}) - julianday(day) AS INTEGER) FROM listens
             WHERE guild_id = ?1 AND user_id = ?2 AND secs > 0 ORDER BY 1"
        ))?;
        let days = days.query_map([guild, user], |r| r.get(0))?.collect::<Result<Vec<i64>, _>>()?;
        let mut artists: HashMap<&str, u64> = HashMap::new();
        for (track, plays) in &songs {
            if let Some(name) = track.uploader.as_deref().map(artist_name).filter(|n| !n.is_empty()) {
                *artists.entry(name).or_default() += plays;
            }
        }
        let artist = artists.into_iter().max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(a.0)));
        Ok(Some(Person {
            secs: secs as u64,
            plays: plays as u64,
            asked: asked as u64,
            different: different as u64,
            rank: ahead as u64 + 1,
            streak: streak(&days),
            artist: artist.map(|(name, plays)| (name.to_owned(), plays)),
            favorite_plays: songs.first().map_or(0, |(_, plays)| *plays),
        }))
    }

    /// En çok dinleyenler; `user` ilk `limit` kişide değilse sona kendi sırasıyla eklenir. `guild` boşsa bütün sunucular.
    pub fn ranking(&self, guild: Option<&str>, user: &str, limit: usize) -> anyhow::Result<Vec<Listener>> {
        let db = self.db.lock().unwrap();
        let mut query = db.prepare(
            "SELECT * FROM (
                 SELECT row_number() OVER (ORDER BY sum(secs) DESC, user_id) AS place, user_id, sum(secs), sum(plays)
                 FROM listens WHERE ?1 IS NULL OR guild_id = ?1 GROUP BY user_id HAVING sum(secs) > 0)
             WHERE place <= ?2 OR user_id = ?3 ORDER BY place",
        )?;
        let read = |r: &Row| {
            let number = |i| r.get::<_, i64>(i).map(|n| n as u64);
            Ok(Listener { place: number(0)?, user: r.get(1)?, secs: number(2)?, plays: number(3)? })
        };
        Ok(query.query_map(params![guild, limit as i64, user], read)?.collect::<Result<_, _>>()?)
    }

    /// Global sıralamada adı gizli mi.
    pub fn hidden(&self, user: &str) -> bool {
        let found = self.db.lock().unwrap().query_row("SELECT count(*) FROM hidden WHERE user_id = ?1", [user], |r| r.get::<_, i64>(0));
        // Okunamazsa ad gösterilmez.
        found.inspect_err(|e| tracing::error!("gizlilik okunamadı: {e}")).map_or(true, |n| n > 0)
    }

    pub fn set_hidden(&self, user: &str, hidden: bool) -> anyhow::Result<()> {
        let sql = if hidden { "INSERT OR IGNORE INTO hidden (user_id) VALUES (?1)" } else { "DELETE FROM hidden WHERE user_id = ?1" };
        self.db.lock().unwrap().execute(sql, [user])?;
        Ok(())
    }

    /// En çok dinlenen şarkılar ve kaç kez dinlendikleri.
    pub fn songs(&self, scope: &Scope, limit: usize) -> anyhow::Result<Vec<(Track, u64)>> {
        let rows = self.most(
            "SELECT songs.track, sum(plays) FROM listens JOIN songs USING (url)",
            "GROUP BY url HAVING sum(plays) > 0 ORDER BY sum(plays) DESC, sum(secs) DESC, url",
            scope,
            limit,
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64)),
        )?;
        rows.into_iter().map(|(track, plays)| Ok((serde_json::from_str(&track)?, plays))).collect()
    }

    /// En çok açılan listeler ve kaç kez açıldıkları.
    pub fn top_lists(&self, scope: &Scope, limit: usize) -> anyhow::Result<Vec<(ListInfo, u64)>> {
        self.most(
            "SELECT url, title, image, sum(plays) FROM list_plays",
            "GROUP BY url ORDER BY sum(plays) DESC, max(day) DESC, url",
            scope,
            limit,
            |r| Ok((ListInfo { url: r.get(0)?, title: r.get(1)?, image: r.get(2)? }, r.get::<_, i64>(3)? as u64)),
        )
    }

    fn most<T>(
        &self,
        select: &str,
        order: &str,
        scope: &Scope,
        limit: usize,
        read: impl FnMut(&Row) -> rusqlite::Result<T>,
    ) -> anyhow::Result<Vec<T>> {
        let db = self.db.lock().unwrap();
        let mut query = db.prepare(&format!(
            "{select} WHERE guild_id = :guild AND (:user IS NULL OR user_id = :user)
             AND (:days IS NULL OR day > date({TODAY}, '-' || :days || ' days')) {order} LIMIT :limit"
        ))?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = query.query_map(
            named_params! {":guild": scope.guild, ":user": scope.user, ":days": scope.days, ":limit": limit},
            read,
        )?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

/// `days`: dinlenen günlerin bugüne uzaklığı, küçükten büyüğe.
fn streak(days: &[i64]) -> u64 {
    let Some(first) = days.first().copied().filter(|d| *d <= 1) else { return 0 };
    days.iter().zip(first..).take_while(|(day, expected)| *day == expected).count() as u64
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn db() -> Settings {
        Settings::open(Path::new(":memory:"), "!".into()).unwrap()
    }

    fn track(n: usize, uploader: &str) -> Track {
        Track { title: format!("p{n}"), url: format!("u{n}"), duration_secs: None, uploader: Some(uploader.into()), thumbnail: None, requested_by: "a".into() }
    }

    fn heard(user: &str, secs: u64, play: bool, asked: bool) -> Heard<'_> {
        Heard { user, secs, play, asked, finished: false }
    }

    #[test]
    fn a_person_is_summed_up() {
        let s = db();
        assert_eq!(s.person("1", "a").unwrap(), None);
        s.add_listening("1", &track(1, "Tarkan - Topic"), &[heard("a", 30, true, true), heard("b", 100, true, false)]).unwrap();
        s.add_listening("1", &track(1, "Tarkan - Topic"), &[heard("a", 10, true, false)]).unwrap();
        s.add_listening("1", &track(2, "TarkanVEVO"), &[heard("a", 5, true, false)]).unwrap();
        s.add_listening("2", &track(3, "Başka"), &[heard("a", 500, true, true)]).unwrap();
        let expected = Person { secs: 45, plays: 3, asked: 1, different: 2, rank: 2, streak: 1, artist: Some(("Tarkan".into(), 3)), favorite_plays: 2 };
        assert_eq!(s.person("1", "a").unwrap(), Some(expected));
        assert_eq!(s.person("1", "b").unwrap().unwrap().rank, 1);
    }

    #[test]
    fn top_songs_follow_the_scope() {
        let s = db();
        s.add_listening("1", &track(1, "x"), &[heard("a", 30, true, false)]).unwrap();
        for _ in 0..2 {
            s.add_listening("1", &track(2, "x"), &[heard("b", 30, true, false)]).unwrap();
        }
        s.add_listening("1", &track(3, "x"), &[heard("a", 5, false, false)]).unwrap();
        let titles = |user, days| -> Vec<String> {
            s.songs(&Scope { guild: "1", user, days }, 10).unwrap().into_iter().map(|(t, n)| format!("{} {n}", t.title)).collect()
        };
        assert_eq!(titles(None, None), ["p2 2", "p1 1"]);
        assert_eq!(titles(Some("a"), Some(7)), ["p1 1"]);
        s.db.lock().unwrap().execute("UPDATE listens SET day = date('now', '-20 days') WHERE user_id = 'b'", []).unwrap();
        assert_eq!(titles(None, Some(7)), ["p1 1"]);
        assert_eq!(titles(None, Some(30)), ["p2 2", "p1 1"]);
    }

    #[test]
    fn lists_are_counted() {
        let s = db();
        let list = |url: &str| ListInfo { url: url.into(), title: format!("ad {url}"), image: None };
        for url in ["x", "y", "y"] {
            s.add_list_play("1", "a", &list(url)).unwrap();
        }
        let top = s.top_lists(&Scope { guild: "1", user: Some("a"), days: None }, 1).unwrap();
        assert_eq!((top.len(), top[0].0.title.as_str(), top[0].1), (1, "ad y", 2));
    }

    #[test]
    fn moment_records_are_kept() {
        let s = db();
        let people = |names: &[&str]| names.iter().map(|n| (n.to_string(), 100)).collect::<Vec<_>>();
        s.add_moment("1", 10, &people(&["b", "a"])).unwrap();
        s.add_moment("1", 10, &people(&["a", "b"])).unwrap();
        s.add_moment("1", 5, &people(&["a"])).unwrap();
        s.add_skip("1", "a", &track(1, "x")).unwrap();
        s.add_listening("1", &track(1, "x"), &[Heard { finished: true, ..heard("a", 10, true, false) }]).unwrap();
        let db = s.db.lock().unwrap();
        let read = |sql: &str| db.query_row(sql, [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))).unwrap();
        assert_eq!(read("SELECT sum(secs), sum(alone) FROM hours WHERE user_id = 'a'"), (25, 5));
        assert_eq!(read("SELECT count(*), sum(secs) FROM companions WHERE user_id = 'a' AND other_id = 'b'"), (1, 20));
        assert_eq!(read("SELECT count(*), max(secs) FROM sessions"), (2, 25));
        assert_eq!(read("SELECT skipped, finished FROM listens"), (1, 1));
    }

    #[test]
    fn ranking_covers_one_server_or_all() {
        let s = db();
        for (guild, user, secs) in [("1", "a", 50), ("1", "b", 40), ("1", "c", 30), ("2", "c", 100)] {
            s.add_listening(guild, &track(1, "x"), &[heard(user, secs, true, false)]).unwrap();
        }
        let order = |guild, user, limit| -> Vec<String> {
            s.ranking(guild, user, limit).unwrap().iter().map(|l| format!("{}{} {}", l.place, l.user, l.secs)).collect()
        };
        assert_eq!(order(Some("1"), "c", 1), ["1a 50", "3c 30"]);
        assert_eq!(order(Some("1"), "yok", 2), ["1a 50", "2b 40"]);
        assert_eq!(order(None, "a", 10), ["1c 130", "2a 50", "3b 40"]);
    }

    #[test]
    fn hiding_can_be_undone() {
        let s = db();
        s.set_hidden("a", true).unwrap();
        s.set_hidden("a", true).unwrap();
        assert!(s.hidden("a") && !s.hidden("b"));
        s.set_hidden("a", false).unwrap();
        assert!(!s.hidden("a"));
    }

    #[test]
    fn first_moments_do_not_change() {
        let s = db();
        s.add_listening("1", &track(1, "x"), &[heard("a", 30, true, false)]).unwrap();
        s.add_favorite("a", &track(1, "x")).unwrap();
        s.db.lock().unwrap().execute_batch("UPDATE firsts SET at = 5; UPDATE favorites SET added = 6;").unwrap();
        s.add_listening("1", &track(1, "x"), &[heard("a", 30, true, false)]).unwrap();
        let read = |sql| s.db.lock().unwrap().query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!((read("SELECT at FROM firsts"), read("SELECT added FROM favorites")), (5, 6));
    }

    #[test]
    fn streak_ends_at_a_gap() {
        assert_eq!(streak(&[0, 1, 2, 4]), 3);
        assert_eq!(streak(&[1, 2]), 2);
        assert_eq!(streak(&[2, 3]), 0);
        assert_eq!(streak(&[]), 0);
    }
}
