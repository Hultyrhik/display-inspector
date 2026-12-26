//! QA/CI Watchdog policy evaluation, threshold parsing, and JUnit XML reporting (task 018).
//!
//! Pure, UI-independent core module with zero external dependencies.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use crate::baseline::{BaselineResourceEntry, BaselineSnapshot};
use crate::error::InspectorError;
use crate::history::{ResourceTypeRegistry, TickRecord};
use crate::leak::format_bytes_compact;
use crate::model::{AppDetailedSnapshot, LeakStatus, ResourceBreakdownRow};

/// Default post-exit grace period in seconds for catching `OrphanedLeak` after process exit.
pub const DEFAULT_POST_EXIT_GRACE_SECS: u64 = 3;

/// Standardized process exit codes for QA/CI Watchdog mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum WatchdogExitCode {
    /// No leaks and all configured thresholds passed.
    Pass = 0,
    /// System error, display server connection error, or report write failure.
    SystemError = 1,
    /// Invalid CLI arguments, ambiguous `-a` conflict, or app did not appear in time.
    InvalidArgs = 2,
    /// Leak detected (`SuspectedLeak` / `OrphanedLeak`) or a threshold was violated.
    Fail = 10,
    /// Safety timeout (`--max-wait-seconds`) expired in `--until-exit` mode.
    Timeout = 124,
    /// Interrupted by `SIGINT` / `SIGTERM` (reports still flushed to disk).
    Interrupted = 130,
}

impl WatchdogExitCode {
    /// Returns the raw numeric exit code.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// Returns the short uppercase verdict label.
    #[must_use]
    pub const fn verdict(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::Timeout => "TIMEOUT",
            Self::Interrupted => "INTERRUPTED",
            Self::InvalidArgs | Self::SystemError => "ERROR",
        }
    }
}

/// Duration control mode for Watchdog monitoring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchdogDuration {
    /// Monitor for a fixed number of seconds (`--watch-seconds <N>`).
    FixedSeconds(u64),
    /// Monitor until the target process exits, then run a post-exit grace check.
    UntilExit {
        max_wait_seconds: Option<u64>,
        post_exit_grace_secs: u64,
    },
}

/// Parsed per-resource threshold (`--max-resource TYPE=N` or `--max-resource-growth TYPE=+N`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceThreshold {
    /// Lowercased normalized type key for case-insensitive matching.
    pub resource_key: String,
    /// Human-readable resource type name as provided by the user.
    pub display_name: String,
    /// Maximum allowed count or growth.
    pub value: u64,
}

impl ResourceThreshold {
    /// Parses a `TYPE=N` or `TYPE=+N` specification (case-insensitive resource type).
    pub fn parse(raw: &str) -> Result<Self, String> {
        let Some((lhs, rhs)) = raw.split_once('=') else {
            return Err(format!(
                "invalid resource threshold '{raw}' (expected TYPE=N, e.g. Cursor=50)"
            ));
        };
        let name = lhs.trim();
        if name.is_empty() {
            return Err(format!(
                "empty resource type in threshold '{raw}' (expected TYPE=N)"
            ));
        }
        let val_str = rhs.trim();
        let val_clean = val_str.strip_prefix('+').unwrap_or(val_str);
        if val_clean.is_empty() || val_clean.starts_with('-') {
            return Err(format!(
                "invalid numeric value in threshold '{raw}' (expected non-negative integer)"
            ));
        }
        let value = val_clean
            .parse::<u64>()
            .map_err(|_| format!("invalid integer value '{val_str}' in threshold '{raw}'"))?;
        Ok(Self {
            resource_key: name.to_ascii_lowercase(),
            display_name: name.to_owned(),
            value,
        })
    }
}

/// Parses a non-negative integer that may carry a leading `+` (e.g. `+10` or `10`).
pub fn parse_plus_u64(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    let clean = trimmed.strip_prefix('+').unwrap_or(trimmed);
    if clean.is_empty() || clean.starts_with('-') {
        return Err(format!(
            "invalid value '{raw}' (expected non-negative integer, optionally prefixed with '+')"
        ));
    }
    clean
        .parse::<u64>()
        .map_err(|_| format!("invalid integer value '{raw}'"))
}

