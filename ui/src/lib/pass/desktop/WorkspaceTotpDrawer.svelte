<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!-- The TOTP drawer of a workspace page (an entity view of scope `workspace`). -->
<script lang="ts">
  import TotpGenerator from '$lib/pass/components/TotpGenerator.svelte';

  let { id, open = $bindable(false) }: { id: string; open?: boolean } = $props();
</script>

<TotpGenerator bind:open context="workspace" contextId={id} />
