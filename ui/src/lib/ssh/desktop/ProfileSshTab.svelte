<!-- SPDX-FileCopyrightText: 2026 Veydan Project -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Additional terms of the licence (its section 7): NOTICE.md -->

<!-- The SSH tab of a browser profile's panel (an entity view of scope `profile`). -->
<script lang="ts">
  import SshProfileTab from '$lib/ssh/components/SshProfileTab.svelte';

  let { id, workspaceId = '' }: { id: string; workspaceId?: string } = $props();
</script>

<SshProfileTab profileId={id} {workspaceId} />
