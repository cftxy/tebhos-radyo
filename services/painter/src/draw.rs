//! Kartların yerleşimi. Değişmeyen kısım (`base`) bir kez çizilir; kişiye özel kısım her seferinde onun üstüne eklenir.

use std::{collections::HashMap, sync::Arc};

use anyhow::Context;
use common::{CardIcon, CardItem, ProfileCard, RankCard, TopCard};
use image::RgbImage;
use resvg::{
    tiny_skia::{Pixmap, Transform},
    usvg::{ImageHrefResolver, ImageKind, Options, Tree},
};

use crate::{
    fonts::{FAMILY, Fonts, escape},
    images::{self, Picture},
};

pub const WIDTH: u32 = 1200;
/// Bannerın üstündeki karartma.
const DIM: f32 = 0.68;
const BOLD: u16 = 700;
const MEDIUM: u16 = 500;

pub struct Painter {
    fonts: Fonts,
}

#[derive(Clone, Copy)]
struct Area {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    /// Köşe yuvarlaklığı
    r: f32,
}

impl Area {
    fn rect(self, more: &str) -> String {
        let Self { x, y, w, h, r } = self;
        format!(r#"<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{r}" {more}/>"#)
    }
}

#[derive(Clone, Copy)]
struct Style {
    size: f32,
    /// Sığmayınca en fazla bu kadar küçülür, sonra kesilir.
    smallest: f32,
    weight: u16,
    opacity: f32,
    centered: bool,
    color: &'static str,
}

const fn style(size: f32, smallest: f32, weight: u16, opacity: f32) -> Style {
    Style { size, smallest, weight, opacity, centered: false, color: "white" }
}

impl Style {
    const fn centered(self) -> Self {
        Self { centered: true, ..self }
    }

    const fn colored(self, color: &'static str) -> Self {
        Self { color, ..self }
    }
}

/// Yazılmakta olan kart: SVG metni ve içinde adıyla geçen resimler.
struct Sheet {
    height: u32,
    defs: String,
    body: String,
    images: HashMap<String, Arc<Vec<u8>>>,
}

fn icon_shape(icon: CardIcon) -> &'static str {
    match icon {
        CardIcon::Clock => include_str!("../assets/icons/clock.svg"),
        CardIcon::Disc => include_str!("../assets/icons/disc-3.svg"),
        CardIcon::Headphones => include_str!("../assets/icons/headphones.svg"),
        CardIcon::Artist => include_str!("../assets/icons/mic-vocal.svg"),
        CardIcon::Trophy => include_str!("../assets/icons/trophy.svg"),
        CardIcon::Streak => include_str!("../assets/icons/flame.svg"),
        CardIcon::Song => include_str!("../assets/icons/music.svg"),
        CardIcon::List => include_str!("../assets/icons/list-music.svg"),
        CardIcon::House => include_str!("../assets/icons/house.svg"),
        CardIcon::Globe => include_str!("../assets/icons/globe.svg"),
    }
}

/// 24 birimlik çizgi ikonunu ortası verilen noktaya gelecek şekilde koyar.
fn icon(svg: &str, x: f32, y: f32, size: f32, color: &str) -> String {
    let inside = svg.split_once("<svg").and_then(|(_, rest)| rest.split_once('>')).map_or("", |(_, rest)| rest);
    let inside = inside.trim_end().trim_end_matches("</svg>");
    format!(
        r#"<g transform="translate({} {}) scale({})" fill="none" stroke="{color}" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">{inside}</g>"#,
        x - size / 2.0,
        y - size / 2.0,
        size / 24.0
    )
}

