// Audio thread for the web version: microphone tap and per-speaker mixer.

const MAX_QUEUED = 9600; // 200 ms at 48 kHz per speaker; older audio is dropped
const LOOPBACK = -1; // microphone test: holds a 1 s delay on purpose

class Mic extends AudioWorkletProcessor {
  process(inputs) {
    const samples = inputs[0]?.[0];
    if (samples) this.port.postMessage(samples.slice());
    return true;
  }
}

class Player extends AudioWorkletProcessor {
  constructor() {
    super();
    this.queues = new Map(); // session -> { chunks: Float32Array[], offset, total }
    this.port.onmessage = ({ data }) => {
      if (data.clear) return this.queues.delete(data.session);
      let q = this.queues.get(data.session);
      if (!q) this.queues.set(data.session, (q = { chunks: [], offset: 0, total: 0 }));
      q.chunks.push(data.pcm);
      q.total += data.pcm.length;
      while (data.session !== LOOPBACK && q.total - q.offset > MAX_QUEUED && q.chunks.length > 1) {
        q.total -= q.chunks.shift().length;
        q.offset = 0;
      }
    };
  }

  process(_inputs, outputs) {
    const out = outputs[0][0];
    for (const q of this.queues.values()) {
      let i = 0;
      while (i < out.length && q.chunks.length) {
        const head = q.chunks[0];
        const n = Math.min(out.length - i, head.length - q.offset);
        for (let k = 0; k < n; k++) out[i + k] += head[q.offset + k];
        i += n;
        q.offset += n;
        if (q.offset >= head.length) {
          q.total -= q.chunks.shift().length;
          q.offset = 0;
        }
      }
    }
    for (let k = 0; k < out.length; k++) out[k] = Math.max(-1, Math.min(1, out[k]));
    return true;
  }
}

registerProcessor('susurro-mic', Mic);
registerProcessor('susurro-player', Player);