/// Parses a non-negative floating-point megabyte value that may carry a leading `+`.
pub fn parse_plus_f64(raw: &str) -> Result<f64, String> {
    let trimmed = raw.trim();
    let clean = trimmed.strip_prefix('+').unwrap_or(trimmed);
    if clean.is_empty() || clean.starts_with('-') {
        return Err(format!(
            "invalid value '{raw}' (expected non-negative number, optionally prefixed with '+')"
        ));
    }
    let val = clean
        .parse::<f64>()
        .map_err(|_| format!("invalid number '{raw}'"))?;
    if !val.is_finite() || val < 0.0 {
        return Err(format!(
            "invalid value '{raw}' (must be a finite non-negative number)"
        ));
    }
    Ok(val)
}

/// Configurable pass/fail policy for a Watchdog run.
#[derive(Debug, Clone, Default)]
pub struct WatchdogPolicy {
    pub fail_on_leak: bool,
    pub warmup_seconds: u64,
    pub max_objects: Option<u64>,
    pub max_object_growth: Option<u64>,
    pub max_memory_mb: Option<f64>,
    pub max_memory_growth_mb: Option<f64>,
    pub max_resources: Vec<ResourceThreshold>,
    pub max_resource_growth: Vec<ResourceThreshold>,
}

/// Result of a single policy check (rendered in human output and as a JUnit `<testcase>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchdogCheckResult {
    pub name: String,
    pub passed: bool,
    pub actual: String,
    pub expected: String,
    pub message: String,
}

/// Baseline counts captured after warmup or loaded from `--baseline-file`.
#[derive(Debug, Clone, Default)]
pub struct WatchdogBaseline {
    pub source_label: String,
    pub total_objects: u64,
    pub total_bytes: u64,
    /// Lowercased resource type name -> count.
    pub resource_counts: BTreeMap<String, u64>,
}

impl WatchdogBaseline {
    /// Creates a baseline directly from a captured [`AppDetailedSnapshot`].
    #[must_use]
    pub fn from_detail(detail: &AppDetailedSnapshot, source_label: impl Into<String>) -> Self {
        let mut resource_counts = BTreeMap::new();
        for row in &detail.resources {
            insert_resource_count(&mut resource_counts, row);
        }
        Self {
            source_label: source_label.into(),
            total_objects: detail.summary.total_objects,
            total_bytes: detail.summary.total_estimated_bytes,
            resource_counts,
        }
    }

    /// Creates a baseline from a compact [`TickRecord`] and its [`ResourceTypeRegistry`].
    #[must_use]
    pub fn from_tick_record(
        record: &TickRecord,
        registry: &ResourceTypeRegistry,
        source_label: impl Into<String>,
    ) -> Self {
        let mut resource_counts = BTreeMap::new();
        for entry in &record.resources {
            let key = registry.label(entry.type_id).to_ascii_lowercase();
            *resource_counts.entry(key).or_insert(0) += u64::from(entry.count);
        }
        Self {
            source_label: source_label.into(),
            total_objects: record.total_objects,
            total_bytes: record.total_estimated_bytes,
            resource_counts,
        }
    }

    /// Creates a baseline from a loaded [`BaselineSnapshot`] for the matching app/client.
    #[must_use]
    pub fn from_baseline_snapshot(
        snapshot: &BaselineSnapshot,
        source_label: impl Into<String>,
    ) -> Option<Self> {
        let app = snapshot.app.as_ref()?;
        let mut resource_counts = BTreeMap::new();
        for res in &app.resources {
            record_baseline_resource(&mut resource_counts, res);
        }
        Some(Self {
            source_label: source_label.into(),
            total_objects: app.total_objects,
            total_bytes: app.total_estimated_bytes,
            resource_counts,
        })
    }

    /// Looks up the baseline count for a case-insensitive resource key.
    #[must_use]
    pub fn resource_count(&self, key: &str) -> u64 {
        let lower = key.to_ascii_lowercase();
        self.resource_counts.get(&lower).copied().unwrap_or(0)
    }
}

fn insert_resource_count(map: &mut BTreeMap<String, u64>, row: &ResourceBreakdownRow) {
    let key = row.kind.as_str().to_ascii_lowercase();
    *map.entry(key).or_insert(0) += row.count;
}

fn record_baseline_resource(map: &mut BTreeMap<String, u64>, res: &BaselineResourceEntry) {
    let key = res.kind.as_str().to_ascii_lowercase();
    *map.entry(key).or_insert(0) += res.count;
}

