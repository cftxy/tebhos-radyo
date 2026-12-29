//! Biri konuşurken müziği yumuşakça kısar. Konuşulanlar kaydedilmez; yalnızca "konuşan var mı" bilgisi kullanılır.

/// Kısıkken müziğin binde kaçı duyulur.
const LOW: i32 = 300;
const FULL: i32 = 1000;
/// Cümle arasındaki kısa duraklarda müzik zıplamasın (10 ms'lik kare).
const HOLD_FRAMES: u32 = 100;

pub struct Duck {
    pub enabled: bool,
    pub speaking: bool,
    quiet_frames: u32,
    gain: i32,
}

impl Duck {
    pub fn new(enabled: bool) -> Self {
        Self { enabled, speaking: false, quiet_frames: HOLD_FRAMES, gain: FULL }
    }

    /// Her karede bir kez çağrılır, o karenin ses çarpanını (binde) döner.
    pub fn step(&mut self) -> i32 {
        self.quiet_frames = if self.speaking { 0 } else { self.quiet_frames.saturating_add(1) };
        let low = self.enabled && self.quiet_frames < HOLD_FRAMES;
        // Yaklaşık 0,3 saniyede kısılır, 1 saniyede geri açılır.
        self.gain += (if low { LOW } else { FULL } - self.gain).clamp(-25, 7);
        self.gain
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(duck: &mut Duck, frames: usize) -> i32 {
        (0..frames).map(|_| duck.step()).last().unwrap()
    }

    #[test]
    fn lowers_holds_and_returns() {
        let mut d = Duck::new(true);
        assert_eq!(after(&mut d, 5), FULL);
        d.speaking = true;
        assert_eq!(after(&mut d, 50), LOW);
        d.speaking = false;
        assert_eq!(after(&mut d, 50), LOW);
        assert_eq!(after(&mut d, 250), FULL);
    }

    #[test]
    fn disabled_never_touches_the_music() {
        let mut d = Duck::new(false);
        d.speaking = true;
        assert_eq!(after(&mut d, 100), FULL);
    }
}
