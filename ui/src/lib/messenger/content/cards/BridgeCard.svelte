<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!-- A bridge someone shared: where it is, and a way to start using it. -->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import Notice from '$lib/core/ui/Notice.svelte';
  import Icon from '$lib/core/Icon.svelte';
  import type { LinkView } from '../../api';
  import { netErrorText } from '../../net/errors';
  import { netStore } from '../../net/netStore.svelte';

  interface Props { view: Extract<LinkView, { kind: 'vlink' }> }
  let { view }: Props = $props();

  /** Added from this card, or known to be added when the card was made. */
  let added = $state(false);
  /** The failure of adding from this card; a failure elsewhere is not shown here. */
  let failure = $state('');
  const error = $derived(netErrorText(failure, $t));
  const known = $derived(added || view.added || Boolean(netStore.status?.private.some((b) => b.id === view.id)));

  async function add() {
    failure = await netStore.addBridgeFromCard(view.link);
    if (!failure) added = true;
  }
</script>

<div class="box">
  <div class="top">
    <Icon name="building-bridge" size={22} />
    <div class="about">
      <span class="name">{$t('msg_bridge_card_title')}</span>
      <span class="sub"><code>{view.addr}</code></span>
    </div>
  </div>
  <p class="text">{$t('msg_bridge_card_text')}</p>
  {#if error}<Notice tone="danger">{error}</Notice>{/if}
  <div class="row">
    {#if known}
      <span class="known"><Icon name="check" size={12} />{$t('msg_bridge_card_added')}</span>
    {:else}
      <button class="btn btn-primary btn-sm" disabled={netStore.busy} onclick={add}>
        <Icon name="plus" size={13} />{$t('msg_bridge_add')}
      </button>
    {/if}
  </div>
</div>

<style>
  .box { display: flex; flex-direction: column; gap: var(--sp-2); }
  .top { display: flex; align-items: center; gap: var(--sp-3); min-width: 0; }
  .about { display: flex; flex-direction: column; gap: 2px; min-width: 0; }
  .name { font-size: var(--fs-md); font-weight: var(--fw-semibold); }
  .sub { font-size: var(--fs-xs); color: var(--text-3); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .sub code { font-family: var(--font-mono); }
  .text { margin: 0; font-size: var(--fs-xs); color: var(--text-2); line-height: var(--lh-snug); }
  .row { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; }
  .known { display: inline-flex; align-items: center; gap: 4px; font-size: var(--fs-xs); color: var(--text-3); padding: 0 4px; }
</style>