/// Accumulated metrics collected during a Watchdog observation run.
#[derive(Debug, Clone)]
pub struct WatchdogObservation {
    pub app_name: String,
    pub client_id: u32,
    pub pid: Option<u32>,
    pub duration_secs: u64,
    pub samples_collected: usize,
    pub warmup_seconds: u64,
    pub post_exit_grace_secs: u64,
    pub process_exited: bool,
    pub timed_out: bool,
    pub interrupted: bool,
    pub baseline: Option<WatchdogBaseline>,
    pub peak_objects: u64,
    pub final_objects: u64,
    pub peak_memory_bytes: u64,
    pub final_memory_bytes: u64,
    pub worst_leak_status: LeakStatus,
    pub final_leak_status: LeakStatus,
    /// Lowercased resource name -> final observed count.
    pub final_resource_counts: BTreeMap<String, u64>,
    /// Lowercased resource name -> peak observed count (post-warmup).
    pub peak_resource_counts: BTreeMap<String, u64>,
}

impl WatchdogObservation {
    /// Updates peak and final resource maps from a compact [`TickRecord`].
    pub fn record_tick_resources(
        &mut self,
        record: &TickRecord,
        registry: &ResourceTypeRegistry,
        update_peak: bool,
    ) {
        self.final_resource_counts.clear();
        for entry in &record.resources {
            let key = registry.label(entry.type_id).to_ascii_lowercase();
            *self.final_resource_counts.entry(key).or_insert(0) += u64::from(entry.count);
        }
        if update_peak {
            for (k, &v) in &self.final_resource_counts {
                let slot = self.peak_resource_counts.entry(k.clone()).or_insert(0);
                if v > *slot {
                    *slot = v;
                }
            }
        }
    }

    /// Updates peak and final resource maps from a snapshot row list.
    pub fn record_resources(&mut self, rows: &[ResourceBreakdownRow]) {
        self.final_resource_counts.clear();
        for row in rows {
            insert_resource_count(&mut self.final_resource_counts, row);
        }
        for (k, &v) in &self.final_resource_counts {
            let entry = self.peak_resource_counts.entry(k.clone()).or_insert(0);
            if v > *entry {
                *entry = v;
            }
        }
    }
}

/// Final Watchdog evaluation report.
#[derive(Debug, Clone)]
pub struct WatchdogReport {
    pub app_name: String,
    pub client_id: u32,
    pub pid: Option<u32>,
    pub exit_code: WatchdogExitCode,
    pub duration_secs: u64,
    pub samples_collected: usize,
    pub warmup_seconds: u64,
    pub post_exit_grace_secs: u64,
    pub process_exited: bool,
    pub baseline_source: Option<String>,
    pub peak_objects: u64,
    pub final_objects: u64,
    pub peak_memory_bytes: u64,
    pub final_memory_bytes: u64,
    pub final_leak_status: LeakStatus,
    pub worst_leak_status: LeakStatus,
    pub checks: Vec<WatchdogCheckResult>,
}

impl WatchdogReport {
    /// Concise single-line verdict suitable for `--quiet` mode and CI logs.
    #[must_use]
    pub fn summary_line(&self) -> String {
        let failed = self.checks.iter().filter(|c| !c.passed).count();
        let pid_str = self.pid.map_or_else(|| "-".to_owned(), |p| p.to_string());
        format!(
            "{} | app={} pid={} client_id=0x{:08x} | duration={}s samples={} exited={} | objects={} (peak {}) mem={} (peak {}) | leak={} | checks={}/{} failed={}",
            self.exit_code.verdict(),
            self.app_name,
            pid_str,
            self.client_id,
            self.duration_secs,
            self.samples_collected,
            self.process_exited,
            self.final_objects,
            self.peak_objects,
            format_bytes_compact(self.final_memory_bytes),
            format_bytes_compact(self.peak_memory_bytes),
            self.worst_leak_status.as_str(),
            self.checks.len().saturating_sub(failed),
            self.checks.len(),
            failed,
        )
    }

