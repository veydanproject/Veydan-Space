<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  «Устройства и доступ» on the page of the cloud (cloud-recovery.md §6, §8,
  §11): one list of the ways into the account — another device, the
  Recovery Key, the trusted people — and the help to a friend. The Recovery
  Key is set up and reissued here: both ask the secret of the lock and show
  the 12 words, with the check of three words (RecoveryKeyCard). The words
  shown are in force only after «Done» of the card (row 134 of the plan):
  until then the old ones stand, and a card that was left is offered again
  here — the same words, or «Cancel» to give them up.
  Another device and the help to a friend go over the relays and need no
  account; the Recovery Key and the trusted people keep their copy in the
  account, so without one they are not offered.
  The copy for recovery carries the vault of sync (§4): on a device that
  syncs nowhere the setup turns on Veydan Cloud first and says so; a
  storage of the user's own that is chosen but not connected is finished
  in the settings of sync, and the way there is shown.
-->
<script lang="ts">
  import { onMount } from 'svelte';
  import { t, locale } from '$lib/core/i18n';
  import { joinErrorKey } from '$lib/core/join-error';
  import { isMobile } from '$lib/core/platform';
  import { appLock } from '$lib/core/lock/store.svelte';
  import RecoveryKeyCard from '$lib/core/lock/RecoveryKeyCard.svelte';
  import { asCloudError, cloudApi, socialApi, type CloudError, type CloudRecoveryInfo, type CloudRecoveryKeyStatus, type CloudTrustees } from '$lib/cloud/api';
  import { dateOf } from '$lib/cloud/account';
  import { escrowNotes, lockWordsLine } from '$lib/cloud/accessWords';
  import { noteStale, staleNotice } from '$lib/cloud/social.svelte';
  import { confirmedWay, issueWords, keyElsewhere, peopleSilent, recoveryRefusal, waitingLine, wordsActions, wordsAgain, wordsFinal } from '$lib/cloud/recoveryKey';
  import { cloudPage } from '$lib/cloud/status.svelte';
  import { connectCloudVault, loadVaultState, type VaultState } from '$lib/cloud/vault';
  import { acceptableManifest, acceptCloudVault, cloudVaultExists, VAULT_DOWNGRADED, vaultWord } from '$lib/core/sync/cloud';
  import Actions from '$lib/cloud/Actions.svelte';
  import NavRow from '$lib/core/ui/NavRow.svelte';
  import Notice from '$lib/core/ui/Notice.svelte';
  import RowList from '$lib/cloud/RowList.svelte';

  let {
    hasAccount,
    recovery = null,
  }: {
    hasAccount: boolean;
    /** What the server knows of the trusted people of the account. */
    recovery?: CloudRecoveryInfo | null;
  } = $props();

  let status = $state<CloudRecoveryKeyStatus | null>(null);
  /** The trusted people this device keeps; the server may know others (KA1-03). */
  let trustees = $state<CloudTrustees | null>(null);
  let loadError = $state<CloudError | null>(null);
  let secret = $state('');
  let asking = $state<'setup' | 'reissue' | null>(null);
  let busy = $state(false);
  let error = $state('');
  let words = $state<string | null>(null);
  /**
   * The three words were checked and the words are being put in force (seconds: the escrow, the old words, the lock):
   * the card gives way to a line that says so, as on the screen of the protection (QA 2026-12-10 round 3, F18b).
   */
  let saving = $state(false);
  /** They are in force now: one line says the words are saved, the card having closed by itself (F18b). */
  let saved = $state(false);
  /** Names the words of the card: «Done» and «Cancel» act on these alone. */
  let token = $state<string | null>(null);
  let how = $state(false);
  /** The last refusal was `no_sync_vault`: the way to the settings of sync is shown. */
  let noVault = $state(false);
  /** The vault of sync of this device, asked when the setup opens. */
  let vault = $state<VaultState>('joined');
  /**
   * The join of the first setup was refused as a vault still locked the old way (cloud-recovery.md 14.2): the sha256
   * of its manifest, for the person's word «It's my vault — connect» (QA 2026-12-10, D1). Null otherwise.
   */
  let downgraded = $state<string | null>(null);
  /**
   * The first setup joins the vault the account has, and the lock that is on refuses that join (`ERR_JOIN_OWN_LOCK`,
   * its key holds data behind its own lock): said when the setup opens, before the secret is typed, with the way to
   * the settings of sync (QA 2026-12-10, D2).
   */
  let lockBlocks = $state(false);
  /** The settings of sync: a card of the settings on a computer, a page on a phone. */
  const syncHref = isMobile ? '/settings/sync' : '/settings#sync';

  const lockOn = $derived(appLock.status.enabled);
  const issued = $derived(status?.issued === true);
  /** Words were shown and are not in force yet, and their card is not open: they are offered again. */
  const waiting = $derived(status?.words_prepared === true && !words);
  /** The person confirmed them and they are not in force yet: the app finishes by itself (`wait`), or it needs the person (`retry`, `anew`). Not confirmed: `null`. */
  const way = $derived(confirmedWay(status, Date.now() / 1000));
  /** The confirmed words took the place of the others in the storage: no cancel and no «issue anew» from here, only the words again with the secret of the lock. */
  const final = $derived(wordsFinal(status));
  const offers = $derived(wordsActions(way, final));
  /** The key was issued on another device: nothing of it is here, yet the server says the recovery is configured (the row of the lock proves nothing) (KA1-02), or the words of this device were replaced there. */
  const elsewhere = $derived(keyElsewhere(status, recovery));
  /** The person's word to issue anew: sent with the call. */
  let anyway = $state(false);
  /** The call itself was refused as «issued elsewhere» (the storage knows what vcloud does not): the open form offers «Issue anew». */
  let anew = $state(false);
  const keyLine = $derived.by(() => {
    if (!status) return loadError ? loadError.message || loadError.code : '';
    if (elsewhere) return $t('cloud_recovery_elsewhere');
    if (!status.issued) return $t('cloud_recovery_not_issued');
    // The day the words were issued, never that of a later write of their copy (QA 2026-12-10, D6).
    return status.words_issued_at
      ? $t('cloud_recovery_issued', { date: dateOf(status.words_issued_at, $locale) })
      : $t('cloud_recovery_key');
  });
  /** What the words say of the lock of this device, and of the copy kept under them (never an alarm: notes with the reissue as the way on). */
  const lockWords = $derived(lockWordsLine(status));
  const notes = $derived(escrowNotes(status));
  const notesShown = $derived(!asking && !words && !waiting && issued && !elsewhere);
  /** The words just confirmed here are in force: not while others wait or the confirmation could not end yet. */
  const savedShown = $derived(saved && !saving && !asking && !words && !waiting && !way && issued);
  const trusteesLine = $derived.by(() => {
    if (!issued) return $t('cloud_trustees_need_key');
    if (recovery?.configured && trustees && !trustees.configured) return $t('cloud_trustees_missing');
    // A set that is stale says why, here too: nothing of it is sent from this device.
    const stale = trustees ? staleNotice(trustees) : null;
    if (stale) return $t(stale.key);
    if (recovery?.configured && recovery.k && recovery.n) return $t('cloud_recovery_on', { k: String(recovery.k), n: String(recovery.n) });
    return $t('cloud_trustees_off');
  });

  onMount(() => {
    void appLock.refresh();
    void load();
  });

  async function load() {
    try {
      status = await cloudApi.recoveryStatus();
      trustees = await socialApi.trustees().catch(() => null);
      loadError = null;
    } catch (e) {
      loadError = asCloudError(e);
    }
  }

  async function start(what: 'setup' | 'reissue') {
    error = '';
    saved = false;
    secret = '';
    noVault = false;
    if (what === 'setup') vault = await loadVaultState();
    lockBlocks = what === 'setup' && vault === 'none' && lockOn && (await cloudVaultExists());
    // The explicit word of the owner: the button said «issue anew» and the form asks again.
    anyway = elsewhere;
    anew = false;
    downgraded = null;
    asking = what;
  }

  async function issue() {
    // Words that wait are shown again by the call that made them: the same words come.
    const what = asking ?? (waiting ? (issued ? 'reissue' : 'setup') : null);
    if (!what || busy) return;
    busy = true;
    error = '';
    noVault = false;
    try {
      if (asking === 'setup' && vault === 'none') {
        if (downgraded) await acceptCloudVault(downgraded);
        else await connectCloudVault(cloudPage.status?.account?.plan ?? cloudPage.status?.kept?.plan ?? null);
        downgraded = null;
        vault = 'joined';
      }
      // Words that wait are asked for by their token: a row that is behind the app never gets other words in their place.
      const result = await issueWords(what, lockOn ? secret : null, anyway, asking ? null : wordsAgain(status));
      if ('anew' in result) {
        // Refused although nothing here said so: the form stays, says why, and its button is «Issue anew».
        anyway = true;
        anew = true;
        error = recoveryRefusal(result.anew, (key) => $t(key));
        return;
      }
      words = result.shown.words;
      token = result.shown.token;
      noteStale(result.shown.trustees_stale, (key) => $t(key));
      asking = null;
      anyway = false;
      anew = false;
      secret = '';
      await load();
    } catch (e) {
      const refusal = asCloudError(e);
      if (!asking && refusal.code === 'reissue_not_prepared') {
        // The words wait no more (the app put them in force meanwhile, or they were given up): the row was behind, and says how they stand now.
        secret = '';
        await load();
        return;
      }
      noVault = refusal.code === 'no_sync_vault';
      // The vault of the account was not joined: the words of the settings of sync. One still locked the old way is
      // the person's to accept here; with a lock on, the word would only reach the refusal of the lock (D2), so that
      // refusal and its way out are said instead.
      const joinKey = joinErrorKey(e);
      const old = vaultWord(e)?.code === VAULT_DOWNGRADED;
      downgraded = old && !lockOn ? await acceptableManifest(e) : null;
      lockBlocks = asking === 'setup' && (joinKey === 'settings_sync_join_own_lock' || (old && lockOn));
      error = old && lockOn ? $t('settings_sync_join_own_lock') : joinKey ? $t(joinKey) : recoveryRefusal(refusal, (key) => $t(key));
    } finally {
      busy = false;
    }
  }

  /**
   * «Done» of the card: the words are written down and checked. Only now they take the place
   * of the old ones (`cloud_recovery_key_confirm`, for the words of this card alone). A
   * confirmation that could not end yet stays the person's word: the card closes and the row
   * says the words are being put in place. Words that are not the ones waiting any more, or a
   * lock that changed since they were shown: the card closes and what waits is offered again.
   */
  async function done() {
    if (busy || !token) return;
    busy = true;
    saving = true;
    saved = false;
    error = '';
    try {
      noteStale((await cloudApi.recoveryKeyConfirm(token))?.trustees_stale, (key) => $t(key));
      words = null;
      token = null;
      void appLock.refresh();
      await load();
      saved = true;
    } catch (e) {
      const refusal = asCloudError(e);
      await load();
      // Also words that are no more: other words were confirmed on another device since, and these were given up.
      if (refusal.code === 'reissue_secret_needed' || refusal.code === 'reissue_not_prepared' || status?.words_confirmed || status?.words_prepared === false) {
        words = null;
        token = null;
      }
      // The form that opens says what to do (the secret again), and so does the row of words
      // being put in place; the other refusals are told.
      error = refusal.code === 'reissue_secret_needed' || status?.words_confirmed ? '' : recoveryRefusal(refusal, (key) => $t(key));
    } finally {
      busy = false;
      saving = false;
    }
  }

  /**
   * The way out of words confirmed that cannot be put in force beside what the storage holds of another
   * device: they are given up, and the form to issue anew opens with the person's word given.
   */
  async function issueAnew() {
    const what = issued ? 'reissue' : 'setup';
    await giveUp();
    if (error || status?.words_prepared) return;
    await start(what);
    anyway = true;
    anew = true;
  }

  /** «Later» of a card whose words are not given up any more: it closes, and the row offers the words again. */
  function later() {
    words = null;
    token = null;
    error = '';
  }

  /** «Cancel»: the words that are not in force yet are given up, the old ones stand. */
  async function giveUp() {
    if (busy) return;
    busy = true;
    error = '';
    try {
      await cloudApi.recoveryKeyCancel(token);
      words = null;
      token = null;
      secret = '';
      void appLock.refresh();
    } catch (e) {
      error = recoveryRefusal(asCloudError(e), (key) => $t(key));
    } finally {
      await load();
      busy = false;
    }
  }
