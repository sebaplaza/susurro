<script>
  import { SvelteSet } from 'svelte/reactivity';
  import { tick, untrack } from 'svelte';
  import { createTransport } from './transport.js';
  import ChannelTree from './ChannelTree.svelte';
  import Icon from './Icon.svelte';

  const transport = createTransport();
  const FORM_KEY = 'susurro.form';
  // The web gateway connects to one fixed server, so the page address names it.
  const desktop = transport.kind === 'desktop';
  const serverName = (f) => (desktop ? `${f.host}:${f.port}` : location.host);
  const pinKey = (f) => `susurro.pin.${serverName(f)}`;
  // Client certificate per server and name: a registered name needs the same one each time.
  const identityKey = (f) => `susurro.identity.${serverName(f)}.${f.username}`;

  let form = $state(load(FORM_KEY, { host: '', port: 64738, username: '' }));
  let phase = $state('login'); // login | connecting | live
  let error = $state('');
  let certChanged = $state(false);
  let snap = $state({ me: null, channels: [], users: [] });
  const talking = new SvelteSet();
  const whispering = new SvelteSet(); // people whispering to us right now
  let chats = $state({}); // channel id -> lines
  // Keyed by user name: sessions change on each connection, names do not.
  let dms = $state({}); // name -> { name, lines, unread }
  let dmWith = $state(null); // name of the open private conversation, or null for the channel
  let rejoin = $state(false); // join the last channel once we know where we are
  let draft = $state('');
  let voiceDetected = $state(false); // voice activation is sending right now
  let whisperOn = $state(false); // the open private conversation receives our voice
  let chatEnd = $state();

  const AUDIO_KEY = 'susurro.audio';
  let audio = $state(load(AUDIO_KEY, { input: null, output: null, input_gain: 1, output_gain: 1 }));
  let devices = $state({ inputs: [], outputs: [] });
  let panel = $state(null); // null | 'input' | 'output'
  let audioError = $state('');
  let micLevel = $state(0);
  let testingMic = $state(false); // we hear ourselves 1 s later; nothing goes to the server
  $effect(() => {
    if (panel !== 'input') testingMic = false;
  });
  $effect(() => {
    const on = testingMic && phase === 'live';
    transport.testMic(on).catch(() => {});
  });
  // Volume of each person, by name, as sessions change on each connection.
  const volumesKey = () => `susurro.volumes.${serverName(form)}`;
  let volumes = $state({});

  const me = $derived(snap.users.find((u) => u.session === snap.me));
  const channel = $derived(snap.channels.find((c) => c.id === me?.channel));
  // Voice activation is always on: the audio code decides when we send.
  const speaking = $derived(voiceDetected && !me?.muted);
  const dm = $derived(dmWith == null ? null : dms[dmWith]);
  const dmSession = $derived(dmWith == null ? null : sessionOf(dmWith));
  const dmOnline = $derived(dmSession != null);
  // The whisper toggle sends our voice only to the person of the open private conversation.
  const whisperTo = $derived(whisperOn && dmOnline ? dmSession : null);
  const lines = $derived(dm ? dm.lines : (chats[wantedChannel ?? channel?.id] ?? []));
  const dmList = $derived(Object.values(dms));

  // History per server and user name, so it comes back on the next connection.
  const historyKey = () => `susurro.history.${serverName(form)}.${form.username}`;
  const channelKey = () => `susurro.channel.${serverName(form)}.${form.username}`;
  const HISTORY_LINES = 200;
  // Server messages (welcome text) come again on each connection: do not keep them.
  // Images are dropped from the history: a few of them fill the 5 MB of localStorage.
  const keep = (lines) => lines.filter((l) => l.from != null).slice(-HISTORY_LINES).map(({ images, ...l }) => l);
  $effect(() => {
    if (phase !== 'live') return;
    const saved = { chats: {}, dms: {} };
    for (const [id, l] of Object.entries(chats)) saved.chats[id] = keep(l);
    for (const d of Object.values(dms)) saved.dms[d.name] = { name: d.name, lines: keep(d.lines), unread: d.unread };
    save(historyKey(), $state.snapshot(saved));
  });
  $effect(() => {
    if (phase === 'live' && !rejoin && channel) save(channelKey(), channel.id);
  });

  transport.onUpdate(async (u) => {
    switch (u.type) {
      case 'connected':
        if (u.cert_sha256) save(pinKey(form), u.cert_sha256);
        ({ chats = {}, dms = {} } = load(historyKey(), {}));
        volumes = load(volumesKey(), {});
        rejoin = true;
        phase = 'live';
        rejoinLastChannel();
        break;
      case 'identity':
        save(identityKey(form), u.pem);
        break;
      case 'state': {
        const before = me?.channel;
        const peersBefore = peers();
        const namesBefore = new Map(snap.users.map((x) => [x.session, x.name]));
        snap = u;
        rejoinLastChannel();
        continueJoin();
        if (phase !== 'live' || before == null) break;
        if (before === me?.channel) {
          // Changes in our channel; our own move is not a join.
          const peersAfter = peers();
          const joined = [...peersAfter].filter((s) => !peersBefore.has(s));
          const left = [...peersBefore].filter((s) => !peersAfter.has(s));
          if (joined.length) beep(SOUND.join);
          else if (left.length) beep(SOUND.leave);
          for (const s of joined) toast(`${nameOf(s)} entró en #${channel?.name}`);
          for (const s of left) {
            const now = snap.users.find((x) => x.session === s);
            toast(now ? `${namesBefore.get(s)} se fue a #${channelName(now.channel)}` : `${namesBefore.get(s)} se desconectó`);
          }
        } else if (quietMove) {
          quietMove = false; // the move back to the last channel after connecting
        } else {
          beep(SOUND.move);
        }
        // People who connect or disconnect somewhere else on the server.
        for (const x of snap.users) {
          if (!namesBefore.has(x.session) && x.channel !== me?.channel) toast(`${x.name} se conectó (#${channelName(x.channel)})`);
        }
        for (const [s, name] of namesBefore) {
          if (!peersBefore.has(s) && s !== snap.me && !snap.users.some((x) => x.session === s)) toast(`${name} se desconectó`);
        }
        break;
      }
      case 'chat':
        u.mention = !u.private && mentionsMe(u.text);
        if (u.from != null) {
          beep(u.mention ? SOUND.mention : SOUND.message);
          const where = u.private ? '(privado)' : u.mention ? `te menciona en #${channelName(u.channel)}` : `en #${channelName(u.channel)}`;
          notify(`${u.from} ${where}`, u.text);
        }
        if (u.private && u.session != null) {
          const name = u.from ?? nameOf(u.session);
          const d = conversation(name);
          d.lines.push(u);
          if (dmWith !== name) d.unread++;
        } else {
          // Server messages have no channel: show them in the current one.
          channelLines(u.channel ?? me?.channel).push(u);
        }
        await scrollDown();
        break;
      case 'talking':
        u.on ? talking.add(u.session) : talking.delete(u.session);
        if (u.on && u.whisper) {
          whispering.add(u.session);
          conversation(nameOf(u.session));
        } else if (!u.on) {
          whispering.delete(u.session);
        }
        break;
      case 'tray_mute': // desktop tray menu
        transport.send({ type: 'mute', on: !me?.muted });
        break;
      case 'denied':
        cancelJoin(); // a refused move (no Enter permission) must not block later clicks
        // The core sends the refusal kind (a CamelCase word) when the server gives no text.
        showNotice(/^[A-Za-z]+$/.test(u.reason) ? 'El servidor no te deja hacer eso (falta permiso).' : u.reason);
        break;
      case 'disconnected':
        phase = 'login';
        error = u.reason === 'Requested' ? '' : `Desconectado: ${u.reason}`;
        reset();
        break;
    }
  });

  async function connect(event) {
    event?.preventDefault();
    error = '';
    certChanged = false;
    phase = 'connecting';
    save(FORM_KEY, $state.snapshot(form));
    // Asked during the click: browsers refuse the prompt without a user action.
    if ('Notification' in window && Notification.permission === 'default') Notification.requestPermission().catch(() => {});
    try {
      await transport.connect(
        { ...form, port: Number(form.port), password: form.password || null, pinned_cert: load(pinKey(form), null), identity: load(identityKey(form), null) },
        audioSettings(),
      );
    } catch (e) {
      phase = 'login';
      const text = String(e?.message ?? e);
      // Display text of the core's ConnectError::CertificateRejected.
      certChanged = /certificate not trusted/i.test(text);
      error = certChanged
        ? 'El certificado del servidor cambió desde la última vez. Si esperabas el cambio, confía en el nuevo.'
        : /WrongUserPassword/.test(text)
          ? `El nombre «${form.username}» está reservado. Solo el ${desktop ? 'equipo' : 'navegador'} que lo reservó puede usarlo.`
          : /WrongServerPassword/.test(text)
            ? desktop
              ? 'El servidor pide una contraseña, y la contraseña está vacía o no es correcta.'
              : 'El servidor pide una contraseña, y esta página no tiene la correcta. Avisa a su administrador (variable SUSURRO_PASSWORD).'
            : text;
    }
  }

  function trustNewCert() {
    localStorage.removeItem(pinKey(form));
    connect();
  }

  function reset() {
    snap = { me: null, channels: [], users: [] };
    talking.clear();
    whispering.clear();
    chats = {};
    dms = {};
    dmWith = null;
    whisperOn = voiceDetected = false;
    cancelJoin();
  }

  // The first state can come before or after "connected": try on both.
  function rejoinLastChannel() {
    const mine = snap.users.find((x) => x.session === snap.me);
    if (!rejoin || !mine) return;
    rejoin = false;
    const last = load(channelKey(), null);
    if (last !== mine.channel && snap.channels.some((c) => c.id === last)) {
      quietMove = true;
      transport.send({ type: 'join', channel: last });
    }
  }

  /** Other people in our channel, by session. */
  const peers = () =>
    new Set(snap.users.filter((x) => x.channel === me?.channel && x.session !== snap.me).map((x) => x.session));
  const channelName = (id) => snap.channels.find((c) => c.id === (id ?? me?.channel))?.name ?? '';

  // Short tones made in code: no sound files to ship.
  const SOUND = { join: [660, 880], leave: [880, 660], move: [523, 784], message: [990], mention: [990, 1320, 990] };
  let quietMove = false; // no move sound for the automatic rejoin after connecting

  // Short popups (joins, leaves, connections) that close by themselves.
  let toasts = $state([]);
  let toastId = 0;
  function toast(text) {
    const id = ++toastId;
    toasts = [...toasts.slice(-3), { id, text }];
    setTimeout(() => (toasts = toasts.filter((t) => t.id !== id)), 4000);
  }
  let beepCtx = null;
  // shortcut: tones play on the system default output, not on the chosen device.
  function beep(freqs) {
    if (audio.sounds === false) return;
    try {
      beepCtx ??= new AudioContext();
      freqs.forEach((f, i) => {
        const t = beepCtx.currentTime + i * 0.09;
        const osc = beepCtx.createOscillator();
        const env = beepCtx.createGain();
        osc.frequency.value = f;
        env.gain.setValueAtTime(0.0001, t);
        env.gain.exponentialRampToValueAtTime(0.12, t + 0.01);
        env.gain.exponentialRampToValueAtTime(0.0001, t + 0.12);
        osc.connect(env).connect(beepCtx.destination);
        osc.start(t);
        osc.stop(t + 0.13);
      });
    } catch {}
  }

  const escapeRe = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  /** Whether the text holds "@" + our name, not followed by more name characters. */
  function mentionsMe(text) {
    return !!me?.name && new RegExp(`@${escapeRe(me.name)}(?![\\w-])`, 'i').test(text);
  }

  // Message text: links become clickable (http and https only) and common smileys become emoji.
  const URL_RE = /(https?:\/\/[^\s<]+[^\s<.,;:!?)\]'"])/;
  const EMOJI = { ':)': '🙂', ':-)': '🙂', ':(': '🙁', ':-(': '🙁', ':D': '😄', ';)': '😉', ':P': '😛', ':p': '😛',
    '<3': '❤️', ':o': '😮', ':O': '😮', xD: '😆', XD: '😆', ":'(": '😢' };
  const EMOJI_RE = new RegExp(`(^|\\s)(${Object.keys(EMOJI).map(escapeRe).join('|')})(?=\\s|$)`, 'g');
  /** Splits text into plain parts and links; split() puts each captured link at an odd index. */
  const richText = (text) =>
    text.split(URL_RE).map((p, i) => (i % 2 ? { url: p } : { text: p.replace(EMOJI_RE, (_, pre, e) => pre + EMOJI[e]) }));

  // "@" completion in the composer: the names that start with what follows the last "@".
  const mentionQuery = $derived(/(?:^|\s)@([^\s@]*)$/.exec(draft)?.[1] ?? null);
  const mentionList = $derived(
    mentionQuery == null
      ? []
      : snap.users.map((u) => u.name).filter((n) => n !== me?.name && n.toLowerCase().startsWith(mentionQuery.toLowerCase())).slice(0, 5),
  );
  let composer = $state();
  function complete(name) {
    draft = draft.replace(/@[^\s@]*$/, `@${name} `);
    composer?.focus();
  }
  function onComposerKey(event) {
    if (event.key === 'Tab' && mentionList.length) {
      event.preventDefault();
      complete(mentionList[0]);
    }
  }

  // Registration cannot be undone from the client: the first click only asks for a second one.
  let confirmRegister = $state(false);
  let confirmTimer;
  function register() {
    if (!confirmRegister) {
      confirmRegister = true;
      confirmTimer = setTimeout(() => (confirmRegister = false), 6000);
      return;
    }
    clearTimeout(confirmTimer);
    confirmRegister = false;
    transport.send({ type: 'register' });
  }

  // Desktop: Mumble servers that announce themselves on the local network (mDNS).
  let lanServers = $state([]);
  let searching = $state(false);
  async function searchLan() {
    searching = true;
    lanServers = await transport.discover().catch(() => []);
    searching = false;
  }
  $effect(() => {
    if (desktop && phase === 'login') untrack(searchLan);
  });

  // Export and import of the client certificate, to use a registered name on another device.
  let importText = $state('');
  let importMsg = $state('');
  const isIdentity = (t) => t.includes('-----BEGIN CERTIFICATE-----') && /-----BEGIN [A-Z ]*PRIVATE KEY-----/.test(t);
  async function importFile(event) {
    const file = event.currentTarget.files?.[0];
    if (file) importText = await file.text();
  }
  function importIdentity() {
    if (!form.username.trim()) return (importMsg = 'Escribe primero tu nombre.');
    if (!isIdentity(importText)) return (importMsg = 'Eso no es una identidad de Susurro: falta el certificado o la clave.');
    save(identityKey(form), `${importText.trim()}\n`);
    importText = '';
    importMsg = `Identidad importada para «${form.username}». Ya puedes conectar.`;
  }
  async function exportIdentity() {
    const pem = load(identityKey(form), null);
    if (!pem) return showNotice('No hay identidad guardada en este dispositivo.');
    try {
      await navigator.clipboard.writeText(pem);
    } catch {}
    const link = document.createElement('a');
    link.href = URL.createObjectURL(new Blob([pem], { type: 'application/x-pem-file' }));
    link.download = `susurro-${form.username}.pem`;
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 1000);
    showNotice(`Identidad copiada y descargada (${link.download}). Guárdala como una contraseña: quien la tenga puede usar tu nombre.`, true);
  }

  let notice = $state('');
  let noticeOk = $state(false);
  let noticeTimer;
  function showNotice(text, ok = false) {
    notice = text;
    noticeOk = ok;
    clearTimeout(noticeTimer);
    noticeTimer = setTimeout(() => (notice = ''), ok ? 10000 : 5000);
  }

  /** Desktop notification, only while the user does not look at Susurro (hidden tab or window without focus). */
  function notify(title, body) {
    const looking = !document.hidden && document.hasFocus();
    if (looking || !('Notification' in window) || Notification.permission !== 'granted') return;
    const n = new Notification(title, { body, icon: '/logo.svg', tag: title });
    n.onclick = () => {
      window.focus();
      n.close();
    };
  }

  const nameOf = (session) => snap.users.find((u) => u.session === session)?.name ?? '?';
  function sessionOf(name) {
    return snap.users.find((u) => u.name === name)?.session ?? null;
  }

  /** The private conversation with `name`, created on first use. */
  function conversation(name) {
    dms[name] ??= { name, lines: [], unread: 0 };
    return dms[name];
  }

  function channelLines(id) {
    chats[id] ??= [];
    return chats[id];
  }

  async function openDm(name) {
    if (name === me?.name) return;
    conversation(name).unread = 0;
    dmWith = name;
    await scrollDown();
  }

  // Mumble servers accept 5 channel moves in a row, then 1 per second, and the protocol library
  // queues the rest (4 in a row, then 1 per 1.2 s), so fast clicks used to wait behind each other.
  // Now one move at most is on its way, and the same budget is kept here: when it is used up,
  // the next move waits and goes straight to the last channel clicked.
  const MOVE_BURST = 4;
  const MOVE_DRAIN_MS = 1250;
  let moveLevel = 0; // leaky bucket: moves sent, minus one per MOVE_DRAIN_MS
  let moveLevelAt = 0;
  let wantedChannel = $state(null); // channel shown at once, until the server moves us there
  let joinInFlight = null;
  let joinTimer;
  let pacer = null;
  function openChannel(id) {
    dmWith = null;
    wantedChannel = id === channel?.id && joinInFlight == null ? null : id;
    pumpJoin();
  }
  function pumpJoin() {
    if (joinInFlight != null || pacer || wantedChannel == null) return;
    if (wantedChannel === channel?.id) return void (wantedChannel = null);
    const now = performance.now();
    moveLevel = Math.max(0, moveLevel - (now - moveLevelAt) / MOVE_DRAIN_MS);
    moveLevelAt = now;
    if (moveLevel > MOVE_BURST - 1) {
      pacer = setTimeout(() => {
        pacer = null;
        pumpJoin();
      }, (moveLevel - (MOVE_BURST - 1)) * MOVE_DRAIN_MS);
      return;
    }
    moveLevel += 1;
    joinInFlight = wantedChannel;
    transport.send({ type: 'join', channel: joinInFlight });
    clearTimeout(joinTimer);
    // No answer (a lost message): give up, so later clicks work again.
    joinTimer = setTimeout(cancelJoin, 15000);
  }
  /** After each state: when the move arrived, send the next one if the target changed meanwhile. */
  function continueJoin() {
    if (joinInFlight == null || me?.channel !== joinInFlight) return;
    joinInFlight = null;
    clearTimeout(joinTimer);
    pumpJoin();
  }
  function cancelJoin() {
    joinInFlight = wantedChannel = null;
    clearTimeout(joinTimer);
    clearTimeout(pacer);
    pacer = null;
  }

  async function scrollDown() {
    await tick();
    chatEnd?.scrollIntoView({ block: 'end' });
  }

  async function sendChat(event) {
    event.preventDefault();
    const text = draft.trim();
    if (!text) return;
    if (dm) {
      if (!dmOnline) return;
      transport.send({ type: 'message', session: dmSession, text });
      dm.lines.push({ from: me?.name, private: true, text, mine: true });
    } else {
      if (!channel) return;
      transport.send({ type: 'chat', channel: channel.id, text });
      channelLines(channel.id).push({ from: me?.name, private: false, text, mine: true });
    }
    draft = '';
    await scrollDown();
  }

  // Sends the voice target to the server when the whisper toggle or the open conversation changes.
  let whisperTarget = null;
  $effect(() => {
    const target = whisperTo;
    if (target === whisperTarget) return;
    whisperTarget = target;
    // After a disconnect there is no session; the next connection starts on the channel.
    transport.send({ type: 'whisper', session: target }).catch(() => {});
  });

  // Voice activation indicator for the own avatar: the server does not echo our own talking.
  $effect(() => {
    if (phase !== 'live') return;
    const timer = setInterval(async () => (voiceDetected = await transport.voiceDetected().catch(() => false)), 100);
    return () => {
      clearInterval(timer);
      voiceDetected = false;
    };
  });

  // Level meter, read once per screen frame while its panel is open: it jumps up at once and
  // falls back smoothly, like a hardware meter.
  $effect(() => {
    if (panel !== 'input') return;
    let running = true;
    const frame = async () => {
      const peak = await transport.micLevel().catch(() => 0);
      if (!running) return;
      micLevel = Math.max(peak, micLevel * 0.85);
      requestAnimationFrame(frame);
    };
    frame();
    return () => {
      running = false;
      micLevel = 0;
    };
  });

  async function togglePanel(name) {
    panel = panel === name ? null : name;
    audioError = '';
    if (panel) devices = await transport.devices().catch(() => devices);
  }

  // No push-to-talk: the microphone always sends on voice.
  const audioSettings = () => ({ ...$state.snapshot(audio), voice_activation: true, user_gains: userGains() });

  /** Volumes by session for the people connected now. */
  function userGains() {
    const gains = {};
    for (const u of snap.users) if (volumes[u.name] != null) gains[u.session] = volumes[u.name];
    return gains;
  }

  // Sends the volumes again when one changes or people come and go.
  $effect(() => {
    if (phase !== 'live') return;
    userGains();
    save(volumesKey(), $state.snapshot(volumes));
    untrack(() => transport.setAudio(audioSettings()).catch(() => {}));
  });

  async function applyAudio() {
    save(AUDIO_KEY, $state.snapshot(audio));
    try {
      await transport.setAudio(audioSettings());
      audioError = '';
    } catch (e) {
      audioError = `No se pudo usar ese dispositivo: ${e?.message ?? e}`;
    }
  }

  // Close an audio panel on a click outside it.
  function onClick(event) {
    if (panel && !event.target.closest?.('.split')) panel = null;
  }

  // Escape closes an audio panel.
  function onKey(event) {
    if (event.key === 'Escape') panel = null;
  }

  function load(key, fallback) {
    try {
      const v = localStorage.getItem(key);
      return v ? JSON.parse(v) : fallback;
    } catch {
      return fallback;
    }
  }
  function save(key, value) {
    try {
      localStorage.setItem(key, JSON.stringify(value));
    } catch {}
  }
