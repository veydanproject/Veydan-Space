<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  The save of the data on the screen of an update the network asks for
  (internal/platform-spec.md 14.8), named by what it does: the save the
  product already has, on the data of this device alone — the modules that
  talk to the network stand still under the screen. Each save is a module's
  own (`ModuleDef.dataSave`, given by its `entry/desktop.ts`): the core names
  no command of a module (17.1). Space: «Save a backup», the full encrypted
  backup of the data folder (the backup's, into the folder and under the
  passphrase set in its settings) when it is set up, else «Save notes» with
  the line that passwords and chats are not in it; Notes: «Save notes» into
  a ZIP (the notes'). Pass, Chat and a phone have no save of their data: one
  line that it stays on the device. No export of passwords. The lock opens
  first (`unlockFirst`): the screen stands in place of the lock screen, and
  the commands refuse behind a closed lock themselves
  (`veydan_shell::unlocked`).
-->
<script lang="ts">
  import { onMount } from 'svelte';
  import { t } from '$lib/core/i18n';
  import { isDesktop } from '$lib/core/platform';
  import { registry } from '$lib/core/registry';
  import { formatError } from '$lib/core/utils';
  import { exportWay, type ExportPlan } from '$lib/core/store/update-required.svelte';

  /** Resolves true once the lock is open (at once when it is), false when the person turns back. */
  let { unlockFirst }: { unlockFirst: () => Promise<boolean> } = $props();

  let plan = $state<ExportPlan | null>(null);
  /** Known: the plan was read (a line is shown only then, not while it is read). */
  let known = $state(false);
  let busy = $state(false);
  let done = $state('');
  let error = $state('');

  onMount(async () => {
    plan = await exportWay({ desktop: isDesktop, saves: registry.dataSaves(), has: (id) => registry.has(id) });
    known = true;
  });

  async function run() {
    if (busy || !plan) return;
    busy = true;
    done = '';
    error = '';
    try {
      if (!(await unlockFirst())) return;
      done = await plan.save.run();
    } catch (e) {
      error = formatError(e);
      console.error('the export of the data failed:', error);
    } finally {
      busy = false;
    }
  }
</script>

{#if plan}
  <div class="export">
    {#if done}
      <p class="note" role="status">{$t('common_done')}: {done}</p>
    {:else if error}
      <p class="note" role="alert">{error}</p>
    {/if}
    <button class="btn btn-ghost btn-sm" disabled={busy} onclick={run}>
      {$t(plan.save.title)}
    </button>
    {#if plan.notesOnly}
      <p class="note">{$t('update_required_notes_only')}</p>
    {/if}
  </div>
{:else if known}
  <p class="note">{$t('update_required_data_stays')}</p>
{/if}

<style>
  .export {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--sp-2);
  }
  .note {
    margin: 0;
    font-size: var(--fs-sm);
    color: var(--text-2);
    line-height: var(--lh-snug);
    overflow-wrap: anywhere;
  }
</style>
