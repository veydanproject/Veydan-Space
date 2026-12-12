<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!-- «Добавить устройство» (cloud-recovery.md §6, §11): the QR code or the 8 words of the new device, then its 4 words to compare and the lock's password; «Совпадает» sends the account, «Не совпадает» sends nothing. -->
<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import { isMobile } from '$lib/core/platform';
  import { appLock } from '$lib/core/lock/store.svelte';
  import { linkErrorKey, OldDeviceLink, sentOutcome } from '$lib/cloud/link.svelte';
  import Notice from '$lib/core/ui/Notice.svelte';
  import { sentenceKey } from '$lib/cloud/vaultWords';
  import Actions from '$lib/cloud/Actions.svelte';
  import QrScanner from '$lib/core/ui/QrScanner.svelte';
  import StateView from '$lib/cloud/StateView.svelte';
  import Steps from '$lib/cloud/Steps.svelte';
  import WordChips from '$lib/cloud/WordChips.svelte';

  /** Where «Done» leads: the page the person came from (task 17 of the review of 2026-12-12). */
  let { doneHref = '/cloud' }: { doneHref?: string } = $props();

  const link = new OldDeviceLink();
  let input = $state('');
  let field = $state<HTMLTextAreaElement | null>(null);
  let password = $state('');
  let scanning = $state(false);

  const errorText = $derived.by(() => {
    const key = linkErrorKey(link.error);
    if (key) return $t(key);
    // A code nobody wrote a sentence for gets the general one: never the developer's text.
    return link.error ? $t(sentenceKey(link.error.code)) : '';
  });
  /** The lock guards the account: its password is asked before it goes. */
  const needsPassword = $derived(appLock.status.enabled);
  const comparing = $derived(link.phase === 'compare' || link.phase === 'sending');
  const steps = $derived([$t('cloud_link_step_code'), $t('cloud_link_step_compare'), $t('common_done')]);
  /** What the backend said went: the protection key, or why it did not (task 11 of the review of 2026-12-12). */
  const outcome = $derived(sentOutcome(link.sentAs));
  const noKey = $derived(outcome === 'no_key_here' ? 'cloud_link_sent_no_key_here' : outcome === 'no_key_old' ? 'cloud_link_sent_no_key_old' : null);

  /**
   * «Далее»: the words as the field holds them at this moment. On a phone the keyboard may still hold the last
   * word when «Далее» is tapped and give it to the field with that tap: the button was disabled until then and the
   * first tap did nothing (QA 2026-12-10, D7). The button no longer waits for the field, and an empty one is said.
   */
  async function next() {
    input = field?.value ?? input;
    await link.resolve(input);
  }

  /** The camera read a code: it goes where the typed words go. */
  async function scanned(content: string) {
    scanning = false;
    input = content;
    await link.resolve(content);
  }

  async function approve() {
    const secret = password;
    password = '';
    await link.approve(needsPassword ? secret : null);
    if (link.phase === 'sent') input = '';
  }

  // Once sent, the other device's word is looked for: the page says it is in only then (D8).
  let timer: ReturnType<typeof setInterval> | null = null;
  onMount(() => {
    timer = setInterval(() => void link.watch(), 2000);
  });

  onDestroy(() => {
    if (timer) clearInterval(timer);
    // A link found and not sent ends with the page.
    if (link.phase === 'compare') void link.reset();
  });
</script>

