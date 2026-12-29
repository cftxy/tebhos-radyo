#!/bin/bash
# Girdi: 1. satır Client ID, 2. satır Client Secret, 3. satır açık bir liste bağlantısı.
# Anahtarı Spotify'da dener, geçerliyse .env'e yazar ve listenin ne kadarının okunabildiğini söyler.
cd "$(dirname "$0")" || exit 1
env=${ENV_FILE:-.env}
read -r id; read -r secret; read -r link
id=$(printf %s "$id" | tr -d '[:space:]'); secret=$(printf %s "$secret" | tr -d '[:space:]')
if ! [[ $id =~ ^[0-9a-f]{32}$ && $secret =~ ^[0-9a-f]{32}$ ]] || [ "$id" = "$secret" ]; then
  echo "Client ID veya Client Secret yanlis kopyalanmis. Hicbir sey degismedi."
  exit 1
fi
if ! [[ $link =~ open\.spotify\.com/(intl-[a-z]+/)?playlist/([A-Za-z0-9]{22}) ]]; then
  echo "Ucuncu adimda Spotify liste baglantisi kopyalanmamis. Hicbir sey degismedi."
  exit 1
fi
list=${BASH_REMATCH[2]}
# Anahtar işlem listesinde görünmesin diye curl'e standart girdiden verilir.
answer=$(printf 'user = "%s:%s"\n' "$id" "$secret" | curl -s -m 15 -K - -d grant_type=client_credentials https://accounts.spotify.com/api/token)
token=$(printf %s "$answer" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("access_token",""))' 2>/dev/null)
if [ -z "$token" ]; then
  echo "Spotify anahtari kabul etmedi. Hicbir sey degismedi."
  exit 1
fi
umask 077
{ grep -v '^SPOTIFY_CLIENT_' "$env"; echo "SPOTIFY_CLIENT_ID=$id"; echo "SPOTIFY_CLIENT_SECRET=$secret"; } > "$env.yeni" && mv "$env.yeni" "$env" || exit 1
echo "Anahtar gecerli, kaydedildi."
printf 'header = "Authorization: Bearer %s"\n' "$token" |
  curl -s -m 20 -K - -w '\n%{http_code}' "https://api.spotify.com/v1/playlists/$list/items?limit=100" | python3 -c '
import json, sys
body, code = sys.stdin.read().rsplit("\n", 1)
try: data = json.loads(body)
except ValueError: data = {}
if code == "200" and "items" in data:
    print("LISTE OKUNDU: toplam", data.get("total"), "sarki, ilk sayfada", len(data["items"]))
else:
    error = data.get("error")
    print("LISTE OKUNAMADI:", code, error.get("message", "") if isinstance(error, dict) else "")
' | tee deneme/spotify-sonuc.txt
