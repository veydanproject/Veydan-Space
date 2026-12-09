<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The banner of an update the network asks for with `warn`, or with a `block`
  learned while the app ran, which waits for a safe moment to take the screen
  (internal/platform-spec.md 14.8, store/update-required): the version asked
  for, the button of the update when there is a place to go, and for a
  warning a cross that closes it until the next start; the banner of a held
  block cannot be closed. Both shells put it over the page.
-->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import { isDesktop, isMobile } from '$lib/core/platform';
  import { startUpdate, updateRequired } from '$lib/core/store/update-required.svelte';

  let busy = $state(false);

  async function update() {
    if (busy) return;
    busy = true;
    try {
      await startUpdate(isDesktop);
    } finally {
      busy = false;
    }
  }
</script>

{#if updateRequired.warned}
  <!-- DS-STUB: the banner of an update the network asks for — the shell has no banner column of its own; a card of the column of the cloud's banners (cloud/QuotaBanner), at the bottom left on a computer, at the top on a phone -->
  <div class="required" class:m={isMobile} role="status">
    <span class="mark"><Icon name="circle-arrow-up" size={16} /></span>
    <p class="text">
      {$t(updateRequired.heldBlock ? 'update_required_held' : 'update_required_warn', { version: updateRequired.answer?.below ?? '' })}
    </p>
    {#if updateRequired.answer?.can_open || isDesktop}
      <button class="btn btn-primary btn-sm" type="button" disabled={busy} onclick={update}>{$t('update_required_button')}</button>
    {/if}
    {#if !updateRequired.heldBlock}
      <button class="close" type="button" aria-label={$t('common_close')} onclick={() => updateRequired.close()}><Icon name="x" size={14} /></button>
    {/if}
  </div>
{/if}

<style>
  .required {
    position: fixed; left: var(--sp-4); bottom: var(--sp-4); z-index: var(--z-panel);
    width: min(440px, calc(100vw - 2 * var(--sp-4)));
    display: flex; align-items: center; gap: var(--sp-3);
    padding: var(--sp-3) var(--sp-4); border-radius: var(--radius-md);
    background: var(--surface-drawer); border: 1px solid var(--accent-border); box-shadow: var(--shadow-lg);
    font-size: var(--fs-sm); color: var(--text);
  }
  .required.m {
    left: var(--sp-3); right: var(--sp-3); width: auto; bottom: auto;
    top: calc(var(--sat, 0px) + var(--sp-2));
  }
  .mark {
    display: inline-flex; align-items: center; justify-content: center; width: 28px; height: 28px; border-radius: 50%; flex-shrink: 0;
    background: var(--accent-tint); color: var(--accent-text);
  }
  .text { flex: 1; min-width: 0; margin: 0; line-height: var(--lh-snug); }
  .close {
    display: inline-flex; align-items: center; justify-content: center; width: 28px; height: 28px; flex-shrink: 0;
    border: 0; border-radius: var(--radius-sm); background: none; color: var(--text-3); cursor: pointer;
  }
  .close:hover { background: var(--surface-hover); color: var(--text); }
</style>
