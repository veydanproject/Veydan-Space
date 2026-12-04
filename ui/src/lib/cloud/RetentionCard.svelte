<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!-- How long the servers keep the files the account sent in chats and channels, counted from the last download. The periods are chips (`.chip`, a radio group): the account's steps, the plan's own marked, and the steps above the cap of the plan as locked chips that lead to the plans. A longer period is saved at once; a shorter one asks first (the app's confirmation, `ask`), since it deletes files nobody downloaded for longer than it. -->
<script lang="ts">
  import { countKey, locale, t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import Notice from '$lib/core/ui/Notice.svelte';
  import { ask } from '$lib/core/ui/confirm.svelte';
  import { errorKeyOf, type ShownAccount } from '$lib/cloud/account';
  import { cloudPage } from '$lib/cloud/status.svelte';
  import { cardDisabled, changeFor, FREE_RETENTION_DAYS, isBelowFree, optionsOf, periodLabel, type RetentionChange, type SavedKind } from '$lib/cloud/retention';

  let {
    account,
    onMore,
  }: { account: ShownAccount; /** The way to a larger plan, when the page has one. */ onMore?: () => void } = $props();

  const retention = $derived(account.retention);
  const options = $derived(retention ? optionsOf(retention) : []);
  const open = $derived(options.filter((o) => !o.locked));
  const locked = $derived(options.filter((o) => o.locked));
  const suspended = $derived(cardDisabled(account));
  /** A call is under way: the choice waits for it. */
  let saving = $state(false);
  let saved = $state<SavedKind | null>(null);
  let savedDays = $state(0);
  let error = $state('');

  const period = (days: number) => {
    const p = periodLabel(days);
    return $t(p.plural ? countKey('cloud_retention_days', days, $locale) : p.key, p.params);
  };

  /** The words of a refusal: the cap and the hour are said here, any other code as the page says it. */
  function refusal(code: string, message: string): string {
    if (code === 'plan_limit' && retention) return $t('cloud_retention_err_plan_limit', { period: period(retention.max) });
    if (code === 'rate_limited') return $t('cloud_retention_err_rate_limited');
    const key = errorKeyOf(code);
    return key ? $t(key) : message || code;
  }

  async function apply(change: Exclude<RetentionChange, { kind: 'none' }>) {
    saving = true;
    saved = null;
    error = '';
    try {
      if (await cloudPage.setRetention(change.kind === 'reset' ? null : change.days)) {
        saved = change.saved;
        savedDays = change.days;
      } else if (cloudPage.error) {
        error = refusal(cloudPage.error.code, cloudPage.error.message);
      }
      // Said here: the page does not repeat it under itself.
      cloudPage.error = null;
    } finally {
      saving = false;
    }
  }

  async function choose(days: number) {
    if (!retention || saving || suspended) return;
    const change = changeFor(retention, days);
    if (change.kind === 'none') return;
    if (change.confirm !== 'none') {
      const below = change.confirm === 'below';
      const params = { period: period(days), free: period(FREE_RETENTION_DAYS) };
      const yes = await ask({
        title: $t(below ? 'cloud_retention_below_title' : 'cloud_retention_confirm_title', params),
        message: $t(below ? 'cloud_retention_below_text' : 'cloud_retention_confirm_text', params),
        confirmLabel: $t('cloud_retention_confirm_button'),
        icon: 'trash-2',
      });
      if (!yes) return;
    }
    await apply(change);
  }
</script>

{#if retention}
  <section class="retention" aria-labelledby="cloud-retention-title">
    <h2 id="cloud-retention-title">{$t('cloud_retention_title')}</h2>
    <p class="text">{$t('cloud_retention_text')}</p>
    <p class="now">{period(retention.days)}</p>

    <div class="chips" role="radiogroup" aria-labelledby="cloud-retention-title" aria-busy={saving}>
      {#each open as o (o.days)}
        <button
          type="button"
          class="chip"
          class:active={o.days === retention.days}
          role="radio"
          aria-checked={o.days === retention.days}
          disabled={saving || suspended}
          onclick={() => choose(o.days)}
        >
          {period(o.days)}{#if o.planDefault}<span class="mark">{$t('cloud_retention_plan_default')}</span>{/if}
        </button>
      {/each}
    </div>

    {#if locked.length > 0}
      <div class="locked">
        <span class="hint">{$t('cloud_retention_locked')}</span>
        <div class="chips">
          {#each locked as o (o.days)}
            <button type="button" class="chip lock" aria-disabled="true" title={$t('cloud_retention_locked')} onclick={() => onMore?.()}>
              <Icon name="lock" size={14} />{period(o.days)}
            </button>
          {/each}
        </div>
      </div>
    {/if}

    {#if suspended}
      <Notice tone="warn">{$t('cloud_err_suspended')}</Notice>
    {:else if error}
      <Notice tone="danger">{error}</Notice>
    {:else if saved}
      <Notice tone="ok" role="status">
        {saved === 'below' ? $t('cloud_retention_saved_below', { period: period(savedDays) }) : saved === 'shorter' ? $t('cloud_retention_saved_shorter') : $t('cloud_retention_saved_longer')}
      </Notice>
    {/if}

    {#if isBelowFree(retention.days)}
      <p class="hint">{$t('cloud_retention_below_hint', { period: period(retention.days), free: period(FREE_RETENTION_DAYS) })}</p>
    {/if}
    <p class="hint">{$t('cloud_retention_pictures')}</p>
  </section>
{/if}

<style>
  .retention { display: flex; flex-direction: column; gap: var(--sp-3); }
  h2 { margin: 0; font-size: var(--fs-md); font-weight: var(--fw-bold); }
  .text { margin: 0; font-size: var(--fs-base); color: var(--text-body); line-height: var(--lh-base); }
  .now { margin: 0; font-size: var(--fs-xl); font-weight: var(--fw-extrabold); color: var(--text); }
  .chips { display: flex; flex-wrap: wrap; gap: var(--sp-2); }
  .chip:disabled { opacity: 0.5; cursor: not-allowed; }
  .mark { font-size: var(--fs-xs); font-weight: var(--fw-regular, 400); color: var(--text-3); }
  .chip.active .mark { color: inherit; }
  .locked { display: flex; flex-direction: column; gap: var(--sp-2); }
  .lock { opacity: 0.6; border-style: dashed; }
  .hint { margin: 0; }
</style>
