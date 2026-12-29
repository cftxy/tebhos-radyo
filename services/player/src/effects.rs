//! Ses efektleri çalarken uygulanır; ayar değişince parça yeniden başlamaz, ses kesilmez.

use std::{
    collections::VecDeque,
    f64::consts::{FRAC_PI_4, SQRT_2, TAU},
};

use common::{Effect, Sound};

use crate::pipeline::{SAMPLE_RATE, SAMPLES_PER_CHANNEL};

type Pair = [f64; 2];

const RATE: f64 = SAMPLE_RATE as f64;
/// Bir bas kademesinin gücü (dB)
const BASS_STEP: f64 = 3.0;
/// Bas bir karede (10 ms) en fazla bu kadar değişir; geçişte çıtırtı olmaz.
const BASS_RAMP: f64 = 0.5;
const BASS_HZ: f64 = 100.0;
/// Tepeler bunun üstüne çıkmaz, ses cızırdamaz.
const CEILING: f64 = 0.95;
/// Sınırlayıcı sesi bu kadar örnek geriden verir, yaklaşan tepeyi önceden görür (5 ms).
const LOOKAHEAD: usize = 240;
/// Sesin çevrede bir turu (saniye)
const TURN_SECS: f64 = 11.0;

pub struct Effects {
    pub sound: Sound,
    bass_db: f64,
    shelf: Shelf,
    speed: Speed,
    reverb: Reverb,
    angle: f64,
    limiter: Limiter,
    out: Vec<i16>,
}

impl Effects {
    pub fn new() -> Self {
        Self {
            sound: Sound::default(),
            bass_db: 0.0,
            shelf: Shelf::default(),
            speed: Speed::default(),
            reverb: Reverb::new(),
            angle: 0.0,
            limiter: Limiter::default(),
            out: Vec::new(),
        }
    }

    /// Hız değiştiği için bir kareden sıfır, bir ya da iki kare çıkabilir.
    pub fn apply(&mut self, pcm: Vec<i16>) -> Vec<Vec<i16>> {
        let target = f64::from(self.sound.bass) * BASS_STEP;
        if self.sound == Sound::default() && self.bass_db == 0.0 {
            self.out.clear();
            return vec![pcm];
        }
        if self.bass_db != target {
            self.bass_db += (target - self.bass_db).clamp(-BASS_RAMP, BASS_RAMP);
            self.shelf.tune(self.bass_db);
        }
        // Bas yükselirken geri kalanı biraz kısılır, yoksa sınırlayıcı bütün şarkıyı ezer.
        let speed = self.sound.speed_percent() as f64 / 100.0;
        let room = 10f64.powf(-self.bass_db * 0.2 / 20.0);
        for [l, r] in pcm.as_chunks::<2>().0 {
            self.speed.push([f64::from(*l) / 32768.0, f64::from(*r) / 32768.0]);
            while let Some(mut pair) = self.speed.pull(speed) {
                pair = self.shelf.run(pair.map(|s| s * room));
                match self.sound.effect {
                    Effect::Slowed => pair = self.reverb.run(pair),
                    Effect::Around => pair = self.turn(pair),
                    Effect::None | Effect::Nightcore => {}
                }
                self.out.extend(self.limiter.run(pair).map(|s| (s * 32767.0) as i16));
            }
        }
        let size = SAMPLES_PER_CHANNEL as usize * 2;
        let whole = self.out.len() / size * size;
        self.out.drain(..whole).collect::<Vec<_>>().chunks(size).map(<[i16]>::to_vec).collect()
    }

    /// Sesi dinleyenin çevresinde yavaşça gezdirir.
    fn turn(&mut self, [l, r]: Pair) -> Pair {
        self.angle = (self.angle + TAU / (TURN_SECS * RATE)) % TAU;
        let (middle, side) = ((l + r) / 2.0, (l - r) * 0.2);
        let (right, left) = ((self.angle.sin() * 0.9 + 1.0) * FRAC_PI_4).sin_cos();
        [(middle + side) * left * SQRT_2, (middle - side) * right * SQRT_2]
    }
}

/// Bası yükselten filtre (RBJ low shelf)
#[derive(Default)]
struct Shelf {
    /// b0, b1, b2, a1, a2
    c: [f64; 5],
    past: [[f64; 4]; 2],
}

