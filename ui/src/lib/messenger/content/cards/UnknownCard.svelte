<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  A link inside that leads nowhere here: written by a newer version, or
  broken. It is never opened as a link outside and never shown as a
  link that works.
-->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import Icon from '$lib/core/Icon.svelte';
  import type { LinkView } from '../../api';
  import { linkActions } from '../actions';

  interface Props {
    view: Extract<LinkView, { kind: 'unknown' | 'invalid' }>;
    /** The link as the message has it. */
    text: string;
  }
  let { view, text }: Props = $props();

  /** «Скопировано» is the toast of the copy; the button stays as it is. */
  async function copy() {
    try { await linkActions.copy(text); } catch { /* nothing to copy to */ }
  }
</script>

<div class="box">
  <div class="top">
    <span class="ico" class:bad={view.kind === 'invalid'}><Icon name={view.kind === 'unknown' ? 'info' : 'alert-triangle'} size={18} /></span>
    <div class="about">
      <span class="name">{$t(view.kind === 'unknown' ? 'msg_card_unknown_title' : 'msg_card_invalid_title')}</span>
      <span class="sub">
        {#if view.kind === 'unknown'}{$t('msg_card_unknown_text', { type: view.link_type })}
        {:else}{$t('msg_card_invalid_text')}{/if}
      </span>
    </div>
    <button class="copy" onclick={copy} aria-label={$t('common_copy')} title={$t('common_copy')}><Icon name="copy" size={18} /></button>
  </div>
</div>

<style>
  .box { display: flex; flex-direction: column; gap: var(--sp-2); align-items: flex-start; }
  .top { display: flex; align-items: flex-start; gap: var(--sp-3); min-width: 0; width: 100%; }
  .about { flex: 1; }
  .copy {
    position: relative; flex-shrink: 0; width: 40px; height: 40px; border: none; padding: 0; border-radius: var(--radius-md); cursor: pointer; display: inline-flex; align-items: center; justify-content: center;
    background: var(--accent-bg); color: var(--accent-text-2);
  }
  .copy::before { content: ''; position: absolute; inset: -2px; }
  .ico {
    width: 40px; height: 40px; flex-shrink: 0; border-radius: var(--radius-md); display: inline-flex; align-items: center; justify-content: center;
    background: var(--surface-3); color: var(--text-2);
  }
  .ico.bad { color: var(--warn-text); background: var(--warn-bg); }
  .about { display: flex; flex-direction: column; gap: 2px; min-width: 0; }
  .name { font-size: var(--fs-md); font-weight: var(--fw-semibold); }
  .sub { font-size: var(--fs-xs); color: var(--text-2); line-height: var(--lh-snug); overflow-wrap: anywhere; }
</style>
