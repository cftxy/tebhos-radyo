//! Bir ses bağlantısı = bir oturum. Her oturum kendi görevinde çalışır, durumu kimseyle paylaşmaz.

use std::time::Duration;

use common::{
    ApiError, ConnectRequest, ErrorKind, LoopMode, PlayerCommand, PlayerEvent, PlayerEventKind, PlayerState, Sound,
};
use livekit::{
    e2ee::{E2eeOptions, EncryptionType, key_provider::{KeyProvider, KeyProviderOptions}},
    options::{AudioEncoding, TrackPublishOptions},
    prelude::*,
    webrtc::{
        audio_frame::AudioFrame,
        audio_source::{AudioSourceOptions, RtcAudioSource, native::NativeAudioSource},
    },
};
use tokio::{
    sync::{broadcast, mpsc, oneshot},
    time::{Instant, MissedTickBehavior, interval, timeout},
};

use crate::{
    duck::Duck,
    effects::Effects,
    pipeline::{CHANNELS, Chunk, Pipeline, SAMPLE_RATE, SAMPLES_PER_CHANNEL, Source},
    queue::{Ended, Queue},
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const IDLE_AFTER: Duration = Duration::from_secs(300);
/// Parçanın bitmesine bu kadar kala sıradaki hazırlanır.
const PRELOAD_SECS: u64 = 15;
const FRAMES_PER_SEC: u64 = 100;
const ANNOUNCE_AFTER: u64 = 3 * FRAMES_PER_SEC;

pub enum Message {
    Command(PlayerCommand, oneshot::Sender<Result<PlayerState, ApiError>>),
    /// Kanal veya bölge değişti; kuyruk korunur, yalnızca bağlantı yenilenir.
    Reconnect(ConnectRequest, Connection),
}

pub struct Connection {
    room: Room,
    events: mpsc::UnboundedReceiver<RoomEvent>,
    output: NativeAudioSource,
}

impl Connection {
    pub async fn open(req: &ConnectRequest) -> Result<Self, ApiError> {
        let mut options = RoomOptions::default();
        // Kısma kapalıyken bot kimseyi dinlemez; gelen sesi almak boşuna trafik olur.
        options.auto_subscribe = false;
        if let Some(key) = &req.e2ee_key {
            options.encryption = Some(E2eeOptions {
                encryption_type: EncryptionType::Gcm,
                key_provider: KeyProvider::with_shared_key(KeyProviderOptions::default(), key.clone().into_bytes()),
            });
        }
        let (room, events) = timeout(CONNECT_TIMEOUT, Room::connect(&req.endpoint, &req.token, options))
            .await
            .map_err(|_| ApiError::new(ErrorKind::Timeout, "LiveKit bağlantısı uzadı"))?
            .map_err(|e| ApiError::internal(format!("LiveKit: {e}")))?;
        // Yankı ve gürültü önleme konuşma içindir, müziği bozar.
        let output = NativeAudioSource::new(AudioSourceOptions::default(), SAMPLE_RATE, CHANNELS, 200);
        let track = LocalAudioTrack::create_audio_track("music", RtcAudioSource::Native(output.clone()));
        let publish = TrackPublishOptions {
            source: TrackSource::Microphone,
            audio_encoding: Some(AudioEncoding { max_bitrate: 96_000 }),
            dtx: false,
            red: false,
            ..Default::default()
        };
        timeout(CONNECT_TIMEOUT, room.local_participant().publish_track(LocalTrack::Audio(track), publish))
            .await
            .map_err(|_| ApiError::new(ErrorKind::Timeout, "ses yayını başlamadı"))?
            .map_err(|e| ApiError::internal(format!("ses yayınlanamadı: {e}")))?;
        let connection = Self { room, events, output };
        if req.duck {
            connection.listen(true);
        }
        Ok(connection)
    }

    /// LiveKit, konuşan bilgisini yalnızca sesine abone olunan kişiler için gönderir.
    fn listen(&self, on: bool) {
        for person in self.room.remote_participants().into_values() {
            for publication in person.track_publications().into_values() {
                if publication.kind() == TrackKind::Audio {
                    publication.set_subscribed(on);
                }
            }
        }
    }
}

pub struct Session {
    id: String,
    info: ConnectRequest,
    connection: Connection,
    source: Source,
    events: broadcast::Sender<PlayerEvent>,
    queue: Queue,
    playing: Option<Pipeline>,
    /// Sıradaki parçanın adresi ve hazır hattı.
    preload: Option<(String, Pipeline)>,
    /// Resolver'a önceden haber verilen sıradaki parça.
    announced: Option<String>,
    frames: u64,
    paused: bool,
    volume: u8,
    duck: Duck,
    effects: Effects,
    last_active: Instant,
}

impl Session {
    pub fn new(
        id: String,
        info: ConnectRequest,
        connection: Connection,
        source: Source,
        events: broadcast::Sender<PlayerEvent>,
    ) -> Self {
        let volume = info.volume.min(100);
        let duck = Duck::new(info.duck);
        Self {
            id, info, connection, source, events, volume, duck,
            effects: Effects::new(),
            queue: Queue::default(),
            playing: None,
            preload: None,
            announced: None,
            frames: 0,
            paused: false,
            last_active: Instant::now(),
        }
    }

    pub async fn run(mut self, mut inbox: mpsc::Receiver<Message>) {
        let mut idle_check = interval(Duration::from_secs(30));
        idle_check.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let audible = self.playing.is_some() && !self.paused;
            tokio::select! {
                // Komutlar sesten önce gelir, yoksa "atla" gecikir.
                biased;
                message = inbox.recv() => match message {
                    Some(Message::Command(command, reply)) => {
                        reply.send(self.handle(command)).ok();
                    }
                    Some(Message::Reconnect(info, connection)) => {
                        let old = std::mem::replace(&mut self.connection, connection);
                        self.duck.enabled = info.duck;
                        self.duck.speaking = false;
                        self.info = info;
                        old.room.close().await.ok();
                    }
                    None => break,
                },
                event = self.connection.events.recv() => {
                    match event {
                        None | Some(RoomEvent::Disconnected { .. }) => {
                            tracing::info!("oturum {} koptu", self.id);
                            self.emit(PlayerEventKind::Disconnected);
                            break;
                        }
                        Some(event) => self.on_room_event(event),
                    }
                }
                _ = idle_check.tick() => {
                    if audible {
                        self.last_active = Instant::now();
                    } else if self.last_active.elapsed() >= IDLE_AFTER {
                        self.last_active = Instant::now();
                        self.emit(PlayerEventKind::Idle);
                    }
                }
                chunk = next_chunk(&mut self.playing), if audible => self.on_chunk(chunk).await,
            }
        }
        self.connection.room.close().await.ok();
    }

    fn on_room_event(&mut self, event: RoomEvent) {
        if !self.duck.enabled {
            return;
        }
        match event {
            RoomEvent::TrackPublished { publication, .. } if publication.kind() == TrackKind::Audio => {
                publication.set_subscribed(true);
            }
            RoomEvent::ActiveSpeakersChanged { speakers } => {
                // Tek kişi varsa konuşacağı kimse yoktur, müzik kısılmaz.
                let company = self.connection.room.remote_participants().len() >= 2;
                self.duck.speaking = company && speakers.iter().any(|p| matches!(p, Participant::Remote(_)));
            }
            RoomEvent::ParticipantDisconnected(_) => self.duck.speaking = false,
            _ => {}
        }
    }

    async fn on_chunk(&mut self, chunk: Chunk) {
        match chunk {
            Chunk::Frame(pcm) => {
                for mut pcm in self.effects.apply(pcm) {
                    let gain = i32::from(self.volume) * self.duck.step() / 100;
                    if gain != 1000 {
                        pcm.iter_mut().for_each(|s| *s = (i32::from(*s) * gain / 1000) as i16);
                    }
                    let frame = AudioFrame {
                        data: pcm.into(),
                        sample_rate: SAMPLE_RATE,
                        num_channels: CHANNELS,
                        samples_per_channel: SAMPLES_PER_CHANNEL,
                    };
                    // Tampon doluyken bekler; çalma hızını bu belirler.
                    if let Err(e) = self.connection.output.capture_frame(&frame).await {
                        tracing::warn!("ses karesi verilemedi: {e}");
                    }
                }
                // Efektsiz sesin karesi sayılır; konum hız değişse de şaşmaz.
                self.frames += 1;
                self.maybe_announce();
                self.maybe_preload();
            }
            Chunk::End(Ok(())) => self.next(Ended::Finished),
            Chunk::End(Err(error)) => {
                tracing::warn!("parça çalınamadı: {error}");
                if let Some(track) = self.queue.current.clone() {
                    self.emit(PlayerEventKind::TrackFailed { track, error: error.kind });
                }
                self.next(Ended::Failed);
            }
        }
    }

    /// Sıradakinin ses adresi erkenden bulunur; "atla" denince beklenmez.
    /// Art arda atlarken boşuna istek gitmesin diye parça birkaç saniye çalmadan sorulmaz.
    fn maybe_announce(&mut self) {
        if self.frames < ANNOUNCE_AFTER || !self.frames.is_multiple_of(FRAMES_PER_SEC) {
            return;
        }
        let Some(next) = self.queue.upcoming.front() else { return };
        if self.announced.as_ref() != Some(&next.url) {
            self.announced = Some(next.url.clone());
            self.source.prepare(&next.url);
        }
    }

    fn maybe_preload(&mut self) {
        if self.preload.is_some() || matches!(self.queue.loop_mode, LoopMode::Track | LoopMode::Once) {
            return;
        }
        let Some(total) = self.queue.current.as_ref().and_then(|t| t.duration_secs) else { return };
        if self.frames / FRAMES_PER_SEC + PRELOAD_SECS < total {
            return;
        }
        if let Some(next) = self.queue.upcoming.front() {
            let url = next.url.clone();
            self.preload = Some((url.clone(), Pipeline::start(self.source.clone(), url, 0)));
        }
    }

    fn next(&mut self, ended: Ended) {
        let last = self.queue.current.clone();
        self.queue.advance(ended);
        self.start_current();
        if last.is_some() && self.queue.current.is_none() {
            self.emit(PlayerEventKind::QueueEnded { last });
        }
    }

    fn start_current(&mut self) {
        self.frames = 0;
        self.paused = false;
        self.last_active = Instant::now();
        let preload = self.preload.take();
        self.playing = self.queue.current.as_ref().map(|track| match preload {
            Some((url, pipeline)) if url == track.url => pipeline,
            _ => Pipeline::start(self.source.clone(), track.url.clone(), 0),
        });
        if let Some(track) = self.queue.current.clone() {
            self.emit(PlayerEventKind::TrackStarted { track });
        }
    }

    /// Durdurulan parçayı kaldığı saniyeden başlatır. Süresi bilinmeyen parça baştan başlar.
    fn resume_stopped(&mut self) -> Option<()> {
        let position = self.queue.restore()?;
        let track = self.queue.current.as_ref()?;
        let secs = if track.duration_secs.is_some_and(|total| position < total) { position } else { 0 };
        self.playing = Some(Pipeline::start(self.source.clone(), track.url.clone(), secs));
        self.frames = secs * FRAMES_PER_SEC;
        self.last_active = Instant::now();
        Some(())
    }

    fn handle(&mut self, command: PlayerCommand) -> Result<PlayerState, ApiError> {
        let bad = |detail: &str| ApiError::new(ErrorKind::BadRequest, detail);
        match command {
            PlayerCommand::Enqueue(tracks) => {
                if self.queue.push(tracks) == 0 {
                    return Err(ApiError::new(ErrorKind::QueueFull, "yer yok"));
                }
                if self.queue.current.is_none() {
                    self.next(Ended::Finished);
                }
            }
            PlayerCommand::EnqueueRest(tracks) => {
                self.queue.push_rest(tracks);
                if self.queue.current.is_none() {
                    self.next(Ended::Finished);
                }
            }
            PlayerCommand::Pause => {
                self.paused = self.playing.is_some();
                self.last_active = Instant::now();
            }
            PlayerCommand::Resume => {
                if self.queue.current.is_none() {
                    self.resume_stopped().ok_or_else(|| bad("devam edecek parça yok"))?;
                }
                self.paused = false;
            }
            PlayerCommand::Skip => {
                self.connection.output.clear_buffer();
                self.next(Ended::Skipped);
            }
            PlayerCommand::SkipTo(position) => {
                if !self.queue.drop_before(position) {
                    return Err(bad("bu sırada parça yok"));
                }
                self.connection.output.clear_buffer();
                self.next(Ended::Skipped);
            }
            PlayerCommand::Previous => {
                if !self.queue.back() {
                    return Err(bad("önceki parça yok"));
                }
                self.connection.output.clear_buffer();
                self.start_current();
            }
            PlayerCommand::Stop => {
                self.queue.stop(self.frames / FRAMES_PER_SEC);
                self.preload = None;
                self.connection.output.clear_buffer();
                self.start_current();
            }
            PlayerCommand::Clear => {
                self.queue.clear();
                self.preload = None;
            }
            PlayerCommand::Shuffle => self.queue.shuffle(),
            PlayerCommand::Remove(position) => {
                self.queue.remove(position).ok_or_else(|| bad("bu sırada parça yok"))?;
            }
            PlayerCommand::Move(from, to) => {
                if !self.queue.relocate(from, to) {
                    return Err(bad("bu sırada parça yok"));
                }
            }
            PlayerCommand::Duck(on) => {
                self.duck.enabled = on;
                self.duck.speaking = false;
                self.connection.listen(on);
            }
            PlayerCommand::Volume(volume) => self.volume = volume.min(100),
            PlayerCommand::Sound(sound) => self.effects.sound = Sound { bass: sound.bass.min(Sound::MAX_BASS), ..sound },
            PlayerCommand::Loop(mode) => self.queue.loop_mode = mode,
            PlayerCommand::Seek(secs) => {
                let track = self.queue.current.as_ref().ok_or_else(|| bad("çalan parça yok"))?;
                if track.duration_secs.is_none_or(|total| secs >= total) {
                    return Err(bad("süre parçanın dışında"));
                }
                self.playing = Some(Pipeline::start(self.source.clone(), track.url.clone(), secs));
                self.connection.output.clear_buffer();
                self.frames = secs * FRAMES_PER_SEC;
            }
            PlayerCommand::State => {}
        }
        Ok(PlayerState {
            current: self.queue.current.clone(),
            position_secs: self.frames / FRAMES_PER_SEC,
            paused: self.paused,
            volume: self.volume,
            loop_mode: self.queue.loop_mode,
            queue: self.queue.upcoming.iter().cloned().collect(),
            sound: self.effects.sound,
        })
    }

    fn emit(&self, kind: PlayerEventKind) {
        // Dinleyen yoksa (bot yeniden başlıyorsa) olay düşer, çalma etkilenmez.
        self.events
            .send(PlayerEvent {
                connection_id: self.id.clone(),
                guild_id: self.info.guild_id.clone(),
                text_channel_id: self.info.text_channel_id.clone(),
                kind,
            })
            .ok();
    }
}

async fn next_chunk(playing: &mut Option<Pipeline>) -> Chunk {
    match playing {
        Some(pipeline) => pipeline.next().await,
        None => std::future::pending().await,
    }
}