impl Shelf {
    fn tune(&mut self, db: f64) {
        let a = 10f64.powf(db / 40.0);
        let (sin, cos) = (TAU * BASS_HZ / RATE).sin_cos();
        let slope = 2.0 * a.sqrt() * sin / 2.0 * SQRT_2;
        let (up, down) = (a + 1.0, a - 1.0);
        let a0 = up + down * cos + slope;
        self.c = [
            a * (up - down * cos + slope),
            2.0 * a * (down - up * cos),
            a * (up - down * cos - slope),
            -2.0 * (down + up * cos),
            up + down * cos - slope,
        ]
        .map(|c| c / a0);
    }

    fn run(&mut self, pair: Pair) -> Pair {
        if self.c[0] == 0.0 {
            return pair;
        }
        let [b0, b1, b2, a1, a2] = self.c;
        let mut out = pair;
        for (x, [x1, x2, y1, y2]) in out.iter_mut().zip(&mut self.past) {
            let y = b0 * *x + b1 * *x1 + b2 * *x2 - a1 * *y1 - a2 * *y2;
            (*x2, *x1, *y2, *y1) = (*x1, *x, *y1, y);
            *x = y;
        }
        out
    }
}

/// Hızı ve perdeyi birlikte değiştirir; ara değerler eğriyle bulunur.
#[derive(Default)]
struct Speed {
    last: VecDeque<Pair>,
    at: f64,
}

impl Speed {
    fn push(&mut self, pair: Pair) {
        self.last.push_back(pair);
    }

    fn pull(&mut self, speed: f64) -> Option<Pair> {
        while self.at >= 1.0 && self.last.len() > 4 {
            self.last.pop_front();
            self.at -= 1.0;
        }
        if self.at >= 1.0 || self.last.len() < 4 {
            return None;
        }
        let t = self.at;
        self.at += speed;
        Some([0, 1].map(|side| {
            let [a, b, c, d] = [0, 1, 2, 3].map(|i| self.last[i][side]);
            b + 0.5 * t * (c - a + t * (2.0 * a - 5.0 * b + 4.0 * c - d + t * (3.0 * (b - c) + d - a)))
        }))
    }
}

/// Geciken sesi kendine geri besleyen halka
struct Loop {
    ring: Vec<f64>,
    at: usize,
    soft: f64,
}

impl Loop {
    fn new(len: usize) -> Self {
        Self { ring: vec![0.0; len], at: 0, soft: 0.0 }
    }

    fn swap(&mut self, value: f64) {
        self.ring[self.at] = value;
        self.at = (self.at + 1) % self.ring.len();
    }

    fn echo(&mut self, x: f64) -> f64 {
        let old = self.ring[self.at];
        // Her turda tiz biraz söner, oda yankısı gibi duyulur.
        self.soft = old * 0.65 + self.soft * 0.35;
        self.swap(x + self.soft * 0.82);
        old
    }

    fn blur(&mut self, x: f64) -> f64 {
        let old = self.ring[self.at];
        self.swap(x + old * 0.5);
        old - x * 0.5
    }
}

struct Reverb([([Loop; 4], [Loop; 2]); 2]);

impl Reverb {
    fn new() -> Self {
        // Uzunlukların ortak böleni yoktur; sağ kulak biraz farklıdır, ses geniş duyulur.
        Self([0, 25].map(|more| ([1693, 1759, 1621, 1547].map(|n| Loop::new(n + more)), [605, 480].map(|n| Loop::new(n + more)))))
    }

    fn run(&mut self, [l, r]: Pair) -> Pair {
        let x = (l + r) * 0.5;
        let wet = |(echoes, blurs): &mut ([Loop; 4], [Loop; 2])| {
            let sum: f64 = echoes.iter_mut().map(|e| e.echo(x)).sum();
            blurs.iter_mut().fold(sum * 0.25, |x, b| b.blur(x))
        };
        let [left, right] = &mut self.0;
        [l * 0.85 + wet(left) * 0.4, r * 0.85 + wet(right) * 0.4]
    }
}

struct Limiter {
    late: VecDeque<Pair>,
    gain: f64,
}

impl Default for Limiter {
    fn default() -> Self {
        Self { late: VecDeque::from([[0.0; 2]; LOOKAHEAD]), gain: 1.0 }
    }
}

