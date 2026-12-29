//! Kalıcı veriler (SQLite): sunucu ayarları, çalma geçmişi ve kişisel listeler. İstatistikler `stats.rs` içinde.

use std::{path::Path, sync::Mutex};

use common::{MAX_PLAYLIST, Track};
use rusqlite::{Connection, OptionalExtension, params};

const HISTORY_PER_GUILD: u32 = 50;
/// Karttaki ⭐ ile dolan liste.
pub const FAVORITES: &str = "favoriler";
const BACKUPS: usize = 7;
pub const MAX_LISTS: usize = 25;

#[derive(Debug, Clone, PartialEq)]
pub struct GuildSettings {
    pub prefix: String,
    pub volume: u8,
    pub dj_role: Option<String>,
    pub autoplay: bool,
    /// Bu kanala yazılan her mesaj şarkı isteği sayılır.
    pub music_channel: Option<String>,
    /// Ayarlıysa komutlar yalnızca burada çalışır.
    pub command_channel: Option<String>,
    /// Biri konuşunca müzik kısılır.
    pub duck: bool,
}

#[derive(Debug, PartialEq)]
pub enum Added {
    Yes,
    AlreadyThere,
    Full,
}

pub struct Settings {
    pub(crate) db: Mutex<Connection>,
    default_prefix: String,
}

