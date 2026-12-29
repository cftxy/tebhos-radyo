//! Kuyruk kuralları. Ses ve ağdan bağımsızdır, bu yüzden tek başına test edilir.

use std::{
    collections::VecDeque,
    hash::{BuildHasher, RandomState},
};

use common::{LoopMode, MAX_QUEUE, Track};

const MAX_HISTORY: usize = 50;

#[derive(Default)]
pub struct Queue {
    pub current: Option<Track>,
    pub upcoming: VecDeque<Track>,
    pub loop_mode: LoopMode,
    history: Vec<Track>,
    /// Durdurulan kuyruk ve çalan parçanın saniyesi; "devam" denirse geri gelir.
    stopped: Option<Box<(Queue, u64)>>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Ended {
    Finished,
    Skipped,
    Failed,
}

impl Queue {
    /// Sığan kadarını ekler, eklenen sayısını döner.
    pub fn push(&mut self, tracks: Vec<Track>) -> usize {
        let room = MAX_QUEUE.saturating_sub(self.upcoming.len());
        let count = tracks.len().min(room);
        self.upcoming.extend(tracks.into_iter().take(count));
        self.stopped = None;
        count
    }

    /// Listenin sonradan gelen kalanı; müzik durdurulduysa saklanan kuyruğa girer.
    pub fn push_rest(&mut self, tracks: Vec<Track>) {
        match &mut self.stopped {
            Some(stopped) => stopped.0.push(tracks),
            None => self.push(tracks),
        };
    }

    /// Her şeyi boşaltır ama geri getirilebilsin diye saklar.
    pub fn stop(&mut self, position_secs: u64) {
        if self.current.is_some() {
            let old = std::mem::take(self);
            self.stopped = Some(Box::new((old, position_secs)));
        }
    }

    /// Durdurulan kuyruğu geri getirir, çalan parçanın kaldığı saniyeyi döner.
    pub fn restore(&mut self) -> Option<u64> {
        let (old, position_secs) = *self.stopped.take()?;
        *self = old;
        Some(position_secs)
    }

    pub fn clear(&mut self) {
        self.upcoming.clear();
        if let Some(stopped) = &mut self.stopped {
            stopped.0.upcoming.clear();
        }
    }

    /// Çalanı bitirir ve sıradakini `current` yapar.
    pub fn advance(&mut self, ended: Ended) -> Option<&Track> {
        let once = self.loop_mode == LoopMode::Once;
        if let Some(done) = self.current.take() {
            match (self.loop_mode, ended) {
                // Çalınamayan parça tekrara girerse bot sonsuz döngüye düşer.
                (_, Ended::Failed) => {}
                (LoopMode::Track | LoopMode::Once, Ended::Finished) => self.upcoming.push_front(done),
                (LoopMode::Queue, _) => {
                    self.remember(done.clone());
                    self.upcoming.push_back(done);
                }
                _ => self.remember(done),
            }
            if once {
                self.loop_mode = LoopMode::Off;
            }
        }
        self.current = self.upcoming.pop_front();
        self.current.as_ref()
    }

    /// Önceki parçaya döner; çalan parça sıranın başına geçer.
    pub fn back(&mut self) -> bool {
        let Some(previous) = self.history.pop() else { return false };
        if let Some(current) = self.current.take() {
            self.upcoming.push_front(current);
        }
        self.current = Some(previous);
        true
    }

    pub fn remove(&mut self, position: usize) -> Option<Track> {
        self.upcoming.remove(position.checked_sub(1)?)
    }

    pub fn relocate(&mut self, from: usize, to: usize) -> bool {
        if to == 0 || to > self.upcoming.len() {
            return false;
        }
        let Some(track) = self.remove(from) else { return false };
        self.upcoming.insert(to - 1, track);
        true
    }

    /// Bu sıradan öncekileri geçer; kuyruk tekrarında geçilenler sona eklenir.
    pub fn drop_before(&mut self, position: usize) -> bool {
        if position == 0 || position > self.upcoming.len() {
            return false;
        }
        let passed = self.upcoming.drain(..position - 1).collect::<Vec<_>>();
        if self.loop_mode == LoopMode::Queue {
            self.upcoming.extend(passed);
        }
        true
    }

