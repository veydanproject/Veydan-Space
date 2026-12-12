<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The vault of sync in the settings of sync (cloud-recovery.md 14.6, 14.13), drawn from `cloud_vault_status`:
  whether it is closed, why it does not open, the warning of a vault still under the old passphrase with the
  offer to make it anew (the mark «protected» of a chat speaks of messages only: owner, 2026-12-06), its
  re-creation, and «start the vault anew» where nothing opens it, with taking it back and «delete the old vault
  anyway» (D36). Every word of the module has a sentence here; a code is never shown. Trusted people set up on this
  device that stand in the way of the vault: the four steps, the last one (add them again) once it is closed (№12 of
  the review of 2026-12-12). A device that keeps no seed phrase: a new one here only where the re-encryption here can
  follow it, else which device does it (№13 of that review).
-->
<script module lang="ts">
  import type { CloudVaultStatus as Known } from '$lib/cloud/api';
  /**
   * The status the card last drew, for as long as the app runs: a card opened again shows it at once while the look
   * of the vault runs, never an empty space (QA 2026-12-10, R4-5).
   */
  let lastKnown: Known | null = null;
</script>

<script lang="ts">
  import { onMount, untrack } from 'svelte';
  import { goto } from '$app/navigation';
  import NavRow from '$lib/core/ui/NavRow.svelte';
  import Notice from '$lib/core/ui/Notice.svelte';
  import { ask } from '$lib/core/ui/confirm.svelte';
  import { t, locale } from '$lib/core/i18n';
  import { isMobile } from '$lib/core/platform';
  import { SYNC_HREF } from '$lib/core/onboarding/setup';
  import { acceptCloudVault } from '$lib/core/sync/cloud';
  import { asCloudError, cloudApi, VAULT_EVENT, type CloudError, type CloudVaultStatus } from '$lib/cloud/api';
  import { dateOf } from '$lib/cloud/account';
  import Actions from '$lib/cloud/Actions.svelte';
  import RowList from '$lib/cloud/RowList.svelte';
  import DeleteOldDialog from '$lib/cloud/DeleteOldDialog.svelte';
  import TrustedSteps from '$lib/cloud/TrustedSteps.svelte';
  import { api, type StorageDevice } from '$lib/core/api';
  import { shortId } from '$lib/core/sync/devices';
  import { devicesState, moveReminder } from '$lib/cloud/moveReminder.svelte';
  import {
    acceptableOf, anewPhase, asksDropNew, canRecreate, deleteOldView, exposedKeys, oldBuild, pauseKey, pauseOffersWords, recreateConfirmKeys, refusalText, elsewhereKey, readOnShow, remedyOf, runningKey, shouldPoll, startArgs, vaultKind, waitsCopy, warningKey, wordKey,
    EVERY_KIND, moveCount, moveLineKey, whyKey, moveRuns, notMovedHere, startChecks, stateKey, typesUnknownKey, typesUnknownShown, vaultWordOf,
    TRUSTEES_HREF, elsewhereLines, stepWay, trustedStep, type TrustedStep,
  } from '$lib/cloud/vaultWords';

  let {
    /** The way to the card of the words: the remedy «issue the 12 words anew first». */
    onwords,
    /** The status as the page already holds it (a test or a page that read it); read here when not given. */
    initial = null,
    /** The Sync tab is seen: the card looks again by itself only then. */
    visible = true,
    /**
     * The reminder of the settings led here by «Re-encrypt the vault» (row 233 of §11): the confirmation of the start
     * is asked at once, once, when the status read on showing still offers it — the start itself stays this card's.
     */
    askStart = false,
  }: { onwords?: () => void; initial?: CloudVaultStatus | null; visible?: boolean; askStart?: boolean } = $props();

  // The status known before the look of the card: its own of the run, else the one the module told the reminder.
  // svelte-ignore state_referenced_locally
  let status = $state<CloudVaultStatus | null>(initial ?? lastKnown ?? moveReminder.status);
  /** The status was read since the card was shown: the one kept may be old, and `askStart` waits for this one. */
  let fresh = $state(false);
  let started = false;
  /** A refusal, and the state it was said under: it goes once the status stands elsewhere (R4-4). */
  let said = $state<{ text: string; at: string } | null>(null);
  const error = $derived(said && said.at === stateKey(status) ? said.text : '');
  let busy = $state(false);
  let noOther = $state(false);
  let wordsLost = $state(false);
  let deleteOpen = $state(false);
  /** The start of a re-encryption reads the whole vault before it answers: a minute and more on a phone. */
  let checking = $state(false);

  const kind = $derived(vaultKind(status));
  const anew = $derived(status?.anew ?? null);
  const phase = $derived(anewPhase(anew));
  const exposed = $derived(exposedKeys(status?.exposed ?? []));
  const remedy = $derived(status ? remedyOf(status) : null);
  /** The first of the four steps of the trusted people not done yet (№12). */
  const step = $derived(trustedStep(status));
  /** With `reissue_words_elsewhere`: what is said, and whether a new seed phrase is offered here (№13). */
  const elsewhere = $derived(status && remedy === 'reissue_words_elsewhere' ? elsewhereLines(status, EVERY_KIND) : null);
  /** Why to re-encrypt a vault made before 5.3.0 (row 229). */
  const why = $derived(whyKey(status));
  const move = $derived(status?.move && status.move.stage !== 'none' && status.move.stage !== 'ended' ? status.move : null);
  /** What is copied, and about how many there are once that is known (row 228). */
  const count = $derived(move ? moveCount(move) : null);
  /** The course switched and this device moves at its next sync: the line of the course says it, once (RE-1). */
  const movesNext = $derived(!!move && notMovedHere(status));
  const start = $derived(startArgs(anew, { noOtherDevice: noOther, wordsLost }));
  const delView = $derived(deleteOldView(status));
  /** An older build on another device still writes the copy under the words (row 117): said whatever the state row is. */
  const old = $derived(oldBuild(status));
  /** The panel under the state row holds something; a closed vault of the account has nothing to add. */
  const hasPanel = $derived(kind === 'warning' || kind === 'waits' || waitsCopy(status) || kind === 'blocked' || old || !!move || !!status?.move?.elsewhere || phase !== null || error !== '' || step === 4);
  const date = (s: number | null | undefined) => (s ? dateOf(s, $locale) : '');
  $effect(() => {
    if (status) lastKnown = status;
    // The reminder at the top of the settings says what the card knows (row 233).
    moveReminder.note(status);
  });
  // The module tells the status itself as a look ends and while a re-encryption goes on (`cloud://vault`, 14.6):
  // the count of the carry, its steps, a course of another device, the remedy gone after a switch (R4-2, R4-4).
  onMount(() => {
    let live = true;
    let stop: (() => void) | null = null;
    void (async () => {
      if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) return;
      const { listen } = await import('@tauri-apps/api/event');
      const un = await listen<CloudVaultStatus | null>(VAULT_EVENT, (e) => {
        if (e.payload) status = e.payload;
      });
      if (live) stop = un;
      else un();
    })();
    return () => {
      live = false;
      stop?.();
    };
  });

  async function load() {
    try {
      status = await cloudApi.vaultStatus();
      fresh = true;
    } catch {
      // A product or a host without the vault: the card stays as it was, or hidden.
    }
  }
  // One reading each time the tab is shown: a hidden tab asks for nothing, and a state that is not busy is read here only.
  let wasVisible = false;
  $effect(() => {
    const show = readOnShow(visible, wasVisible);
    wasVisible = visible;
    if (show && !initial) untrack(() => void load());
  });
  // A look is the one the person asks for: it is repeated only while the tab is seen and something goes on.
  $effect(() => {
    if (!shouldPoll(status, { visible, deleteOpen })) return;
    const timer = setInterval(() => void load(), 20_000);
    return () => clearInterval(timer);
  });
  // Led here by the reminder: the confirmation of the start, once, if the status read now still offers it.
  $effect(() => {
    if (!askStart || started || !fresh || !visible || busy || !status || !canRecreate(status)) return;
    started = true;
    untrack(() => void recreate());
  });
  // The pause was lifted while the screen of the deletion stood open: nothing is left to ask about.
  $effect(() => {
    if (deleteOpen && !delView) deleteOpen = false;
  });

  /** One action: its answer is the new status; a refusal is said in its own words. */
  async function run(task: () => Promise<CloudVaultStatus>) {
    busy = true;
    said = null;
    try {
      status = await task();
    } catch (e) {
      const refusal = asCloudError(e);
      const text = refusalText(refusal, (k) => $t(k));
      await load();
      said = { text, at: stateKey(status) };
      return refusal;
    } finally {
      busy = false;
    }
    return null;
  }

  /**
   * Where «Start» of the steps leads, when this device can take the step now: the trusted people, the seed phrase, or the
   * re-encryption as its own button starts it (none while it cannot: the card says why below).
   */
  function stepGo(at: TrustedStep): (() => void) | undefined {
    const to = stepWay(at);
    if (to === 'trustees') return () => void goto(TRUSTEES_HREF);
    if (to === 'words') return onwords;
    return status && canRecreate(status) && !busy && !checking ? () => void recreate() : undefined;
  }

  async function recreate() {
    // The other devices by their cards, as the reminder in the settings says them: the update line only where it is due.
    const devices = await api.sync.status().then((s) => (s.joined ? s.storage_devices : null)).catch(() => null);
    const others = devicesState(devices);
    const name = (d: StorageDevice) => d.name || $t('settings_sync_dev_named', { id: shortId(d.id) });
    const names = others && !others.all ? others.behind.map(name).join(', ') : '';
    const message = recreateConfirmKeys(status, others).map((key) => $t(key, { names })).join('\n\n');
    if (!(await ask({ title: $t('cloud_vault_recreate_go'), message, confirmLabel: $t('cloud_vault_recreate_go'), variant: 'primary' }))) return;
    checking = true;
    const refusal = await run(() => cloudApi.vaultMoveStart()).finally(() => (checking = false));
    // The kinds of the vault refused it: the status read again says so where the button was, once.
    if (refusal && vaultWordOf(refusal) === 'vault_types_unknown' && typesUnknownShown(status)) said = null;
  }

  /** The person's word that the device of the older build is updated or gone: the copy under the words stops holding the old vault. */
  async function oldBuildGone() {
    if (!(await ask({ title: $t('cloud_vault_old_build_gone'), message: $t('cloud_vault_old_build_gone_confirm'), confirmLabel: $t('cloud_vault_old_build_gone'), variant: 'primary' }))) return;
    await run(() => cloudApi.vaultOldBuildGone());
  }

  const cancelMove = (elsewhere = false) => run(() => cloudApi.vaultMoveCancel(elsewhere));

  /**
   * The person's word that the vault refused with `vault_downgraded` is theirs: the join again with `accept_v1` of the
   * manifest the status named (cloud-recovery.md 14.2). A manifest laid there since is refused again with the same word.
   */
  const acceptVault = (manifest: string) =>
    run(async () => {
      await acceptCloudVault(manifest);
      return cloudApi.vaultStatus();
    });

  async function startAnew() {
    const args = start;
    if (!args) return;
    if (!(await ask({ title: $t('cloud_anew_go'), message: `${$t('cloud_anew_lead')}\n\n${$t('cloud_anew_keep')}`, confirmLabel: $t('cloud_anew_go'), icon: 'refresh-cw' }))) return;
    await run(() => cloudApi.vaultStartAnew(args.manifest, true, args.wordsLost));
    noOther = false;
    wordsLost = false;
  }

  async function undo() {
    if (!(await ask({ title: $t('cloud_anew_undo'), message: $t('cloud_anew_undo_confirm'), confirmLabel: $t('cloud_anew_undo'), variant: 'danger' }))) return;
    const refusal: CloudError | null = await run(() => cloudApi.vaultStartAnewUndo(false));
    if (refusal && asksDropNew(refusal)) {
      // Another device wrote into the new vault: only the person's second word drops what it wrote there alone.
      if (await ask({ title: $t('cloud_anew_undo'), message: $t('cloud_w_anew_joined'), confirmLabel: $t('cloud_anew_undo_drop') })) {
        said = null;
        await run(() => cloudApi.vaultStartAnewUndo(true));
      }
    }
  }
