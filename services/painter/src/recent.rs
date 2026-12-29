//! Son kullanılanları tutan küçük bellek: aynı kapak yeniden inmez, aynı arka plan yeniden çizilmez.

use std::{collections::HashMap, sync::Mutex};

pub struct Recent<T> {
    limit: usize,
    shelf: Mutex<Shelf<T>>,
}

struct Shelf<T> {
    turn: u64,
    /// Anahtar -> son kullanıldığı sıra ve değer
    items: HashMap<String, (u64, T)>,
}

impl<T: Clone> Recent<T> {
    pub fn new(limit: usize) -> Self {
        Self { limit, shelf: Mutex::new(Shelf { turn: 0, items: HashMap::new() }) }
    }

    pub fn get(&self, key: &str) -> Option<T> {
        let mut shelf = self.shelf.lock().unwrap();
        shelf.turn += 1;
        let turn = shelf.turn;
        let (used, value) = shelf.items.get_mut(key)?;
        *used = turn;
        Some(value.clone())
    }

    /// Yer kalmadıysa en uzun süredir kullanılmayan çıkar.
    pub fn put(&self, key: String, value: T) {
        let mut shelf = self.shelf.lock().unwrap();
        shelf.turn += 1;
        let turn = shelf.turn;
        shelf.items.insert(key, (turn, value));
        if shelf.items.len() > self.limit
            && let Some(oldest) = shelf.items.iter().min_by_key(|(_, (used, _))| *used).map(|(key, _)| key.clone())
        {
            shelf.items.remove(&oldest);
        }
    }
}

#[test]
fn the_least_recently_used_leaves() {
    let recent = Recent::new(2);
    recent.put("a".into(), 1);
    recent.put("b".into(), 2);
    recent.get("a");
    recent.put("c".into(), 3);
    assert_eq!([recent.get("a"), recent.get("b"), recent.get("c")], [Some(1), None, Some(3)]);
}