    pub fn shuffle(&mut self) {
        let random = RandomState::new();
        for i in (1..self.upcoming.len()).rev() {
            self.upcoming.swap(i, random.hash_one(i) as usize % (i + 1));
        }
    }

    fn remember(&mut self, track: Track) {
        if self.history.len() == MAX_HISTORY {
            self.history.remove(0);
        }
        self.history.push(track);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(name: &str) -> Track {
        Track {
            title: name.into(),
            url: name.into(),
            duration_secs: None,
            uploader: None,
            thumbnail: None,
            requested_by: String::new(),
        }
    }
    fn queue(names: &[&str], loop_mode: LoopMode) -> Queue {
        let mut q = Queue { loop_mode, ..Default::default() };
        q.push(names.iter().map(|n| track(n)).collect());
        q.advance(Ended::Finished);
        q
    }
    fn now(q: &Queue) -> Option<&str> {
        q.current.as_ref().map(|t| t.title.as_str())
    }

    #[test]
    fn track_loop_repeats_but_skip_moves_on() {
        let mut q = queue(&["a", "b"], LoopMode::Track);
        q.advance(Ended::Finished);
        assert_eq!(now(&q), Some("a"));
        q.advance(Ended::Skipped);
        assert_eq!(now(&q), Some("b"));
    }

    #[test]
    fn once_repeats_a_single_time() {
        let mut q = queue(&["a", "b"], LoopMode::Off);
        q.loop_mode = LoopMode::Once;
        q.advance(Ended::Finished);
        assert_eq!((now(&q), q.loop_mode), (Some("a"), LoopMode::Off));
        q.advance(Ended::Finished);
        assert_eq!(now(&q), Some("b"));
    }

    #[test]
    fn moving_and_jumping() {
        let titles = |q: &Queue| q.upcoming.iter().map(|t| t.title.clone()).collect::<String>();
        let mut q = queue(&["a", "b", "c", "d"], LoopMode::Off);
        assert!(q.relocate(3, 1));
        assert_eq!(titles(&q), "dbc");
        assert!(!q.relocate(1, 4) && !q.relocate(4, 1) && !q.relocate(0, 1));
        assert_eq!(titles(&q), "dbc");
        assert!(!q.drop_before(4) && q.drop_before(3));
        assert_eq!(titles(&q), "c");
        let mut q = queue(&["a", "b", "c"], LoopMode::Queue);
        assert!(q.drop_before(2));
        assert_eq!(titles(&q), "cb");
    }

    #[test]
    fn stopped_queue_comes_back_once() {
        let mut q = queue(&["a", "b"], LoopMode::Queue);
        q.stop(42);
        assert!(q.current.is_none() && q.upcoming.is_empty() && q.loop_mode == LoopMode::Off);
        q.stop(0);
        assert_eq!(q.restore(), Some(42));
        assert_eq!((now(&q), q.upcoming.len(), q.loop_mode), (Some("a"), 1, LoopMode::Queue));
        assert_eq!(q.restore(), None);
        q.stop(1);
        q.push_rest(vec![track("d")]);
        assert!(q.upcoming.is_empty());
        q.restore();
        assert_eq!(q.upcoming.len(), 2);
        q.stop(1);
        q.push(vec![track("c")]);
        assert_eq!(q.restore(), None);
    }

    #[test]
    fn failed_track_never_loops() {
        let mut q = queue(&["a"], LoopMode::Queue);
        q.advance(Ended::Failed);
        assert_eq!(now(&q), None);
    }

    #[test]
    fn back_restores_order() {
        let mut q = queue(&["a", "b", "c"], LoopMode::Off);
        q.advance(Ended::Skipped);
        assert!(q.back());
        assert_eq!(now(&q), Some("a"));
        assert_eq!(q.upcoming[0].title, "b");
        assert!(!q.back());
    }

    #[test]
    fn limits_and_bad_positions() {
        let mut q = Queue::default();
        assert_eq!(q.push(vec![track("x"); MAX_QUEUE + 5]), MAX_QUEUE);
        assert!(q.remove(0).is_none());
        assert!(q.remove(MAX_QUEUE + 1).is_none());
        q.shuffle();
        assert_eq!(q.upcoming.len(), MAX_QUEUE);
    }
}
