//! Müzik çalarken kanaldakilerin dinleme süresini sayar. Duraklatılan müzik ve sesi kapatanlar sayılmaz.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use common::{PlayerCommand, PlayerState, Sound, Track};

use crate::{App, stats::Heard};

const EVERY: Duration = Duration::from_secs(10);
/// Şarkının yarısı dinlenince "dinledi" sayılır; uzun ya da süresi bilinmeyen parçada bu kadar saniye yeter.
const ENOUGH: u64 = 240;

/// Bu kadar ara verilirse dinleme oturumu biter.
const SESSION_GAP: i64 = 600;

/// Kimin ne zamandır aralıksız dinlediği: (sunucu, kişi) -> (başlangıç, son an)
#[derive(Default)]
struct Sessions(HashMap<(String, String), (i64, i64)>);

impl Sessions {
    fn hear(&mut self, guild: &str, user: &str, now: i64) -> i64 {
        let (started, last) = self.0.entry((guild.to_owned(), user.to_owned())).or_insert((now, now));
        if now - *last > SESSION_GAP {
            *started = now;
        }
        *last = now;
        *started
    }

    fn forget_old(&mut self, now: i64) {
        self.0.retain(|_, (_, last)| now - *last <= SESSION_GAP);
    }
}

/// Bir bağlantıda çalmakta olan parça ve onu kimin kaç saniye dinlediği.
#[derive(Default)]
struct Playing {
    url: String,
    position: u64,
    heard: HashMap<String, Share>,
    asked_counted: bool,
}

/// Bir kişinin çalan parçadan dinlediği.
#[derive(Default)]
struct Share {
    /// Parçanın dinlenen kısmı, saniyenin yüzde biri. Hızlı çalan parçada geçen süreden uzundur.
    part: u64,
    played: bool,
    finished: bool,
}

struct Entry {
    user: String,
    secs: u64,
    play: bool,
    finished: bool,
}

impl Playing {
    /// `secs` saniye daha dinlendi. Yeni parça ya da baştan başlayan aynı parça yeniden sayılır.
    fn hear(&mut self, track: &Track, position: u64, secs: u64, sound: Sound, users: Vec<String>) -> Vec<Entry> {
        let restarted = position < self.position && position <= 2 * EVERY.as_secs();
        if self.url != track.url || restarted {
            *self = Self { url: track.url.clone(), ..Self::default() };
        }
        self.position = position;
        let needed = track.duration_secs.map_or(ENOUGH, |d| d.div_ceil(2).clamp(1, ENOUGH));
        // Sayım aralıklı olduğundan son saniyeler kaçabilir; %85 sonuna kadar sayılır.
        let whole = track.duration_secs.map_or(u64::MAX, |d| (d * 85 / 100).max(1));
        let mut hear = |user: String| {
            let share = self.heard.entry(user.clone()).or_default();
            share.part += secs * sound.speed_percent();
            // Süre çalarken öğrenilirse eşik değişir; bu yüzden sayılıp sayılmadığı ayrıca tutulur.
            let play = !share.played && share.part >= needed * 100;
            let finished = !share.finished && share.part >= whole.saturating_mul(100);
            share.played |= play;
            share.finished |= finished;
            Entry { user, secs, play, finished }
        };
        users.into_iter().map(&mut hear).collect()
    }

    /// Şarkıyı açan kişiye, biri onu gerçekten dinleyince bir kez yazılır.
    fn counts_for_requester(&mut self, entries: &[Entry]) -> bool {
        let now = !self.asked_counted && entries.iter().any(|e| e.play);
        self.asked_counted |= now;
        now
    }
}

