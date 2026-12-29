#!/bin/bash
# yt-dlp'yi zip'ten açıp önceden derler: her çağrı yarım saniyeden fazla kısalır.
# Kullanım: bash ytdlp-kur.sh [yeni-yt-dlp-dosyası]   Müzik çalarken çalıştırma.
set -e
cd "$(dirname "$0")"
zip=${1:-bin/yt-dlp}
# Kurulumdan sonra bin/yt-dlp yalnızca kısa bir başlatıcıdır; zip yedekte durur.
if [ -z "$1" ] && grep -aq '^exec python3' bin/yt-dlp; then zip=yedek/yt-dlp-zip; fi
version=$(python3 -I "$zip" --version)
dir=$PWD/bin/yt-dlp-$version
if [ ! -d "$dir" ]; then
  rm -rf "$dir.yeni"; mkdir "$dir.yeni"
  python3 -I -c 'import sys, zipfile; zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])' "$zip" "$dir.yeni"
  mv "$dir.yeni" "$dir"
  python3 -m compileall -q "$dir"
fi
[ "$zip" = yedek/yt-dlp-zip ] || cp -p "$zip" yedek/yt-dlp-zip
[ "$(python3 "$dir/__main__.py" --version)" = "$version" ]
printf '#!/bin/sh\nexec python3 %s/__main__.py "$@"\n' "$dir" > bin/yt-dlp.yeni
chmod 755 bin/yt-dlp.yeni
mv bin/yt-dlp.yeni bin/yt-dlp
echo "yt-dlp $(bin/yt-dlp --version) hazır"
