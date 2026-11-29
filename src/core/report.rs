//! Run reports: HTML & CSV export plus searchable history (Feature #14).
//!
//! Generates self-contained, HTML-escaped audit reports and RFC-4180 CSV exports from transfer
//! runs, and maintains an append-only searchable history file.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

/// One file outcome row inside a [`RunReport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunReportEntry {
    pub source: String,
    pub destination: String,
    pub bytes: u64,
    pub status: String,
    pub sha256: Option<String>,
    pub error: Option<String>,
}

/// Complete audit report for one transfer run.
#[derive(Debug, Clone)]
pub struct RunReport {
    pub run_id: String,
    pub timestamp_utc: String,
    pub mode: String,
    pub total_files: u64,
    pub completed_files: u64,
    pub failed_files: u64,
    pub skipped_files: u64,
    pub total_bytes: u64,
    pub elapsed_ms: u64,
    pub entries: Vec<RunReportEntry>,
}

impl RunReport {
    /// Exports this report as an RFC-4180 CSV file.
    pub fn export_csv(&self, path: &Path) -> Result<(), String> {
        ensure_parent(path);
        let mut out = String::from("run_id,timestamp_utc,mode,source,destination,bytes,status,sha256,error\n");
        for e in &self.entries {
            out.push_str(&format!(
                "{},{},{},{},{},{},{},{},{}\n",
                csv_escape(&self.run_id),
                csv_escape(&self.timestamp_utc),
                csv_escape(&self.mode),
                csv_escape(&e.source),
                csv_escape(&e.destination),
                e.bytes,
                csv_escape(&e.status),
                csv_escape(e.sha256.as_deref().unwrap_or("")),
                csv_escape(e.error.as_deref().unwrap_or("")),
            ));
        }
        fs::write(path, out).map_err(|e| format!("failed to write CSV report: {e}"))
    }