pub async fn track(app: Arc<App>) {
    let mut playing: HashMap<String, Playing> = HashMap::new();
    let mut sessions = Sessions::default();
    let mut last = Instant::now();
    loop {
        tokio::time::sleep(EVERY).await;
        let secs = last.elapsed().as_secs().min(2 * EVERY.as_secs());
        last = Instant::now();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_secs() as i64);
        sessions.forget_old(now);
        let active = app.voice.all();
        playing.retain(|id, _| active.iter().any(|a| a.connection_id == *id));
        for a in active {
            let Ok(state) = app.services.command(&a.connection_id, PlayerCommand::State).await else { continue };
            let PlayerState { current: Some(track), position_secs, paused: false, sound, .. } = state else { continue };
            if !track.url.starts_with("http") {
                continue;
            }
            let users: Vec<String> = app.cache.lock().unwrap().hearing(&a.guild_id, &a.channel_id);
            let moment: Vec<(String, i64)> = users.iter().map(|u| (u.clone(), sessions.hear(&a.guild_id, u, now))).collect();
            if !moment.is_empty()
                && let Err(e) = app.settings.add_moment(&a.guild_id, secs, &moment)
            {
                tracing::error!("dinleme anı yazılamadı: {e:#}");
            }
            // Parça az önce başladıysa önceki parçanın saniyeleri buna yazılmaz.
            let entry = playing.entry(a.connection_id).or_default();
            let secs = if entry.url == track.url { secs } else { secs.min(position_secs) };
            let heard = entry.hear(&track, position_secs, secs, sound, users);
            let asked = entry.counts_for_requester(&heard);
            let mut rows: Vec<Heard> =
                heard.iter().map(|e| Heard { user: &e.user, secs: e.secs, play: e.play, asked: false, finished: e.finished }).collect();
            if asked && !track.requested_by.is_empty() {
                rows.push(Heard { user: &track.requested_by, secs: 0, play: false, asked: true, finished: false });
            }
            if !rows.is_empty()
                && let Err(e) = app.settings.add_listening(&a.guild_id, &track, &rows)
            {
                tracing::error!("dinleme yazılamadı: {e:#}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(url: &str, duration: u64) -> Track {
        Track { title: url.into(), url: url.into(), duration_secs: Some(duration), uploader: None, thumbnail: None, requested_by: "a".into() }
    }

    #[test]
    fn a_song_counts_once_after_half_of_it() {
        let mut p = Playing::default();
        let mut plays = |url: &str, position: u64| {
            let entries = p.hear(&track(url, 60), position, 10, Sound::default(), vec!["a".into()]);
            (entries[0].play, p.counts_for_requester(&entries))
        };
        assert_eq!([plays("x", 10), plays("x", 20)], [(false, false); 2]);
        assert_eq!(plays("x", 30), (true, true));
        assert_eq!(plays("x", 40), (false, false));
        // Geri sarmak yeni dinleme değildir, baştan çalması öyledir.
        assert_eq!(plays("x", 25), (false, false));
        assert_eq!([plays("x", 5), plays("x", 15)], [(false, false); 2]);
        assert_eq!(plays("x", 25), (true, true));
        assert_eq!(plays("y", 5), (false, false));
    }

    /// Kaç saniye dinleyince sayıldığı; sona sarmak bunu kısaltmaz.
    #[test]
    fn half_is_needed_but_four_minutes_are_enough() {
        let needed = |duration: Option<u64>| {
            let song = Track { duration_secs: duration, ..track("x", 0) };
            let mut p = Playing::default();
            (1..).find(|_| p.hear(&song, duration.unwrap_or(500) - 1, 1, Sound::default(), vec!["a".into()])[0].play).unwrap()
        };
        assert_eq!([Some(20), Some(181), Some(3600), None].map(needed), [10, 91, 240, 240]);
    }

    #[test]
    fn a_length_learned_midway_still_counts_once() {
        let mut p = Playing::default();
        let mut play = |duration, position| {
            let song = Track { duration_secs: duration, ..track("x", 0) };
            let entry = p.hear(&song, position, 50, Sound::default(), vec!["a".into()]).remove(0);
            (entry.play, entry.finished)
        };
        assert_eq!([play(None, 50), play(None, 100)], [(false, false); 2]);
        assert_eq!([play(Some(150), 150), play(Some(150), 151)], [(true, true), (false, false)]);
    }

    /// 100 saniyelik şarkı nightcore ile 83 saniyede biter; yine de sonuna kadar dinlenmiş sayılır.
    #[test]
    fn a_faster_song_can_still_be_finished() {
        let sound = Sound { effect: common::Effect::Nightcore, bass: 0 };
        let mut p = Playing::default();
        let finished = (1..=8).any(|i| p.hear(&track("x", 100), i * 12, 10, sound, vec!["a".into()])[0].finished);
        assert!(finished);
    }

    #[test]
    fn a_long_break_starts_a_new_session() {
        let mut s = Sessions::default();
        assert_eq!([s.hear("1", "a", 100), s.hear("1", "a", 500), s.hear("1", "a", 1200)], [100, 100, 1200]);
        s.forget_old(1900);
        assert!(s.0.is_empty());
    }
}
