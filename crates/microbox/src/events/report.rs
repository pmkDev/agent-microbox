//! Reading a run's event file back: `microbox events <run>`.
//!
//! Filters the records by type and groups the denials by destination with counts, so a user can
//! see which allow entries a task would need (the deny-by-default loop). The file is the host's
//! own record; it is still treated as data: every line must be a record of the schema version
//! this build writes, and text shown to humans is escaped.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;

use serde::Serialize;
use serde_json::Value;
use thiserror::Error;

use super::EVENT_SCHEMA_VERSION;

/// Denials of one destination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DenialGroup {
    pub destination: String,
    /// The denial kinds seen for it, sorted (`dns`, `tcp`).
    pub kinds: Vec<String>,
    pub count: u64,
}

/// A run's events after filtering, with the denials grouped by destination.
#[derive(Debug, Clone, PartialEq)]
pub struct EventsReport {
    pub run_id: String,
    /// The records that passed the type filter, in file order.
    pub events: Vec<Value>,
    /// The denials among `events`, grouped by destination; most frequent first, then by name.
    pub denials_by_destination: Vec<DenialGroup>,
}

/// Why an event file cannot be reported on.
#[derive(Debug, Error)]
pub enum EventsReportError {
    #[error("line {line} is not an event record: {reason}")]
    Malformed { line: usize, reason: String },
    #[error(
        "line {line} has schema version {found}; this build reads version {EVENT_SCHEMA_VERSION}"
    )]
    UnsupportedSchemaVersion { line: usize, found: String },
    #[error("the event file holds no records")]
    Empty,
}

impl EventsReport {
    /// Reads the JSONL text of one event file. `types` keeps only records of these types; empty
    /// keeps all.
    pub fn from_jsonl(text: &str, types: &[String]) -> Result<Self, EventsReportError> {
        let mut run_id = None;
        let mut events = Vec::new();
        for (index, raw) in text.lines().enumerate() {
            let line = index + 1;
            let record = parse_record(raw, line)?;
            if run_id.is_none() {
                run_id = record["run_id"].as_str().map(str::to_owned);
            }
            let ty = record["type"].as_str().unwrap_or_default();
            if types.is_empty() || types.iter().any(|t| t == ty) {
                events.push(record);
            }
        }
        let run_id = run_id.ok_or(EventsReportError::Empty)?;
        let denials_by_destination = group_denials(&events);
        Ok(Self {
            run_id,
            events,
            denials_by_destination,
        })
    }

    /// One-line JSON for machine callers (`microbox events --json`).
    pub fn to_json(&self) -> String {
        #[derive(Serialize)]
        struct Json<'a> {
            schema_version: u32,
            run_id: &'a str,
            events: &'a [Value],
            denials_by_destination: &'a [DenialGroup],
        }
        let json = Json {
            schema_version: EVENT_SCHEMA_VERSION,
            run_id: &self.run_id,
            events: &self.events,
            denials_by_destination: &self.denials_by_destination,
        };
        // Values that were parsed from JSON serialize back without error; the fallback keeps the
        // output machine-readable should that ever change.
        serde_json::to_string(&json).unwrap_or_else(|e| {
            serde_json::json!({
                "schema_version": EVENT_SCHEMA_VERSION,
                "error": format!("cannot serialize report: {e}"),
            })
            .to_string()
        })
    }

    /// Text for humans. Never parse it; use [`EventsReport::to_json`].
    pub fn to_human(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "run {} ({} events)",
            shown(&self.run_id),
            self.events.len()
        );
        for event in &self.events {
            let field = |key: &str| match &event[key] {
                Value::Null => String::new(),
                Value::String(s) => shown(s),
                other => shown(&other.to_string()),
            };
            let mut line = format!("{}  {}", field("ts"), field("type"));
            for key in ["kind", "destination", "port", "status", "error"] {
                let value = field(key);
                if !value.is_empty() {
                    let _ = write!(line, "  {key}={value}");
                }
            }
            let _ = writeln!(out, "{line}");
        }
        if !self.denials_by_destination.is_empty() {
            let _ = writeln!(out, "\ndenials by destination:");
            let _ = writeln!(out, "{:>7}  {:<8}  destination", "count", "kinds");
            for g in &self.denials_by_destination {
                let _ = writeln!(
                    out,
                    "{:>7}  {:<8}  {}",
                    g.count,
                    shown(&g.kinds.join(",")),
                    shown(&g.destination)
                );
            }
        }
        out
    }
}

fn parse_record(raw: &str, line: usize) -> Result<Value, EventsReportError> {
    let malformed = |reason: &str| EventsReportError::Malformed {
        line,
        reason: reason.to_owned(),
    };
    let record: Value = serde_json::from_str(raw).map_err(|e| malformed(&e.to_string()))?;
    if !record.is_object() {
        return Err(malformed("not a JSON object"));
    }
    if record["schema_version"] != EVENT_SCHEMA_VERSION {
        return Err(EventsReportError::UnsupportedSchemaVersion {
            line,
            found: record["schema_version"].to_string(),
        });
    }
    if !record["run_id"].is_string() || !record["type"].is_string() {
        return Err(malformed("missing `run_id` or `type`"));
    }
    Ok(record)
}

fn group_denials(events: &[Value]) -> Vec<DenialGroup> {
    let mut groups: HashMap<&str, (BTreeSet<&str>, u64)> = HashMap::new();
    for event in events.iter().filter(|e| e["type"] == "denial") {
        let destination = event["destination"].as_str().unwrap_or("unknown");
        let kind = event["kind"].as_str().unwrap_or("unknown");
        let entry = groups.entry(destination).or_default();
        entry.0.insert(kind);
        entry.1 += 1;
    }
    let mut groups: Vec<DenialGroup> = groups
        .into_iter()
        .map(|(destination, (kinds, count))| DenialGroup {
            destination: destination.to_owned(),
            kinds: kinds.into_iter().map(str::to_owned).collect(),
            count,
        })
        .collect();
    groups.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.destination.cmp(&b.destination))
    });
    groups
}

/// Escapes control and other non-printable characters before text reaches a terminal.
pub(crate) fn shown(s: &str) -> String {
    s.chars()
        .flat_map(|c| {
            if c.is_control() {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}
