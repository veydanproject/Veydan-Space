// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! What a probe is, what it hands back, and what it writes down on the way.

use crate::Stand;
use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A named scenario against a stand of its own. A probe that reproduces a
/// finding of the audit fails while the finding stands, and passes once it
/// is fixed.
#[async_trait]
pub trait Probe: Send + Sync {
    /// The name `messenger-stand run <name>` takes: snake_case.
    fn name(&self) -> &str;
    /// The finding it checks (`B-3` of the backend audit), or `harness`.
    fn audit_ref(&self) -> &str;
    /// One line for `messenger-stand list`.
    fn about(&self) -> &str {
        ""
    }
    /// The longest it may run before it is failed.
    fn time_limit(&self) -> Duration {
        crate::PROBE_TIMEOUT
    }
    async fn run(&self, stand: &mut Stand, log: &mut Log) -> Outcome;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Passed,
    Failed(String),
    /// The probe could not be run here (a missing piece), which is neither
    /// a pass nor a fail.
    Skipped(String),
}

/// A probe's body written with `?` ends here: `Ok` passes, `Err` fails.
impl From<Result<(), String>> for Outcome {
    fn from(r: Result<(), String>) -> Self {
        match r {
            Ok(()) => Outcome::Passed,
            Err(reason) => Outcome::Failed(reason),
        }
    }
}

/// `Err(what)` unless `cond` holds: a check of a probe, for `?`.
pub fn ensure(cond: bool, what: impl Into<String>) -> Result<(), String> {
    if cond {
        Ok(())
    } else {
        Err(what.into())
    }
}

/// Polls `check` every 200 ms until it holds; after `timeout`, `Err` that
/// names `what`.
pub async fn wait_until<F, Fut>(what: &str, timeout: Duration, mut check: F) -> Result<(), String>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let start = Instant::now();
    loop {
        if check().await {
            return Ok(());
        }
        if start.elapsed() >= timeout {
            return Err(format!(
                "timed out after {} ms waiting for: {what}",
                timeout.as_millis()
            ));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// One step of a probe, timed.
#[derive(Clone, Debug, Serialize)]
pub struct Step {
    pub name: String,
    /// Since the probe started.
    pub at_ms: u64,
    pub duration_ms: u64,
}

/// What a probe writes down: its steps (each ends where the next begins)
/// and notes, both in the report. A failure is told with the step it
/// happened in.
#[derive(Default)]
pub struct Log {
    inner: Arc<std::sync::Mutex<LogInner>>,
}

#[derive(Default)]
struct LogInner {
    started: Option<Instant>,
    steps: Vec<Step>,
    open: Option<(String, Instant)>,
    notes: BTreeMap<String, Value>,
}

impl Log {
    pub(crate) fn new() -> Self {
        let log = Self::default();
        log.inner.lock().unwrap().started = Some(Instant::now());
        log
    }

    /// A handle on the same log, kept by the runner so that what a probe
    /// wrote survives its panic.
    pub(crate) fn share(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }

    /// Ends the step under way and begins `name`.
    pub fn step(&mut self, name: &str) {
        let mut l = self.inner.lock().unwrap();
        l.close();
        l.open = Some((name.to_string(), Instant::now()));
    }

    /// Writes `key` down as `value` (a later note of the key replaces it).
    pub fn note(&mut self, key: &str, value: impl Into<Value>) {
        self.inner
            .lock()
            .unwrap()
            .notes
            .insert(key.to_string(), value.into());
    }

    /// Ends the step under way and hands everything over: the steps, the
    /// notes, the step that was under way.
    pub(crate) fn finish(&self) -> (Vec<Step>, BTreeMap<String, Value>, Option<String>) {
        let mut l = self.inner.lock().unwrap();
        let last = l.open.as_ref().map(|(n, _)| n.clone());
        l.close();
        (l.steps.clone(), l.notes.clone(), last)
    }
}

impl LogInner {
    fn close(&mut self) {
        let Some((name, began)) = self.open.take() else {
            return;
        };
        let started = self.started.unwrap_or(began);
        self.steps.push(Step {
            name,
            at_ms: began.duration_since(started).as_millis() as u64,
            duration_ms: began.elapsed().as_millis() as u64,
        });
    }
}
