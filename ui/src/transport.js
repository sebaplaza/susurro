// One interface for both front ends: connect(config, audio), send(command), talk(on), testMic(on),
// devices(), setAudio(settings), micLevel(), voiceDetected(), onUpdate(fn).
// Desktop: Tauri IPC to the Rust core. Browser: WebSocket to the susurro gateway.

import { listDevices, startWebAudio } from './webaudio.js';
import { t } from './i18n.svelte.js';

export function createTransport() {
  return '__TAURI_INTERNALS__' in window ? desktopTransport() : webTransport();
}

function desktopTransport() {
  let handler = () => {};
  const ready = Promise.all([import('@tauri-apps/api/core'), import('@tauri-apps/api/event')]).then(
    async ([core, event]) => {
      await event.listen('update', (e) => handler(e.payload));
      return core;
    },
  );
  return {
    kind: 'desktop',
    onUpdate: (fn) => (handler = fn),
    connect: async (config, audio) => (await ready).invoke('connect', { config, audio }),
    send: async (command) => (await ready).invoke('send', { command }),
    talk: async (on) => (await ready).invoke('talk', { on }),
    testMic: async (on) => (await ready).invoke('test_mic', { on }),
    discover: async () => (await ready).invoke('discover_servers'),
    trayTexts: async (texts) => (await ready).invoke('set_tray_texts', { texts }),
    devices: async () => (await ready).invoke('audio_devices'),
    micLevel: async () => (await ready).invoke('mic_level'),
    voiceDetected: async () => (await ready).invoke('voice_detected'),
    setAudio: async (audio) => (await ready).invoke('set_audio', { audio }),
  };
}

function webTransport() {
  let handler = () => {};
  let ws = null;
  let audio = null;
  let settings = null;

  function connect(config, audioSettings) {
    settings = audioSettings;
    // Created inside the click handler, before any await, so the browser lets it play.
    const ctx = new AudioContext({ sampleRate: 48000 });
    return new Promise((resolve, reject) => {
      const scheme = location.protocol === 'https:' ? 'wss' : 'ws';
      const socket = (ws = new WebSocket(`${scheme}://${location.host}/ws`));
      let opened = false; // the Mumble login succeeded
      let finished = false;
      socket.binaryType = 'arraybuffer';
      socket.onopen = () =>
        socket.send(JSON.stringify({ username: config.username, password: config.password, pinned_cert: config.pinned_cert, identity: config.identity }));
      socket.onmessage = (e) => {
        if (typeof e.data !== 'string') return audio?.play(new Uint8Array(e.data));
        const update = JSON.parse(e.data);
        if (update.type === 'error') return reject(new Error(update.message));
        if (update.type === 'disconnected') finished = true;
        handler(update);
        if (update.type === 'connected') {
          opened = true;
          resolve();
          startWebAudio(ctx, socket, settings).then(
            (a) => (audio = a),
            (err) => handler({ type: 'chat', from: null, private: false, text: t('err.noAudio', { reason: err.message }) }),
          );
        }
      };
      socket.onclose = () => {
        audio?.stop();
        audio = null;
        if (ctx.state !== 'closed') ctx.close();
        // Before login this is a failed connect (the error message, if any, already rejected);
        // after login it is a lost connection.
        reject(new Error(t('err.gateway')));
        if (opened && !finished) handler({ type: 'disconnected', reason: 'Closed' });
      };
    });
  }

  return {
    kind: 'web',
    onUpdate: (fn) => (handler = fn),
    connect,
    send: async (command) => ws?.send(JSON.stringify(command)),
    talk: async (on) => audio?.talk(on),
    testMic: async (on) => audio?.testMic(on),
    // Browsers cannot listen to mDNS, and the gateway serves one fixed server.
    discover: async () => [],
    trayTexts: async () => {}, // no tray in a browser
    devices: listDevices,
    micLevel: async () => audio?.level() ?? 0,
    voiceDetected: async () => audio?.voiceDetected() ?? false,
    setAudio: async (s) => {
      settings = s;
      await audio?.configure(s);
    },
  };
}
