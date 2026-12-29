//! Kapak, avatar ve arka planları indirir ve kırpar.

use std::{io::Cursor, sync::Arc, time::Duration};

use anyhow::{Context, bail, ensure};
use image::{DynamicImage, GenericImageView, ImageReader, Limits, Rgb, RgbImage, codecs::jpeg::JpegEncoder, imageops::FilterType};
use reqwest::{Client, redirect::Policy};
use url::Url;

use crate::recent::Recent;

const MAX_BYTES: usize = 8 << 20;
const MAX_SIDE: u32 = 5000;
/// Yalnızca kart resimlerinin bulunduğu yerlere istek atılır.
const HOSTS: [&str; 7] = ["tebhos.com", "ytimg.com", "ggpht.com", "googleusercontent.com", "scdn.co", "spotifycdn.com", "sndcdn.com"];

/// Hazır tutulan resim sayısı; her biri 100 KB'tan küçüktür.
const KEPT: usize = 400;

/// Yerine tam oturacak şekilde kırpılmış resim.
pub struct Picture {
    pub jpeg: Arc<Vec<u8>>,
    /// Ortalama parlaklık, 0 ile 1 arası.
    pub brightness: f32,
}

impl Picture {
    pub fn cut(image: &DynamicImage, width: u32, height: u32) -> anyhow::Result<Self> {
        let image = cover(image, width, height);
        Ok(Self { jpeg: Arc::new(jpeg(&image, 90)?), brightness: brightness(&image) })
    }
}

pub struct Images {
    http: Client,
    kept: Recent<Arc<Picture>>,
}

fn allowed(link: &str) -> Option<Url> {
    let url = Url::parse(link).ok()?;
    let host = url.host_str()?;
    let known = HOSTS.iter().any(|h| host == *h || host.strip_suffix(h).is_some_and(|start| start.ends_with('.')));
    (url.scheme() == "https" && known).then_some(url)
}

impl Images {
    pub fn new() -> anyhow::Result<Self> {
        let redirects = Policy::custom(|next| {
            if next.previous().len() < 3 && allowed(next.url().as_str()).is_some() { next.follow() } else { next.stop() }
        });
        Ok(Self { http: Client::builder().timeout(Duration::from_secs(6)).redirect(redirects).build()?, kept: Recent::new(KEPT) })
    }

    /// Resim alınamazsa kart onsuz çizilir.
    pub async fn get(&self, link: Option<&str>, (width, height): (u32, u32)) -> Option<Arc<Picture>> {
        let link = link?;
        let key = format!("{width}x{height} {link}");
        if let Some(picture) = self.kept.get(&key) {
            return Some(picture);
        }
        let first = self.fetch(link, width, height).await;
        // Eski videolarda en büyük kapak bulunmaz.
        let result = match first {
            Err(_) if link.contains("/maxresdefault") => self.fetch(&link.replace("/maxresdefault", "/hqdefault"), width, height).await,
            result => result,
        };
        let picture = Arc::new(result.inspect_err(|e| tracing::warn!("resim alınamadı: {e:#}")).ok()?);
        self.kept.put(key, picture.clone());
        Some(picture)
    }

    async fn fetch(&self, link: &str, width: u32, height: u32) -> anyhow::Result<Picture> {
        let url = allowed(link).context("resim adresi izinli değil")?;
        let mut response = self.http.get(url).send().await.map_err(|e| e.without_url())?;
        ensure!(response.status().is_success(), "yanıt {}", response.status());
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| e.without_url())? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_BYTES {
                bail!("resim çok büyük");
            }
        }
        tokio::task::spawn_blocking(move || Picture::cut(&decode(&body)?, width, height)).await?
    }
}

fn decode(bytes: &[u8]) -> anyhow::Result<DynamicImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(128 << 20);
    reader.limits(limits);
    Ok(reader.decode()?)
}

/// Eski YouTube kapaklarında resim 4:3 siyah çerçeve içindedir; şeritler atılır.
fn without_bars(image: &DynamicImage) -> DynamicImage {
    let (width, height) = (image.width(), image.height());
    let bar = height / 8;
    if bar < 4 || width * 3 != height * 4 {
        return image.clone();
    }
    let dark = |y: u32| (0..width).step_by(8).all(|x| image.get_pixel(x, y).0[..3].iter().all(|c| *c < 40));
    if [1, bar * 3 / 4, height - bar * 3 / 4, height - 2].into_iter().all(dark) {
        image.crop_imm(0, bar, width, height - 2 * bar)
    } else {
        image.clone()
    }
}

/// Kutuyu tam dolduracak şekilde ortadan kırpar. Saydam yerler koyu kalır.
fn cover(image: &DynamicImage, width: u32, height: u32) -> RgbImage {
    const BEHIND: [f32; 3] = [24.0, 24.0, 28.0];
    let fitted = without_bars(image).resize_to_fill(width, height, FilterType::CatmullRom).into_rgba8();
    RgbImage::from_fn(width, height, |x, y| {
        let [r, g, b, a] = fitted.get_pixel(x, y).0;
        let a = f32::from(a) / 255.0;
        let mix = |c: u8, behind: f32| (f32::from(c) * a + behind * (1.0 - a)) as u8;
        Rgb([mix(r, BEHIND[0]), mix(g, BEHIND[1]), mix(b, BEHIND[2])])
    })
}

/// Ortalama parlaklık, 0 ile 1 arası.
fn brightness(image: &RgbImage) -> f32 {
    let sum: f64 = image.pixels().map(|p| 0.2126 * f64::from(p[0]) + 0.7152 * f64::from(p[1]) + 0.0722 * f64::from(p[2])).sum();
    (sum / f64::from(image.width() * image.height()).max(1.0) / 255.0) as f32
}

pub fn jpeg(image: &RgbImage, quality: u8) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, quality).encode_image(image)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_hosts_over_https() {
        for ok in ["https://tebhos.com/media/avatars/1/a.webp", "https://i.ytimg.com/vi/x/hqdefault.jpg", "https://i.scdn.co/image/a"] {
            assert!(allowed(ok).is_some(), "{ok}");
        }
        for bad in ["http://tebhos.com/a.png", "https://eviltebhos.com/a.png", "https://127.0.0.1/a", "https://tebhos.com.evil.com/a", "file:///etc/passwd", ""] {
            assert!(allowed(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn cover_fills_the_box() {
        let wide = DynamicImage::ImageRgb8(RgbImage::from_pixel(200, 50, Rgb([255, 0, 0])));
        let cut = cover(&wide, 30, 60);
        assert_eq!((cut.dimensions(), cut.get_pixel(0, 0).0), ((30, 60), [255, 0, 0]));
    }

    #[test]
    fn black_bars_are_removed() {
        let framed = |edge: u8| {
            DynamicImage::ImageRgb8(RgbImage::from_fn(480, 360, |_, y| Rgb([if (45..315).contains(&y) { 200 } else { edge }; 3])))
        };
        assert_eq!(without_bars(&framed(0)).height(), 270);
        assert_eq!(without_bars(&framed(90)).height(), 360);
    }

    #[test]
    fn broken_file_is_refused() {
        assert!(decode(b"resim degil").is_err());
    }
}