{#if scanning}
  <QrScanner
    title={$t('cloud_scan_title')}
    hint={$t('cloud_scan_hint')}
    manual={$t('cloud_scan_manual')}
    words={{
      starting: $t('cloud_scan_starting'),
      denied: $t('cloud_scan_denied'),
      failed: $t('cloud_scan_failed'),
      retry: $t('cloud_scan_retry'),
      openSettings: $t('cloud_scan_open_settings'),
    }}
    onresult={scanned}
    onclose={() => (scanning = false)}
  />
{/if}

{#if link.phase === 'sent' && link.sent === 'taken'}
  <StateView tone="ok" title={$t('cloud_link_taken_title')}>
    <p>{outcome === 'with_key' ? $t('cloud_link_taken_key') : $t('cloud_link_taken_text')}</p>
    {#if noKey}<Notice tone="warn">{$t(noKey)}</Notice>{/if}
    {#snippet actions()}
      <Actions><a class="btn btn-primary" href={doneHref}>{$t('common_done')}</a></Actions>
    {/snippet}
  </StateView>
{:else if link.phase === 'sent' && link.sent === 'unanswered'}
  <!-- No word from the other device within the time of the link: it may have closed, or refused what came (`not_clean`
       and the like: the link carries only its word that it took it, `device.link.done`, never a refusal back); nothing
       says it is in, and the person is sent to look at it (QA 2026-12-10 round 3, D8). -->
  <StateView tone="warn" title={$t('cloud_link_unanswered_title')}>
    <p>{$t('cloud_link_unanswered_text')}</p>
    {#if noKey}<Notice tone="warn">{$t(noKey)}</Notice>{/if}
    {#snippet actions()}
      <Actions>
        <a class="btn btn-ghost" href={doneHref}>{$t('common_done')}</a>
        <button class="btn btn-primary" type="button" onclick={() => link.reset()}>{$t('cloud_link_again')}</button>
      </Actions>
    {/snippet}
  </StateView>
{:else if link.phase === 'sent'}
  <StateView tone="info" title={$t('cloud_link_sent_title')}>
    <p class="wait"><span class="spinner" aria-hidden="true"></span>{$t('cloud_link_sent_text')}</p>
    <!-- Known the moment it went: the person learns at once that the other device will still have to be confirmed. -->
    {#if noKey}<Notice tone="warn">{$t(noKey)}</Notice>{/if}
    {#snippet actions()}
      <Actions><a class="btn btn-ghost" href={doneHref}>{$t('common_done')}</a></Actions>
    {/snippet}
  </StateView>
{:else if link.phase === 'mismatch'}
  <StateView tone="warn" title={$t('cloud_link_mismatch_title')}>
    <p>{$t('cloud_link_mismatch_text')}</p>
    {#snippet actions()}
      <Actions><button class="btn btn-primary" type="button" onclick={() => link.reset()}>{$t('cloud_link_again')}</button></Actions>
    {/snippet}
  </StateView>
{:else}
  <Steps {steps} current={comparing ? 1 : 0} />
  {#if comparing && link.target}
    <div class="block">
      <h2>{$t('cloud_link_compare')}</h2>
      <p class="text">{$t('cloud_link_compare_hint')}</p>
    </div>
    <WordChips words={link.target.fingerprint} large />
    {#if needsPassword}
      <div class="form-group">
        <label for="cloud-link-password">{$t('cloud_link_password')}</label>
        <input id="cloud-link-password" type="password" bind:value={password} autocomplete="current-password" disabled={link.phase === 'sending'} />
      </div>
    {/if}
    {#if errorText}<div class="error-msg" role="alert">{errorText}</div>{/if}
    <Actions>
      <button class="btn btn-ghost" type="button" disabled={link.phase === 'sending'} onclick={() => link.mismatch()}>
        {$t('cloud_link_no_match')}
      </button>
      <button class="btn btn-primary" type="button" disabled={link.phase === 'sending' || (needsPassword && !password)} onclick={approve}>
        {link.phase === 'sending' ? $t('cloud_link_sending') : $t('cloud_link_match')}
      </button>
    </Actions>
  {:else}
    <div class="block">
      <h2>{$t('cloud_link_code_title')}</h2>
      <p class="text">{$t('cloud_link_add_hint')}</p>
    </div>
    {#if isMobile}
      <button class="m-btn-grad" type="button" disabled={link.phase === 'resolving'} onclick={() => (scanning = true)}>
        <Icon name="scan" size={18} />{$t('cloud_link_scan')}
      </button>
      <div class="or"><span>{$t('cloud_or')}</span></div>
    {/if}
    <form class="form" onsubmit={(e) => { e.preventDefault(); void next(); }}>
      <div class="form-group">
        <label for="cloud-link-words">{$t('cloud_link_input_label')}</label>
        <textarea id="cloud-link-words" class="mono" rows="3" bind:this={field} bind:value={input} spellcheck="false" autocomplete="off" autocapitalize="off" disabled={link.phase === 'resolving'}></textarea>
      </div>
      {#if errorText}<div class="error-msg" role="alert">{errorText}</div>{/if}
      <Actions>
        <button class="btn" class:btn-primary={!isMobile} class:btn-ghost={isMobile} type="submit" disabled={link.phase === 'resolving'}>
          {link.phase === 'resolving' ? $t('cloud_link_looking') : $t('cloud_link_next')}
        </button>
      </Actions>
    </form>
  {/if}
{/if}

<style>
  .block { display: flex; flex-direction: column; gap: var(--sp-1); }
  h2 { margin: 0; font-size: var(--fs-md); font-weight: var(--fw-bold); color: var(--text); }
  .text { margin: 0; color: var(--text-2); font-size: var(--fs-base); line-height: var(--lh-base); }
  .form { display: flex; flex-direction: column; gap: var(--sp-3); }
  textarea { resize: vertical; line-height: var(--lh-base); }
  .or { display: flex; align-items: center; gap: var(--sp-3); color: var(--text-3); font-size: var(--fs-sm); }
  .or::before, .or::after { content: ''; flex: 1; height: 1px; background: var(--border-2); }
  .wait { display: flex; align-items: center; justify-content: center; gap: var(--sp-2); }
  .spinner { width: 14px; height: 14px; border-width: 2px; flex-shrink: 0; }
</style>
