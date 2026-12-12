// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The outbox shows every request to the service of the direct messages
//! before it is tried (`messenger_ingress::Reseal`): a copy of a message
//! queued under NIP-44 to a receiver whose post-quantum key this device
//! holds by now leaves sealed anew, hybrid (`DmService::reseal_queued`;
//! internal/messenger-wire.md §0, «Очередь и новый ключ»).

use async_trait::async_trait;
use messenger_core::{Outbound, Result};
use messenger_dm::DmService;

pub(crate) struct DmReseal(pub(crate) DmService);

#[async_trait]
impl messenger_ingress::Reseal for DmReseal {
    async fn reseal(&self, local_id: &str, out: &Outbound) -> Result<Option<Outbound>> {
        self.0.reseal_queued(local_id, out).await
    }
}
