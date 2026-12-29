//! Gateway olaylarından tutulan küçük bellek: sunucu sahibi, rol yetkileri ve kim hangi ses kanalında.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

const ADMINISTRATOR: u64 = 1 << 3;
const MANAGE_GUILD: u64 = 1 << 5;

#[derive(Default)]
struct Guild {
    owner: String,
    roles: HashMap<String, u64>,
    /// connection_id -> (kullanıcı, kanal)
    voice: HashMap<String, (String, String)>,
    /// Müziği duymayan bağlantılar: sesi kapalı olanlar ve botlar.
    deaf: HashSet<String>,
}

#[derive(Default)]
pub struct Cache {
    guilds: HashMap<String, Guild>,
    /// Botun üye olduğu bütün sunucular; geçici olarak erişilemeyenler de sayılır.
    joined: HashSet<String>,
    /// Durum yazısı yenilenmeli: oturum açıldı ya da sunucu sayısı değişti.
    status_stale: bool,
    pub bot_id: String,
    pub bot_name: String,
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

impl Cache {
    /// Durum yazısı eskidiyse yenisini verir, değilse `None`.
    pub fn take_status(&mut self) -> Option<String> {
        std::mem::take(&mut self.status_stale).then(|| format!("{} sunucuda", self.joined.len()))
    }

    pub fn apply(&mut self, name: &str, d: &Value) {
        let guild_id = text(&d["guild_id"]);
        match name {
            "READY" => {
                self.guilds.clear();
                self.joined = d["guilds"].as_array().into_iter().flatten().map(|g| text(&g["id"])).collect();
                self.status_stale = true;
                self.bot_id = text(&d["user"]["id"]);
                self.bot_name = d["user"]["global_name"].as_str().unwrap_or(d["user"]["username"].as_str().unwrap_or("Müzik")).to_owned();
            }
            "GUILD_CREATE" if d["unavailable"] != true => {
                let mut guild = Guild { owner: text(&d["properties"]["owner_id"]), ..Default::default() };
                d["roles"].as_array().into_iter().flatten().for_each(|r| guild.set_role(r));
                d["voice_states"].as_array().into_iter().flatten().for_each(|v| guild.set_voice(v));
                self.guilds.insert(text(&d["id"]), guild);
                self.status_stale |= self.joined.insert(text(&d["id"]));
            }
            "GUILD_DELETE" => {
                self.guilds.remove(&text(&d["id"]));
                // Kesintide de bu olay gelir; bot sunucudan çıkmış sayılmaz.
                if d["unavailable"] != true {
                    self.status_stale |= self.joined.remove(&text(&d["id"]));
                }
            }
            _ => {
                let Some(guild) = self.guilds.get_mut(&guild_id) else { return };
                match name {
                    "GUILD_UPDATE" => {
                        if let Some(owner) = d["owner_id"].as_str() {
                            guild.owner = owner.to_owned();
                        }
                    }
                    "GUILD_ROLE_CREATE" | "GUILD_ROLE_UPDATE" => guild.set_role(&d["role"]),
                    "GUILD_ROLE_UPDATE_BULK" => d["roles"].as_array().into_iter().flatten().for_each(|r| guild.set_role(r)),
                    "GUILD_ROLE_DELETE" => {
                        guild.roles.remove(&text(&d["role_id"]));
                    }
                    "VOICE_STATE_UPDATE" => guild.set_voice(d),
                    _ => {}
                }
            }
        }
    }

    pub fn voice_channel_of(&self, guild: &str, user: &str) -> Option<String> {
        self.guilds.get(guild)?.voice.values().find(|(u, _)| u == user).map(|(_, channel)| channel.clone())
    }

    /// Bot dışında kanalda kaç kişi var.
    pub fn listeners(&self, guild: &str, channel: &str) -> usize {
        let Some(guild) = self.guilds.get(guild) else { return 0 };
        let users: HashSet<_> =
            guild.voice.values().filter(|(u, c)| c == channel && *u != self.bot_id).map(|(u, _)| u).collect();
        users.len()
    }

    /// Kanalda müziği duyanlar.
    pub fn hearing(&self, guild: &str, channel: &str) -> Vec<String> {
        let Some(guild) = self.guilds.get(guild) else { return Vec::new() };
        let hears = |(connection, (user, c)): (&String, &(String, String))| {
            (c == channel && *user != self.bot_id && !guild.deaf.contains(connection)).then(|| user.clone())
        };
        guild.voice.iter().filter_map(hears).collect::<HashSet<_>>().into_iter().collect()
    }

