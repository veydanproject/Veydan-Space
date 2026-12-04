<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!-- The plan of the account (vcloud-plan.md 4.2, 4.5): its name and state, the day it is paid until, the plan that waits for that day, the three numbers a person feels (room, a file of a chat, how long media stay), and the two ways to change it: the plans and a key. How old the numbers are is said when the server could not be asked. -->
<script lang="ts">
  import { t, locale } from '$lib/core/i18n';
  import Pill from '$lib/core/ui/Pill.svelte';
  import Icon from '$lib/core/Icon.svelte';
  import { isMobile } from '$lib/core/platform';
  import { dateOf, formatBytes, type ShownAccount } from '$lib/cloud/account';
  import Notice from '$lib/core/ui/Notice.svelte';

  let {
    account,
    name,
    nextName = '',
    hasPlans = false,
    onPlans,
    onKey,
  }: {
    account: ShownAccount;
    /** The name of the plan as the server calls it. */
    name: string;
    /** The name of the plan that starts when this one ends, if one waits. */
    nextName?: string;
    /** There is a choice of plans on the page to lead to. */
    hasPlans?: boolean;
    onPlans: () => void;
    onKey: () => void;
  } = $props();

  const stateKey = $derived(
    ({ free: 'cloud_state_free', paid: 'cloud_state_paid', grace: 'cloud_state_grace', suspended: 'cloud_state_suspended' } as const)[
      account.state
    ],
  );
  /** A plan with a shared storage shows that room, for everything; the files' own number would be a second figure of it. */
  const total = $derived(account.limits['storage.total_bytes']);
  const files = $derived(account.limits['vault.files_bytes']);
  const chatFile = $derived(account.limits['media.max_file_bytes']);
  /** What the plan gives (its default period), not the account's own choice (the usage card tells that one). */
  const retention = $derived(account.retention?.plan_days ?? account.limits['media.retention_days']);
</script>

<section class="hero" class:m={isMobile} aria-labelledby="cloud-plan-title">
  <div class="top">
    <span class="tile"><Icon name="cloud" size={22} /></span>
    <div class="words">
      <span class="label" id="cloud-plan-title">{$t('cloud_plan_title')}</span>
      <span class="name">{name}</span>
    </div>
    <Pill tone={account.state === 'paid' || account.state === 'free' ? 'ok' : account.state === 'grace' ? 'warn' : account.state === 'suspended' ? 'bad' : 'neutral'} text={$t(stateKey)} />
  </div>

  {#if account.state === 'grace' && account.grace_until}
    <Notice tone="warn">
      {$t('cloud_grace_until', { date: dateOf(account.grace_until, $locale) })}
      <span class="more">{$t('cloud_grace_retention')}</span>
    </Notice>
  {:else if account.state === 'suspended'}
    <Notice tone="danger">{$t('cloud_suspended_text')}</Notice>
  {:else if account.until}
    <p class="line">{$t('cloud_until', { date: dateOf(account.until, $locale) })}</p>
  {/if}
  {#if account.next && nextName}
    <p class="line">{$t('cloud_next_plan', { plan: nextName, date: dateOf(account.next.since, $locale) })}</p>
  {/if}

  {#if total || files || chatFile || retention}
    <dl class="facts">
      {#if total}<div><dd>{formatBytes(total)}</dd><dt>{$t('cloud_fact_total')}</dt></div>
      {:else if files}<div><dd>{formatBytes(files)}</dd><dt>{$t('cloud_fact_files')}</dt></div>{/if}
      {#if chatFile}<div><dd>{formatBytes(chatFile)}</dd><dt>{$t('cloud_fact_chat_file')}</dt></div>{/if}
      {#if retention}<div><dd>{$t('cloud_fact_days', { days: String(retention) })}</dd><dt>{$t('cloud_fact_retention')}</dt></div>{/if}
    </dl>
  {/if}

  <div class="actions">
    {#if hasPlans}
      <!-- The plans of the choice are right under this card, the one they point at carries the page's one primary button. -->
      <button class="btn" class:btn-primary={account.state === 'free'} class:btn-ghost={account.state !== 'free'} type="button" onclick={onPlans}>
        {account.state === 'free' ? $t('cloud_plan_upgrade') : $t('cloud_plan_see_all')}
      </button>
    {/if}
    <button class="btn btn-ghost" type="button" onclick={onKey}><Icon name="key" size={14} />{$t('cloud_key_enter')}</button>
  </div>

  {#if account.keptAt}
    <p class="line muted">{$t('cloud_kept_at', { date: dateOf(account.keptAt, $locale) })}</p>
  {/if}
</section>

<style>
  .hero { display: flex; flex-direction: column; gap: var(--sp-4); }
  .top { display: flex; align-items: center; gap: var(--sp-3); }
  .tile {
    display: inline-flex; align-items: center; justify-content: center; width: 48px; height: 48px; flex-shrink: 0;
    border-radius: var(--radius-md); background: var(--accent-grad); color: var(--on-accent); box-shadow: var(--shadow-accent);
  }
  .words { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 2px; }
  .label { font-size: var(--fs-xs); font-weight: var(--fw-bold); color: var(--text-dim); }
  .name { font-size: var(--fs-xl); font-weight: var(--fw-extrabold); color: var(--text); line-height: var(--lh-tight); }
  .more { display: block; margin-top: var(--sp-1); }
  .line { margin: 0; font-size: var(--fs-base); color: var(--text-body); }
  .muted { color: var(--text-3); font-size: var(--fs-sm); }
  .facts { margin: 0; display: grid; grid-auto-flow: column; grid-auto-columns: minmax(0, 1fr); gap: var(--sp-2); }
  .facts div { display: flex; flex-direction: column; gap: 2px; padding: var(--sp-3); border-radius: var(--radius-md); background: var(--surface-2); border: 1px solid var(--border); min-width: 0; }
  .facts dd { margin: 0; font-size: var(--fs-lg); font-weight: var(--fw-bold); color: var(--text); white-space: nowrap; }
  .facts dt { font-size: var(--fs-xs); color: var(--text-2); line-height: var(--lh-snug); }
  .actions { display: flex; gap: var(--sp-2); flex-wrap: wrap; }
  .m .actions .btn { flex: 1 1 auto; min-height: 48px; font-size: var(--fs-body); }
  .m .facts div { padding: var(--sp-2) var(--sp-3); }
  .m .facts dd { font-size: var(--fs-md); }
</style>
