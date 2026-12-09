<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  «Запрос отправлен» (cloud-recovery.md §8.5, §11): the code to say by
  voice, the time left of the 30 minutes, «Подтвердили: 1 из 3» with who
  confirmed, a damaged share by name, «Отменить» and «Поделиться ссылкой».
  One screen for both ways of a request: a clean install
  (`RecoverTrusted`) and the locked screen of the owner's own device
  (`LockTrusted`).
-->
<script lang="ts">
  import { copied as copiedToast } from '$lib/core/ui/toast.svelte';
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import Notice from '$lib/core/ui/Notice.svelte';
  import Actions from '$lib/cloud/Actions.svelte';
  import Countdown from '$lib/cloud/Countdown.svelte';
  import type { CloudRequestView } from '$lib/cloud/api';
  import { shortKey } from '$lib/cloud/social.svelte';

  interface Props {
    view: CloudRequestView;
    /** Unix seconds, moved by the screen every second. */
    now: number;
    /** The text of an error to show above the buttons; empty for none. */
    error: string;
    oncancel: () => void;
  }

  let { view, now, error, oncancel }: Props = $props();

  async function share() {
    if (!view.link) return;
    try {
      await navigator.clipboard.writeText(view.link);
      copiedToast();
    } catch {
      // No clipboard here: the link is on the screen.
    }
  }
</script>

<div class="block">
  <h2>{$t('cloud_recover_sent_title')}</h2>
  <p class="text">{$t('cloud_recover_say_code')}</p>
</div>
<p class="code mono">{view.code}</p>
{#if view.expires_at !== null}
  <Countdown expiresAt={view.expires_at} total={view.created_at !== null ? view.expires_at - view.created_at : 1800} {now} label={(time) => $t('cloud_recover_time_left', { time })} />
{/if}
<div class="confirmed">
  <div class="pips" aria-hidden="true">
    {#each Array(view.k) as _, i (i)}<span class="pip" class:on={i < view.confirmed.length}></span>{/each}
  </div>
  <div class="who">
    <span class="count">{$t('cloud_recover_confirmed', { n: String(view.confirmed.length), k: String(view.k) })}</span>
    {#each view.confirmed as c (c.npub)}
      <code class="mono-chip" class:forged={c.forged}>{shortKey(c.npub)}</code>
    {/each}
  </div>
</div>
{#each view.confirmed.filter((c) => c.forged) as c (c.npub)}
  <Notice tone="danger">{$t('cloud_recover_forged', { who: shortKey(c.npub) })}</Notice>
{/each}
{#if error}<Notice tone="danger">{error}</Notice>{/if}
<Actions>
  <button class="btn btn-ghost" type="button" onclick={oncancel}>{$t('cloud_recover_cancel')}</button>
  {#if view.link}
    <button class="btn btn-primary" type="button" onclick={share}>
      <Icon name="copy" size={14} />{$t('cloud_recover_share_link')}
    </button>
  {/if}
</Actions>

<style>
  .block { display: flex; flex-direction: column; gap: var(--sp-1); }
  h2 { margin: 0; font-size: var(--fs-md); font-weight: var(--fw-bold); color: var(--text); }
  .text { margin: 0; color: var(--text-2); font-size: var(--fs-base); line-height: var(--lh-base); }
  /* The code is said by voice: large, apart, never broken inside a group. */
  .code {
    margin: 0; padding: var(--sp-4); text-align: center; border-radius: var(--radius-md);
    background: var(--accent-tint); border: 1px solid var(--accent-tint-border); color: var(--text);
    font-size: var(--fs-xl); font-weight: var(--fw-bold); white-space: nowrap;
    user-select: text; -webkit-user-select: text;
  }
  .confirmed { display: flex; align-items: center; gap: var(--sp-3); flex-wrap: wrap; padding: var(--sp-3) var(--sp-4); border-radius: var(--radius-md); background: var(--surface-2); border: 1px solid var(--border); }
  /* One dot for each person needed: unlike the line of the time above, these fill one by one. */
  .pips { display: flex; gap: var(--sp-2); }
  .pip { width: 14px; height: 14px; border-radius: 50%; background: var(--surface-3); border: 1px solid var(--border-2); }
  .pip.on { background: var(--success); border-color: var(--success); }
  .who { display: flex; align-items: center; gap: var(--sp-2); flex-wrap: wrap; font-size: var(--fs-base); color: var(--text-body); }
  .count { font-weight: var(--fw-semibold); }
  .forged { color: var(--danger-text); }
</style>
