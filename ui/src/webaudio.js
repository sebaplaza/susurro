// Web audio: microphone -> RNNoise -> WebCodecs Opus -> WebSocket, and WebSocket -> Opus
// decoders -> mixer. Opus frames are 20 ms, as the gateway expects.

import createRNNWasmModule from '@jitsi/rnnoise-wasm/dist/rnnoise.js';
import rnnoiseWasmUrl from '@jitsi/rnnoise-wasm/dist/rnnoise.wasm?url';
import { t } from './i18n.svelte.js';

const RATE = 48000;
const FRAME_US = 20000;
/** RNNoise block: 10 ms at 48 kHz, samples on the 16-bit integer scale. */
const BLOCK = 480;
const I16_SCALE = 32768;
/** Default speech probability above which a block counts as speech. */
const VOICE_PROB = 0.6;
/** Player queue of the microphone test (the worklet keeps its 1 s delay). */
const LOOPBACK = -1;
/** Voice activation stays open this many 10 ms blocks after the last speech (300 ms). */
const HANGOVER = 30;

// Echo cancellation stays on: others must not hear themselves through our speakers. No browser
// auto gain (it ramps the level up slowly after each silence; the volume slider sets it) and no
// browser noise suppression (RNNoise does it better, keyboard clicks included).
const MIC_CONSTRAINTS = { echoCancellation: true, noiseSuppression: false, autoGainControl: false, channelCount: 1 };

/** RNNoise in WebAssembly: `process(block)` cleans 480 samples in place and returns P(speech). */
async function loadRnnoise() {
  const mod = await createRNNWasmModule({ locateFile: () => rnnoiseWasmUrl });
  const state = mod._rnnoise_create(0);
  const inPtr = mod._malloc(BLOCK * 4);
  const outPtr = mod._malloc(BLOCK * 4);
  return {
    process(block) {
      const heap = mod.HEAPF32;
      for (let i = 0; i < BLOCK; i++) heap[(inPtr >> 2) + i] = block[i] * I16_SCALE;
      const speech = mod._rnnoise_process_frame(state, outPtr, inPtr);
      for (let i = 0; i < BLOCK; i++) block[i] = mod.HEAPF32[(outPtr >> 2) + i] / I16_SCALE;
      return speech;
    },
  };
}
const canPickOutput = 'setSinkId' in AudioContext.prototype;
const gain = (v) => (Number.isFinite(v) ? Math.min(Math.max(v, 0), 2) : 1);

/** Microphones and speakers; names appear once the page has microphone access. */
export async function listDevices() {
  const all = await navigator.mediaDevices.enumerateDevices();
  // "default" and "communications" are aliases of real devices; the UI offers its own default.
  const pick = (kind) =>
    all
      .filter((d) => d.kind === kind && d.deviceId && !['default', 'communications'].includes(d.deviceId))
      .map((d, i) => ({ id: d.deviceId, name: d.label || t('audio.deviceN', { n: i + 1 }) }));
  return { inputs: pick('audioinput'), outputs: canPickOutput ? pick('audiooutput') : [] };
}

