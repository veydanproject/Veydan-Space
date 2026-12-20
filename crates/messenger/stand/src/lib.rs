// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The audit stand of the messenger: real runtimes against a local relay,
//! each through a proxy with fault knobs, driven by named probes, with a
//! report a machine reads. Deterministic and offline: nothing leaves the
//! loopback. See README.md.
//!
//! - [`relay::StandRelay`]: the relay, whose database the stand reads and
//!   deletes from.
//! - [`proxy::Proxy`]: one per device, between it and the relay.
//! - [`device::Device`]: a runtime in a folder of its own.
//! - [`probe::Probe`]: a scenario; [`probes::all`] is the registry.
//! - [`report`]: the JSON report and the table.

pub mod device;
pub mod probe;
pub mod probes;
pub mod proxy;
pub mod relay;
pub mod report;

pub use device::Device;
pub use probe::{ensure, wait_until, Log, Outcome, Probe};
pub use proxy::{Direction, Proxy};
pub use relay::StandRelay;

use nostr::key::Keys;
use report::{ProbeReport, Report};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The longest a probe may run before it is failed, unless it says
/// otherwise (`Probe::time_limit`).
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(300);

/// The proxies of a stand by the name of their device, kept apart so that
/// their counters reach the report whatever became of the probe.
type Proxies = Arc<Mutex<Vec<(String, Arc<Proxy>)>>>;

/// What one probe runs against: a fresh relay and the devices it makes.
pub struct Stand {
    relay: StandRelay,
    root: PathBuf,
    proxies: Proxies,
}

impl Stand {
    /// A stand whose devices keep their folders under `root`.
    pub async fn new(root: &Path) -> Self {
        Self {
            relay: StandRelay::start().await,
            root: root.to_path_buf(),
            proxies: Arc::default(),
        }
    }

    pub fn relay(&self) -> &StandRelay {
        &self.relay
    }

    /// A new device named `name` (unique in the stand) with the account
    /// `keys`, behind a proxy of its own, started and connected. Two
    /// devices of one key are the same account on two phones.
    pub async fn device(&mut self, name: &str, keys: &Keys) -> Result<Device, String> {
        self.device_with(name, keys, |_| {}).await
    }

    /// As `device`, with `shape` turning the knobs of the new proxy before
    /// the runtime starts: a fault that must hold from the device's first
    /// frame (a relay muted before the start, so the very first reads meet
    /// silence).
    pub async fn device_with(
        &mut self,
        name: &str,
        keys: &Keys,
        shape: impl FnOnce(&Proxy),
    ) -> Result<Device, String> {
        if self.proxies.lock().unwrap().iter().any(|(n, _)| n == name) {
            return Err(format!("a device named {name} is already on the stand"));
        }
        let proxy = Arc::new(
            Proxy::start(self.relay.url())
                .await
                .map_err(|e| format!("{name}: proxy: {e}"))?,
        );
        self.proxies
            .lock()
            .unwrap()
            .push((name.to_string(), proxy.clone()));
        shape(&proxy);
        Device::start(name, keys, self.root.join(name), proxy).await
    }

    /// The proxy of the device `name`.
    pub fn proxy(&self, name: &str) -> Option<Arc<Proxy>> {
        self.proxies
            .lock()
            .unwrap()
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, p)| p.clone())
    }
}

impl Drop for Stand {
    /// The proxies go before the relay: a device still reconnecting at the
    /// end of a probe finds no door rather than a relay going away.
    fn drop(&mut self) {
        for (_, proxy) in self.proxies.lock().unwrap().iter() {
            proxy.shutdown();
        }
    }
}

/// Every probe of the registry named in `names`, in its order; an unknown
/// name is `Err` with it.
pub fn select(names: &[String]) -> Result<Vec<Arc<dyn Probe>>, String> {
    let all = probes::all();
    names
        .iter()
        .map(|n| {
            all.iter()
                .find(|p| p.name() == n)
                .cloned()
                .ok_or_else(|| format!("no probe named {n}"))
        })
        .collect()
}

/// Runs `probes` one after the other, each on a stand of its own in a
/// temporary folder (left on disk with `keep_data`), and reports them.
pub async fn run_probes(probes: &[Arc<dyn Probe>], keep_data: bool) -> Report {
    let mut report = Report::new();
    for probe in probes {
        report.probes.push(run_one(probe.clone(), keep_data).await);
    }
    report
}

async fn run_one(probe: Arc<dyn Probe>, keep_data: bool) -> ProbeReport {
    let started = Instant::now();
    let dir = match tempfile::Builder::new()
        .prefix(&format!("messenger-stand-{}-", probe.name()))
        .tempdir()
    {
        Ok(dir) => dir,
        Err(e) => return ProbeReport::broken(probe.as_ref(), format!("no temporary folder: {e}")),
    };
    let mut stand = Stand::new(dir.path()).await;
    let proxies = stand.proxies.clone();
    let mut log = Log::new();
    let kept_log = log.share();
    // On a task of its own: a panic of the probe is its failure, not the
    // end of the run.
    let task = tokio::spawn({
        let probe = probe.clone();
        async move {
            let outcome = probe.run(&mut stand, &mut log).await;
            drop(stand);
            outcome
        }
    });
    let abort = task.abort_handle();
    let limit = probe.time_limit();
    let outcome = match tokio::time::timeout(limit, task).await {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(e)) if e.is_panic() => {
            Outcome::Failed(format!("panicked: {}", panic_text(e.into_panic())))
        }
        Ok(Err(e)) => Outcome::Failed(format!("the task ended: {e}")),
        Err(_) => {
            abort.abort();
            Outcome::Failed(format!("timed out after {} s", limit.as_secs()))
        }
    };
    let (steps, notes, last_step) = kept_log.finish();
    let counters = proxies
        .lock()
        .unwrap()
        .iter()
        .map(|(n, p)| (n.clone(), p.counters()))
        .collect();
    let data_dir = keep_data.then(|| dir.keep().display().to_string());
    ProbeReport::new(
        probe.as_ref(),
        outcome,
        started.elapsed(),
        steps,
        notes,
        last_step,
        counters,
        data_dir,
    )
}

fn panic_text(p: Box<dyn std::any::Any + Send>) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic without a message".into())
}
