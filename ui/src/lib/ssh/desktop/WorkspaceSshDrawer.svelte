<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!-- The SSH drawer of a workspace page (an entity view of scope `workspace`). -->
<script lang="ts">
  import SSHPanel from '$lib/ssh/components/SSHPanel.svelte';

  let { id, open = $bindable(false) }: { id: string; open?: boolean } = $props();
</script>

<SSHPanel bind:open context="workspace" workspaceId={id} />