impl Settings {
    pub fn open(path: &Path, default_prefix: String) -> anyhow::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let db = Connection::open(path)?;
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS guild_settings (
                 guild_id TEXT PRIMARY KEY, prefix TEXT NOT NULL, volume INTEGER NOT NULL, dj_role TEXT);",
        )?;
        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version < 1 {
            db.execute_batch(
                "BEGIN;
                 ALTER TABLE guild_settings ADD COLUMN autoplay INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE guild_settings ADD COLUMN music_channel TEXT;
                 ALTER TABLE guild_settings ADD COLUMN command_channel TEXT;
                 CREATE TABLE history (id INTEGER PRIMARY KEY, guild_id TEXT NOT NULL, track TEXT NOT NULL);
                 CREATE INDEX history_guild ON history (guild_id, id);
                 CREATE TABLE lists (
                     user_id TEXT NOT NULL, name TEXT NOT NULL, tracks TEXT NOT NULL, PRIMARY KEY (user_id, name));
                 PRAGMA user_version = 1;
                 COMMIT;",
            )?;
        }
        if version < 2 {
            db.execute_batch(
                "BEGIN;
                 ALTER TABLE guild_settings ADD COLUMN duck INTEGER NOT NULL DEFAULT 0;
                 PRAGMA user_version = 2;
                 COMMIT;",
            )?;
        }
        if version < 3 {
            db.execute_batch(&format!("BEGIN; {} PRAGMA user_version = 3; COMMIT;", crate::stats::TABLES))?;
        }
        if version < 4 {
            db.execute_batch(&format!("BEGIN; {} PRAGMA user_version = 4; COMMIT;", crate::stats::MOMENT_TABLES))?;
        }
        if version < 5 {
            db.execute_batch(&format!("BEGIN; {} PRAGMA user_version = 5; COMMIT;", crate::stats::FIRST_TABLES))?;
        }
        Ok(Self { db: Mutex::new(db), default_prefix })
    }

    pub fn get(&self, guild: &str) -> GuildSettings {
        let row = self.db.lock().unwrap().query_row(
            "SELECT prefix, volume, dj_role, autoplay, music_channel, command_channel, duck
             FROM guild_settings WHERE guild_id = ?1",
            [guild],
            |r| {
                Ok(GuildSettings {
                    prefix: r.get(0)?,
                    volume: r.get(1)?,
                    dj_role: r.get(2)?,
                    autoplay: r.get(3)?,
                    music_channel: r.get(4)?,
                    command_channel: r.get(5)?,
                    duck: r.get(6)?,
                })
            },
        );
        let found = row.optional().unwrap_or_else(|e| {
            tracing::error!("ayar okunamadı: {e}");
            None
        });
        found.unwrap_or_else(|| GuildSettings {
            prefix: self.default_prefix.clone(),
            volume: 75,
            dj_role: None,
            autoplay: false,
            music_channel: None,
            command_channel: None,
            duck: false,
        })
    }

    pub fn update(&self, guild: &str, change: impl FnOnce(&mut GuildSettings)) -> anyhow::Result<()> {
        let mut s = self.get(guild);
        change(&mut s);
        self.db.lock().unwrap().execute(
            "INSERT INTO guild_settings (guild_id, prefix, volume, dj_role, autoplay, music_channel, command_channel, duck)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(guild_id) DO UPDATE SET prefix = ?2, volume = ?3, dj_role = ?4, autoplay = ?5,
                 music_channel = ?6, command_channel = ?7, duck = ?8",
            params![guild, s.prefix, s.volume, s.dj_role, s.autoplay, s.music_channel, s.command_channel, s.duck],
        )?;
        Ok(())
    }

    pub fn remember(&self, guild: &str, track: &Track) -> anyhow::Result<()> {
        // Tekrar eden ya da yeniden başlayan parça geçmişi doldurmasın.
        if self.history(guild)?.first().is_some_and(|last| last.url == track.url) {
            return Ok(());
        }
        let db = self.db.lock().unwrap();
        db.execute("INSERT INTO history (guild_id, track) VALUES (?1, ?2)", params![guild, serde_json::to_string(track)?])?;
        db.execute(
            "DELETE FROM history WHERE guild_id = ?1 AND id NOT IN
                 (SELECT id FROM history WHERE guild_id = ?1 ORDER BY id DESC LIMIT ?2)",
            params![guild, HISTORY_PER_GUILD],
        )?;
        Ok(())
    }

    /// En yeni parça başta.
    pub fn history(&self, guild: &str) -> anyhow::Result<Vec<Track>> {
        let db = self.db.lock().unwrap();
        let mut query = db.prepare("SELECT track FROM history WHERE guild_id = ?1 ORDER BY id DESC")?;
        let rows = query.query_map([guild], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
        rows.iter().map(|t| Ok(serde_json::from_str(t)?)).collect()
    }

    /// Liste adları ve parça sayıları.
    pub fn lists(&self, user: &str) -> anyhow::Result<Vec<(String, usize)>> {
        let db = self.db.lock().unwrap();
        let mut query =
            db.prepare("SELECT name, json_array_length(tracks) FROM lists WHERE user_id = ?1 ORDER BY name")?;
        let rows = query.query_map([user], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as usize)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn list(&self, user: &str, name: &str) -> anyhow::Result<Option<Vec<Track>>> {
        let row = self.db.lock().unwrap().query_row(
            "SELECT tracks FROM lists WHERE user_id = ?1 AND name = ?2",
            [user, name],
            |r| r.get::<_, String>(0),
        );
        Ok(row.optional()?.map(|t| serde_json::from_str(&t)).transpose()?)
    }

    pub fn save_list(&self, user: &str, name: &str, tracks: &[Track]) -> anyhow::Result<()> {
        self.db.lock().unwrap().execute(
            "INSERT INTO lists (user_id, name, tracks) VALUES (?1, ?2, ?3)
             ON CONFLICT(user_id, name) DO UPDATE SET tracks = ?3",
            params![user, name, serde_json::to_string(tracks)?],
        )?;
        Ok(())
    }

    pub fn add_favorite(&self, user: &str, track: &Track) -> anyhow::Result<Added> {
        let saved = self.list(user, FAVORITES)?;
        if saved.is_none() && self.lists(user)?.len() >= MAX_LISTS {
            return Ok(Added::Full);
        }
        let mut tracks = saved.unwrap_or_default();
        if tracks.iter().any(|t| t.url == track.url) {
            return Ok(Added::AlreadyThere);
        }
        if tracks.len() >= MAX_PLAYLIST {
            return Ok(Added::Full);
        }
        tracks.push(track.clone());
        self.save_list(user, FAVORITES, &tracks)?;
        self.db.lock().unwrap().execute(
            "INSERT OR IGNORE INTO favorites (user_id, url, added) VALUES (?1, ?2, CAST(strftime('%s', 'now') AS INTEGER))",
            [user, &track.url],
        )?;
        Ok(Added::Yes)
    }

    /// Günün yedeği yoksa alır, en yeni yedi yedeği tutar.
    pub fn backup(&self, dir: &Path) -> anyhow::Result<()> {
        std::fs::create_dir_all(dir)?;
        let db = self.db.lock().unwrap();
        let day: String = db.query_row("SELECT date('now')", [], |r| r.get(0))?;
        let path = dir.join(format!("bot-{day}.db"));
        if path.exists() {
            return Ok(());
        }
        // Yarım kalan yedek tamammış gibi görünmesin.
        let part = dir.join("yarim.tmp");
        std::fs::remove_file(&part).ok();
        db.execute("VACUUM INTO ?1", [part.to_string_lossy()])?;
        drop(db);
        std::fs::rename(&part, &path)?;
        let mut old: Vec<_> = std::fs::read_dir(dir)?
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("bot-") && n.ends_with(".db")))
            .collect();
        old.sort();
        for path in old.iter().take(old.len().saturating_sub(BACKUPS)) {
            std::fs::remove_file(path)?;
        }
        tracing::info!("veritabanı yedeklendi");
        Ok(())
    }

    pub fn delete_list(&self, user: &str, name: &str) -> anyhow::Result<bool> {
        let count = self.db.lock().unwrap().execute("DELETE FROM lists WHERE user_id = ?1 AND name = ?2", [user, name])?;
        Ok(count > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(n: usize) -> Track {
        Track { title: format!("p{n}"), url: format!("u{n}"), duration_secs: None, uploader: None, thumbnail: None, requested_by: String::new() }
    }

    #[test]
    fn settings_survive_a_round_trip() {
        let s = Settings::open(Path::new(":memory:"), "!".into()).unwrap();
        assert_eq!(s.get("1").prefix, "!");
        s.update("1", |g| g.prefix = "?".into()).unwrap();
        s.update("1", |g| g.autoplay = true).unwrap();
        assert!(s.get("1").autoplay && s.get("1").prefix == "?" && !s.get("2").autoplay);
    }

    #[test]
    fn history_is_bounded_and_newest_first() {
        let s = Settings::open(Path::new(":memory:"), "!".into()).unwrap();
        (0..60).for_each(|n| s.remember("1", &track(n)).unwrap());
        let h = s.history("1").unwrap();
        assert_eq!((h.len(), h[0].title.as_str()), (50, "p59"));
    }

    #[test]
    fn repeats_do_not_fill_history() {
        let s = Settings::open(Path::new(":memory:"), "!".into()).unwrap();
        [1, 1, 2, 1].iter().for_each(|n| s.remember("1", &track(*n)).unwrap());
        assert_eq!(s.history("1").unwrap().len(), 3);
    }

    #[test]
    fn favorites_have_no_duplicates_and_a_limit() {
        let s = Settings::open(Path::new(":memory:"), "!".into()).unwrap();
        assert_eq!(s.add_favorite("a", &track(0)).unwrap(), Added::Yes);
        assert_eq!(s.add_favorite("a", &track(0)).unwrap(), Added::AlreadyThere);
        (1..MAX_PLAYLIST).for_each(|n| assert_eq!(s.add_favorite("a", &track(n)).unwrap(), Added::Yes));
        assert_eq!(s.add_favorite("a", &track(999)).unwrap(), Added::Full);
    }

    #[test]
    fn backup_opens_and_old_ones_go() {
        let dir = std::env::temp_dir().join(format!("muzik-yedek-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        (1..=8).for_each(|n| std::fs::write(dir.join(format!("bot-2020-01-0{n}.db")), "").unwrap());
        let s = Settings::open(Path::new(":memory:"), "!".into()).unwrap();
        s.save_list("a", "yol", &[track(1)]).unwrap();
        s.backup(&dir).unwrap();
        s.backup(&dir).unwrap();
        let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
        files.sort();
        assert_eq!(files.len(), BACKUPS);
        let copy = Settings::open(files.last().unwrap(), "!".into()).unwrap();
        assert_eq!(copy.lists("a").unwrap().len(), 1);
        drop(copy);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn lists_belong_to_their_owner() {
        let s = Settings::open(Path::new(":memory:"), "!".into()).unwrap();
        s.save_list("a", "yol", &[track(1), track(2)]).unwrap();
        assert_eq!(s.lists("a").unwrap(), vec![("yol".to_owned(), 2)]);
        assert!(s.list("b", "yol").unwrap().is_none());
        assert!(!s.delete_list("b", "yol").unwrap() && s.delete_list("a", "yol").unwrap());
    }

    #[test]
    fn first_version_database_is_upgraded() {
        let path = std::env::temp_dir().join(format!("muzik-{}.db", std::process::id()));
        std::fs::remove_file(&path).ok();
        Connection::open(&path).unwrap().execute_batch(
            "CREATE TABLE guild_settings (guild_id TEXT PRIMARY KEY, prefix TEXT NOT NULL, volume INTEGER NOT NULL, dj_role TEXT);
             INSERT INTO guild_settings VALUES ('1', '?', 40, NULL);").unwrap();
        let s = Settings::open(&path, "!".into()).unwrap();
        assert_eq!((s.get("1").prefix.as_str(), s.get("1").volume), ("?", 40));
        drop(s);
        Settings::open(&path, "!".into()).unwrap();
        std::fs::remove_file(&path).ok();
    }
}
