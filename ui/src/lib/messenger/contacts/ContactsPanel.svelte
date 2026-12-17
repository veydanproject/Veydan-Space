<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<script lang="ts">
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import { toast } from '$lib/core/ui/toast.svelte';
  import { messengerStore } from '../store.svelte';
  import { confirmStore } from '../shared/confirm.svelte';
  import { contactLabel, messengerError, type MessengerContact } from '../api';
  import ShareDialog from '../content/ShareDialog.svelte';
  import MessageContent from '../content/MessageContent.svelte';
  import BioView from './BioView.svelte';
  import SocialLinks from './SocialLinks.svelte';
  import Avatar from './Avatar.svelte';
  import ContactAddForm from './ContactAddForm.svelte';
  import ContextMenu, { type MenuEntry } from '$lib/core/ui/ContextMenu.svelte';
  import MyQrButton from '../invites/MyQrButton.svelte';
  import ScanQrButton from '../invites/ScanQrButton.svelte';
  import { contactHaystacks, matchesQuery } from '../shared/search';
  import { chatStore } from '../chats/chatStore.svelte';
  import BotLabel from './BotLabel.svelte';

  interface Props {
    onchat?: (pubkey: string) => void;
    /** The phone: its screen has the title and the add action; the contacts are a list, not a card. */
    compact?: boolean;
    /** The phone's search above the list: the rows it finds, as the computer's ContactList finds them. */
    query?: string;
  }
  let { onchat, compact = false, query = '' }: Props = $props();

  const q = $derived(query.trim());
  const haystacks = $derived(contactHaystacks(messengerStore.contacts));
  const found = $derived(q ? messengerStore.contacts.filter((c) => matchesQuery(haystacks.get(c.pubkey) ?? '', q)) : messengerStore.contacts);

  let busy = $state(false);
  let openId = $state<string | null>(null);
  let editNick = $state('');
  let editNote = $state('');
  let nip05Result = $state<Record<string, boolean>>({});
  /** Whose link is being shared. */
  let sharing = $state<string | null>(null);
  let shareOpen = $state(false);

  async function run(fn: () => Promise<unknown>) {
    busy = true;
    try { await fn(); }
    catch (e) { toast.error(messengerError(e), { action: false }); }
    finally { busy = false; }
  }

  /** Removal asks first, in the words of the card and the chat; a refusal removes nothing. */
  async function remove(c: MessengerContact) {
    if (!(await confirmStore.ask($t('msg_rel_confirm_remove', { name: contactLabel(c) }), $t('common_remove'), true, 'user-minus'))) return;
    await run(() => messengerStore.removeContact(c.pubkey));
  }

  // The phone: Write and Save stay buttons, the rest of a contact's actions are a sheet.
  let moreFor = $state<MessengerContact | null>(null);
  const moreItems = $derived.by<MenuEntry[]>(() => {
    const c = moreFor;
    if (!c) return [];
    return [
      { label: $t('msg_share_contact'), icon: 'share', onselect: () => { sharing = c.pubkey; shareOpen = true; } },
      {
        label: c.followed ? $t('msg_contacts_unfollow') : $t('msg_contacts_follow'),
        icon: 'user',
        onselect: () => void run(() => messengerStore.setFollowed(c.pubkey, !c.followed)),
      },
      { label: $t('msg_contacts_refresh'), icon: 'refresh-cw', onselect: () => void run(() => messengerStore.requestProfile(c.pubkey)) },
      ...(c.profile?.nip05
        ? [{
            label: $t('msg_contacts_verify_nip05') + (c.pubkey in nip05Result ? (nip05Result[c.pubkey] ? ' ✓' : ' ✗') : ''),
            icon: 'rosette-discount-check',
            onselect: () => void run(async () => { nip05Result = { ...nip05Result, [c.pubkey]: await messengerStore.verifyNip05(c.pubkey) }; }),
          }]
        : []),
      { type: 'separator' },
      { label: $t('common_remove'), icon: 'user-minus', danger: true, onselect: () => void remove(c) },
    ];
  });

  function toggle(c: MessengerContact) {
    if (openId === c.pubkey) { openId = null; return; }
    openId = c.pubkey;
    editNick = c.nickname ?? '';
    editNote = c.note ?? '';
  }


  /** The bot of Veydan Cloud, by the key built into the app. */
  const official = $derived(chatStore.chats.find((c) => c.bot)?.peer_pubkey ?? null);