</script>

{#if kind !== 'hidden' || old}
  <div class="vc">
  <RowList label={$t('cloud_vault_title')} id="sync-vault">
    {#if kind === 'closed'}
      <NavRow variant="list" icon="shield-check" title={$t('cloud_vault_state_closed')} sub={status?.since ? $t('cloud_vault_since', { date: date(status.since) }) : ''} />
    {:else if kind === 'own'}
      <NavRow variant="list" icon="key" title={$t('cloud_vault_state_own')} />
    {:else if kind === 'unknown'}
      <NavRow variant="list" icon="info" title={$t('cloud_vault_state_unknown')} tone="warn" />
    {:else if kind === 'waits'}
      <NavRow variant="list" icon="shield-question" title={$t('cloud_vault_state_waits')} />
    {:else if kind === 'warning'}
      <NavRow variant="list" icon="shield-off" title={$t('cloud_vault_state_open')} tone="warn" />
    {:else if kind === 'blocked'}
      <NavRow variant="list" icon="alert-triangle" title={$t('cloud_vault_state_blocked')} tone="warn" />
    {/if}

    {#if hasPanel}
    <div class="panel on-glass" class:m={isMobile}>
      {#if kind === 'warning' && status}
        <!-- A separate warning of the vault; the mark of a chat speaks of messages only. -->
        <Notice tone="warn">{$t(warningKey(status.warning) ?? 'cloud_vault_warn_vault_exposed')}
          {#if why}<span class="line">{$t(why)}</span>{/if}
        </Notice>
        {#if exposed.length}
          <p class="note">{$t('cloud_vault_exp_lead')}</p>
          <ul class="why">{#each exposed as key (key)}<li>{$t(key)}</li>{/each}</ul>
        {/if}
        <p class="note">{$t('cloud_vault_note_messages')}</p>
        {#if remedy === 'confirm_device'}<Notice tone="info">{$t('cloud_vault_remedy_confirm')}</Notice>{/if}
        {#if step && step !== 4}
          <!-- Trusted people set up on this device would get the new seed phrase again: the four steps (№12). -->
          <TrustedSteps {step} ongo={stepGo(step)} />
        {:else if remedy === 'reissue_words'}
          <Notice tone="info">{$t('cloud_vault_remedy_reissue')}
            {#snippet action()}{#if onwords}<button class="btn btn-ghost btn-sm" type="button" onclick={onwords}>{$t('cloud_vault_remedy_reissue_go')}</button>{/if}{/snippet}
          </Notice>
        {/if}
        <!-- This device keeps no words, or knows nothing of their shares: it says where the new ones are issued (row 230),
             and offers them here only where the re-encryption here can follow them (№13). -->
        {#if remedy === 'reissue_words_elsewhere' && elsewhere}
          <Notice tone="info">{#each elsewhere.keys as key, i (key)}{#if i}<span class="line">{$t(key)}</span>{:else}{$t(key)}{/if}{/each}
            {#snippet action()}{#if elsewhere?.words && onwords}<button class="btn btn-ghost btn-sm" type="button" onclick={onwords}>{$t('cloud_vault_remedy_reissue_go')}</button>{/if}{/snippet}
          </Notice>
        {/if}
        {#if checking || startChecks(status)}
          <!-- A start reads the whole vault before the course has its row: a minute and more on a phone. -->
          <Notice tone="info" wait>{$t('cloud_vault_recreate_checking')}</Notice>
        {:else if status && canRecreate(status) && step !== 3}
          <Actions><button class="btn btn-primary" type="button" disabled={busy} onclick={recreate}>{$t('cloud_vault_recreate_go')}</button></Actions>
        {:else if typesUnknownShown(status)}
          <!-- The vault keeps kinds of records this app does not hold: a start here is refused (14.3, «Кто начинает»). -->
          <Notice tone="info">{$t(typesUnknownKey(EVERY_KIND))}</Notice>
        {/if}
      {/if}

      {#if step === 4}
        <!-- The vault is re-encrypted: the trusted people turned off for it are to be added again (№12). -->
        <TrustedSteps {step} ongo={stepGo(step)} />
      {/if}

      {#if old}
        <!-- An app of an older build still writes the copy under the words, naming the vault before (14.3, row 117). -->
        <Notice tone="warn">{$t('cloud_vault_old_build')}
          {#snippet action()}
            <button class="btn btn-ghost btn-sm" type="button" disabled={busy} onclick={oldBuildGone}>{$t('cloud_vault_old_build_gone')}</button>
            {#if onwords}<button class="btn btn-ghost btn-sm" type="button" onclick={onwords}>{$t('cloud_vault_remedy_reissue_go')}</button>{/if}
          {/snippet}
        </Notice>
      {/if}

      {#if waitsCopy(status)}
        <!-- A vault of the first kind is locked under the new key when a copy of that key is kept outside this device. -->
        <Notice tone="info">{$t('cloud_vault_rewrap_waits')}
          {#snippet action()}{#if onwords}<button class="btn btn-ghost btn-sm" type="button" onclick={onwords}>{$t('cloud_vault_rewrap_go')}</button>{/if}{/snippet}
        </Notice>
      {/if}
      {#if status?.why_not && kind === 'blocked' && !movesNext}
        {@const key = wordKey(status.why_not)}
        {@const manifest = acceptableOf(status)}
        {#if key && manifest}
          <Notice tone="warn">{$t(key)}
            <span class="line">{$t('settings_sync_accept_v1_hint')}</span>
            {#snippet action()}<button class="btn btn-ghost btn-sm" type="button" disabled={busy} onclick={() => acceptVault(manifest)}>{$t('settings_sync_accept_v1')}</button>{/snippet}
          </Notice>
        {:else if key}<Notice tone="warn">{$t(key)}</Notice>{/if}
      {/if}

      {#if move && status?.move}
        <!-- Each step of the pass in words, and a count of what is copied that only grows, of about how many (R4-2, row 228). -->
        <Notice tone="info" wait={moveRuns(move)}>
          {$t(moveLineKey(move, movesNext), { done: String(count?.done ?? move.done), total: String(count?.total ?? ''), date: date(move.delete_at) })}
          {#if move.paused}<span class="line">{$t(pauseKey(move.paused) ?? 'cloud_vault_paused_wait')}</span>{/if}
          {#snippet action()}
            {#if move.stage === 'made' || move.stage === 'carrying' || move.paused === 'not_converging' || move.paused === 'keys_lost'}
              <button class="btn btn-ghost btn-sm" type="button" disabled={busy} onclick={() => cancelMove()}>{$t('cloud_vault_move_cancel')}</button>
            {/if}
            <!-- The pause whose way out is new words offers them (the notice of an older build offers them already). -->
            {#if pauseOffersWords(move) && onwords && !old}
              <button class="btn btn-ghost btn-sm" type="button" onclick={onwords}>{$t('cloud_vault_remedy_reissue_go')}</button>
            {/if}
          {/snippet}
        </Notice>
      {:else if status?.move?.elsewhere}
        <Notice tone="info">{$t('cloud_vault_move_other')}
          {#snippet action()}<button class="btn btn-ghost btn-sm" type="button" disabled={busy} onclick={() => cancelMove(true)}>{$t('cloud_vault_move_cancel')}</button>{/snippet}
        </Notice>
      {/if}

      <!-- «Начать заново» (14.13) -->
      {#if phase === 'offer' && anew}
        <h3>{$t('cloud_anew_title')}</h3>
        <p class="text">{$t('cloud_anew_lead')}</p>
        <p class="text">{$t('cloud_anew_keep')}</p>
        <label class="ack"><input type="checkbox" bind:checked={noOther} disabled={busy} /><span>{$t('cloud_anew_check_nodev')}</span></label>
        {#if anew.escrow === 'stands'}
          <label class="ack"><input type="checkbox" bind:checked={wordsLost} disabled={busy} /><span>{$t('cloud_anew_check_words')}</span></label>
        {/if}
        <Actions><button class="btn btn-danger" type="button" disabled={busy || !start} onclick={startAnew}>{$t('cloud_anew_go')}</button></Actions>
      {:else if phase === 'refused' && anew}
        {@const why = wordKey(anew.why_not)}
        <h3>{$t('cloud_anew_title')}</h3>
        <p class="text">{why ? $t(why) : $t('cloud_w_unknown')}</p>
        {#if anew.why_not === 'anew_watching' && anew.watch_until}<p class="note">{$t('cloud_anew_watch', { date: date(anew.watch_until) })}</p>{/if}
        {#if anew.why_not === 'anew_vault_in_use' && anew.last_write_at}<p class="note">{$t('cloud_anew_lastwrite', { date: date(anew.last_write_at) })}</p>{/if}
      {:else if phase === 'running' && anew}
        <h3>{$t('cloud_anew_started')}</h3>
        <p class="text">{$t(runningKey(anew), { at: date(anew.at), delete: date(anew.delete_at) })}</p>
        {#if anew.paused === 'old_in_use'}
          <Notice tone="warn">{$t('cloud_anew_held')}</Notice>
        {:else if anew.paused}
          <Notice tone="info">{$t(pauseKey(anew.paused) ?? 'cloud_vault_paused_wait')}</Notice>
        {/if}
        <Actions>
          {#if anew.can_undo}<button class="btn btn-ghost" type="button" disabled={busy} onclick={undo}>{$t('cloud_anew_undo')}</button>{/if}
          {#if delView}<button class="btn btn-danger" type="button" disabled={busy} onclick={() => (deleteOpen = true)}>{$t('cloud_anew_delete_btn')}</button>{/if}
        </Actions>
      {:else if phase === 'elsewhere' && anew}
        <h3>{$t('cloud_anew_started')}</h3>
        <p class="text">{$t(elsewhereKey(anew), { at: date(anew.at), delete: date(anew.delete_at) })}</p>
        <p class="text">{$t('cloud_anew_elsewhere_how')}</p>
        <p class="note">{$t('settings_sync_leave_late')}</p>
        <Actions start><a class="btn btn-ghost" href={SYNC_HREF}>{$t('nav_settings')} → {$t('settings_sync_section')}</a></Actions>
      {/if}

      {#if error}<Notice tone="danger">{error}</Notice>{/if}
    </div>
    {/if}
  </RowList>
  </div>

  <DeleteOldDialog bind:open={deleteOpen} view={delView} onstatus={(s) => (status = s)} />
{/if}

<style>
  .vc { margin-top: var(--sp-4); }
  .panel { display: flex; flex-direction: column; gap: var(--sp-3); padding: var(--sp-5); border-top: 1px solid var(--border); background: var(--surface-2); }
  .panel.m { padding: var(--sp-4); }
  h3 { margin: 0; font-size: var(--fs-md); font-weight: var(--fw-bold); color: var(--text); }
  .text { margin: 0; font-size: var(--fs-base); color: var(--text-2); line-height: var(--lh-base); }
  .note { margin: 0; font-size: var(--fs-sm); color: var(--text-3); line-height: var(--lh-snug); }
  .line { display: block; margin-top: var(--sp-1); }
  .why { margin: 0; padding-left: var(--sp-5); display: flex; flex-direction: column; gap: var(--sp-1); font-size: var(--fs-sm); color: var(--text-2); line-height: var(--lh-snug); }
  .ack { display: flex; align-items: flex-start; gap: var(--sp-3); font-size: var(--fs-base); line-height: var(--lh-snug); cursor: pointer; color: var(--text-body); }
  .ack input { margin-top: 1px; }
</style>
