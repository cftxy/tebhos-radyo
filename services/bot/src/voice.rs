//! Ses kanalına giriş çıkış: Gateway'den izin alır, player'a teslim eder.
//! Kayıtlar kanala göre tutulur; böylece tek bot aynı sunucuda birden fazla kanalda çalabilir.

use std::{collections::HashMap, sync::Mutex, time::Duration};

use common::{ApiError, ConnectRequest, ErrorKind, PlayerCommand};
use serde_json::{Value, json};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};

use crate::services::Services;

#[derive(Clone, Debug)]
pub struct Active {
    pub connection_id: String,
    pub guild_id: String,
    pub channel_id: String,
    pub text_channel_id: String,
    pub volume: u8,
    pub duck: bool,
}

type Waiter = oneshot::Sender<Result<Value, String>>;

pub struct Voice {
    gateway: mpsc::Sender<Value>,
    services: Services,
    /// Ses kanalı -> bağlantı
    active: Mutex<HashMap<String, Active>>,
    /// İzin bekleyen ses kanalları
    waiting: Mutex<HashMap<String, Waiter>>,
}

impl Voice {
    pub fn new(gateway: mpsc::Sender<Value>, services: Services) -> Self {
        Self { gateway, services, active: Mutex::default(), waiting: Mutex::default() }
    }

    pub fn get(&self, channel: &str) -> Option<Active> {
        self.active.lock().unwrap().get(channel).cloned()
    }

    pub fn by_connection(&self, id: &str) -> Option<Active> {
        self.active.lock().unwrap().values().find(|a| a.connection_id == id).cloned()
    }

    pub fn all(&self) -> Vec<Active> {
        self.active.lock().unwrap().values().cloned().collect()
    }

    pub async fn join(&self, guild: &str, channel: &str, text_channel: &str, volume: u8, duck: bool) -> Result<Active, ApiError> {
        if let Some(active) = self.get(channel) {
            return Ok(active);
        }
        let (tx, rx) = oneshot::channel();
        {
            let mut waiting = self.waiting.lock().unwrap();
            if waiting.contains_key(channel) {
                return Err(ApiError::new(ErrorKind::Busy, "bu kanala zaten giriliyor"));
            }
            waiting.insert(channel.to_owned(), tx);
        }
        let result = self.request_grant(guild, channel, duck, rx).await;
        self.waiting.lock().unwrap().remove(channel);
        let grant = result?;

        let active = Active {
            connection_id: grant["connection_id"].as_str().unwrap_or_default().to_owned(),
            guild_id: guild.to_owned(),
            channel_id: channel.to_owned(),
            text_channel_id: text_channel.to_owned(),
            volume,
            duck,
        };
        if let Err(e) = self.hand_over(&active, &grant).await {
            self.send_leave(&active).await;
            return Err(e);
        }
        self.active.lock().unwrap().insert(channel.to_owned(), active.clone());
        Ok(active)
    }

    async fn request_grant(
        &self,
        guild: &str,
        channel: &str,
        duck: bool,
        rx: oneshot::Receiver<Result<Value, String>>,
    ) -> Result<Value, ApiError> {
        // Kısma açıkken bot konuşanları duymak zorundadır; bu yüzden sağır görünmez.
        let join = json!({"op": 4, "d": {"guild_id": guild, "channel_id": channel, "self_mute": false, "self_deaf": !duck}});
        self.gateway.send(join).await.map_err(ApiError::internal)?;
        match timeout(Duration::from_secs(10), rx).await {
            Ok(Ok(Ok(grant))) => Ok(grant),
            Ok(Ok(Err(code))) => Err(ApiError::internal(format!("ses kanalı reddetti: {code}"))),
            // TEBHOS çoğu reddi (izin yok, zaman aşımı cezası) sessizce geçer.
            _ => Err(ApiError::new(ErrorKind::Timeout, "ses izni gelmedi; Bağlan/Konuş yetkisi eksik olabilir")),
        }
    }