impl Sheet {
    fn new(height: u32) -> Self {
        // Cam neredeyse saydamdır; krom görüntüyü kenardaki açık-koyu geçişler verir.
        let defs = r#"
<linearGradient id="glass" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="white" stop-opacity=".26"/><stop offset=".32" stop-color="white" stop-opacity=".05"/><stop offset=".68" stop-color="white" stop-opacity=".03"/><stop offset="1" stop-color="white" stop-opacity=".16"/></linearGradient>
<linearGradient id="chrome" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="white"/><stop offset=".18" stop-color="rgb(150,156,166)"/><stop offset=".34" stop-color="rgb(236,240,245)"/><stop offset=".52" stop-color="rgb(108,113,122)"/><stop offset=".70" stop-color="rgb(214,219,226)"/><stop offset=".86" stop-color="rgb(128,133,142)"/><stop offset="1" stop-color="white"/></linearGradient>
<linearGradient id="empty" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="white" stop-opacity=".20"/><stop offset="1" stop-color="white" stop-opacity=".05"/></linearGradient>
<linearGradient id="place1" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="rgb(255,240,170)"/><stop offset=".45" stop-color="rgb(255,200,55)"/><stop offset="1" stop-color="rgb(214,142,14)"/></linearGradient>
<linearGradient id="place2" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="white"/><stop offset=".45" stop-color="rgb(200,208,220)"/><stop offset="1" stop-color="rgb(134,144,160)"/></linearGradient>
<linearGradient id="place3" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="rgb(250,200,156)"/><stop offset=".45" stop-color="rgb(214,136,76)"/><stop offset="1" stop-color="rgb(148,82,38)"/></linearGradient>
<radialGradient id="glow" cx=".18" cy="0" r="1"><stop offset="0" stop-color="rgb(58,58,66)"/><stop offset=".6" stop-color="rgb(16,16,19)"/><stop offset="1" stop-color="rgb(5,5,6)"/></radialGradient>
<filter id="soft" x="-10%" y="-40%" width="120%" height="180%"><feGaussianBlur stdDeviation="2"/></filter>"#;
        Self { height, defs: defs.to_owned(), body: String::new(), images: HashMap::new() }
    }

    fn add(&mut self, svg: impl AsRef<str>) {
        self.body.push_str(svg.as_ref());
    }