    /// Exports this report as a self-contained HTML5 document with summary KPI cards.
    pub fn export_html(&self, path: &Path) -> Result<(), String> {
        ensure_parent(path);
        let speed_mbs = if self.elapsed_ms > 0 {
            (self.total_bytes as f64) / (self.elapsed_ms as f64 / 1000.0) / 1_000_000.0
        } else {
            0.0
        };
        let mut html = format!(
            "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
            <title>SuperCopy Run Report — {}</title>\
            <style>\
            body{{font-family:Segoe UI,system-ui,sans-serif;margin:24px;color:#1f2328;background:#f6f8fa}}\
            .cards{{display:flex;gap:12px;flex-wrap:wrap;margin-bottom:20px}}\
            .card{{background:#fff;border:1px solid #d0d7de;border-radius:8px;padding:12px 16px;min-width:140px}}\
            .card h3{{margin:0 0 4px;font-size:12px;color:#57606a;text-transform:uppercase}}\
            .card p{{margin:0;font-size:20px;font-weight:600}}\
            table{{width:100%;border-collapse:collapse;background:#fff;border:1px solid #d0d7de}}\
            th,td{{padding:8px 10px;border-bottom:1px solid #eaeef2;text-align:left;font-size:13px}}\
            th{{background:#f6f8fa}}\
            .ok{{color:#1a7f37;font-weight:600}}.err{{color:#cf222e;font-weight:600}}\
            </style></head><body>\
            <h1>SuperCopy Run Report</h1>\
            <p>Run ID: <code>{}</code> &middot; Time: {} &middot; Mode: <strong>{}</strong></p>\
            <div class=\"cards\">\
            <div class=\"card\"><h3>Completed</h3><p>{} / {}</p></div>\
            <div class=\"card\"><h3>Failed</h3><p>{}</p></div>\
            <div class=\"card\"><h3>Skipped</h3><p>{}</p></div>\
            <div class=\"card\"><h3>Total Bytes</h3><p>{}</p></div>\
            <div class=\"card\"><h3>Throughput</h3><p>{:.2} MB/s</p></div>\
            </div>\
            <table><thead><tr><th>Source</th><th>Destination</th><th>Bytes</th><th>Status</th><th>SHA-256</th><th>Error</th></tr></thead><tbody>\n",
            html_escape(&self.run_id),
            html_escape(&self.run_id),
            html_escape(&self.timestamp_utc),
            html_escape(&self.mode),
            self.completed_files,
            self.total_files,
            self.failed_files,
            self.skipped_files,
            self.total_bytes,
            speed_mbs,
        );
        for e in &self.entries {
            let cls = if e.error.is_some() || e.status.eq_ignore_ascii_case("failed") {
                "err"
            } else {
                "ok"
            };
            html.push_str(&format!(
                "<tr><td>{}</td><td>{}</td><td>{}</td><td class=\"{}\">{}</td><td><code>{}</code></td><td>{}</td></tr>\n",
                html_escape(&e.source),
                html_escape(&e.destination),
                e.bytes,
                cls,
                html_escape(&e.status),
                html_escape(e.sha256.as_deref().unwrap_or("")),
                html_escape(e.error.as_deref().unwrap_or("")),
            ));
        }
        html.push_str("</tbody></table></body></html>\n");
        fs::write(path, html).map_err(|e| format!("failed to write HTML report: {e}"))
    }
}

/// Lightweight summary row stored in the searchable run-history log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRecord {
    pub run_id: String,
    pub timestamp_utc: String,
    pub mode: String,
    pub completed_files: u64,
    pub failed_files: u64,
    pub total_bytes: u64,
    pub summary: String,
}

/// Append-only searchable history store.
pub struct ReportHistory;

impl ReportHistory {
    /// Appends a [`RunReport`] summary line to `history_path`.
    pub fn append(history_path: &Path, report: &RunReport, summary: &str) -> Result<(), String> {
        ensure_parent(history_path);
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(history_path)
            .map_err(|e| format!("open history: {e}"))?;
        let line = format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            sanitize_tsv(&report.run_id),
            sanitize_tsv(&report.timestamp_utc),
            sanitize_tsv(&report.mode),
            report.completed_files,
            report.failed_files,
            report.total_bytes,
            sanitize_tsv(summary),
        );
        f.write_all(line.as_bytes())
            .map_err(|e| format!("write history: {e}"))
    }

    /// Loads all history records from `history_path`.
    pub fn load(history_path: &Path) -> Result<Vec<HistoryRecord>, String> {
        if !history_path.exists() {
            return Ok(Vec::new());
        }
        let text = fs::read_to_string(history_path).map_err(|e| format!("read history: {e}"))?;
        let mut records = Vec::new();
        for line in text.lines() {
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() >= 7 {
                records.push(HistoryRecord {
                    run_id: parts[0].to_string(),
                    timestamp_utc: parts[1].to_string(),
                    mode: parts[2].to_string(),
                    completed_files: parts[3].parse().unwrap_or(0),
                    failed_files: parts[4].parse().unwrap_or(0),
                    total_bytes: parts[5].parse().unwrap_or(0),
                    summary: parts[6].to_string(),
                });
            }
        }
        Ok(records)
    }

    /// Searches history records by case-insensitive substring across `run_id`, `mode`, `timestamp`,
    /// and `summary`, optionally filtering to runs with failures only.
    pub fn search(
        records: &[HistoryRecord],
        query: &str,
        only_with_failures: bool,
    ) -> Vec<HistoryRecord> {
        let q = query.trim().to_ascii_lowercase();
        records
            .iter()
            .filter(|r| {
                if only_with_failures && r.failed_files == 0 {
                    return false;
                }
                if q.is_empty() {
                    return true;
                }
                r.run_id.to_ascii_lowercase().contains(&q)
                    || r.mode.to_ascii_lowercase().contains(&q)
                    || r.timestamp_utc.to_ascii_lowercase().contains(&q)
                    || r.summary.to_ascii_lowercase().contains(&q)
            })
            .cloned()
            .collect()
    }
}

fn ensure_parent(path: &Path) {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
}

fn sanitize_tsv(s: &str) -> String {
    s.replace(['\t', '\r', '\n'], " ")
}

fn csv_escape(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}
