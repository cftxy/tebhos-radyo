//! Yazı tipleri: Figtree gömülüdür, onda olmayan harfler (Korece, Arapça...) sistemdekilerle yazılır.

use std::sync::Arc;

use resvg::usvg::{Options, Tree, fontdb::Database};
use unicode_normalization::UnicodeNormalization;

pub const FAMILY: &str = "Figtree";

pub struct Fonts {
    pub db: Arc<Database>,
}

pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Kartta emoji kullanılmaz; isimdekiler de çizilmez.
fn is_emoji(c: char) -> bool {
    matches!(u32::from(c), 0x1F000..=0x1FAFF | 0x2600..=0x27BF | 0x2B00..=0x2BFF | 0xFE00..=0xFE0F | 0xE0000..=0xE01EF)
}

impl Fonts {
    pub fn new() -> Self {
        let mut db = Database::new();
        db.load_system_fonts();
        db.load_font_data(include_bytes!("../assets/Figtree-Medium.ttf").to_vec());
        db.load_font_data(include_bytes!("../assets/Figtree-Bold.ttf").to_vec());
        Self { db: Arc::new(db) }
    }

    fn has(&self, c: char) -> bool {
        // Latin harflerin hepsi Figtree'de var.
        c < '\u{250}'
            || self.db.faces().any(|face| {
                let found = self.db.with_face_data(face.id, |data, index| {
                    ttf_parser::Face::parse(data, index).is_ok_and(|f| f.glyph_index(c).is_some())
                });
                found == Some(true)
            })
    }

    /// Süslü harfleri (𝓐) düzüne çevirir, çizilemeyenleri atar.
    pub fn clean(&self, text: &str) -> String {
        let plain: String = text.nfkc().filter(|c| !c.is_control() && !is_emoji(*c)).filter(|c| self.has(*c)).take(120).collect();
        plain.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    pub fn width(&self, text: &str, size: f32, weight: u16) -> f32 {
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><text font-family="{FAMILY}" font-size="{size}" font-weight="{weight}">{}</text></svg>"#,
            escape(text)
        );
        let options = Options { fontdb: self.db.clone(), ..Options::default() };
        Tree::from_str(&svg, &options).map(|t| t.root().abs_bounding_box().width()).unwrap_or(0.0)
    }

    /// Yazıyı genişliğe sığdırır: önce küçültür, yetmezse sonunu keser.
    pub fn fit(&self, text: &str, size: f32, smallest: f32, weight: u16, room: f32) -> (String, f32) {
        let text = self.clean(text);
        let width = self.width(&text, size, weight);
        if width <= room {
            return (text, size);
        }
        let size = (size * room / width).max(smallest);
        if self.width(&text, size, weight) <= room {
            return (text, size);
        }
        let letters: Vec<char> = text.chars().collect();
        let cut = |n: usize| letters[..n].iter().collect::<String>().trim_end().to_owned() + "…";
        let (mut fits, mut over) = (1, letters.len());
        while over - fits > 1 {
            let middle = (fits + over) / 2;
            if self.width(&cut(middle), size, weight) <= room { fits = middle } else { over = middle }
        }
        (cut(fits), size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_text_is_cut_to_the_room() {
        let fonts = Fonts::new();
        assert_eq!(fonts.fit("Şarkı", 24.0, 20.0, 700, 300.0), ("Şarkı".to_owned(), 24.0));
        let (text, size) = fonts.fit(&"ğüşİ ".repeat(20), 24.0, 20.0, 700, 200.0);
        assert!(text.ends_with('…') && fonts.width(&text, size, 700) <= 200.0, "{text}");
    }

    #[test]
    fn names_are_cleaned() {
        let fonts = Fonts::new();
        assert_eq!(fonts.clean("  𝓐hmet 🔥\n İpek "), "Ahmet İpek");
        assert_eq!(escape("<a&\">"), "&lt;a&amp;&quot;&gt;");
    }
}