</script>

<RowList label={$t('cloud_access_title')} id="recovery-key">
  <NavRow variant="list" icon="smartphone" title={$t('cloud_link_add_entry')} sub={$t('cloud_link_add_sub')} href="/cloud/add-device" />
  {#if hasAccount}
    <NavRow variant="list" icon="key" title={$t('cloud_recovery_key')} sub={keyLine} tone={status && (!issued || elsewhere) ? 'warn' : undefined}>
      {#snippet end()}
        {#if !asking && !words && !waiting && status}
          {#if issued && !elsewhere}
            <button class="btn btn-ghost btn-sm" type="button" onclick={() => start('reissue')}>{$t('cloud_recovery_reissue_short')}</button>
          {:else}
            <button class="btn btn-primary btn-sm" type="button" onclick={() => start(issued ? 'reissue' : 'setup')}>{elsewhere ? $t('cloud_recovery_elsewhere_anew') : $t('cloud_recovery_setup_short')}</button>
          {/if}
        {/if}
      {/snippet}
    </NavRow>

    {#if savedShown}
      <!-- The card closed by itself: one line says the words are saved; words still being put in place say so below. -->
      <div class="panel on-glass" class:m={isMobile}><Notice tone="ok" role="status">{$t('cloud_recovery_words_saved')}</Notice></div>
    {/if}

    {#if notesShown && (lockWords || notes.length)}
      <div class="panel on-glass notes" class:m={isMobile}>
        {#if lockWords}
          <Notice tone={lockWords.tone}>{$t(lockWords.key)}
            {#snippet action()}{#if lockWords.reissue}<button class="btn btn-ghost btn-sm" type="button" onclick={() => start('reissue')}>{$t('cloud_recovery_reissue_short')}</button>{/if}{/snippet}
          </Notice>
        {/if}
        {#each notes as note (note.key)}
          <Notice tone={note.tone}>{$t(note.key)}
            {#snippet action()}{#if note.reissue}<button class="btn btn-ghost btn-sm" type="button" onclick={() => start('reissue')}>{$t('cloud_recovery_reissue_short')}</button>{/if}{/snippet}
          </Notice>
        {/each}
      </div>
    {/if}

    {#if saving}
      <!-- Checked: the card goes at once, and the words are said to be put in force until that ends (F18b). -->
      <div class="panel on-glass" class:m={isMobile}><Notice tone="info" wait>{$t('cloud_pq_words_saving')}</Notice></div>
    {:else if words}
      <div class="panel on-glass" class:m={isMobile}>
        <RecoveryKeyCard code={words} ondone={done} />
        {#if error}<Notice tone="danger">{error}</Notice>{/if}
        <Actions>
          {#if final}
            <!-- Nothing is given up after the replace: the card is only closed, the words wait. -->
            <button class="btn btn-ghost" type="button" disabled={busy} onclick={later}>{$t('common_later')}</button>
          {:else}
            <button class="btn btn-ghost" type="button" disabled={busy} onclick={giveUp}>{$t('common_cancel')}</button>
          {/if}
        </Actions>
      </div>
    {:else if waiting}
      <form class="panel on-glass" class:m={isMobile} onsubmit={(e) => { e.preventDefault(); void issue(); }}>
        <!-- Words confirmed that need the person are told as such: the old ones are still the ones in force. -->
        <Notice tone={way === 'wait' ? 'info' : way === 'unsettled' ? 'warn' : way ? 'danger' : 'warn'}>{$t(waitingLine(way, final, peopleSilent(status), status?.words_confirmed_stuck ?? null))}</Notice>
        {#if lockOn && offers.secret}
          <div class="form-group">
            <label for="cloud-recovery-secret">{$t('cloud_recovery_lock_secret')}</label>
            <input id="cloud-recovery-secret" type="password" bind:value={secret} autocomplete="current-password" disabled={busy} />
          </div>
        {/if}
        {#if error}<Notice tone="danger">{error}</Notice>{/if}
        <Actions>
          {#if offers.cancel}
            <button class="btn btn-ghost" type="button" disabled={busy} onclick={giveUp}>{$t('common_cancel')}</button>
          {/if}
          {#if offers.anew}
            <button class="btn btn-primary" type="button" disabled={busy} onclick={issueAnew}>{$t('cloud_recovery_elsewhere_anew')}</button>
          {:else if offers.show}
            <button class="btn btn-primary" type="submit" disabled={busy || (lockOn && !secret)}>{$t('cloud_recovery_show_words')}</button>
          {/if}
        </Actions>
      </form>
    {:else if asking}
      <form class="panel on-glass" class:m={isMobile} onsubmit={(e) => { e.preventDefault(); void issue(); }}>
        <h3>{asking === 'setup' ? $t('cloud_recovery_setup') : $t('cloud_recovery_reissue')}</h3>
        {#if elsewhere || anew}
          <Notice tone="warn">{$t('cloud_recovery_elsewhere_hint')}</Notice>
        {:else if asking === 'reissue'}
          <Notice tone="warn">{$t('cloud_recovery_reissue_hint')}</Notice>
        {:else}
          {#if lockOn && appLock.status.recovery_version !== null}
            <Notice tone="warn">{$t('cloud_recovery_setup_replaces')}</Notice>
          {:else}
            <p class="text">{$t('cloud_recovery_how_text')}</p>
          {/if}
          {#if lockBlocks}
            <Notice tone="warn">{$t('settings_sync_join_own_lock')}</Notice>
          {:else if vault === 'none'}
            <Notice tone="info">{$t('cloud_recovery_turns_sync_on')}</Notice>
          {:else if vault === 'own'}
            <Notice tone="warn">{$t('cloud_recovery_no_vault')}</Notice>
          {/if}
        {/if}
        {#if lockOn && !(asking === 'setup' && (vault === 'own' || lockBlocks))}
          <div class="form-group">
            <label for="cloud-recovery-secret">{$t('cloud_recovery_lock_secret')}</label>
            <!-- svelte-ignore a11y_autofocus -->
            <input id="cloud-recovery-secret" type="password" bind:value={secret} autocomplete="current-password" disabled={busy} autofocus />
          </div>
        {/if}
        {#if downgraded}
          <Notice tone="info">{error}</Notice>
          <Notice tone="info">{$t('settings_sync_accept_v1_hint')}</Notice>
        {:else if error && !lockBlocks}<Notice tone="danger">{error}</Notice>{/if}
        <Actions>
          <button class="btn btn-ghost" type="button" disabled={busy} onclick={() => (asking = null)}>{$t('common_cancel')}</button>
          {#if asking === 'setup' && (vault === 'own' || lockBlocks)}
            <a class="btn btn-primary" href={syncHref}>{$t('nav_settings')} → {$t('settings_sync_section')}</a>
          {:else}
            <button class="btn btn-primary" type="submit" disabled={busy || (lockOn && !secret)}>
              {downgraded ? $t('settings_sync_accept_v1') : anew ? $t('cloud_recovery_elsewhere_anew') : asking === 'setup' ? $t('cloud_recovery_show_words') : $t('cloud_recovery_reissue')}
            </button>
          {/if}
        </Actions>
        {#if noVault}
          <a class="link" href={syncHref}>{$t('nav_settings')} → {$t('settings_sync_section')}</a>
        {/if}
      </form>
    {:else if error}
      <div class="panel on-glass" class:m={isMobile}><Notice tone="danger">{error}</Notice></div>
    {/if}

    <NavRow variant="list" icon="users" title={$t('cloud_trustees_entry')} sub={trusteesLine} tone={trustees && staleNotice(trustees) ? 'warn' : undefined} href="/cloud/trustees" disabled={!issued} />
  {/if}
  <NavRow variant="list" icon="heart" title={$t('cloud_trustees_help_entry')} sub={$t('cloud_help_sub')} href="/cloud/help" />
</RowList>

{#if hasAccount}
  <div class="how" class:m={isMobile}>
    <button class="link" type="button" aria-expanded={how} onclick={() => (how = !how)}>{$t('cloud_recovery_how')}</button>
    {#if how}<Notice tone="info">{$t('cloud_recovery_how_text')}</Notice>{/if}
  </div>
{/if}

<style>
  .panel { display: flex; flex-direction: column; gap: var(--sp-3); padding: var(--sp-5); border-bottom: 1px solid var(--border); background: var(--surface-2); }
  .panel.m { padding: var(--sp-4); }
  h3 { margin: 0; font-size: var(--fs-md); font-weight: var(--fw-bold); color: var(--text); }
  .text { margin: 0; font-size: var(--fs-base); color: var(--text-2); line-height: var(--lh-base); }
  .how { display: flex; flex-direction: column; align-items: flex-start; gap: var(--sp-2); margin-top: var(--sp-1); }
  .link {
    display: inline-flex; align-items: center; min-height: 32px; padding: 0 var(--sp-1); border: 0; background: none; cursor: pointer;
    color: var(--accent-text-3); font: inherit; font-size: var(--fs-sm); font-weight: var(--fw-semibold);
  }
  .how.m .link { min-height: 44px; font-size: var(--fs-base); }
</style>
