<script>
  import ChannelTree from './ChannelTree.svelte';
  import Icon from './Icon.svelte';
  import { t } from './i18n.svelte.js';

  let { snap, talking, whispering, current, onjoin, onuser, onmove, parent = null } = $props();

  const children = $derived(
    snap.channels
      .filter((c) => c.parent === parent)
      .sort((a, b) => a.position - b.position || a.name.localeCompare(b.name)),
  );

  // Drag a person onto a channel to move them there; the server checks the permission.
  const DRAG_TYPE = 'application/x-susurro-session';
  let over = $state(null); // channel under the dragged person
  const carriesPerson = (event) => event.dataTransfer?.types.includes(DRAG_TYPE);
  function onDrop(event, channel) {
    over = null;
    const session = Number(event.dataTransfer.getData(DRAG_TYPE));
    const person = snap.users.find((u) => u.session === session);
    if (person && person.channel !== channel) onmove(session, channel);
  }
</script>

<ul class="tree">
  {#each children as ch (ch.id)}
    <li>
      <button class="channel" class:current={ch.id === current} class:drop={over === ch.id} onclick={() => onjoin(ch.id)}
        title={ch.id === current ? t('tree.here') : t('tree.enter', { name: ch.name })}
        ondragover={(e) => { if (carriesPerson(e)) { e.preventDefault(); over = ch.id; } }}
        ondragleave={() => (over = null)}
        ondrop={(e) => { e.preventDefault(); onDrop(e, ch.id); }}>
        <span class="hash">#</span>{ch.name}
      </button>
      <ul class="users">
        {#each snap.users.filter((u) => u.channel === ch.id) as u (u.session)}
          {@const me = u.session === snap.me}
          <li>
            <button class="user" class:me disabled={me} onclick={() => onuser(u.session)} draggable={!me}
              ondragstart={(e) => e.dataTransfer.setData(DRAG_TYPE, String(u.session))}
              title={me ? t('tree.you') : t('tree.user', { name: u.name })}>
              <span class="avatar small" class:talking={talking.has(u.session)} class:whisper={whispering.has(u.session)}>{u.name[0]}</span>
              <span class="name">{u.name}</span>
              {#if u.deafened}<Icon name="headphones-off" size={14} />{:else if u.muted}<Icon name="mic-off" size={14} />{/if}
            </button>
          </li>
        {/each}
      </ul>
      <ChannelTree {snap} {talking} {whispering} {current} {onjoin} {onuser} {onmove} parent={ch.id} />
    </li>
  {/each}
</ul>
