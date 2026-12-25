//! Desktop audio: microphone -> Opus -> server, and server -> one Opus decoder per speaker ->
//! mixer -> speakers. Devices and volumes change while running, without reconnecting.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use opus::{Application, Bitrate, Channels, Decoder, Encoder};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::{OutgoingAudio, Session, VoicePacket};

const RATE: u32 = 48_000;
/// 20 ms at 48 kHz: the packet size Mumble clients use.
const FRAME: usize = 960;
/// Mumble counts sequence numbers in 10 ms frames.
const FRAMES_PER_PACKET: u8 = 2;
/// Largest Opus frame (120 ms).
const MAX_DECODED: usize = 5760;
/// Audio queued per speaker above this is dropped, so delay cannot grow without limit.
const MAX_QUEUE: usize = RATE as usize / 5;
/// Volume sliders go from 0 to 200 %.
const MAX_GAIN: f32 = 2.0;
/// RNNoise works on 10 ms blocks; one Opus packet holds two.
const RNNOISE_FRAME: usize = nnnoiseless::FRAME_SIZE;
/// RNNoise expects samples on the 16-bit integer scale.
const I16_SCALE: f32 = 32768.0;
/// Default speech probability (RNNoise) above which a block counts as speech.
const VOICE_PROB: f32 = 0.6;
/// Mixer queue of the microphone test, outside the range of Mumble sessions we hear.
const LOOPBACK: u32 = u32::MAX;
/// Voice activation keeps sending this many 20 ms packets after the last speech, so word
/// endings are not cut (300 ms).
const HANGOVER: u8 = 15;
/// Jitter buffer: a speaker starts to play when 60 ms of audio is queued, or 60 ms after their
/// first sample (so a short word still plays). Packets that arrive late then do not cut the voice.
const JITTER: usize = RATE as usize / 1000 * 60;
type Mixer = Arc<Mutex<HashMap<u32, Speaker>>>;

/// Queued audio of one speaker.
#[derive(Default)]
struct Speaker {
    samples: VecDeque<f32>,
    playing: bool,
    /// Output samples waited since the first queued sample, while not playing.
    waited: usize,
}

impl Speaker {
    /// Adds decoded audio; above [`MAX_QUEUE`] the oldest audio is dropped, so delay cannot grow.
    fn push(&mut self, pcm: &[f32]) {
        self.samples.extend(pcm);
        let excess = self.samples.len().saturating_sub(MAX_QUEUE);
        self.samples.drain(..excess);
    }

    /// Next sample to play, or `None` while the buffer fills or after the speaker stops.
    fn pop(&mut self) -> Option<f32> {
        if !self.playing {
            if self.samples.is_empty() {
                return None;
            }
            if self.samples.len() < JITTER && self.waited < JITTER {
                self.waited += 1;
                return None;
            }
            self.playing = true;
        }
        let sample = self.samples.pop_front();
        if sample.is_none() {
            // Out of audio: fill the buffer again before the next sample.
            self.playing = false;
            self.waited = 0;
        }
        sample
    }
}
type UserGains = Arc<Mutex<HashMap<u32, f32>>>;

/// What the user picks in the audio panel. `None` devices follow the system default.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioSettings {
    #[serde(default)]
    pub input: Option<String>,
    #[serde(default)]
    pub output: Option<String>,
    #[serde(default = "unity")]
    pub input_gain: f32,
    #[serde(default = "unity")]
    pub output_gain: f32,
    /// RNNoise on the microphone (keyboard, fans, background).
    #[serde(default = "yes")]
    pub noise_suppression: bool,
    /// Send while speech is detected, without holding the talk key.
    #[serde(default)]
    pub voice_activation: bool,
    /// Speech probability that opens voice activation: higher needs clearer speech.
    #[serde(default = "voice_prob")]
    pub voice_threshold: f32,
    /// Volume of each speaker by session; a missing session plays at 1.0.
    #[serde(default)]
    pub user_gains: HashMap<u32, f32>,
}

fn unity() -> f32 {
    1.0
}

fn yes() -> bool {
    true
}

fn voice_prob() -> f32 {
    VOICE_PROB
}

