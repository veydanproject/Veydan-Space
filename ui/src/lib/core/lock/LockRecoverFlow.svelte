<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  «Забыл пароль» (platform-spec 8.1, cloud-recovery.md §5). A lock whose
  recovery wrap is the Recovery Key of 12 words: the words, a new PIN or
  password, done — the words stay the same. An older lock with a code of 24
  characters: the code, a new PIN or password, and the Recovery Key of 12
  words that replaces the code, shown once. The version is the row's, never
  the input's: one field takes both. A lock of the 12 words also offers the
  way of another module under the field (`ModuleDef.lockRecover`: «Слов нет?
  Через доверенных людей»); it draws its own steps here and, once it opened
  the lock, its words are step 3 as a key issued would be.
-->
<script lang="ts">
  import Icon from '$lib/core/Icon.svelte';
  import { api } from '$lib/core/api';
  import { appLock } from '$lib/core/lock/store.svelte';
  import { t } from '$lib/core/i18n';
  import { formatError } from '$lib/core/utils';
  import { passwordErrorKey } from '$lib/core/password-error';
  import { lockSecretIssue } from '$lib/core/lock/secret';
  import { looksLikeCode, looksLikeWords } from '$lib/core/lock/words';
  import type { LockKind } from '$lib/core/types';
  import LockSecretFields from './LockSecretFields.svelte';
  import RecoveryKeyCard from './RecoveryKeyCard.svelte';
  import RecoveryHeldCard from './RecoveryHeldCard.svelte';
  import { backOfOtherWay, offersOtherWay, recoveryStep } from './gate';
  import { registry } from '$lib/core/registry';

  interface Props {
    onback: () => void;
    /** Runs after the last step is acknowledged; the app is unlocked by then. */
    ondone: () => void;
  }

  let { onback, ondone }: Props = $props();

  // A key issued before a lock is shown again after the unlock (gate.ts).
  let step = $state<1 | 2 | 3>(recoveryStep({ locked: appLock.locked, newKey: appLock.newRecoveryKey }));
  let code = $state('');
  let kind = $state<LockKind>('pin');
  let password = $state('');
  let confirm = $state('');
  let hint = $state('');
  const newCode = $derived(appLock.newRecoveryKey ?? '');
  let error = $state('');
  let busy = $state(false);

  const hasRecovery = $derived(appLock.status.has_recovery);
  /** The row's wrap: 2 the words, 1 the code of an older lock. */
  const version = $derived(appLock.status.recovery_version ?? 2);
  // A key issued (a code of 24 characters gave way to the words) is step 3
  // of 3 even after the row became one of the words.
  const steps = $derived(newCode && !appLock.keyKept ? 3 : version === 2 ? 2 : 3);
  const secretValid = $derived(lockSecretIssue(kind, password, confirm) === null);
  const inputReady = $derived(version === 2 ? looksLikeWords(code) : looksLikeCode(code));
  /** Another module's way beside the words (the trusted people). */
  const way = $derived(registry.lockRecover());
  const otherOffered = $derived(offersOtherWay({ hasWay: !!way, hasRecovery, version: appLock.status.recovery_version }));
  const other = $derived(appLock.recoverOther && otherOffered && step !== 3);

  /** The other way opened the lock: its words are step 3. */
  function otherUnlocked(words: string, note: string | null) {
    // The status follows the command at once, not the event of the backend.
    void appLock.keepWords(words, note);
    appLock.recoverOther = false;
    step = 3;
  }

  /**
   * The arrow of the header. Inside the other way with no request of it
   * running it goes back to the words field; while a request runs it leaves
   * to the locked screen, and «Забыл пароль» there opens the request again.
   */
  async function back() {
    if (other && way) {
      const running = await way.running().catch(() => false);
      if (backOfOtherWay(running) === 'words') {
        appLock.recoverOther = false;
        return;
      }
    }
    onback();
  }

  /** Uppercase groups of 4 while typing a code; the backend ignores dashes anyway. */
  function formatCode(raw: string): string {
    const clean = raw.toUpperCase().replace(/[^0-9A-Z]/g, '').slice(0, 24);
    return clean.replace(/(.{4})(?=.)/g, '$1-');
  }

  function onCodeInput(e: Event) {
    code = formatCode((e.currentTarget as HTMLInputElement).value);
  }

  async function paste() {
    try {
      const text = await navigator.clipboard.readText();
      code = version === 2 ? text : formatCode(text);
    } catch {}
  }

  async function run(task: () => Promise<void>) {
    busy = true;
    error = '';
    try {
      await task();
    } catch (e) {
      const key = passwordErrorKey(e);
      error = key ? $t(key) : formatError(e);
    } finally {
      busy = false;
    }
  }

  const check = () =>
    run(async () => {
      await api.lock.recoveryCheck(code);
      step = 2;
    });

  const recover = () =>
    run(async () => {
      const secret = { password: password.trim(), kind, hint: hint.trim() || null };
      if (version === 2) {
        // The words stay: nothing to show, the app is open.
        await appLock.recoverKeep(code, secret);
        step = 3;
        // A request of the other way has nothing left to open.
        void way?.forget().catch(() => {});
      } else {
        await appLock.recover(code, secret);
        step = 3;
      }
    });
</script>

