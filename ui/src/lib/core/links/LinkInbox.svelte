<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!--
  Where the router of links meets the module that shows them
  (`ModuleDef.links`). Mounted by both shells while the app is unlocked: a
  link that came while it was locked waits with the shell until then.
-->
<script lang="ts">
  import { registry } from '../registry';
  import { linkRouter } from './router';

  const reader = $derived(registry.active.find((m) => m.links)?.links ?? null);

  $effect(() => {
    const r = reader;
    if (!r) return;
    return linkRouter.provide(r.read);
  });

  // The module became able to read (its runtime started): a link may wait for it.
  $effect(() => {
    if (reader?.ready()) void linkRouter.pull();
  });
</script>
