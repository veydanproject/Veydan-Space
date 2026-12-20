// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The probes of the stand, one file each. A new probe is a file here, a
//! `mod` line and a line of `all`.

use crate::probe::Probe;
use std::sync::Arc;

mod catchup_silent_relay;
mod closed_error_resubscribe;
mod flapping_link;
mod heal_journal_latch;
mod lost_op_requested;
mod relations_empty_snapshot;
mod smoke_dm;
mod sync_burst_lossless;

/// Every probe, in the order `messenger-stand all` runs them.
pub fn all() -> Vec<Arc<dyn Probe>> {
    vec![
        Arc::new(smoke_dm::SmokeDm),
        Arc::new(relations_empty_snapshot::RelationsEmptySnapshot),
        Arc::new(catchup_silent_relay::CatchupSilentRelay),
        Arc::new(sync_burst_lossless::SyncBurstLossless),
        Arc::new(closed_error_resubscribe::ClosedErrorResubscribe),
        Arc::new(heal_journal_latch::HealJournalLatch),
        Arc::new(lost_op_requested::LostOpRequested),
        Arc::new(flapping_link::FlappingLink),
    ]
}