<div class="flow">
  <div class="head">
    <button class="back" type="button" onclick={back} aria-label={$t('lock_recover_back')} disabled={step === 3}>
      <Icon name="chevron-left" size={20} />
    </button>
    <div class="titles">
      <h3>{$t('lock_recover_title')}</h3>
      {#if !other && !appLock.keyKept && step <= steps}
        <span class="step">
          {steps === 2 ? $t('lock_recover_step_of_2', { n: String(step) }) : $t('lock_recover_step', { n: String(step) })}
        </span>
      {/if}
    </div>
  </div>

  {#if other && way}
    <way.component onback={() => (appLock.recoverOther = false)} onunlocked={otherUnlocked} />
  {:else if step === 1}
    <p class="lead">{$t('lock_recover_step1')}</p>
    {#if hasRecovery}
      <p class="sub">{version === 2 ? $t('lock_recover_step1_words_hint') : $t('lock_recover_step1_hint')}</p>
      {#if version === 2}
        <textarea
          class="field words mono"
          rows="3"
          bind:value={code}
          autocomplete="off"
          autocapitalize="off"
          spellcheck="false"
          disabled={busy}
        ></textarea>
      {:else}
        <input
          class="field code mono"
          type="text"
          value={code}
          oninput={onCodeInput}
          placeholder="XXXX-XXXX-XXXX-XXXX-XXXX-XXXX"
          autocomplete="off"
          autocapitalize="characters"
          spellcheck="false"
          disabled={busy}
        />
      {/if}
      <div class="row">
        <button class="btn btn-ghost" type="button" onclick={paste} disabled={busy}>{$t('lock_recover_paste')}</button>
        <button class="btn btn-primary grow" type="button" onclick={check} disabled={busy || !inputReady}>
          {$t('lock_recover_continue')}
        </button>
      </div>
      {#if otherOffered && way}
        <button class="other" type="button" onclick={() => (appLock.recoverOther = true)} disabled={busy}>{$t(way.title)}</button>
      {/if}
    {:else}
      <p class="sub none">{$t('lock_recover_none')}</p>
      <button class="btn btn-ghost wide" type="button" onclick={onback}>{$t('lock_recover_back')}</button>
    {/if}
  {:else if step === 2}
    <p class="lead">{$t('lock_recover_step2')}</p>
    <LockSecretFields bind:kind bind:password bind:confirm bind:hint disabled={busy} />
    <button class="btn btn-primary wide" type="button" onclick={recover} disabled={busy || !secretValid}>
      {$t('lock_recover_continue')}
    </button>
  {:else if newCode && appLock.keyKept}
    <!-- The words another way put together: the same key, written down once more. -->
    <p class="lead kept"><Icon name="check" size={18} />{$t('lock_recover_kept')}</p>
    {#if appLock.recoveryNote}<p class="sub">{appLock.recoveryNote}</p>{/if}
    <RecoveryKeyCard code={newCode} {ondone} />
  {:else if newCode}
    <!-- A key of 24 characters gave way to the 12 words: the new key, once. -->
    <RecoveryKeyCard code={newCode} title={$t('lock_recover_step3')} intro={$t('lock_recover_step3_hint')} {ondone} />
  {:else if appLock.status.recovery_held}
    <!-- The lock made no key: its recovery is the 12 words of the Cloud, and the card says so. -->
    <RecoveryHeldCard written={appLock.status.has_recovery} {ondone} />
  {:else}
    <p class="lead kept"><Icon name="check" size={18} />{$t('lock_recover_kept')}</p>
    <button class="btn btn-primary wide" type="button" onclick={ondone}>{$t('common_done')}</button>
  {/if}

  {#if error}<p class="error-msg">{error}</p>{/if}
</div>

<style>
  .flow { display: flex; flex-direction: column; gap: var(--sp-3); width: 100%; }
  .head { display: flex; align-items: center; gap: var(--sp-2); }
  .back {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 32px;
    height: 32px;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-2);
    cursor: pointer;
  }
  .back:disabled { opacity: 0.45; cursor: default; }
  .titles { display: flex; flex-direction: column; }
  .titles h3 { margin: 0; font-size: var(--fs-lg); font-weight: var(--fw-bold); letter-spacing: var(--ls-tight); line-height: var(--lh-tight); color: var(--text); }
  .step { font-size: var(--fs-xs); color: var(--text-3); }
  .lead { margin: 0; font-size: var(--fs-base); font-weight: var(--fw-semibold); color: var(--text); }
  .lead.kept { display: flex; align-items: center; gap: var(--sp-2); color: var(--success-text); }
  .sub { margin: 0; font-size: var(--fs-sm); color: var(--text-2); line-height: var(--lh-snug); }
  .sub.none { color: var(--warn-text); }
  .field {
    width: 100%;
    min-height: 40px;
    padding: 6px 10px;
    font: inherit;
    border: 1px solid var(--border);
    border-radius: var(--radius-field);
    background: var(--bg-2);
    color: var(--text);
  }
  .field.code { text-align: center; }
  .field.words { resize: vertical; line-height: var(--lh-base); }
  .row { display: flex; gap: var(--sp-2); }
  .grow { flex: 1; justify-content: center; }
  .wide { width: 100%; justify-content: center; }
  .error-msg { margin: 0; }
  .other {
    align-self: center;
    border: none;
    background: transparent;
    color: var(--accent-text);
    font: inherit;
    font-size: var(--fs-sm);
    font-weight: var(--fw-bold);
    cursor: pointer;
  }
  .other:hover { text-decoration: underline; }
  .other:disabled { opacity: 0.45; cursor: default; }
</style>