/// Untrusted UI value: keep the threshold where voice activation can still open and close.
fn threshold(value: f32) -> f32 {
    if value.is_finite() { value.clamp(0.1, 0.99) } else { VOICE_PROB }
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            input: None,
            output: None,
            input_gain: 1.0,
            output_gain: 1.0,
            noise_suppression: true,
            voice_activation: false,
            voice_threshold: VOICE_PROB,
            user_gains: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Devices {
    pub inputs: Vec<DeviceInfo>,
    pub outputs: Vec<DeviceInfo>,
}

/// Microphones and speakers the user can choose from.
pub fn devices() -> Devices {
    let host = host();
    let list = |devices: Result<Vec<cpal::Device>, cpal::Error>| -> Vec<DeviceInfo> {
        devices
            .unwrap_or_default()
            .into_iter()
            .filter_map(|d| Some(DeviceInfo { id: d.id().ok()?.to_string(), name: d.to_string() }))
            // A "monitor" source records what the speakers play; it is not a microphone.
            .filter(|d| !d.id.ends_with(".monitor"))
            .collect()
    };
    Devices {
        inputs: list(host.input_devices().map(Iterator::collect)),
        outputs: list(host.output_devices().map(Iterator::collect)),
    }
}

fn host() -> cpal::Host {
    // PulseAudio (also served by PipeWire) names devices clearly; ALSA lists raw plugins.
    #[cfg(target_os = "linux")]
    if let Ok(host) = cpal::host_from_id(cpal::HostId::PulseAudio) {
        return host;
    }
    cpal::default_host()
}

/// Running audio. Dropping it stops the microphone and the speakers.
pub struct Audio {
    flags: Arc<Flags>,
    input_gain: Arc<AtomicU32>,
    output_gain: Arc<AtomicU32>,
    /// Microphone peak after the volume since the last [`Audio::mic_level`] call, 0.0 to 1.0.
    level: Arc<AtomicU32>,
    user_gains: UserGains,
    current: Mutex<AudioSettings>,
    control: mpsc::Sender<Switch>,
}

/// Switches the UI flips and the encoder thread reads for every packet.
#[derive(Default)]
struct Flags {
    /// Push-to-talk key held.
    talking: AtomicBool,
    noise_suppression: AtomicBool,
    voice_activation: AtomicBool,
    /// Voice activation currently sends (for the UI).
    voice_detected: AtomicBool,
    /// Speech probability threshold, as f32 bits.
    threshold: AtomicU32,
    /// Microphone test: the voice goes to our own speakers, not to the server.
    testing: AtomicBool,
}

/// Rebuilds one stream on another device; the reply says whether it worked.
enum Switch {
    Input(Option<String>, mpsc::Sender<Result<(), String>>),
    Output(Option<String>, mpsc::Sender<Result<(), String>>),
}

impl Audio {
    pub fn start(
        session: Session,
        voice: UnboundedReceiver<VoicePacket>,
        settings: &AudioSettings,
    ) -> Result<Self, String> {
        let flags = Arc::new(Flags::default());
        flags.noise_suppression.store(settings.noise_suppression, Ordering::Relaxed);
        flags.voice_activation.store(settings.voice_activation, Ordering::Relaxed);
        flags.threshold.store(threshold(settings.voice_threshold).to_bits(), Ordering::Relaxed);
        let input_gain = Arc::new(AtomicU32::new(gain(settings.input_gain).to_bits()));
        let output_gain = Arc::new(AtomicU32::new(gain(settings.output_gain).to_bits()));
        let level = Arc::new(AtomicU32::new(0));
        let user_gains = UserGains::new(Mutex::new(clamp_all(&settings.user_gains)));
        let mixer = Mixer::default();
        let (mic_tx, mic_rx) = mpsc::channel();
        let (control, control_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();

        let streams = Streams {
            host: host(),
            mic: mic_tx,
            mixer: Arc::clone(&mixer),
            input_gain: Arc::clone(&input_gain),
            output_gain: Arc::clone(&output_gain),
            level: Arc::clone(&level),
        };
        let (input, output) = (settings.input.clone(), settings.output.clone());
        // cpal streams are not Send: build them and keep them on one thread.
        std::thread::spawn(move || {
            // A saved device that is gone falls back to the system default.
            let opened = streams
                .input(input.as_deref())
                .or_else(|_| streams.input(None))
                .and_then(|i| Ok((i, streams.output(output.as_deref()).or_else(|_| streams.output(None))?)));
            let (mut input, mut output) = match opened {
                Ok(pair) => pair,
                Err(err) => {
                    let _ = ready_tx.send(Err(err));
                    return;
                }
            };
            let _ = ready_tx.send(Ok(()));
            // Ends when `Audio` is dropped; the old streams stop with this thread.
            for switch in control_rx {
                match switch {
                    Switch::Input(id, reply) => {
                        let _ = reply.send(streams.input(id.as_deref()).map(|s| input = s));
                    }
                    Switch::Output(id, reply) => {
                        let _ = reply.send(streams.output(id.as_deref()).map(|s| output = s));
                    }
                }
            }
            drop((input, output));
        });
        ready_rx.recv().map_err(|e| e.to_string())??;

        let (encoder_flags, loopback) = (Arc::clone(&flags), Arc::clone(&mixer));
        std::thread::spawn(move || encode_loop(&session, &mic_rx, &encoder_flags, &loopback));
        let decoder_gains = Arc::clone(&user_gains);
        std::thread::spawn(move || decode_loop(voice, &mixer, &decoder_gains));
        Ok(Self {
            flags,
            input_gain,
            output_gain,
            level,
            user_gains,
            current: Mutex::new(settings.clone()),
            control,
        })
    }

    /// Push-to-talk: while on, the microphone is sent whatever voice activation detects.
    pub fn set_talking(&self, on: bool) {
        self.flags.talking.store(on, Ordering::Relaxed);
    }

    /// Microphone test: while on, we hear ourselves 1 s later and send nothing to the server.
    pub fn set_testing(&self, on: bool) {
        self.flags.testing.store(on, Ordering::Relaxed);
    }

    pub fn is_talking(&self) -> bool {
        self.flags.talking.load(Ordering::Relaxed)
    }

    /// Whether voice activation is sending right now.
    pub fn voice_detected(&self) -> bool {
        self.flags.voice_detected.load(Ordering::Relaxed)
    }

    /// Microphone peak for the meter (0.0 to 1.0) since the previous call, measured whether or
    /// not we talk. Reading resets it, so no peak between two reads is lost.
    pub fn mic_level(&self) -> f32 {
        f32::from_bits(self.level.swap(0, Ordering::Relaxed))
    }

    /// Applies new volumes at once and reopens a device only if it changed.
    pub fn configure(&self, settings: &AudioSettings) -> Result<(), String> {
        self.input_gain.store(gain(settings.input_gain).to_bits(), Ordering::Relaxed);
        self.output_gain.store(gain(settings.output_gain).to_bits(), Ordering::Relaxed);
        self.flags.noise_suppression.store(settings.noise_suppression, Ordering::Relaxed);
        self.flags.voice_activation.store(settings.voice_activation, Ordering::Relaxed);
        self.flags.threshold.store(threshold(settings.voice_threshold).to_bits(), Ordering::Relaxed);
        *self.user_gains.lock().unwrap_or_else(|p| p.into_inner()) = clamp_all(&settings.user_gains);
        let mut current = self.current.lock().unwrap_or_else(|p| p.into_inner());
        if settings.input != current.input {
            self.switch(|reply| Switch::Input(settings.input.clone(), reply))?;
        }
        if settings.output != current.output {
            self.switch(|reply| Switch::Output(settings.output.clone(), reply))?;
        }
        *current = settings.clone();
        Ok(())
    }

    fn switch(&self, make: impl FnOnce(mpsc::Sender<Result<(), String>>) -> Switch) -> Result<(), String> {
        let (reply, answer) = mpsc::channel();
        self.control.send(make(reply)).map_err(|_| "audio stopped".to_owned())?;
        answer.recv().map_err(|_| "audio stopped".to_owned())?
    }
}

/// Untrusted UI value: keep it inside the slider range.
fn gain(value: f32) -> f32 {
    if value.is_finite() { value.clamp(0.0, MAX_GAIN) } else { 1.0 }
}

fn clamp_all(gains: &HashMap<u32, f32>) -> HashMap<u32, f32> {
    gains.iter().map(|(&s, &g)| (s, gain(g))).collect()
}

fn load(gain: &AtomicU32) -> f32 {
    f32::from_bits(gain.load(Ordering::Relaxed))
}

struct Streams {
    host: cpal::Host,
    mic: mpsc::Sender<Vec<f32>>,
    mixer: Mixer,
    input_gain: Arc<AtomicU32>,
    output_gain: Arc<AtomicU32>,
    level: Arc<AtomicU32>,
}

impl Streams {
    fn find(&self, id: Option<&str>, input: bool) -> Result<cpal::Device, String> {
        let found = match id {
            None if input => self.host.default_input_device(),
            None => self.host.default_output_device(),
            Some(id) => {
                let mut all = if input { self.host.input_devices() } else { self.host.output_devices() }
                    .map_err(text)?;
                all.find(|d| d.id().is_ok_and(|d| d.to_string() == id))
            }
        };
        found.ok_or_else(|| if input { "microphone not found" } else { "speakers not found" }.to_owned())
    }

    fn input(&self, id: Option<&str>) -> Result<cpal::Stream, String> {
        let device = self.find(id, true)?;
        let default = device.default_input_config().map_err(text)?;
        let (channels, rate) = (usize::from(default.channels()), default.sample_rate());
        let (mic, gain, level) = (self.mic.clone(), Arc::clone(&self.input_gain), Arc::clone(&self.level));
        // The device keeps its own rate (often 44.1 kHz on Windows); Opus needs 48 kHz.
        let mut to_opus = (rate != RATE).then(|| Resampler::new(rate, RATE));
        let stream = device
            .build_input_stream(
                config(channels, rate),
                move |data: &[f32], _: &cpal::InputCallbackInfo| {
                    let g = load(&gain);
                    let mono: Vec<f32> =
                        data.chunks(channels).map(|f| f.iter().sum::<f32>() / f.len() as f32 * g).collect();
                    let peak = mono.iter().fold(0f32, |m, s| m.max(s.abs())).min(1.0);
                    // Keep the highest peak until the meter reads it.
                    let _ = level.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |old| {
                        (peak > f32::from_bits(old)).then_some(peak.to_bits())
                    });
                    let mono = match &mut to_opus {
                        Some(resampler) => {
                            let mut out = Vec::with_capacity(mono.len() * 2);
                            resampler.process(&mono, &mut out);
                            out
                        }
                        None => mono,
                    };
                    let _ = mic.send(mono);
                },
                |err| eprintln!("microphone: {err}"),
                None,
            )
            .map_err(text)?;
        stream.play().map_err(text)?;
        Ok(stream)
    }

    fn output(&self, id: Option<&str>) -> Result<cpal::Stream, String> {
        let device = self.find(id, false)?;
        let default = device.default_output_config().map_err(text)?;
        let (channels, rate) = (usize::from(default.channels()), default.sample_rate());
        let (mixer, gain) = (Arc::clone(&self.mixer), Arc::clone(&self.output_gain));
        // The mixer runs at 48 kHz; a device at another rate gets converted samples.
        let mut to_device = (rate != RATE).then(|| Resampler::new(RATE, rate));
        let mut ready: VecDeque<f32> = VecDeque::new();
        let mut block = Vec::with_capacity(RNNOISE_FRAME);
        let stream = device
            .build_output_stream(
                config(channels, rate),
                move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                    let g = load(&gain);
                    let mut queues = mixer.lock().unwrap_or_else(|p| p.into_inner());
                    let mut mix = || queues.values_mut().filter_map(Speaker::pop).sum::<f32>();
                    for frame in data.chunks_mut(channels) {
                        let sample = match &mut to_device {
                            None => mix(),
                            Some(resampler) => {
                                // Mix 10 ms at 48 kHz at a time and convert it.
                                while ready.is_empty() {
                                    block.clear();
                                    block.extend((0..RNNOISE_FRAME).map(|_| mix()));
                                    let mut out = Vec::with_capacity(RNNOISE_FRAME * 2);
                                    resampler.process(&block, &mut out);
                                    ready.extend(out);
                                }
                                ready.pop_front().unwrap_or(0.0)
                            }
                        };
                        frame.fill((sample * g).clamp(-1.0, 1.0));
                    }
                },
                |err| eprintln!("speakers: {err}"),
                None,
            )
            .map_err(text)?;
        stream.play().map_err(text)?;
        Ok(stream)
    }
}