</script>

<svelte:window onkeydown={onKey} onclick={onClick} />

{#snippet audioPanel(kind)}
  {@const isInput = kind === 'input'}
  {@const list = isInput ? devices.inputs : devices.outputs}
  <div class="popover" role="dialog" aria-label={isInput ? 'Ajustes del micrófono' : 'Ajustes de salida'}>
    {#if isInput || list.length}
      <label>
        {isInput ? 'Micrófono' : 'Salida de audio'}
        <select bind:value={audio[kind]} onchange={applyAudio}>
          <option value={null}>Predeterminado del sistema</option>
          {#each list as d (d.id)}<option value={d.id}>{d.name}</option>{/each}
        </select>
      </label>
    {:else}
      <p class="hint">Este navegador no permite elegir la salida.</p>
    {/if}
    <label>
      <span class="row">{isInput ? 'Volumen del micrófono' : 'Volumen de salida'}
        <output>{Math.round(audio[`${kind}_gain`] * 100)} %</output></span>
      <input type="range" min="0" max="2" step="0.05" bind:value={audio[`${kind}_gain`]} oninput={applyAudio} />
    </label>
    {#if isInput}
      <label class="toggle">
        <input type="checkbox" checked={audio.noise_suppression ?? true}
          onchange={(e) => { audio.noise_suppression = e.currentTarget.checked; applyAudio(); }} />
        Reducción de ruido <small>(teclado, ventilador…)</small>
      </label>
    {/if}
    {#if !isInput}
      <label class="toggle">
        <input type="checkbox" checked={audio.sounds ?? true}
          onchange={(e) => { audio.sounds = e.currentTarget.checked; applyAudio(); }} />
        Sonidos de aviso <small>(entradas, mensajes)</small>
      </label>
    {/if}
    {#if isInput}
      <!-- Shown as sensitivity: a lower speech threshold opens the microphone more easily. -->
      {@const sensitivity = 1 - (audio.voice_threshold ?? 0.6)}
      <label>
        <span class="row">Sensibilidad de voz <output>{Math.round(sensitivity * 100)} %</output></span>
        <input type="range" min="0.05" max="0.7" step="0.05" value={sensitivity}
          oninput={(e) => { audio.voice_threshold = 1 - Number(e.currentTarget.value); applyAudio(); }} />
        <small class="hint">Baja si se envían ruidos; sube si se cortan tus palabras.</small>
      </label>
      <button type="button" class="ghost" aria-pressed={testingMic} onclick={() => (testingMic = !testingMic)}>
        {testingMic ? 'Detener la prueba' : 'Probar el micrófono'}
      </button>
      {#if testingMic}<p class="hint" role="status">Te oyes con 1 s de retraso. Los demás no oyen nada.</p>{/if}
      <!-- Square root: quiet speech still moves the bar, as people hear it. -->
      <div class="meter" role="meter" aria-label="Nivel del micrófono" aria-valuemin="0" aria-valuemax="100"
        aria-valuenow={Math.round(micLevel * 100)}>
        <!-- A fixed green-yellow-red scale, revealed up to the current level. -->
        <span style:clip-path="inset(0 {100 - Math.sqrt(micLevel) * 100}% 0 0)"></span>
      </div>
    {/if}
    {#if audioError}<p class="error" role="alert">{audioError}</p>{/if}
  </div>
{/snippet}

{#if phase !== 'live'}
  <main class="login">
    <form class="card" onsubmit={connect}>
      <div class="brand"><img src="/logo.svg" alt="" /> Susurro</div>
      {#if desktop}
        <div class="lan" aria-live="polite">
          <span class="row">En tu red
            <button type="button" class="link" onclick={searchLan} disabled={searching}>
              {searching ? 'buscando…' : 'buscar otra vez'}</button></span>
          {#each lanServers as s (`${s.host}:${s.port}`)}
            <button type="button" class="ghost lan-server" class:picked={form.host === s.host && Number(form.port) === s.port}
              onclick={() => { form.host = s.host; form.port = s.port; }}>
              {s.name} <small>{s.host}:{s.port}</small>
            </button>
          {:else}
            {#if !searching}<small class="hint">Ningún servidor se anuncia en tu red.</small>{/if}
          {/each}
        </div>
        <label>Servidor <input bind:value={form.host} placeholder="mumble.ejemplo.fr" required /></label>
        <label>Puerto <input bind:value={form.port} type="number" min="1" max="65535" /></label>
        <label>Contraseña del servidor <small>(solo si tiene)</small>
          <input bind:value={form.password} type="password" autocomplete="off" /></label>
      {/if}
      <label>Nombre <input bind:value={form.username} placeholder="Tu nombre" required /></label>
      <details class="identity">
        <summary>¿Tu nombre está reservado en otro dispositivo? Importa tu identidad</summary>
        <input type="file" accept=".pem,text/plain" onchange={importFile} aria-label="Archivo de identidad" />
        <textarea bind:value={importText} rows="3" aria-label="Texto de identidad"
          placeholder="o pega aquí el texto que empieza por -----BEGIN CERTIFICATE-----"></textarea>
        <button type="button" class="ghost" onclick={importIdentity}>Importar para «{form.username || '…'}»</button>
      </details>
      {#if importMsg}<p class="hint" role="status">{importMsg}</p>{/if}
      {#if error}<p class="error" role="alert">{error}</p>{/if}
      {#if certChanged}
        <button type="button" class="ghost" onclick={trustNewCert}>Confiar en el nuevo certificado</button>
      {/if}
      <button class="primary" disabled={phase === 'connecting'}>
        {phase === 'connecting' ? 'Conectando…' : 'Conectar'}
      </button>
    </form>
  </main>
{:else}
  <div class="app">
    <div class="toasts" role="status" aria-live="polite">
      {#each toasts as t (t.id)}<p class="toast">{t.text}</p>{/each}
    </div>
    <aside class="sidebar">
      <header class="brand"><img src="/logo.svg" alt="" /> {desktop ? form.host : location.hostname}</header>
      <nav aria-label="Canales">
        <ChannelTree {snap} {talking} {whispering} current={wantedChannel ?? channel?.id} onjoin={openChannel} onuser={(s) => openDm(nameOf(s))}
          onmove={(session, channel) => transport.send({ type: 'move', session, channel })} />
      </nav>
      {#if dmList.length}
        <nav aria-label="Mensajes privados" class="dms">
          <h2>Privado</h2>
          <ul>
            {#each dmList as d (d.name)}
              {@const session = sessionOf(d.name)}
              <li>
                <button class="dm" class:current={d.name === dmWith} class:offline={session == null} onclick={() => openDm(d.name)}>
                  <span class="avatar small" class:whisper={whispering.has(session)}>{d.name[0]}</span>
                  <span class="name">{d.name}</span>
                  {#if d.unread}<span class="badge" aria-label="{d.unread} sin leer">{d.unread}</span>{/if}
                </button>
              </li>
            {/each}
          </ul>
        </nav>
      {/if}
    </aside>

    <section class="chat">
      {#if dm}
        <header class="dm-header">
          <span><span class="hash">@</span>{dm.name}{#if !dmOnline}<small>&nbsp;· desconectado</small>{/if}</span>
          <label class="user-volume" title="Volumen de {dm.name} para ti">
            <Icon name="headphones" size={16} />
            <input type="range" min="0" max="2" step="0.05" aria-label="Volumen de {dm.name}"
              value={volumes[dm.name] ?? 1} oninput={(e) => (volumes[dm.name] = Number(e.currentTarget.value))} />
            <output>{Math.round((volumes[dm.name] ?? 1) * 100)} %</output>
          </label>
          <button class="whisper-btn" class:on={whisperTo != null} aria-pressed={whisperTo != null} disabled={!dmOnline}
            onclick={() => (whisperOn = !whisperOn)}>
            <Icon name="mic" size={16} /> {whisperTo != null ? 'Susurrando' : 'Susurrar'}
          </button>
        </header>
      {:else}
        <header><span class="hash">#</span>{wantedChannel != null ? channelName(wantedChannel) : (channel?.name ?? '…')}
          {#if wantedChannel != null}<small class="moving">entrando…</small>{/if}</header>
      {/if}
      <ol class="messages" aria-live="polite">
        {#each lines as line, i (i)}
          <li class:mine={line.mine} class:mention={line.mention}>
            <strong>{line.from ?? 'Servidor'}</strong>
            {#if line.private && !dm}<em>privado</em>{/if}
            <p>{#each richText(line.text) as part}{#if part.url}<a href={part.url} target="_blank" rel="noopener noreferrer">{part.url}</a>{:else}{part.text}{/if}{/each}</p>
            {#each line.images ?? [] as src}<img class="inline-image" {src} alt="Imagen de {line.from ?? 'Servidor'}" />{/each}
          </li>
        {:else}
          <li class="empty">
            {#if dm}Conversación privada con {dm.name}. Solo {dm.name} ve estos mensajes. Con «Susurrar», solo {dm.name} oye tu voz.
            {:else}Nadie ha escrito todavía. Habla y tu voz se envía al canal. Haz clic en una persona para hablarle en privado.{/if}
          </li>
        {/each}
        <li bind:this={chatEnd} aria-hidden="true"></li>
      </ol>
      {#if notice}<p class="notice" class:ok={noticeOk} role="status">{notice}</p>{/if}
      <form class="composer" onsubmit={sendChat}>
        {#if mentionList.length}
          <ul class="mentions" aria-label="Personas">
            {#each mentionList as name, i (name)}
              <li><button type="button" class:first={i === 0} onclick={() => complete(name)}>@{name}</button></li>
            {/each}
          </ul>
        {/if}
        <input bind:this={composer} bind:value={draft} onkeydown={onComposerKey} aria-label="Mensaje" disabled={dm ? !dmOnline : wantedChannel != null}
          placeholder={dm ? `Mensaje privado a ${dm.name}` : `Mensaje a #${channel?.name ?? ''}`} />
        <button class="primary" aria-label="Enviar"><Icon name="send" /></button>
      </form>
    </section>

    <footer class="controls">
      <div class="who">
        <span class="avatar" class:talking={speaking && whisperTo == null} class:whisper={whisperTo != null}>{me?.name?.[0] ?? '?'}</span>
        <span>{me?.name}{#if me?.registered}<span class="registered" title="Nombre reservado: solo este {desktop ? 'equipo' : 'navegador'} puede usarlo"> ✓</span>{/if}<small>
          {#if testingMic}Probando el micrófono
          {:else if whisperTo != null}Susurrando a {nameOf(whisperTo)}
          {:else if speaking}Hablando en #{channel?.name}
          {:else if me?.muted}Micrófono silenciado
          {:else}Habla y se envía{/if}
        </small></span>
        {#if me?.registered}
          <button class="ghost register" onclick={exportIdentity}
            title="Copia y descarga tu identidad, para usar este nombre en otro dispositivo">Exportar identidad</button>
        {/if}
        {#if me && !me.registered}
          <button class="ghost register" class:confirm={confirmRegister} onclick={register}
            title="Registra tu nombre en el servidor: nadie más podrá usarlo">
            {confirmRegister ? `¿Seguro? Solo este ${desktop ? 'equipo' : 'navegador'} podrá usar «${me.name}»` : 'Reservar mi nombre'}
          </button>
        {/if}
      </div>
      <div class="split">
        <button class="round" class:alert={me?.muted} aria-pressed={me?.muted} title="Silenciar"
          onclick={() => transport.send({ type: 'mute', on: !me?.muted })}><Icon name={me?.muted ? 'mic-off' : 'mic'} /></button>
        <button class="chevron" aria-label="Ajustes del micrófono" aria-expanded={panel === 'input'}
          onclick={() => togglePanel('input')}><Icon name="chevron" size={14} /></button>
        {#if panel === 'input'}{@render audioPanel('input')}{/if}
      </div>
      <div class="split">
        <button class="round" class:alert={me?.deafened} aria-pressed={me?.deafened} title="Ensordecer"
          onclick={() => transport.send({ type: 'deafen', on: !me?.deafened })}><Icon name={me?.deafened ? 'headphones-off' : 'headphones'} /></button>
        <button class="chevron" aria-label="Ajustes de salida" aria-expanded={panel === 'output'}
          onclick={() => togglePanel('output')}><Icon name="chevron" size={14} /></button>
        {#if panel === 'output'}{@render audioPanel('output')}{/if}
      </div>
      <button class="round danger" title="Desconectar" onclick={() => transport.send({ type: 'disconnect' })}><Icon name="leave" /></button>
    </footer>
  </div>
{/if}