    pub fn can_manage(&self, guild_id: &str, user: &str, roles: &[String]) -> bool {
        let Some(guild) = self.guilds.get(guild_id) else { return false };
        // @everyone rolünün ID'si sunucunun ID'sidir.
        let everyone = guild.roles.get(guild_id).copied().unwrap_or(0);
        let all = roles.iter().filter_map(|r| guild.roles.get(r)).fold(everyone, |acc, p| acc | p);
        guild.owner == user || all & (ADMINISTRATOR | MANAGE_GUILD) != 0
    }

    pub fn has_role(&self, guild: &str, role: &str) -> bool {
        self.guilds.get(guild).is_some_and(|g| g.roles.contains_key(role))
    }
}

impl Guild {
    fn set_role(&mut self, role: &Value) {
        let permissions = role["permissions"].as_str().and_then(|p| p.parse().ok()).unwrap_or(0);
        self.roles.insert(text(&role["id"]), permissions);
    }

    fn set_voice(&mut self, state: &Value) {
        let connection = text(&state["connection_id"]);
        let deaf = state["self_deaf"] == true || state["deaf"] == true || state["member"]["user"]["bot"] == true;
        if deaf && !state["channel_id"].is_null() {
            self.deaf.insert(connection.clone());
        } else {
            self.deaf.remove(&connection);
        }
        match state["channel_id"].as_str() {
            Some(channel) => {
                self.voice.insert(connection, (text(&state["user_id"]), channel.to_owned()));
            }
            None => {
                self.voice.remove(&connection);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cache() -> Cache {
        let mut c = Cache { bot_id: "bot".into(), ..Default::default() };
        c.apply("GUILD_CREATE", &json!({"id": "1", "properties": {"owner_id": "sahip"},
            "roles": [{"id": "1", "permissions": "0"}, {"id": "2", "permissions": "32"}],
            "voice_states": [{"connection_id": "a", "user_id": "u", "channel_id": "ses"},
                             {"connection_id": "b", "user_id": "bot", "channel_id": "ses"}]}));
        c
    }

    #[test]
    fn permissions_come_from_owner_or_roles() {
        let c = cache();
        assert!(c.can_manage("1", "sahip", &[]));
        assert!(c.can_manage("1", "u", &["2".into()]));
        assert!(!c.can_manage("1", "u", &[]));
        assert!(!c.can_manage("yok", "sahip", &[]));
    }

    #[test]
    fn status_counts_joined_guilds() {
        let mut c = Cache::default();
        assert_eq!(c.take_status(), None);
        c.apply("READY", &json!({"user": {"id": "bot"}, "guilds": [{"id": "1", "unavailable": true}, {"id": "2", "unavailable": true}]}));
        assert_eq!(c.take_status().as_deref(), Some("2 sunucuda"));
        c.apply("GUILD_CREATE", &json!({"id": "1"}));
        c.apply("GUILD_DELETE", &json!({"id": "2", "unavailable": true}));
        assert_eq!(c.take_status(), None);
        c.apply("GUILD_CREATE", &json!({"id": "3"}));
        assert_eq!(c.take_status().as_deref(), Some("3 sunucuda"));
        c.apply("GUILD_DELETE", &json!({"id": "3"}));
        assert_eq!(c.take_status().as_deref(), Some("2 sunucuda"));
    }

    #[test]
    fn voice_follows_joins_and_leaves() {
        let mut c = cache();
        assert_eq!(c.listeners("1", "ses"), 1);
        assert_eq!(c.voice_channel_of("1", "u").as_deref(), Some("ses"));
        assert_eq!(c.hearing("1", "ses"), ["u"]);
        c.apply("VOICE_STATE_UPDATE", &json!({"guild_id": "1", "connection_id": "a", "user_id": "u", "channel_id": "ses", "self_deaf": true}));
        assert!(c.hearing("1", "ses").is_empty() && c.listeners("1", "ses") == 1);
        c.apply("VOICE_STATE_UPDATE", &json!({"guild_id": "1", "connection_id": "a", "user_id": "u", "channel_id": null}));
        assert_eq!(c.listeners("1", "ses"), 0);
    }
}