/// f32 samples at the device's own rate and channel count (WASAPI shared mode refuses others).
fn config(channels: usize, rate: u32) -> cpal::StreamConfig {
    cpal::StreamConfig { channels: channels as u16, sample_rate: rate, buffer_size: cpal::BufferSize::Default }
}

/// Streaming sample-rate converter between a device rate and the 48 kHz of Opus.
/// shortcut: linear interpolation, clear enough for speech; use a windowed-sinc resampler (rubato)
/// if voices sound dull.
struct Resampler {
    /// Input samples per output sample.
    step: f64,
    /// Position of the next output sample; 0 is the last sample of the previous call.
    pos: f64,
    prev: f32,
}

impl Resampler {
    fn new(from: u32, to: u32) -> Self {
        // Starts at 1.0, the first input sample: starting at 0 would delay the output by one sample.
        Self { step: f64::from(from) / f64::from(to), pos: 1.0, prev: 0.0 }
    }

    /// Converts `input` and appends the result to `out`.
    fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let Some(&last) = input.last() else { return };
        let prev = self.prev;
        let at = |i: usize| if i == 0 { prev } else { input[i - 1] };
        let n = input.len() as f64;
        while self.pos + 1.0 <= n {
            let i = self.pos as usize;
            let frac = (self.pos - i as f64) as f32;
            out.push(at(i) + (at(i + 1) - at(i)) * frac);
            self.pos += self.step;
        }
        self.pos -= n;
        self.prev = last;
    }
}