    /// Resmi, yuvarlak köşeli alanın içine koyar.
    fn picture(&mut self, area: Area, image: &Picture) {
        let name = format!("resim{}", self.images.len());
        self.images.insert(name.clone(), image.jpeg.clone());
        self.defs += &format!(r#"<clipPath id="{name}">{}</clipPath>"#, area.rect(""));
        let Area { x, y, w, h, .. } = area;
        self.add(format!(r#"<g clip-path="url(#{name})"><image href="{name}" x="{x}" y="{y}" width="{w}" height="{h}" preserveAspectRatio="none"/></g>"#));
    }

    /// Arka planı koyar ve üstündeki camların koyuluğunu döner: açık resimde yazı okunsun diye daha koyu olur.
    fn backdrop(&mut self, background: Option<&Picture>) -> f32 {
        let full = Area { x: 0.0, y: 0.0, w: WIDTH as f32, h: self.height as f32, r: 0.0 };
        let Some(image) = background else {
            self.add(full.rect(r#"fill="url(#glow)""#));
            return 0.0;
        };
        self.picture(full, image);
        self.add(full.rect(&format!(r#"fill="black" fill-opacity="{DIM}""#)));
        (1.0 - 0.34 / (image.brightness * (1.0 - DIM)).max(0.01)).clamp(0.32, 0.54)
    }

    /// Arkasını gösteren, krom kenarlı cam.
    fn glass(&mut self, area: Area, tint: f32) {
        self.add(area.rect(&format!(r#"fill="black" fill-opacity="{tint}""#)));
        self.add(area.rect(r#"fill="url(#glass)""#));
        self.add(area.rect(r#"fill="none" stroke="black" stroke-opacity=".28" stroke-width="5""#));
        self.add(area.rect(r#"fill="none" stroke="url(#chrome)" stroke-width="2.6""#));
    }

    /// Kapak ya da avatar; resim yoksa yerine ikonlu cam gelir.
    fn cover(&mut self, area: Area, image: Option<&Picture>, missing: &str) {
        match image {
            Some(image) => self.picture(area, image),
            None => {
                self.add(area.rect(r#"fill="url(#empty)""#));
                self.add(icon(missing, area.x + area.w / 2.0, area.y + area.h / 2.0, area.w * 0.32, "rgba(255,255,255,.55)"));
            }
        }
        self.add(area.rect(r#"fill="none" stroke="white" stroke-opacity=".28" stroke-width="1.5""#));
    }

    /// `under` üstüne çizer.
    fn render(self, fonts: &Fonts, mut under: Pixmap) -> anyhow::Result<Pixmap> {
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{}"><defs>{}</defs>{}</svg>"#,
            self.height, self.defs, self.body
        );
        let images = &self.images;
        let options = Options {
            fontdb: fonts.db.clone(),
            image_href_resolver: ImageHrefResolver {
                resolve_data: ImageHrefResolver::default_data_resolver(),
                // Dosya okunmaz, yalnızca bu kart için hazırlanan resimler verilir.
                resolve_string: Box::new(move |name, _| images.get(name).cloned().map(ImageKind::JPEG)),
            },
            ..Options::default()
        };
        let tree = Tree::from_str(&svg, &options).context("kart yazımı bozuk")?;
        resvg::render(&tree, Transform::identity(), &mut under.as_mut());
        Ok(under)
    }
}

/// Kart tamamen doludur; saydamlık bilgisi atılır.
fn finish(pixels: &Pixmap) -> anyhow::Result<Vec<u8>> {
    let colors = pixels.data().as_chunks::<4>().0.iter().flat_map(|[r, g, b, _]| [*r, *g, *b]).collect();
    let picture = RgbImage::from_raw(pixels.width(), pixels.height(), colors).context("resim boyutu tutmuyor")?;
    images::jpeg(&picture, 86)
}

const PERSON: Area = Area { x: 36.0, y: 36.0, w: 420.0, h: 648.0, r: 48.0 };
const NAME: Area = Area { x: 476.0, y: 36.0, w: 688.0, h: 168.0, r: 40.0 };
const PROFILE_HEIGHT: u32 = 720;
/// Avatarın genişliği ve yüksekliği
pub const AVATAR: (u32, u32) = (392, 620);
/// `!top` kapağının genişliği ve yüksekliği
pub const TOP_COVER: (u32, u32) = (239, 238);
const TOP_ROW: u32 = 356;

fn stat_box(i: usize) -> Area {
    Area { x: 476.0 + (i % 2) as f32 * 354.0, y: 224.0 + (i / 2) as f32 * 160.0, w: 334.0, h: 140.0, r: 36.0 }
}

fn top_tile(row: usize, column: usize) -> Area {
    Area { x: 36.0 + column as f32 * 287.0, y: 36.0 + (row * TOP_ROW as usize) as f32, w: 267.0, h: 336.0, r: 40.0 }
}

/// Kartın değişmeyen kısmı.
pub struct Base {
    /// Aynı görünen kısımların anahtarı aynıdır.
    pub key: String,
    pub background: Option<String>,
    pub height: u32,
    glasses: Vec<Area>,
    /// Kutu başına ikon ve üstündeki sabit yazı
    labels: Vec<(CardIcon, String)>,
    /// En üstteki başlık kutusunun yazısı
    title: Option<(CardIcon, String)>,
}

pub fn profile_base(card: &ProfileCard) -> Base {
    let labels: Vec<_> = card.stats.iter().take(6).map(|s| (s.icon, s.label.clone())).collect();
    let glasses = [PERSON, NAME].into_iter().chain((0..labels.len()).map(stat_box)).collect();
    let key = format!("profil {labels:?} {:?}", card.background);
    Base { key, background: card.background.clone(), height: PROFILE_HEIGHT, glasses, labels, title: None }
}

pub fn top_base(card: &TopCard) -> Base {
    let sizes: Vec<usize> = card.rows.iter().map(Vec::len).collect();
    let glasses = sizes.iter().enumerate().flat_map(|(row, n)| (0..*n).map(move |column| top_tile(row, column))).collect();
    let key = format!("top {sizes:?} {:?}", card.background);
    Base { key, background: card.background.clone(), height: 408 + TOP_ROW * (sizes.len() as u32 - 1), glasses, labels: Vec::new(), title: None }
}

const HEADER: Area = Area { x: 36.0, y: 36.0, w: 1128.0, h: 76.0, r: 38.0 };
/// İlk üç kişinin yazı renkleri: altın, gümüş, bronz
const METALS: [&str; 3] = ["rgb(255,208,72)", "rgb(214,221,231)", "rgb(231,156,98)"];
const LINE_HEIGHT: f32 = 84.0;
const LINES: usize = 4;

/// Sıradaki kişinin kutusu. Birinci ortada ve daha büyük, dördüncüden sonrası iki sütun satır.
fn rank_tile(i: usize) -> Area {
    match i {
        0 => Area { x: 400.0, y: 132.0, w: 400.0, h: 356.0, r: 44.0 },
        1 => Area { x: 36.0, y: 172.0, w: 344.0, h: 316.0, r: 40.0 },
        2 => Area { x: 820.0, y: 172.0, w: 344.0, h: 316.0, r: 40.0 },
        _ => {
            let (column, line) = ((i - 3) / LINES, (i - 3) % LINES);
            Area { x: 36.0 + column as f32 * 574.0, y: 508.0 + line as f32 * (LINE_HEIGHT + 14.0), w: 554.0, h: LINE_HEIGHT, r: 30.0 }
        }
    }
}

pub fn rank_avatar(i: usize) -> (u32, u32) {
    let side = [170, 140, 140].get(i).copied().unwrap_or(58);
    (side, side)
}

pub fn rank_base(card: &RankCard) -> Base {
    let count = card.people.len();
    let glasses: Vec<Area> = std::iter::once(HEADER).chain((0..count).map(rank_tile)).collect();
    let bottom = glasses.iter().map(|a| a.y + a.h).fold(0.0, f32::max);
    let key = format!("sira {count} {:?} {} {:?}", card.icon, card.title, card.background);
    let title = Some((card.icon, card.title.clone()));
    Base { key, background: card.background.clone(), height: bottom as u32 + 36, glasses, labels: Vec::new(), title }
}

impl Painter {
    pub fn new() -> anyhow::Result<Self> {
        let fonts = Fonts::new();
        anyhow::ensure!(fonts.width("a", 20.0, BOLD) > 0.0, "yazı tipi yüklenemedi");
        Ok(Self { fonts })
    }

    /// `room` genişliğine sığdırılmış tek satır yazı. `at` yazının sol ya da orta noktasıdır.
    fn text(&self, at: (f32, f32), text: &str, room: f32, style: Style) -> String {
        let Style { weight, opacity, .. } = style;
        let (text, size) = self.fonts.fit(text, style.size, style.smallest, weight, room);
        let anchor = if style.centered { "middle" } else { "start" };
        let text = escape(&text);
        let (x, y) = at;
        let words = |paint: &str| {
            format!(r#"<text x="{x}" y="{y}" text-anchor="{anchor}" font-family="{FAMILY}" font-size="{size}" font-weight="{weight}" {paint}>{text}</text>"#)
        };
        // Yumuşak gölge, yazıyı karışık resmin üstünde de okutur.
        let shadow = words(r#"fill="black" fill-opacity=".45" filter="url(#soft)""#);
        shadow + &words(&format!(r#"fill="{}" fill-opacity="{opacity}""#, style.color))
    }

    pub fn base(&self, base: &Base, background: Option<&Picture>) -> anyhow::Result<Pixmap> {
        let mut sheet = Sheet::new(base.height);
        let tint = sheet.backdrop(background);
        base.glasses.iter().for_each(|area| sheet.glass(*area, tint));
        for (i, (kind, label)) in base.labels.iter().enumerate() {
            let area = stat_box(i);
            let (x, middle) = (area.x + 57.0, area.y + area.h / 2.0);
            sheet.add(format!(r#"<circle cx="{x}" cy="{middle}" r="33" fill="black" fill-opacity=".30"/>"#));
            sheet.add(icon(icon_shape(*kind), x, middle, 34.0, "white"));
            sheet.add(self.text((area.x + 108.0, middle - 13.0), label, area.w - 128.0, style(21.0, 17.0, MEDIUM, 0.92)));
        }
        if let Some((kind, title)) = &base.title {
            let middle = HEADER.y + HEADER.h / 2.0;
            sheet.add(icon(icon_shape(*kind), HEADER.x + 46.0, middle, 32.0, "white"));
            sheet.add(self.text((HEADER.x + 78.0, middle + 10.5), title, 700.0, style(30.0, 24.0, BOLD, 1.0)));
        }
        let empty = Pixmap::new(WIDTH, base.height).context("resim alanı açılamadı")?;
        sheet.render(&self.fonts, empty)
    }

    pub fn profile(&self, card: &ProfileCard, base: &Pixmap, avatar: Option<&Picture>) -> anyhow::Result<Vec<u8>> {
        let mut sheet = Sheet::new(PROFILE_HEIGHT);
        let picture = Area { x: PERSON.x + 14.0, y: PERSON.y + 14.0, w: AVATAR.0 as f32, h: AVATAR.1 as f32, r: 36.0 };
        sheet.cover(picture, avatar, include_str!("../assets/icons/user-round.svg"));
        let room = NAME.w - 72.0;
        sheet.add(self.text((NAME.x + 36.0, NAME.y + 84.0), &card.name, room, style(58.0, 38.0, BOLD, 1.0)));
        sheet.add(self.text((NAME.x + 38.0, NAME.y + 132.0), &card.line, room, style(27.0, 21.0, MEDIUM, 0.92)));
        for (i, stat) in card.stats.iter().take(6).enumerate() {
            let area = stat_box(i);
            let at = (area.x + 108.0, area.y + area.h / 2.0 + 26.0);
            sheet.add(self.text(at, &stat.value, area.w - 128.0, style(33.0, 22.0, BOLD, 1.0)));
        }
        finish(&sheet.render(&self.fonts, base.clone())?)
    }

    /// `covers`, bütün satırların kapaklarıdır.
    pub fn top(&self, card: &TopCard, base: &Pixmap, covers: &[Option<Arc<Picture>>]) -> anyhow::Result<Vec<u8>> {
        let mut sheet = Sheet::new(base.height());
        let mut covers = covers.iter();
        for (row, items) in card.rows.iter().enumerate() {
            for (column, item) in items.iter().enumerate() {
                let cover = covers.next().and_then(|c| c.as_deref());
                self.top_item(&mut sheet, top_tile(row, column), item, cover);
            }
        }
        finish(&sheet.render(&self.fonts, base.clone())?)
    }

    /// `avatars` kişilerle aynı sıradadır.
    pub fn ranking(&self, card: &RankCard, base: &Pixmap, avatars: &[Option<Arc<Picture>>]) -> anyhow::Result<Vec<u8>> {
        let mut sheet = Sheet::new(base.height());
        for (i, person) in card.people.iter().enumerate() {
            let avatar = avatars.get(i).and_then(|a| a.as_deref());
            let tile = rank_tile(i);
            if person.me {
                sheet.add(tile.rect(r#"fill="white" fill-opacity=".10""#));
            }
            let side = rank_avatar(i).0 as f32;
            let missing = include_str!("../assets/icons/user-round.svg");
            let Some(color) = METALS.get(i) else {
                let middle = tile.y + tile.h / 2.0;
                sheet.add(self.text((tile.x + 44.0, middle + 9.0), &person.place.to_string(), 56.0, style(26.0, 15.0, BOLD, 1.0).centered()));
                sheet.cover(Area { x: tile.x + 82.0, y: middle - side / 2.0, w: side, h: side, r: side / 2.0 }, avatar, missing);
                let left = tile.x + 158.0;
                sheet.add(self.text((left, middle - 3.0), &person.name, 236.0, style(25.0, 21.0, BOLD, 1.0)));
                sheet.add(self.text((left, middle + 24.0), &person.detail, 236.0, style(19.0, 16.0, MEDIUM, 0.8)));
                sheet.add(self.text((tile.x + tile.w - 76.0, middle + 8.0), &person.time, 124.0, style(23.0, 16.0, BOLD, 1.0).centered()));
                continue;
            };
            let metal = format!("url(#place{})", i + 1);
            let center = tile.x + tile.w / 2.0;
            sheet.add(tile.rect(&format!(r#"fill="none" stroke="{metal}" stroke-width="3.4""#)));
            let picture = Area { x: center - side / 2.0, y: tile.y + 26.0, w: side, h: side, r: side / 2.0 };
            sheet.cover(picture, avatar, missing);
            sheet.add(picture.rect(&format!(r#"fill="none" stroke="{metal}" stroke-width="6""#)));
            let foot = picture.y + side;
            sheet.add(format!(r##"<circle cx="{center}" cy="{foot}" r="25" fill="{metal}" stroke="rgb(20,20,24)" stroke-width="4"/>"##));
            sheet.add(format!(
                r#"<text x="{center}" y="{}" text-anchor="middle" font-family="{FAMILY}" font-size="28" font-weight="{BOLD}" fill="rgb(20,20,24)">{}</text>"#,
                foot + 9.8, person.place
            ));
            let room = tile.w - 40.0;
            sheet.add(self.text((center, foot + 62.0), &person.name, room, style(29.0, 23.0, BOLD, 1.0).centered()));
            sheet.add(self.text((center, foot + 97.0), &person.time, room, style(27.0, 20.0, BOLD, 1.0).centered().colored(color)));
            sheet.add(self.text((center, foot + 126.0), &person.detail, room, style(20.0, 17.0, MEDIUM, 0.82).centered()));
        }
        finish(&sheet.render(&self.fonts, base.clone())?)
    }

    fn top_item(&self, sheet: &mut Sheet, tile: Area, item: &CardItem, image: Option<&Picture>) {
        let area = Area { x: tile.x + 14.0, y: tile.y + 14.0, w: TOP_COVER.0 as f32, h: TOP_COVER.1 as f32, r: 28.0 };
        sheet.cover(area, image, icon_shape(item.icon));
        // Şarkı koyu, playlist açık renkli etiketle ayrılır.
        let (name, width, paper, ink) = match item.icon {
            CardIcon::List => ("Playlist", 112.0, "white", "rgb(20,20,24)"),
            _ => ("Şarkı", 94.0, "rgb(20,20,24)", "white"),
        };
        let badge = Area { x: area.x + 12.0, y: area.y + 12.0, w: width, h: 36.0, r: 18.0 };
        sheet.add(badge.rect(&format!(r#"fill="{paper}" fill-opacity=".86""#)));
        sheet.add(badge.rect(r#"fill="none" stroke="white" stroke-opacity=".45" stroke-width="1.2""#));
        sheet.add(icon(icon_shape(item.icon), badge.x + 21.0, badge.y + 18.0, 18.0, ink));
        sheet.add(format!(
            r#"<text x="{}" y="{}" font-family="{FAMILY}" font-size="16" font-weight="{BOLD}" fill="{ink}">{name}</text>"#,
            badge.x + 36.0,
            badge.y + 23.7
        ));
        let middle = area.x + area.w / 2.0;
        let below = area.y + area.h;
        sheet.add(self.text((middle, below + 38.0), &item.title, area.w - 4.0, style(27.0, 23.0, BOLD, 1.0).centered()));
        sheet.add(self.text((middle, below + 66.0), &item.detail, area.w - 4.0, style(20.0, 17.0, MEDIUM, 0.82).centered()));
    }
}

#[cfg(test)]
mod tests {
    use common::CardStat;
    use image::{DynamicImage, Rgb};

    use super::*;

    fn item(icon: CardIcon) -> CardItem {
        CardItem { icon, image: None, title: "Şarkı <&> \"adı\"".into(), detail: "3 kez".into() }
    }

    fn draw_profile(painter: &Painter, card: &ProfileCard, background: Option<&Picture>) -> RgbImage {
        let base = painter.base(&profile_base(card), background).unwrap();
        image::load_from_memory(&painter.profile(card, &base, None).unwrap()).unwrap().into_rgb8()
    }

    fn draw_top(painter: &Painter, rows: Vec<Vec<CardItem>>) -> (u32, u32) {
        let card = TopCard { rows, ..Default::default() };
        let base = painter.base(&top_base(&card), None).unwrap();
        image::load_from_memory(&painter.top(&card, &base, &[]).unwrap()).unwrap().into_rgb8().dimensions()
    }

    #[test]
    fn cards_have_the_expected_size() {
        let painter = Painter::new().unwrap();
        let stat = CardStat { icon: CardIcon::Clock, label: "Dinleme".into(), value: "3 sa".into() };
        let profile = ProfileCard { name: "Ağış <b>".into(), line: "söz".into(), stats: vec![stat; 6], ..Default::default() };
        assert_eq!(draw_profile(&painter, &profile, None).dimensions(), (1200, 720));
        assert_eq!(draw_top(&painter, vec![vec![item(CardIcon::Song)]]), (1200, 408));
        assert_eq!(draw_top(&painter, vec![vec![item(CardIcon::Song); 4], vec![item(CardIcon::List); 2]]), (1200, 764));
    }

    #[test]
    fn ranking_grows_with_the_people() {
        let painter = Painter::new().unwrap();
        let height = |count: u64| {
            let person = |place| common::RankPerson { place, name: "Ağış".into(), avatar: None, time: "3 sa".into(), detail: "5 şarkı".into(), me: place == 2 };
            let card = RankCard { background: None, icon: CardIcon::House, title: "Sunucu sıralaması".into(), people: (1..=count).map(person).collect() };
            let base = painter.base(&rank_base(&card), None).unwrap();
            image::load_from_memory(&painter.ranking(&card, &base, &[]).unwrap()).unwrap().height()
        };
        assert_eq!([height(1), height(3), height(4), height(11)], [524, 524, 628, 922]);
    }

    /// Kişiye özel bilgi hazır kısma karışırsa herkes birbirinin kartını görür.
    #[test]
    fn personal_details_do_not_change_the_base() {
        let stat = |value: &str| CardStat { icon: CardIcon::Clock, label: "Süre".into(), value: value.into() };
        let card = |name: &str, value: &str, banner: &str| ProfileCard {
            name: name.into(), background: Some(banner.into()), stats: vec![stat(value)], ..Default::default()
        };
        assert_eq!(profile_base(&card("a", "1", "x")).key, profile_base(&card("b", "2", "x")).key);
        assert_ne!(profile_base(&card("a", "1", "x")).key, profile_base(&card("a", "1", "y")).key);
    }

    /// Bembeyaz bannerda da cam, beyaz yazıyı okutacak kadar koyudur.
    #[test]
    fn glass_is_dark_enough_on_a_white_banner() {
        let white = DynamicImage::ImageRgb8(RgbImage::from_pixel(300, 200, Rgb([255; 3])));
        let white = Picture::cut(&white, WIDTH, PROFILE_HEIGHT).unwrap();
        let panel = draw_profile(&Painter::new().unwrap(), &ProfileCard::default(), Some(&white)).get_pixel(800, 190).0[0];
        assert!(panel < 150, "{panel}");
    }
}