    async fn hand_over(&self, active: &Active, grant: &Value) -> Result<(), ApiError> {
        let field = |key: &str| grant[key].as_str().map(str::to_owned);
        let (Some(endpoint), Some(token)) = (field("endpoint"), field("token")) else {
            return Err(ApiError::internal("ses izninde endpoint/token yok (kanal P2P olabilir)"));
        };
        let request = ConnectRequest {
            endpoint,
            token,
            e2ee_key: field("e2ee_key"),
            guild_id: active.guild_id.clone(),
            voice_channel_id: active.channel_id.clone(),
            text_channel_id: active.text_channel_id.clone(),
            volume: active.volume,
            duck: active.duck,
        };
        self.services.connect(&active.connection_id, &request).await
    }

    /// VOICE_SERVER_UPDATE: ya beklediğimiz izin ya da taşınma/bölge değişimi.
    pub async fn on_grant(&self, grant: Value) {
        let channel = grant["channel_id"].as_str().unwrap_or_default().to_owned();
        let waiter = self.waiting.lock().unwrap().remove(&channel);
        if let Some(waiter) = waiter {
            waiter.send(Ok(grant)).ok();
            return;
        }
        let id = grant["connection_id"].as_str().unwrap_or_default();
        let Some(mut active) = self.all().into_iter().find(|a| a.connection_id == id) else { return };
        let old = std::mem::replace(&mut active.channel_id, channel.clone());
        match self.hand_over(&active, &grant).await {
            Ok(()) => {
                let mut map = self.active.lock().unwrap();
                map.remove(&old);
                map.insert(channel, active);
            }
            Err(e) => {
                tracing::warn!("taşınan bağlantı kurulamadı: {e}");
                self.leave(&old).await;
            }
        }
    }

    /// Opcode 12 hangi katılımın reddedildiğini söylemez; tek bekleyen varsa ona aittir.
    pub fn on_refused(&self, code: &str) {
        let mut waiting = self.waiting.lock().unwrap();
        if waiting.len() == 1 {
            for (_, waiter) in waiting.drain() {
                waiter.send(Err(code.to_owned())).ok();
            }
        }
    }

    /// Sunucudaki açık bağlantılarda konuşunca kısmayı açar ya da kapatır.
    pub async fn set_duck(&self, guild: &str, on: bool) {
        for active in self.all().into_iter().filter(|a| a.guild_id == guild) {
            if let Some(a) = self.active.lock().unwrap().get_mut(&active.channel_id) {
                a.duck = on;
            }
            let state = json!({"op": 4, "d": {
                "guild_id": guild, "channel_id": active.channel_id, "connection_id": active.connection_id,
                "self_mute": false, "self_deaf": !on}});
            self.gateway.send(state).await.ok();
            if let Err(e) = self.services.command(&active.connection_id, PlayerCommand::Duck(on)).await {
                tracing::warn!("kısma uygulanamadı: {e}");
            }
        }
    }

    /// Bot kanaldan atıldıysa ya da bağlantı koptuysa kaydı ve oturumu temizler.
    pub async fn on_gone(&self, connection_id: &str) {
        let removed = {
            let mut map = self.active.lock().unwrap();
            let channel = map.values().find(|a| a.connection_id == connection_id).map(|a| a.channel_id.clone());
            channel.and_then(|c| map.remove(&c))
        };
        if let Some(active) = removed {
            self.services.close(&active.connection_id).await;
        }
    }

    pub async fn leave(&self, channel: &str) -> bool {
        let Some(active) = self.active.lock().unwrap().remove(channel) else { return false };
        self.send_leave(&active).await;
        self.services.close(&active.connection_id).await;
        true
    }

    async fn send_leave(&self, active: &Active) {
        let leave = json!({"op": 4, "d": {
            "guild_id": active.guild_id, "channel_id": null, "connection_id": active.connection_id}});
        self.gateway.send(leave).await.ok();
    }

    /// Yeni Gateway oturumunda eski ses bağlantıları geçersizdir.
    pub async fn reset(&self) {
        self.active.lock().unwrap().clear();
        self.waiting.lock().unwrap().clear();
        self.services.close_all().await;
    }
}