fn encode_loop(session: &Session, mic: &mpsc::Receiver<Vec<f32>>, flags: &Flags, mixer: &Mixer) {
    let Ok(mut encoder) = Encoder::new(RATE, Channels::Mono, Application::Voip) else {
        eprintln!("opus encoder failed to start");
        return;
    };
    let _ = encoder.set_bitrate(Bitrate::Bits(40_000));
    let mut send = |pcm: &[f32], is_last: bool| {
        let mut out = [0u8; 1024];
        if let Ok(n) = encoder.encode_float(pcm, &mut out) {
            session.send_voice(OutgoingAudio::new(out[..n].to_vec().into(), FRAMES_PER_PACKET, is_last));
        }
    };
    // RNNoise runs on every packet, even while silent: voice activation needs its speech
    // probability, and the model needs a continuous signal.
    let mut denoise = nnnoiseless::DenoiseState::new();
    let mut gate = VoiceGate::default();
    let mut pcm: Vec<f32> = Vec::with_capacity(FRAME * 2);
    let mut clean = [0f32; FRAME];
    let mut was_sending = false;
    let mut was_testing = false;
    for chunk in mic {
        pcm.extend_from_slice(&chunk);
        while pcm.len() >= FRAME {
            let mut speech = 0f32;
            for (raw, out) in pcm[..FRAME].chunks(RNNOISE_FRAME).zip(clean.chunks_mut(RNNOISE_FRAME)) {
                let input: Vec<f32> = raw.iter().map(|s| s * I16_SCALE).collect();
                speech = speech.max(denoise.process_frame(out, &input));
                out.iter_mut().for_each(|s| *s /= I16_SCALE);
            }
            let limit = f32::from_bits(flags.threshold.load(Ordering::Relaxed));
            let by_voice = flags.voice_activation.load(Ordering::Relaxed) && gate.update(speech > limit);
            flags.voice_detected.store(by_voice, Ordering::Relaxed);
            let wants = flags.talking.load(Ordering::Relaxed) || by_voice;
            let frame = if flags.noise_suppression.load(Ordering::Relaxed) { &clean[..] } else { &pcm[..FRAME] };
            let testing = flags.testing.load(Ordering::Relaxed);
            if testing || was_testing {
                let mut queues = mixer.lock().unwrap_or_else(|p| p.into_inner());
                if !testing {
                    queues.remove(&LOOPBACK);
                } else {
                    // Starts with 1 s of silence; silence is queued too, so the delay stays 1 s.
                    let queue = &mut queues
                        .entry(LOOPBACK)
                        .or_insert_with(|| Speaker { samples: VecDeque::from(vec![0.0; RATE as usize]), ..Default::default() })
                        .samples;
                    if wants { queue.extend(frame) } else { queue.extend([0.0; FRAME]) }
                }
            }
            was_testing = testing;
            let sending = wants && !testing;
            if sending {
                send(frame, false);
            } else if was_sending {
                // The packet after the last one ends the transmission.
                send(frame, true);
            }
            was_sending = sending;
            pcm.drain(..FRAME);
        }
    }
}

