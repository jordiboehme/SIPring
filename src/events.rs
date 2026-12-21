//! The event log, one JSON object per line.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use tracing::{error, info, warn};
use uuid::Uuid;

use crate::models::{RingEvent, Time};
use crate::storage::{exclusive_lock, replace_file};

const DAY: i64 = 24 * 60 * 60;

#[derive(Default)]
pub struct EventFilter {
    pub config_id: Option<Uuid>,
    pub since: Option<Time>,
    pub result: Option<String>,
    pub trigger_type: Option<String>,
    pub limit: usize,
    pub offset: usize,
}

pub struct EventStorage {
    path: PathBuf,
    retention_days: u32,
    last_prune: Mutex<Option<Instant>>,
}

impl EventStorage {
    pub fn new(path: PathBuf, retention_days: u32) -> Self {
        Self {
            path,
            retention_days,
            last_prune: Mutex::new(None),
        }
    }

    pub fn append(&self, event: &RingEvent) -> io::Result<()> {
        {
            let _lock = exclusive_lock(&self.path)?;
            let mut file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?;
            file.write_all(format!("{}\n", serde_json::to_string(event)?).as_bytes())?;
        }
        let last = *self
            .last_prune
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if last.is_none_or(|last| last.elapsed() > Duration::from_secs(DAY as u64))
            && let Err(e) = self.prune()
        {
            error!("Failed to remove old events: {e}");
        }
        Ok(())
    }

    /// Remove events older than the retention time. Returns how many.
    pub fn prune(&self) -> io::Result<usize> {
        if self.retention_days == 0 {
            return Ok(0);
        }
        let _lock = exclusive_lock(&self.path)?;
        let content = self.read()?;
        let oldest = Time::seconds_ago(i64::from(self.retention_days) * DAY);
        let lines: Vec<_> = content
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        // A line that can't be read is kept
        let time = |line: &str| {
            let event: serde_json::Value = serde_json::from_str(line).ok()?;
            Time::parse(event.get("timestamp")?.as_str()?)
        };
        let keep: Vec<_> = lines
            .iter()
            .filter(|line| time(line).is_none_or(|t| t >= oldest))
            .copied()
            .collect();
        let removed = lines.len() - keep.len();
        if removed > 0 {
            replace_file(&self.path, &format!("{}\n", keep.join("\n")))?;
            info!(
                "Removed {removed} events older than {} days",
                self.retention_days
            );
        }
        *self
            .last_prune
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
        Ok(removed)
    }

    fn read(&self) -> io::Result<String> {
        match fs::read(&self.path) {
            Ok(content) => Ok(String::from_utf8_lossy(&content).into_owned()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            Err(e) => Err(e),
        }
    }

    /// One page of the matching events, newest first, and the number of all matches.
    pub fn list(&self, filter: &EventFilter) -> io::Result<(Vec<RingEvent>, usize)> {
        let content = {
            let _lock = exclusive_lock(&self.path)?;
            self.read()?
        };
        let mut events: Vec<RingEvent> = content
            .lines()
            .filter(|line| !line.trim().is_empty())
            .filter_map(|line| {
                serde_json::from_str(line)
                    .inspect_err(|e| warn!("Skipping an invalid event line: {e}"))
                    .ok()
            })
            .filter(|event: &RingEvent| {
                filter.config_id.is_none_or(|id| event.config_id == id)
                    && filter.since.is_none_or(|since| event.timestamp >= since)
                    && (filter.result.is_none() || event.result == filter.result)
                    && filter
                        .trigger_type
                        .as_ref()
                        .is_none_or(|t| event.trigger_type == *t)
            })
            .collect();
        events.sort_by_key(|event| std::cmp::Reverse(event.timestamp));
        let total = events.len();
        let page = events
            .into_iter()
            .skip(filter.offset)
            .take(filter.limit)
            .collect();
        Ok((page, total))
    }
}
