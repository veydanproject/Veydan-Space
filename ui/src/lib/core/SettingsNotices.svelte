<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  What the modules that are on ask the settings to say at their top (`ModuleDef.settingsNotice`): on the main page of
  the settings and on the page of sync, a computer and a phone alike. Each draws its own plate; nothing while none
  stands, so the page keeps no empty gap.
-->
<script lang="ts">
  import { onMount } from 'svelte';
  import { registry } from '$lib/core/registry';

  const notices = $derived(registry.settingsNotices());

  // The page is shown: a module that knows nothing yet may look (its notice is not drawn before it knows).
  onMount(() => {
    for (const m of registry.active) m.settingsNotice?.seen?.();
  });
</script>

{#if notices.length}
  <div class="settings-notices">
    {#each notices as notice, i (i)}<notice.component />{/each}
  </div>
{/if}

<style>
  .settings-notices { display: flex; flex-direction: column; gap: var(--sp-3); }
</style>
