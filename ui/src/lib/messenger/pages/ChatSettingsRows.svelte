<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!-- The chat's settings in the settings of a phone: a row per tab, leading to the chat's settings screen on it. -->
<script lang="ts">
  import { t } from '$lib/core/i18n';
  import NavRow from '$lib/core/ui/NavRow.svelte';
  import { SETTINGS_ICONS, SETTINGS_TABS, openSettings } from './settingsTab.svelte';
</script>

<div class="chat-rows">
{#each SETTINGS_TABS as id (id)}
  <NavRow icon={SETTINGS_ICONS[id]} title={$t(`msg_settings_tab_${id}` as 'msg_settings_tab_profile')} onclick={() => openSettings(id, true)} />
{/each}
</div>

<style>
  /* The tile under the icon as the .set-tile of the other rows of Settings. */
  .chat-rows :global(.tile) { background: var(--m-seg); color: var(--text-soft); }
</style>
