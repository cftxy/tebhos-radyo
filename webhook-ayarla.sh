#!/bin/bash
# Güncelleme kanalının webhook bağlantısını sorar, .env'e yazar ve servisi yeniden başlatır.
cd "$(dirname "$0")" || exit 1
env=${ENV_FILE:-.env}
read -rsp "Webhook bağlantısını yapıştır ve Enter'a bas (ekranda görünmez): " link
echo
link=$(printf %s "$link" | tr -d '[:space:]')
if ! [[ $link =~ ^https://([a-z0-9-]+\.)*tebhos\.com/[a-z0-9/]*webhooks/[0-9]+/[A-Za-z0-9_-]+$ ]]; then
  echo "Bu bir TEBHOS webhook bağlantısı değil ya da iki kez yapıştırıldı. Hiçbir şey değişmedi."
  exit 1
fi
umask 077
{ grep -v '^UPDATES_WEBHOOK_URL=' "$env"; echo "UPDATES_WEBHOOK_URL=$link"; } > "$env.yeni" && mv "$env.yeni" "$env" || exit 1
echo "Kaydedildi."
[ -n "$ENV_FILE" ] && exit 0
pm2 restart muzik-announcer > /dev/null && sleep 6
tail -n 4 /root/.pm2/logs/muzik-announcer-out.log
