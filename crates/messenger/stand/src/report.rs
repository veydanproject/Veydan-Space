// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The report of a run: JSON for a machine, a table for a person.

use crate::probe::{Outcome, Probe, Step};
use crate::proxy::CounterSnapshot;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Serialize)]
pub struct ProbeReport {
    pub name: String,
    pub audit_ref: String,
    /// `pass`, `fail` or `skip`.
    pub outcome: &'static str,
    /// Why it failed or was skipped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The step under way when it failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_at: Option<String>,
    pub duration_ms: u64,
    pub steps: Vec<Step>,
    pub notes: BTreeMap<String, Value>,
    /// The counters of each device's proxy at the end.
    pub proxies: BTreeMap<String, CounterSnapshot>,
    /// The folder of the devices, when it was kept (`--keep-data`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_dir: Option<String>,
}

impl ProbeReport {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        probe: &dyn Probe,
        outcome: Outcome,
        took: Duration,
        steps: Vec<Step>,
        notes: BTreeMap<String, Value>,
        last_step: Option<String>,
        proxies: BTreeMap<String, CounterSnapshot>,
        data_dir: Option<String>,
    ) -> Self {
        let (word, reason, failed_at) = match outcome {
            Outcome::Passed => ("pass", None, None),
            Outcome::Failed(r) => ("fail", Some(r), last_step),
            Outcome::Skipped(r) => ("skip", Some(r), None),
        };
        Self {
            name: probe.name().to_string(),
            audit_ref: probe.audit_ref().to_string(),
            outcome: word,
            reason,
            failed_at,
            duration_ms: took.as_millis() as u64,
            steps,
            notes,
            proxies,
            data_dir,
        }
    }

    /// A probe the stand could not even be set up for.
    pub(crate) fn broken(probe: &dyn Probe, reason: String) -> Self {
        Self::new(
            probe,
            Outcome::Failed(reason),
            Duration::ZERO,
            Vec::new(),
            BTreeMap::new(),
            None,
            BTreeMap::new(),
            None,
        )
    }
}

#[derive(Debug, Serialize)]
pub struct Report {
    /// Unix seconds.
    pub started_at: u64,
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub probes: Vec<ProbeReport>,
}

impl Default for Report {
    fn default() -> Self {
        Self::new()
    }
}

impl Report {
    pub fn new() -> Self {
        let started_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        Self {
            started_at,
            passed: 0,
            failed: 0,
            skipped: 0,
            probes: Vec::new(),
        }
    }

    fn count(&mut self) {
        let n = |w: &str| self.probes.iter().filter(|p| p.outcome == w).count();
        (self.passed, self.failed, self.skipped) = (n("pass"), n("fail"), n("skip"));
    }

    pub fn has_failures(&self) -> bool {
        self.probes.iter().any(|p| p.outcome == "fail")
    }

    /// The report as JSON in `path`, its folder made when missing.
    pub fn write(&mut self, path: &Path) -> std::io::Result<()> {
        self.count();
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(path, json + "\n")
    }

    /// One line a probe; a failed or skipped one has its reason on the
    /// line below, with the step it happened in.
    pub fn table(&mut self) -> String {
        self.count();
        let mut out = format!(
            "{:<28} {:<10} {:<8} {:>7}   notes\n",
            "probe", "ref", "result", "ms"
        );
        for p in &self.probes {
            let result = match p.outcome {
                "pass" => "PASS",
                "fail" => "FAIL",
                _ => "SKIP",
            };
            let notes = p
                .notes
                .iter()
                .map(|(k, v)| format!("{k} {}", plain(v)))
                .collect::<Vec<_>>()
                .join(", ");
            let _ = writeln!(
                out,
                "{:<28} {:<10} {:<8} {:>7}   {notes}",
                p.name, p.audit_ref, result, p.duration_ms
            );
            if let Some(reason) = &p.reason {
                match &p.failed_at {
                    Some(step) => {
                        let _ = writeln!(out, "    └ at «{step}»: {reason}");
                    }
                    None => {
                        let _ = writeln!(out, "    └ {reason}");
                    }
                }
            }
        }
        let _ = writeln!(
            out,
            "\n{} passed, {} failed, {} skipped",
            self.passed, self.failed, self.skipped
        );
        out
    }
}

/// A note as the table shows it: a string without its quotes.
fn plain(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}
