"""emojiler/ klasörünü bir TEBHOS sunucusuna yükler ve emojis.json'ı doldurur.
Kullanım: python3 emoji-yukle.py            -> botun sunucularını listeler
          python3 emoji-yukle.py SUNUCU_ID  -> eksik emojileri yükler
"""
import base64, json, pathlib, sys, urllib.error, urllib.request

ROOT = pathlib.Path("/opt/tebhos-muzik")
TOKEN = next(l.split("=", 1)[1].strip() for l in (ROOT / ".env").read_text().splitlines() if l.startswith("TEBHOS_BOT_TOKEN="))


def call(path, body=None):
    data = json.dumps(body).encode() if body else None
    headers = {"Authorization": "Bot " + TOKEN, "User-Agent": "tebhos-muzik", "Content-Type": "application/json"}
    try:
        with urllib.request.urlopen(urllib.request.Request("https://api.tebhos.com/v1" + path, data, headers), timeout=40) as r:
            return json.load(r)
    except urllib.error.HTTPError as e:
        sys.exit(f"{path}: {e.code} {e.read().decode()[:300]}")


if len(sys.argv) < 2:
    for g in call("/users/@me/guilds"):
        p = int(g.get("permissions") or 0)
        names = [e["name"] for e in call(f"/guilds/{g['id']}/emojis")]
        print(g["id"], g["name"], "| emoji ekleyebilir:", bool(p & (1 << 3 | 1 << 43)), "| emojiler:", len(names), names[:30])
    sys.exit()

guild = sys.argv[1]
existing = {e["name"]: e for e in call(f"/guilds/{guild}/emojis")}
files = {"muzik_" + f.stem: f for f in sorted((ROOT / "emojiler").iterdir())}
missing = [{"name": n, "image": base64.b64encode(f.read_bytes()).decode()} for n, f in files.items() if n not in existing]
if missing:
    result = call(f"/guilds/{guild}/emojis/bulk", {"emojis": missing})
    print("yüklenen:", len(result.get("success", [])), "olmayan:", result.get("failed"))
    existing = {e["name"]: e for e in call(f"/guilds/{guild}/emojis")}
codes = {n.removeprefix("muzik_"): f"<{'a' if existing[n].get('animated') else ''}:{n}:{existing[n]['id']}>" for n in files if n in existing}
(ROOT / "emojis.json").write_text(json.dumps(codes, indent=2) + "\n")
print(json.dumps(codes, indent=1))
