# tebhos-radyo

TEBHOS için Rust ile yazılmış müzik botu.

- YouTube, Spotify ve SoundCloud bağlantıları, arama, listeler, favoriler
- Tepkilerle yönetilen oynatıcı kartı
- Ses paneli: 5 kademe bas, nightcore, slowed, 8D; ayar değişirken ses kesilmez
- `!profil`, `!top` ve `!sıralama` resimli kartları

Beş ayrı servis, aralarında 127.0.0.1 üzerinden HTTP konuşur:

| Servis | İşi | Port |
|---|---|---|
| `bot` | Gateway, komutlar, mesajlar, sunucu ayarları (SQLite) | 7100 |
| `player` | Kuyruk, ffmpeg, LiveKit'e ses yayını | 7101 |
| `resolver` | yt-dlp ile arama ve ses akışı; proxy yalnızca burada | 7102 |
| `announcer` | Güncelleme notlarını webhook ile kanala gönderir | 7103 |
| `painter` | `!profil`, `!top` ve `!sıralama` kartlarını resme çevirir | 7104 |

Her servisin `/health` adresi açıktır, diğer yollar `INTERNAL_SECRET` ister.

## Kurulum
1. `ffmpeg`, `yt-dlp` ve `deno` kurulu olmalı (yt-dlp YouTube için deno kullanır). `bash ytdlp-kur.sh [yeni dosya]` yt-dlp'yi açılmış halde kurar; her çağrı yarım saniye kısalır.
2. `.env.example` dosyasını `.env` olarak kopyala, `TEBHOS_BOT_TOKEN` ve `INTERNAL_SECRET` alanlarını doldur.
3. `emojiler/` içindekileri TEBHOS'a yükle, `<:ad:id>` (GIF için `<a:ad:id>`) yazımlarını `emojis.json`'a gir (`test/emoji-yukle.py` ikisini de yapar). Dosya yoksa düz emoji kullanılır. Boş kalan emoji gösterilmez.
4. `pm2 start ecosystem.config.js`

Bot yetkileri: Kanalı Gör, Mesaj Gönder, Mesaj Geçmişini Oku, Bağlantı Yerleştir, Dosya Ekle, Tepki Ekle, Dış Emoji Kullan, Bağlan, Konuş. `!davet` bağlantısı bunları kendiliğinden ister.

## Deneme
- `cargo test`
- `node test/sahte-tebhos.mjs`: token gerektirmeyen uçtan uca bot denemesi
- Spotify: açık liste ve albümün tamamı resmi API'den gelir (`spotify_api.rs`, anahtarı `spotify-ayarla.sh` yazar); anahtar yoksa ya da sınıra takılırsa herkese açık sayfadan ilk 30 şarkı. Ses YouTube'dan.
- `!liste aktar <ad>`: mesaja eklenen CSV/TXT dosyasındaki şarkı adlarını listeye alır
- `!sestest`: YouTube'a çıkmadan 10 saniyelik ton çalar, ses yolunu doğrular

## Proxy
`.env` içinde `PROXY_URL` doldurulup `resolver` yeniden başlatılır. Hem arama hem ses aynı adresten geçer.

## Saklanan şarkılar
Sonuna kadar çalan YouTube parçası `data/sarkilar/<video kimliği>.ses` olarak saklanır ve sonraki sefer oradan çalar. Yarıda atlanan, eksik inen ve 64 MB'tan büyük olanlar saklanmaz. Sınır `.env` içinde `SAVED_SONGS_MB` (varsayılan 4096); dolunca en uzun süredir çalınmayan silinir, `0` özelliği kapatır ve hepsini siler.

## İstatistikler
Müzik çalarken 10 saniyede bir kanaldakilerin dinleme süresi yazılır (`bot.db`, `stats.rs`); duraklatılan müzik, sesi kapalı üyeler ve botlar sayılmaz. Şarkının yarısı (uzunsa 4 dakikası) dinlenince bir kez sayılır. Yazı tipi Figtree (OFL), ikonlar Lucide (ISC).

## Güncelleme notları
`guncellemeler/` klasörüne `2026-12-28-1-baslik.md` gibi bir dosya konur, 20 saniye içinde kanala gider. İlk satır `# Başlık`, altı `- madde`. Her dosya bir kez gönderilir; sonradan düzenlemek kanaldaki mesajı değiştirmez.
Webhook bağlantısı `.env` içinde `UPDATES_WEBHOOK_URL`.

## Yedek ve kaldığı yerden sürme
- Veritabanı günde bir `data/yedek/` içine kopyalanır, son 7 gün tutulur.
- Bot yeniden başlarsa çalan şarkı ve kuyruk `data/oturumlar.json` üzerinden geri gelir. `player` yeniden başlarsa gelmez.