    /// Formats the Watchdog report for human/CI stdout output.
    #[must_use]
    pub fn format_human(&self, quiet: bool) -> String {
        let mut out = self.summary_line();
        out.push('\n');
        if quiet {
            return out;
        }
        if let Some(src) = &self.baseline_source {
            out.push_str(&format!("  baseline: {src}\n"));
        }
        if self.warmup_seconds > 0 || self.post_exit_grace_secs > 0 {
            out.push_str(&format!(
                "  timing:   warmup={}s post_exit_grace={}s\n",
                self.warmup_seconds, self.post_exit_grace_secs
            ));
        }
        for check in &self.checks {
            let status = if check.passed { "PASS" } else { "FAIL" };
            out.push_str(&format!(
                "  [{status}] {}: actual={} expected={} ({})\n",
                check.name, check.actual, check.expected, check.message
            ));
        }
        out
    }

    /// Renders a standard JUnit XML document for GitHub Actions, GitLab CI, and Jenkins.
    #[must_use]
    pub fn render_junit_xml(&self) -> String {
        let total = self.checks.len();
        let failures = self.checks.iter().filter(|c| !c.passed).count();
        let suite_name = format!("display-inspector.watchdog.{}", self.app_name);
        let mut xml = String::new();
        xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        xml.push_str(&format!(
            "<testsuites name=\"display-inspector\" tests=\"{total}\" failures=\"{failures}\" errors=\"0\" time=\"{}\">\n",
            self.duration_secs
        ));
        xml.push_str(&format!(
            "  <testsuite name=\"{}\" tests=\"{total}\" failures=\"{failures}\" errors=\"0\" time=\"{}\">\n",
            xml_escape(&suite_name),
            self.duration_secs
        ));
        for check in &self.checks {
            let classname = xml_escape(&suite_name);
            let name = xml_escape(&check.name);
            if check.passed {
                xml.push_str(&format!(
                    "    <testcase classname=\"{classname}\" name=\"{name}\" time=\"{}\"/>\n",
                    self.duration_secs
                ));
            } else {
                let msg = xml_escape(&check.message);
                let body = xml_escape(&format!(
                    "actual={}; expected={}; {}",
                    check.actual, check.expected, check.message
                ));
                xml.push_str(&format!(
                    "    <testcase classname=\"{classname}\" name=\"{name}\" time=\"{}\">\n",
                    self.duration_secs
                ));
                xml.push_str(&format!(
                    "      <failure message=\"{msg}\" type=\"WatchdogThresholdViolation\">{body}</failure>\n"
                ));
                xml.push_str("    </testcase>\n");
            }
        }
        xml.push_str("  </testsuite>\n");
        xml.push_str("</testsuites>\n");
        xml
    }

    /// Atomically writes the JUnit XML report to `path`.
    pub fn write_junit_xml(&self, path: &Path) -> Result<(), InspectorError> {
        let xml = self.render_junit_xml();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|err| {
                    InspectorError::io(
                        "create junit xml directory",
                        Some(parent.to_path_buf()),
                        err,
                    )
                })?;
            }
        }
        let tmp_name = format!(
            ".{}.tmp-{}",
            path.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("junit.xml"),
            std::process::id()
        );
        let tmp_path = path.with_file_name(tmp_name);
        let mut file = std::fs::File::create(&tmp_path).map_err(|err| {
            InspectorError::io("create temp junit xml file", Some(tmp_path.clone()), err)
        })?;
        file.write_all(xml.as_bytes()).map_err(|err| {
            InspectorError::io("write temp junit xml file", Some(tmp_path.clone()), err)
        })?;
        file.sync_all().map_err(|err| {
            InspectorError::io("sync temp junit xml file", Some(tmp_path.clone()), err)
        })?;
        drop(file);
        std::fs::rename(&tmp_path, path).map_err(|err| {
            let _ = std::fs::remove_file(&tmp_path);
            InspectorError::io("rename junit xml file", Some(path.to_path_buf()), err)
        })?;
        Ok(())
    }
}