impl Limiter {
    fn run(&mut self, pair: Pair) -> Pair {
        let wanted = (CEILING / pair[0].abs().max(pair[1].abs()).max(CEILING)).min(1.0);
        // Hızlı kısılır (1 ms), yavaş açılır (200 ms).
        let rate = if wanted < self.gain { 1.0 / 48.0 } else { 1.0 / 9600.0 };
        self.gain += (wanted - self.gain) * rate;
        self.late.push_back(pair);
        let pair = self.late.pop_front().unwrap_or_default();
        pair.map(|s| (s * self.gain).clamp(-CEILING, CEILING))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f64, volume: f64, frames: usize) -> Vec<Vec<i16>> {
        let sample = |i: usize| (((i / 2) as f64 / RATE * hz * TAU).sin() * volume * 32767.0) as i16;
        let all: Vec<i16> = (0..frames * 960).map(sample).collect();
        all.chunks(960).map(<[i16]>::to_vec).collect()
    }

    fn play(sound: Sound, input: Vec<Vec<i16>>) -> Vec<Vec<i16>> {
        let mut effects = Effects::new();
        effects.sound = sound;
        input.into_iter().flat_map(|f| effects.apply(f)).collect()
    }

    /// Geçiş bittikten sonraki en yüksek değer
    fn peak(frames: &[Vec<i16>]) -> i32 {
        frames[100..].iter().flatten().map(|s| i32::from(*s).abs()).max().unwrap()
    }

    #[test]
    fn nothing_changes_without_effects() {
        let input = tone(440.0, 0.5, 3);
        assert_eq!(play(Sound::default(), input.clone()), input);
    }

    #[test]
    fn bass_lifts_low_sounds_only_and_never_clips() {
        let level = |bass, hz, volume| peak(&play(Sound { bass, ..Sound::default() }, tone(hz, volume, 200)));
        assert!(level(5, 50.0, 0.05) > 3 * level(1, 50.0, 0.05) / 2);
        assert!(level(5, 50.0, 0.05) > 3 * 1638, "{}", level(5, 50.0, 0.05));
        assert!(level(5, 3000.0, 0.05) < 1700);
        assert!(level(5, 50.0, 1.0) <= (CEILING * 32767.0) as i32);
    }

    #[test]
    fn speed_changes_the_length() {
        let length = |effect| play(Sound { effect, bass: 0 }, tone(440.0, 0.5, 300)).len() as i64;
        assert!((length(Effect::Nightcore) - 250).abs() <= 1 && (length(Effect::Slowed) - 353).abs() <= 1);
        assert!((length(Effect::Around) - 300).abs() <= 1);
        assert!(play(Sound { effect: Effect::Nightcore, bass: 3 }, tone(440.0, 0.5, 30)).iter().all(|f| f.len() == 960));
    }

    #[test]
    fn sound_moves_between_ears() {
        let out = play(Sound { effect: Effect::Around, bass: 0 }, tone(440.0, 0.5, 1100));
        let loud = |frames: &[Vec<i16>], ear| frames.iter().flat_map(|f| f.iter().skip(ear).step_by(2)).map(|s| i64::from(*s).abs()).sum::<i64>();
        let (first, second) = (&out[250..300], &out[800..850]);
        assert!(loud(first, 1) > 3 * loud(first, 0) && loud(second, 0) > 3 * loud(second, 1));
    }

    /// `test/ses-dene.sh` kullanır: klasördeki ham sesi efektlerle yazar.
    #[test]
    #[ignore = "örnek üretir"]
    fn write_samples() {
        let folder = std::path::PathBuf::from(std::env::var("SES").unwrap());
        let raw = std::fs::read(folder.join("ham.pcm")).unwrap();
        let frames: Vec<Vec<i16>> =
            raw.as_chunks::<1920>().0.iter().map(|f| f.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect()).collect();
        for (name, bass, effect) in [
            ("0-normal", 0, Effect::None), ("1-bass-2", 2, Effect::None), ("2-bass-5", 5, Effect::None), ("3-nightcore", 0, Effect::Nightcore),
            ("4-slowed", 0, Effect::Slowed), ("5-8d", 0, Effect::Around), ("6-slowed-bass-3", 3, Effect::Slowed),
        ] {
            let start = std::time::Instant::now();
            let out = play(Sound { bass, effect }, frames.clone());
            let bytes: Vec<u8> = out.iter().flatten().flat_map(|s| s.to_le_bytes()).collect();
            println!("{name}: {} sn ses, {} ms", bytes.len() / 192_000, start.elapsed().as_millis());
            std::fs::write(folder.join(format!("{name}.pcm")), bytes).unwrap();
        }
    }
}
