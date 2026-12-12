<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The four steps for trusted people set up on this device whose set stands in the way of the vault (№12 of the review
  of 2026-12-12, the owner's word of that day): a new seed phrase issued while they are set up goes to them again, so
  they are turned off first, the seed phrase issued anew, the vault re-encrypted, and they are added again. The steps
  done are checked, the first one not done stands out, and «Start» leads to it where this device can take it (`ongo`;
  none: the card says below why not here). Said on the card of the vault and at the top of the settings.
-->
<script lang="ts">
  import Icon from '$lib/core/Icon.svelte';
  import Notice from '$lib/core/ui/Notice.svelte';
  import { t } from '$lib/core/i18n';
  import { TRUSTED_STEP_KEYS, type TrustedStep } from '$lib/cloud/vaultWords';

  let { step, ongo }: { step: TrustedStep; ongo?: () => void } = $props();
</script>

<Notice tone="info" icon="shield-check">
  <b>{$t('cloud_vault_steps_title')}</b>
  <!-- Why the first step is asked at all, and that the last one is the person's choice (the owner, 2026-12-12: «это обязательно или нет?»). -->
  <span class="why">{$t('cloud_vault_steps_why')}</span>
  <!-- DS-STUB: a numbered list of steps that are sentences, the passed ones checked — `Steps` is a row of short names -->
  <ol class="steps">
    {#each TRUSTED_STEP_KEYS as key, i (key)}
      <li class:done={i + 1 < step} class:now={i + 1 === step} aria-current={i + 1 === step ? 'step' : undefined}>
        <span class="dot">{#if i + 1 < step}<Icon name="check" size={12} strokeWidth={3} />{:else}{i + 1}{/if}</span>
        <span class="name">{$t(key)}</span>
      </li>
    {/each}
  </ol>
  <!-- Under the steps, not beside them as the `action` of the plate: beside, a phone left the sentences a column of two words. -->
  {#if ongo}<div class="go"><button class="btn btn-primary btn-sm" type="button" onclick={() => ongo()}>{$t('cloud_vault_steps_go')}</button></div>{/if}
</Notice>

<style>
  b { font-weight: var(--fw-semibold); }
  .why { display: block; margin-top: var(--sp-1); color: var(--text-2); }
  .steps { list-style: none; margin: var(--sp-2) 0 0; padding: 0; display: flex; flex-direction: column; gap: var(--sp-2); }
  li { display: flex; align-items: flex-start; gap: var(--sp-2); color: var(--text-2); }
  .dot {
    display: inline-flex; align-items: center; justify-content: center; width: 20px; height: 20px; border-radius: 50%; flex-shrink: 0;
    border: 1px solid var(--border-2); background: var(--surface-3); font-size: var(--fs-xs); color: var(--text-2);
  }
  .name { padding-top: 1px; }
  .go { margin-top: var(--sp-3); }
  .now { color: var(--text); font-weight: var(--fw-semibold); }
  .now .dot { background: var(--accent-bg); border-color: var(--accent-border); color: var(--accent-text); }
  .done .dot { background: var(--success-bg); border-color: var(--success-border); color: var(--success-text); }
</style>