/// Evaluates a [`WatchdogPolicy`] against an accumulated [`WatchdogObservation`].
#[must_use]
pub fn evaluate_watchdog_policy(
    policy: &WatchdogPolicy,
    obs: &WatchdogObservation,
) -> WatchdogReport {
    let mut checks = Vec::new();
    let baseline = obs.baseline.as_ref();

    if policy.fail_on_leak {
        let leaked = matches!(
            obs.worst_leak_status,
            LeakStatus::SuspectedLeak | LeakStatus::OrphanedLeak
        ) || matches!(
            obs.final_leak_status,
            LeakStatus::SuspectedLeak | LeakStatus::OrphanedLeak
        );
        let msg = if leaked {
            format!(
                "leak detected (worst={}, final={})",
                obs.worst_leak_status.as_str(),
                obs.final_leak_status.as_str()
            )
        } else {
            format!(
                "no leak detected (status={})",
                obs.worst_leak_status.as_str()
            )
        };
        checks.push(WatchdogCheckResult {
            name: "leak_status".to_owned(),
            passed: !leaked,
            actual: obs.worst_leak_status.as_str().to_owned(),
            expected: "Ok / Watch".to_owned(),
            message: msg,
        });
    }

    if let Some(max_obj) = policy.max_objects {
        let observed = obs.peak_objects.max(obs.final_objects);
        let passed = observed <= max_obj;
        checks.push(WatchdogCheckResult {
            name: "max_objects".to_owned(),
            passed,
            actual: format!("{} (final {})", obs.peak_objects, obs.final_objects),
            expected: format!("<= {max_obj}"),
            message: if passed {
                "object count within limit".to_owned()
            } else {
                format!("object count {observed} exceeded limit {max_obj}")
            },
        });
    }

    if let Some(max_growth) = policy.max_object_growth {
        let base_obj = baseline.map_or(0, |b| b.total_objects);
        let growth = obs.final_objects.saturating_sub(base_obj);
        let passed = growth <= max_growth;
        checks.push(WatchdogCheckResult {
            name: "max_object_growth".to_owned(),
            passed,
            actual: format!("+{growth} (base {base_obj} -> final {})", obs.final_objects),
            expected: format!("<= +{max_growth}"),
            message: if passed {
                "object growth within limit".to_owned()
            } else {
                format!("object growth +{growth} exceeded limit +{max_growth}")
            },
        });
    }

    let bytes_per_mb = 1024.0 * 1024.0;
    if let Some(max_mb) = policy.max_memory_mb {
        let observed_bytes = obs.peak_memory_bytes.max(obs.final_memory_bytes);
        let observed_mb = observed_bytes as f64 / bytes_per_mb;
        let passed = observed_mb <= max_mb;
        checks.push(WatchdogCheckResult {
            name: "max_memory_mb".to_owned(),
            passed,
            actual: format!("{observed_mb:.2} MiB"),
            expected: format!("<= {max_mb:.2} MiB"),
            message: if passed {
                "memory usage within limit".to_owned()
            } else {
                format!("memory {observed_mb:.2} MiB exceeded limit {max_mb:.2} MiB")
            },
        });
    }

    if let Some(max_growth_mb) = policy.max_memory_growth_mb {
        let base_bytes = baseline.map_or(0, |b| b.total_bytes);
        let growth_bytes = obs.final_memory_bytes.saturating_sub(base_bytes);
        let growth_mb = growth_bytes as f64 / bytes_per_mb;
        let passed = growth_mb <= max_growth_mb;
        checks.push(WatchdogCheckResult {
            name: "max_memory_growth_mb".to_owned(),
            passed,
            actual: format!("+{growth_mb:.2} MiB"),
            expected: format!("<= +{max_growth_mb:.2} MiB"),
            message: if passed {
                "memory growth within limit".to_owned()
            } else {
                format!("memory growth +{growth_mb:.2} MiB exceeded limit +{max_growth_mb:.2} MiB")
            },
        });
    }

    for thr in &policy.max_resources {
        let peak = obs
            .peak_resource_counts
            .get(&thr.resource_key)
            .copied()
            .unwrap_or(0);
        let final_c = obs
            .final_resource_counts
            .get(&thr.resource_key)
            .copied()
            .unwrap_or(0);
        let observed = peak.max(final_c);
        let passed = observed <= thr.value;
        checks.push(WatchdogCheckResult {
            name: format!("max_resource:{}", thr.display_name),
            passed,
            actual: format!("{peak} (final {final_c})"),
            expected: format!("<= {}", thr.value),
            message: if passed {
                format!("{} count within limit", thr.display_name)
            } else {
                format!(
                    "{} count {observed} exceeded limit {}",
                    thr.display_name, thr.value
                )
            },
        });
    }

    for thr in &policy.max_resource_growth {
        let base_c = baseline.map_or(0, |b| b.resource_count(&thr.resource_key));
        let final_c = obs
            .final_resource_counts
            .get(&thr.resource_key)
            .copied()
            .unwrap_or(0);
        let growth = final_c.saturating_sub(base_c);
        let passed = growth <= thr.value;
        checks.push(WatchdogCheckResult {
            name: format!("max_resource_growth:{}", thr.display_name),
            passed,
            actual: format!("+{growth} (base {base_c} -> final {final_c})"),
            expected: format!("<= +{}", thr.value),
            message: if passed {
                format!("{} growth within limit", thr.display_name)
            } else {
                format!(
                    "{} growth +{growth} exceeded limit +{}",
                    thr.display_name, thr.value
                )
            },
        });
    }

    // Ensure at least one check is emitted so JUnit XML always reflects the run verdict.
    if checks.is_empty() {
        let passed = !obs.timed_out && !obs.interrupted;
        checks.push(WatchdogCheckResult {
            name: "watchdog_run".to_owned(),
            passed,
            actual: obs.final_leak_status.as_str().to_owned(),
            expected: "completed".to_owned(),
            message: if passed {
                "observation completed without configured failure thresholds".to_owned()
            } else if obs.interrupted {
                "observation interrupted by signal".to_owned()
            } else {
                "observation timed out".to_owned()
            },
        });
    }

    let any_failed = checks.iter().any(|c| !c.passed);
    let exit_code = if obs.interrupted {
        WatchdogExitCode::Interrupted
    } else if obs.timed_out {
        WatchdogExitCode::Timeout
    } else if any_failed {
        WatchdogExitCode::Fail
    } else {
        WatchdogExitCode::Pass
    };

    WatchdogReport {
        app_name: obs.app_name.clone(),
        client_id: obs.client_id,
        pid: obs.pid,
        exit_code,
        duration_secs: obs.duration_secs,
        samples_collected: obs.samples_collected,
        warmup_seconds: obs.warmup_seconds,
        post_exit_grace_secs: obs.post_exit_grace_secs,
        process_exited: obs.process_exited,
        baseline_source: baseline.map(|b| b.source_label.clone()),
        peak_objects: obs.peak_objects,
        final_objects: obs.final_objects,
        peak_memory_bytes: obs.peak_memory_bytes,
        final_memory_bytes: obs.final_memory_bytes,
        final_leak_status: obs.final_leak_status,
        worst_leak_status: obs.worst_leak_status,
        checks,
    }
}