/// Voice activation: opens on speech and stays open [`HANGOVER`] packets after it.
#[derive(Default)]
struct VoiceGate {
    remaining: u8,
}

impl VoiceGate {
    /// Takes whether this packet holds speech; returns whether it is sent.
    fn update(&mut self, speech: bool) -> bool {
        self.remaining = if speech { HANGOVER } else { self.remaining.saturating_sub(1) };
        self.remaining > 0
    }
}

fn decode_loop(mut voice: UnboundedReceiver<VoicePacket>, mixer: &Mixer, gains: &UserGains) {
    let mut decoders: HashMap<u32, Decoder> = HashMap::new();
    let mut pcm = vec![0f32; MAX_DECODED];
    while let Some(packet) = voice.blocking_recv() {
        if packet.payload.is_empty() {
            continue;
        }
        let decoder = match decoders.entry(packet.session) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => match Decoder::new(RATE, Channels::Mono) {
                Ok(d) => e.insert(d),
                Err(_) => continue,
            },
        };
        // Untrusted payload: a decode error only drops this packet.
        let Ok(n) = decoder.decode_float(&packet.payload, &mut pcm, false) else {
            continue;
        };
        let g = gains.lock().unwrap_or_else(|p| p.into_inner()).get(&packet.session).copied().unwrap_or(1.0);
        pcm[..n].iter_mut().for_each(|s| *s *= g);
        mixer.lock().unwrap_or_else(|p| p.into_inner()).entry(packet.session).or_default().push(&pcm[..n]);
    }
}