/** `ctx` must be created during the user's click, or the browser keeps it suspended. */
export async function startWebAudio(ctx, ws, settings) {
  if (!('AudioEncoder' in window)) throw new Error(t('err.noWebCodecs'));
  await ctx.audioWorklet.addModule('/worklet.js');
  await ctx.resume();

  // Playback: one decoder per speaker, mixed in the worklet.
  const player = new AudioWorkletNode(ctx, 'susurro-player', { numberOfInputs: 0, outputChannelCount: [1] });
  const outputGain = ctx.createGain();
  player.connect(outputGain).connect(ctx.destination);
  const decoders = new Map();
  let userGains = new Map(); // session -> volume of that speaker

  function play(bytes) {
    const session = new DataView(bytes.buffer, bytes.byteOffset).getUint32(0, true);
    const opus = bytes.subarray(5);
    if (!opus.length) return;
    let d = decoders.get(session);
    if (!d) {
      const decoder = new AudioDecoder({
        output: (data) => {
          const pcm = new Float32Array(data.numberOfFrames);
          data.copyTo(pcm, { planeIndex: 0, format: 'f32-planar' });
          data.close();
          const g = userGains.get(session) ?? 1;
          if (g !== 1) for (let i = 0; i < pcm.length; i++) pcm[i] *= g;
          player.port.postMessage({ session, pcm }, [pcm.buffer]);
        },
        error: (e) => console.warn('decoder', e),
      });
      decoder.configure({ codec: 'opus', sampleRate: RATE, numberOfChannels: 1 });
      decoders.set(session, (d = { decoder, timestamp: 0 }));
    }
    // Untrusted data: a bad packet only raises a decoder error.
    d.decoder.decode(new EncodedAudioChunk({ type: 'key', timestamp: d.timestamp, data: opus }));
    d.timestamp += FRAME_US;
  }

  // Capture: the newest Opus packet is held back so the last one can carry the end flag.
  let held = null;
  const sendPacket = (opus, last) => {
    const frame = new Uint8Array(1 + opus.length);
    frame[0] = last ? 1 : 0;
    frame.set(opus, 1);
    if (ws.readyState === WebSocket.OPEN) ws.send(frame);
  };
  const encoder = new AudioEncoder({
    output: (chunk) => {
      const opus = new Uint8Array(chunk.byteLength);
      chunk.copyTo(opus);
      if (held) sendPacket(held, false);
      held = opus;
    },
    error: (e) => console.warn('encoder', e),
  });
  encoder.configure({ codec: 'opus', sampleRate: RATE, numberOfChannels: 1, bitrate: 40000, opus: { frameDuration: FRAME_US } });

  const mic = new AudioWorkletNode(ctx, 'susurro-mic', { numberOfOutputs: 0 });
  const inputGain = ctx.createGain();
  inputGain.connect(mic);
  let stream = null;
  let source = null;
  const current = { input: undefined, output: undefined };
  let noiseSuppression = true;
  let voiceActivation = false;
  let voiceThreshold = VOICE_PROB;
  let testing = false; // microphone test: hear ourselves, send nothing

  async function openMic(s) {
    const audio = s.input ? { ...MIC_CONSTRAINTS, deviceId: { exact: s.input } } : MIC_CONSTRAINTS;
    const next = await navigator.mediaDevices.getUserMedia({ audio });
    source?.disconnect();
    stream?.getTracks().forEach((t) => t.stop());
    stream = next;
    source = ctx.createMediaStreamSource(stream);
    source.connect(inputGain);
  }

  // Volumes apply at once; a device is reopened only when it changed.
  async function configure(s) {
    inputGain.gain.value = gain(s.input_gain);
    outputGain.gain.value = gain(s.output_gain);
    noiseSuppression = s.noise_suppression ?? true;
    voiceActivation = s.voice_activation ?? false;
    const t = Number(s.voice_threshold);
    voiceThreshold = Number.isFinite(t) ? Math.min(Math.max(t, 0.1), 0.99) : VOICE_PROB;
    userGains = new Map(Object.entries(s.user_gains ?? {}).map(([k, v]) => [Number(k), gain(v)]));
    if (s.input !== current.input) {
      await openMic(s);
      current.input = s.input;
    }
    if (canPickOutput && s.output !== current.output) {
      await ctx.setSinkId(s.output ?? '');
      current.output = s.output;
    }
  }
  // A saved device that is gone falls back to the system default.
  await configure(settings).catch(() => configure({ ...settings, input: null, output: null }));

  // shortcut: without RNNoise (wasm blocked) there is no noise suppression and voice activation
  // never opens; push-to-talk still works.
  const rnnoise = await loadRnnoise().catch((e) => console.warn('rnnoise', e));

  let talking = false; // push-to-talk key held
  let sending = false;
  let voiceDetected = false;
  let gateLeft = 0; // voice activation: blocks left open after the last speech
  let timestamp = 0;
  let level = 0;
  const block = new Float32Array(BLOCK);
  let filled = 0;

  // Called for every 10 ms block, sending or not: RNNoise needs a continuous signal.
  function processBlock() {
    const raw = noiseSuppression ? null : block.slice();
    const speech = rnnoise ? rnnoise.process(block) : 0;
    gateLeft = speech > voiceThreshold ? HANGOVER : Math.max(0, gateLeft - 1);
    voiceDetected = voiceActivation && gateLeft > 0;
    const wants = talking || voiceDetected;
    if (testing) {
      // Silence is queued too, so the delay stays 1 s.
      const pcm = wants ? (raw ?? block).slice() : new Float32Array(BLOCK);
      player.port.postMessage({ session: LOOPBACK, pcm }, [pcm.buffer]);
    }
    const send = wants && !testing;
    if (send) {
      const data = raw ?? block.slice();
      encoder.encode(new AudioData({ format: 'f32-planar', sampleRate: RATE, numberOfFrames: BLOCK, numberOfChannels: 1, timestamp, data }));
      timestamp += (BLOCK * 1e6) / RATE;
    } else if (sending) {
      finish();
    }
    sending = send;
  }

  // End of a transmission: the last Opus packet carries the end flag.
  async function finish() {
    await encoder.flush();
    if (held) sendPacket(held, true);
    held = null;
  }

  mic.port.onmessage = ({ data }) => {
    // Highest peak after the volume since the meter last read it, whether or not we talk.
    level = Math.max(level, Math.min(1, data.reduce((m, s) => Math.max(m, Math.abs(s)), 0)));
    for (let i = 0; i < data.length; ) {
      const n = Math.min(BLOCK - filled, data.length - i);
      block.set(data.subarray(i, i + n), filled);
      filled += n;
      i += n;
      if (filled === BLOCK) {
        processBlock();
        filled = 0;
      }
    }
  };

  return {
    play,
    configure,
    level: () => {
      const peak = level;
      level = 0;
      return peak;
    },
    voiceDetected: () => voiceDetected,
    talk(on) {
      talking = on;
    },
    testMic(on) {
      if (on === testing) return;
      testing = on;
      const pcm = new Float32Array(RATE); // 1 s of silence first
      player.port.postMessage(on ? { session: LOOPBACK, pcm } : { session: LOOPBACK, clear: true }, on ? [pcm.buffer] : []);
    },
    stop() {
      stream?.getTracks().forEach((t) => t.stop());
      for (const d of decoders.values()) d.decoder.close();
      if (encoder.state !== 'closed') encoder.close();
      ctx.close();
    },
  };
}