/// Escapes special characters for XML attribute and element content.
#[must_use]
pub fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_obs() -> WatchdogObservation {
        let mut final_res = BTreeMap::new();
        final_res.insert("cursor".to_owned(), 12);
        final_res.insert("pixmap".to_owned(), 4);
        let mut peak_res = final_res.clone();
        peak_res.insert("cursor".to_owned(), 15);

        let mut base_res = BTreeMap::new();
        base_res.insert("cursor".to_owned(), 2);
        base_res.insert("pixmap".to_owned(), 4);

        WatchdogObservation {
            app_name: "demo-app".to_owned(),
            client_id: 0x0040_0000,
            pid: Some(1234),
            duration_secs: 6,
            samples_collected: 6,
            warmup_seconds: 1,
            post_exit_grace_secs: 3,
            process_exited: true,
            timed_out: false,
            interrupted: false,
            baseline: Some(WatchdogBaseline {
                source_label: "warmup".to_owned(),
                total_objects: 6,
                total_bytes: 1024 * 1024,
                resource_counts: base_res,
            }),
            peak_objects: 19,
            final_objects: 16,
            peak_memory_bytes: 4 * 1024 * 1024,
            final_memory_bytes: 3 * 1024 * 1024,
            worst_leak_status: LeakStatus::Ok,
            final_leak_status: LeakStatus::Ok,
            final_resource_counts: final_res,
            peak_resource_counts: peak_res,
        }
    }

    #[test]
    fn parses_resource_thresholds_case_insensitively() {
        let t1 = ResourceThreshold::parse("Cursor=50").unwrap();
        assert_eq!(t1.resource_key, "cursor");
        assert_eq!(t1.display_name, "Cursor");
        assert_eq!(t1.value, 50);

        let t2 = ResourceThreshold::parse("PIXMAP=+12").unwrap();
        assert_eq!(t2.resource_key, "pixmap");
        assert_eq!(t2.value, 12);

        assert!(ResourceThreshold::parse("Cursor").is_err());
        assert!(ResourceThreshold::parse("=10").is_err());
        assert!(ResourceThreshold::parse("Cursor=-1").is_err());
        assert!(ResourceThreshold::parse("Cursor=abc").is_err());
    }

    #[test]
    fn parses_plus_numbers() {
        assert_eq!(parse_plus_u64("10").unwrap(), 10);
        assert_eq!(parse_plus_u64("+25").unwrap(), 25);
        assert!(parse_plus_u64("-3").is_err());
        assert_eq!(parse_plus_f64("+2.5").unwrap(), 2.5);
        assert!(parse_plus_f64("-1.0").is_err());
    }

    #[test]
    fn evaluates_pass_and_fail_exit_codes() {
        let obs = sample_obs();
        let passing = WatchdogPolicy {
            fail_on_leak: true,
            max_objects: Some(20),
            max_object_growth: Some(10),
            max_memory_mb: Some(5.0),
            max_memory_growth_mb: Some(2.0),
            max_resources: vec![ResourceThreshold::parse("cursor=15").unwrap()],
            max_resource_growth: vec![ResourceThreshold::parse("Cursor=+10").unwrap()],
            ..WatchdogPolicy::default()
        };
        let report_pass = evaluate_watchdog_policy(&passing, &obs);
        assert_eq!(report_pass.exit_code, WatchdogExitCode::Pass);
        assert_eq!(report_pass.exit_code.code(), 0);
        assert!(report_pass.checks.iter().all(|c| c.passed));

        let mut leak_obs = obs.clone();
        leak_obs.worst_leak_status = LeakStatus::OrphanedLeak;
        let report_fail = evaluate_watchdog_policy(&passing, &leak_obs);
        assert_eq!(report_fail.exit_code, WatchdogExitCode::Fail);
        assert_eq!(report_fail.exit_code.code(), 10);
        assert!(!report_fail.checks[0].passed);

        let mut timeout_obs = obs.clone();
        timeout_obs.timed_out = true;
        assert_eq!(
            evaluate_watchdog_policy(&passing, &timeout_obs).exit_code,
            WatchdogExitCode::Timeout
        );
        assert_eq!(WatchdogExitCode::Timeout.code(), 124);

        let mut int_obs = obs;
        int_obs.interrupted = true;
        assert_eq!(
            evaluate_watchdog_policy(&passing, &int_obs).exit_code,
            WatchdogExitCode::Interrupted
        );
        assert_eq!(WatchdogExitCode::Interrupted.code(), 130);
    }

    #[test]
    fn evaluates_resource_and_memory_violations() {
        let obs = sample_obs();
        let policy = WatchdogPolicy {
            max_objects: Some(10),
            max_memory_mb: Some(2.0),
            max_resource_growth: vec![ResourceThreshold::parse("Cursor=5").unwrap()],
            ..WatchdogPolicy::default()
        };
        let report = evaluate_watchdog_policy(&policy, &obs);
        assert_eq!(report.exit_code, WatchdogExitCode::Fail);
        assert!(report.checks.iter().all(|c| !c.passed));
    }

    #[test]
    fn renders_valid_junit_xml_with_escaping() {
        let mut obs = sample_obs();
        obs.app_name = "app<1>&\"test\"".to_owned();
        obs.worst_leak_status = LeakStatus::SuspectedLeak;
        let policy = WatchdogPolicy {
            fail_on_leak: true,
            max_objects: Some(100),
            ..WatchdogPolicy::default()
        };
        let report = evaluate_watchdog_policy(&policy, &obs);
        let xml = report.render_junit_xml();
        assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
        assert!(xml.contains("<testsuites "));
        assert!(xml.contains("tests=\"2\" failures=\"1\""));
        assert!(xml.contains("app&lt;1&gt;&amp;&quot;test&quot;"));
        assert!(xml.contains("<failure "));
        assert!(xml.contains("WatchdogThresholdViolation"));
    }

    #[test]
    fn exit_code_values_match_spec() {
        assert_eq!(WatchdogExitCode::Pass.code(), 0);
        assert_eq!(WatchdogExitCode::SystemError.code(), 1);
        assert_eq!(WatchdogExitCode::InvalidArgs.code(), 2);
        assert_eq!(WatchdogExitCode::Fail.code(), 10);
        assert_eq!(WatchdogExitCode::Timeout.code(), 124);
        assert_eq!(WatchdogExitCode::Interrupted.code(), 130);
    }
}
