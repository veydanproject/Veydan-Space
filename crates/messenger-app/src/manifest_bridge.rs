// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The signed manifest of the project through a bridge, for the shell under
//! the screen of a block of an update when the project's places and GitHub
//! are out of reach (internal/platform-spec.md 14.8): the seam
//! `veydan_shell::seams::ManifestBridge`. The bridges are the ones the last
//! run of the messenger wrote down; a rule of the network of its own sends
//! the manifest's hosts through them for this ask and closes after it
//! (`messenger_runtime::net::manifest_bridge`). Nothing else goes through
//! it, and the runtime of the messenger does not start: a module stands
//! still under the block.

use messenger_core::MessengerConfig;
use std::sync::Arc;
use veydan_shell::seams::{code, CloudError, ManifestBridge, SeamFuture};

struct Through {
    config: MessengerConfig,
}

/// Puts the way in place for the shell, with the data of the messenger at `config`.
pub(crate) fn offer(app: &tauri::AppHandle, config: MessengerConfig) {
    let way: Arc<dyn ManifestBridge> = Arc::new(Through { config });
    veydan_shell::seams::provide(app, way);
}

impl ManifestBridge for Through {
    fn fetch<'a>(&'a self, urls: &'a [String]) -> SeamFuture<'a, Vec<Result<String, String>>> {
        Box::pin(async move {
            let way = messenger_runtime::net::manifest_bridge(&self.config, urls)
                .await
                .map_err(|e| CloudError::new(code::TRANSPORT, e.to_string()))?
                .ok_or_else(|| {
                    CloudError::new(code::NO_HOST, "no bridge is written down on this device")
                })?;
            let mut bodies = Vec::with_capacity(urls.len());
            for url in urls {
                bodies.push(way.get(url).await.map_err(|e| e.to_string()));
            }
            Ok(bodies)
        })
    }
}