</script>

<div class="contacts" class:card={!compact} class:compact>
  {#if !compact}
    <div class="title-row">
      <div class="card-title"><Icon name="book-user" size={16} /> {$t('msg_contacts_title')}</div>
      <span class="title-actions">
        <ScanQrButton disabled={!messengerStore.status?.runtime?.session_active} />
        <MyQrButton disabled={!messengerStore.status?.runtime?.session_active} />
      </span>
    </div>
  {/if}
  <p class="muted">{$t('msg_contacts_text')}</p>

  {#if !compact}<ContactAddForm />{/if}

  {#if messengerStore.contacts.length === 0}
    <div class="muted small empty">{$t('msg_contacts_empty')}</div>
  {:else if compact && found.length === 0}
    <div class="muted small empty" role="status">{$t('common_nothing_found')}</div>
  {:else if compact}
    <!-- The phone: the rows are the .list-row of a computer's list (64, an avatar of 48, a hairline from the text);
         the open one is a card with the head of ContactDetails: NIP-05 with its ✓/✗ and the «following» mark (T8-09). -->
    <ul class="list-rows">
      {#each found as c (c.pubkey)}
        <li>
          {#if openId === c.pubkey}
            <div class="open-card">
              <button class="list-row" aria-expanded="true" onclick={() => toggle(c)}>
                <Avatar url={c.profile?.picture ?? null} label={contactLabel(c)} seed={c.pubkey} size={48} />
                <span class="list-row-body">
                  <span class="list-row-top"><span class="list-row-name">{contactLabel(c)}</span>{#if c.profile?.bot || c.pubkey === official}<BotLabel official={c.pubkey === official} />{/if}</span>
                  <span class="list-row-bottom">
                    {#if c.profile?.nip05}
                      <!-- The result of Verify stays here: the sheet that ran it is closed by then. -->
                      {@const checked = c.pubkey in nip05Result ? nip05Result[c.pubkey] : null}
                      {@const ok = checked ?? c.profile.nip05_verified}
                      <span class="nip05" class:ok class:bad={checked === false} aria-live="polite"
                        title={ok ? $t('msg_contacts_nip05_ok') : checked === false ? $t('msg_contacts_nip05_failed') : undefined}>
                        <span class="nip05-text">{c.profile.nip05}</span>{#if ok}<span class="mark" role="img" aria-label={$t('msg_contacts_nip05_ok')}><Icon name="check" size={14} /></span>{:else if checked === false}<span class="mark" role="img" aria-label={$t('msg_contacts_nip05_failed')}><Icon name="x" size={14} /></span>{/if}
                      </span>
                    {:else}
                      <span class="list-row-line">{c.npub.slice(0, 16)}…</span>
                    {/if}
                    {#if c.followed}<span class="follow-tag">{$t('msg_contacts_following')}</span>{/if}
                  </span>
                </span>
              </button>
              {@render details(c)}
            </div>
          {:else}
            <button class="list-row" aria-expanded="false" onclick={() => toggle(c)}>
              <Avatar url={c.profile?.picture ?? null} label={contactLabel(c)} seed={c.pubkey} size={48} />
              <span class="list-row-body">
                <span class="list-row-top"><span class="list-row-name">{contactLabel(c)}</span>{#if c.profile?.bot || c.pubkey === official}<BotLabel official={c.pubkey === official} />{/if}</span>
                <span class="list-row-bottom"><span class="list-row-line">{c.profile?.nip05 || `${c.npub.slice(0, 16)}…`}</span></span>
              </span>
            </button>
          {/if}
        </li>
      {/each}
    </ul>
  {:else}
    <ul class="list divided">
      {#each messengerStore.contacts as c (c.pubkey)}
        <li class="row" class:open={openId === c.pubkey}>
          <button class="head" onclick={() => toggle(c)}>
            <Avatar url={c.profile?.picture ?? null} label={contactLabel(c)} seed={c.pubkey} />
            <span class="info">
              <span class="name">
                {contactLabel(c)}
                {#if c.profile?.bot || c.pubkey === official}<BotLabel official={c.pubkey === official} />{/if}
                {#if c.followed}<span class="tag">{$t('msg_contacts_following')}</span>{/if}
              </span>
              <span class="meta">
                {#if c.profile?.nip05}
                  {@const checked = c.pubkey in nip05Result ? nip05Result[c.pubkey] : null}
                  {@const ok = checked ?? c.profile.nip05_verified}
                  <span
                    class:verified={ok}
                    class:unverified={checked === false}
                    title={ok ? $t('msg_contacts_nip05_ok') : checked === false ? $t('msg_contacts_nip05_failed') : undefined}
                    aria-live="polite"
                  >{c.profile.nip05}{ok ? ' ✓' : checked === false ? ' ✗' : ''}</span> ·
                {/if}
                <code>{c.npub.slice(0, 16)}…</code>
              </span>
            </span>
          </button>

          {#if openId === c.pubkey}{@render details(c)}{/if}
        </li>
      {/each}
    </ul>
  {/if}
</div>

{#snippet details(c: MessengerContact)}
  <div class="details">
    {#if c.profile?.bio?.length}<BioView spans={c.profile.bio} />{:else if c.profile?.about}<div class="about"><MessageContent text={c.profile.about} cards={false} /></div>{/if}
    {#if c.profile?.socials?.length}<SocialLinks socials={c.profile.socials} compact />{/if}
    <div class="grid">
      <label><span>{$t('msg_contacts_nickname')}</span><input type="text" bind:value={editNick} disabled={busy} /></label>
      <label><span>{$t('msg_contacts_note')}</span><input type="text" bind:value={editNote} disabled={busy} /></label>
    </div>
    <div class="actions">
      {#if onchat}
        <button class="btn btn-primary btn-sm" disabled={busy} onclick={() => onchat(c.pubkey)}>
          <Icon name="message-circle" size={12} />{$t('msg_contacts_write')}
        </button>
      {/if}
      <button class="btn btn-ghost btn-sm" disabled={busy}
        onclick={() => run(() => messengerStore.updateContact(c.pubkey, { nickname: editNick.trim() || null, note: editNote.trim() || null }))}>
        {$t('common_save')}
      </button>
      {#if compact}
        <span class="spacer"></span>
        <button class="btn btn-ghost btn-sm more" disabled={busy} onclick={() => (moreFor = c)} aria-label={$t('msg_contacts_more')} title={$t('msg_contacts_more')}>
          <Icon name="more-horizontal" size={16} />
        </button>
      {:else}
      <button class="btn btn-ghost btn-sm" disabled={busy} onclick={() => { sharing = c.pubkey; shareOpen = true; }}>
        <Icon name="share" size={12} />{$t('msg_share_contact')}
      </button>
      <button class="btn btn-ghost btn-sm" disabled={busy}
        onclick={() => run(() => messengerStore.setFollowed(c.pubkey, !c.followed))}>
        {c.followed ? $t('msg_contacts_unfollow') : $t('msg_contacts_follow')}
      </button>
      <button class="btn btn-ghost btn-sm" disabled={busy} onclick={() => run(() => messengerStore.requestProfile(c.pubkey))}>
        <Icon name="refresh-cw" size={12} />{$t('msg_contacts_refresh')}
      </button>
      {#if c.profile?.nip05}
        <button class="btn btn-ghost btn-sm" disabled={busy}
          onclick={() => run(async () => { nip05Result = { ...nip05Result, [c.pubkey]: await messengerStore.verifyNip05(c.pubkey) }; })}>
          {$t('msg_contacts_verify_nip05')}{c.pubkey in nip05Result ? (nip05Result[c.pubkey] ? ' ✓' : ' ✗') : ''}
        </button>
      {/if}
      <span class="spacer"></span>
      <button class="btn btn-danger-soft btn-sm" disabled={busy} onclick={() => remove(c)}>
        <Icon name="user-minus" size={12} />{$t('common_remove')}
      </button>
      {/if}
    </div>
  </div>
{/snippet}

{#if moreFor}
  <ContextMenu open x={0} y={0} items={moreItems} onclose={() => (moreFor = null)} />
{/if}

{#if sharing}
  {@const who = sharing}
  <ShareDialog bind:open={shareOpen} card={{ pubkey: who }} exclude={`dm:${who}`} />
{/if}

<style>
  .contacts { max-width: 680px; width: 100%; margin-inline: auto; display: flex; flex-direction: column; gap: var(--sp-3); }
  .card-title { display: flex; align-items: center; gap: var(--sp-2); }
  .title-row { display: flex; align-items: center; justify-content: space-between; gap: var(--sp-2); }
  .title-actions { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; justify-content: flex-end; }
  .muted { color: var(--text-2); font-size: var(--fs-sm); margin: 0; }
  .small { font-size: var(--fs-xs); }
  .list { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: var(--sp-1); --rows-gap: var(--sp-1); }
  .row { border: 1px solid var(--border); border-radius: var(--radius-sm); background: var(--surface); }
  .row.open { border-color: var(--accent-border); }
  .head {
    display: flex; align-items: center; gap: var(--sp-3); width: 100%; text-align: left;
    background: none; border: none; color: inherit; font: inherit; cursor: pointer; padding: var(--sp-2) var(--sp-3);
  }
  .info { display: flex; flex-direction: column; gap: 2px; min-width: 0; }
  .name { display: flex; align-items: center; gap: 6px; font-weight: var(--fw-semibold); font-size: var(--fs-sm); }
  .tag { font-size: var(--fs-xs); padding: 1px var(--sp-2); border-radius: var(--radius-pill); background: var(--accent-tint); color: var(--accent-text-2); }
  .meta { color: var(--text-3); font-size: var(--fs-xs); }
  .meta code { font-family: var(--font-mono); }
  .verified { color: var(--success-text); }
  .unverified { color: var(--danger-text); }
  .details { display: flex; flex-direction: column; gap: var(--sp-2); padding: 0 var(--sp-3) var(--sp-3); border-top: 1px solid var(--border); padding-top: var(--sp-2); }
  .about { margin: 0; font-size: var(--fs-sm); color: var(--text-body); white-space: pre-wrap; }
  .grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(160px, 1fr)); gap: var(--sp-2); }
  .grid label { display: flex; flex-direction: column; gap: 4px; font-size: var(--fs-xs); color: var(--text-3); }
  .grid input {
    font: inherit; font-size: var(--fs-sm); color: var(--text);
    background: var(--surface-2); border: 1px solid var(--border); border-radius: var(--radius-field); padding: 6px 8px;
  }
  .actions { display: flex; gap: var(--sp-1); flex-wrap: wrap; align-items: center; }
  .spacer { flex: 1; }

  /* The phone: the rows lie on the screen's background as a computer's .list-row; the hint above them is 13 px --text-3. */
  .compact .muted { font-size: var(--fs-sm); color: var(--text-3); line-height: var(--lh-base); padding: 0 var(--sp-3); }
  .compact .empty { text-align: center; padding: var(--sp-6) var(--sp-4); font-size: var(--fs-sm); }
  .compact .list-rows { padding: 0; }
  /* The open one: a card, its head the row, then what ContactDetails has under its head. */
  .open-card {
    margin: var(--sp-1) 0; overflow: hidden; border-radius: var(--radius-lg);
    background: var(--m-card, var(--surface)); border: 1px solid var(--m-card-border, var(--border));
  }
  .open-card .list-row { border-radius: 0; }
  .open-card .list-row:hover { background: none; }
  .open-card .list-row:active { background: var(--surface-hover); }
  .open-card .list-row-bottom { flex-wrap: wrap; row-gap: 2px; }
  .nip05 { display: inline-flex; align-items: center; gap: var(--sp-1); min-width: 0; font-size: var(--fs-sm); color: var(--text-2); }
  .nip05-text { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .nip05 .mark { display: inline-flex; flex-shrink: 0; }
  .nip05.ok { color: var(--success-text); }
  .nip05.bad { color: var(--danger-text); }
  .follow-tag { flex-shrink: 0; line-height: var(--lh-snug); padding: 3px var(--sp-2); border-radius: var(--radius-pill); font-size: var(--fs-xs); font-weight: var(--fw-semibold); background: var(--accent-bg); color: var(--accent-text); }
  .follow-tag::first-letter { text-transform: uppercase; }
  .compact .details { padding: var(--sp-3) var(--sp-4) var(--sp-4); border-top-color: var(--m-card-border, var(--border)); }
  .compact .grid input { font-size: var(--fs-md); padding: 8px 10px; }
</style>