fn text(err: impl std::fmt::Display) -> String {
    err.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gain_stays_in_range() {
        assert_eq!(gain(3.0), MAX_GAIN);
        assert_eq!(gain(-1.0), 0.0);
        assert_eq!(gain(f32::NAN), 1.0);
        let s: AudioSettings = serde_json::from_str(r#"{"input":"pulseaudio:x"}"#).unwrap();
        assert_eq!((s.input_gain, s.output_gain, s.output), (1.0, 1.0, None));
        assert!(s.noise_suppression && !s.voice_activation);
        let s: AudioSettings = serde_json::from_str(r#"{"user_gains":{"7":5.0}}"#).unwrap();
        assert_eq!(clamp_all(&s.user_gains)[&7], MAX_GAIN);
        assert_eq!(s.voice_threshold, VOICE_PROB);
        assert_eq!((threshold(0.0), threshold(2.0), threshold(f32::NAN)), (0.1, 0.99, VOICE_PROB));
    }

    #[test]
    fn voice_gate_keeps_word_endings() {
        let mut gate = VoiceGate::default();
        assert!(!gate.update(false), "silence stays closed");
        assert!(gate.update(true), "speech opens at once");
        let open = (0..HANGOVER).filter(|_| gate.update(false)).count();
        assert_eq!(open, usize::from(HANGOVER) - 1, "stays open for the hangover");
        assert!(!gate.update(false), "then closes");
    }

    #[test]
    fn jitter_buffer_waits_then_plays() {
        let mut s = Speaker::default();
        s.push(&[0.5; 960]);
        // 20 ms queued: waits until 60 ms have passed since the first sample.
        assert!((0..JITTER).all(|_| s.pop().is_none()));
        assert_eq!(s.pop(), Some(0.5));
        // Out of audio: it waits again.
        while s.pop().is_some() {}
        s.push(&[0.5; JITTER]);
        assert_eq!(s.pop(), Some(0.5), "a full buffer plays at once");
    }

    #[test]
    fn resampler_keeps_duration_and_tone() {
        // 1 s of a 440 Hz tone at 44.1 kHz, fed in uneven chunks as a device does.
        let input: Vec<f32> = (0..44_100).map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 44_100.0).sin()).collect();
        let mut up = Resampler::new(44_100, RATE);
        let mut out = Vec::new();
        for chunk in input.chunks(441 + 7) {
            up.process(chunk, &mut out);
        }
        assert!((out.len() as i64 - i64::from(RATE)).abs() <= 2, "1 s stays 1 s: {}", out.len());
        // The same tone at 48 kHz, within the small error of linear interpolation.
        let worst = (100..out.len() - 100)
            .map(|i| (out[i] - (i as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin()).abs())
            .fold(0f32, f32::max);
        assert!(worst < 0.01, "worst error {worst}");

        let mut down = Resampler::new(RATE, 44_100);
        let mut back = Vec::new();
        down.process(&out, &mut back);
        // Each conversion holds back up to 2 samples for its next call; two in a row hold up to 4.
        assert!((back.len() as i64 - 44_100).abs() <= 4, "back to 44.1 kHz: {}", back.len());
    }

    #[test]
    fn rnnoise_frame_fits_packet() {
        assert_eq!(FRAME % RNNOISE_FRAME, 0);
    }
}
