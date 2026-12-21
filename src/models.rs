//! Ring configurations and events, as they are stored and sent.

use std::fmt;

use jiff::{Timestamp, civil, tz::TimeZone};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use serde_json::{Map, Value};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use crate::check;

/// A point in time with microseconds, written like Python writes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Time(Timestamp);

impl Time {
    pub fn now() -> Self {
        let micros = Timestamp::now().as_microsecond();
        Self(Timestamp::from_microsecond(micros).expect("the current time is valid"))
    }

    pub fn seconds_ago(seconds: i64) -> Self {
        let then = Self::now().0.as_second().saturating_sub(seconds);
        Self(Timestamp::from_second(then).unwrap_or(Timestamp::MIN))
    }

    pub fn seconds_since(self, earlier: Self) -> f64 {
        (self.0.as_microsecond() - earlier.0.as_microsecond()) as f64 / 1e6
    }

    /// Old files have times without a time zone, they are UTC.
    pub fn parse(text: &str) -> Option<Self> {
        if let Ok(time) = text.parse::<Timestamp>() {
            return Some(Self(time));
        }
        let local: civil::DateTime = text.parse().ok()?;
        TimeZone::UTC.to_timestamp(local).ok().map(Self)
    }
}

impl fmt::Display for Time {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.strftime("%Y-%m-%dT%H:%M:%S"))?;
        let micros = self.0.as_microsecond().rem_euclid(1_000_000);
        if micros != 0 {
            write!(f, ".{micros:06}")?;
        }
        f.write_str("Z")
    }
}

impl Serialize for Time {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Time {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).ok_or_else(|| de::Error::custom(format!("not a time: {text}")))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Overlap {
    Ignore,
    Extend,
    Replace,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RingConfig {
    pub name: String,
    pub slug: Option<String>,
    pub sip_user: String,
    pub sip_server: String,
    pub sip_port: u16,
    pub caller_name: String,
    pub caller_user: String,
    pub ring_duration: f64,
    pub overlap_behavior: Overlap,
    pub local_port: u16,
    pub enabled: bool,
    pub id: Uuid,
    #[serde(default = "Time::now")]
    pub created_at: Time,
    #[serde(default)]
    pub last_ring_at: Option<Time>,
    #[serde(default)]
    pub last_ring_status: Option<String>,
}

impl RingConfig {
    /// Read an entry of the config file.
    pub fn from_entry(entry: &Map<String, Value>) -> Result<Self, String> {
        let mut fields = check::config_fields(entry, false).map_err(|e| check::message(&e))?;
        for name in ["id", "created_at", "last_ring_at", "last_ring_status"] {
            if let Some(value) = entry.get(name) {
                fields.insert(name.into(), value.clone());
            }
        }
        serde_json::from_value(Value::Object(fields)).map_err(|e| e.to_string())
    }

    /// The name in URLs: the slug, or the id if there is none.
    pub fn identifier(&self) -> String {
        match &self.slug {
            Some(slug) if !slug.is_empty() => slug.clone(),
            _ => self.id.to_string(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RingEvent {
    pub id: Uuid,
    pub timestamp: Time,
    #[serde(default)]
    pub completed_at: Option<Time>,
    pub config_id: Uuid,
    pub config_name: String,
    #[serde(default)]
    pub config_slug: Option<String>,
    pub duration: f64,
    #[serde(default)]
    pub duration_actual: Option<f64>,
    #[serde(default)]
    pub result: Option<String>,
    #[serde(default)]
    pub source_ip: Option<String>,
    #[serde(default)]
    pub source_user: Option<String>,
    #[serde(default = "ring")]
    pub trigger_type: String,
}

fn ring() -> String {
    "ring".into()
}

/// Convert a name to a URL-friendly slug: "Klingel (Tür)" gives "klingel-tur".
pub fn auto_slug(name: &str) -> String {
    let mut slug = String::new();
    for c in name.nfkd().filter(char::is_ascii) {
        if c.is_ascii_alphanumeric() || c == '_' {
            slug.push(c.to_ascii_lowercase());
        } else if (c == '-' || c.is_ascii_whitespace()) && !slug.is_empty() && !slug.ends_with('-')
        {
            slug.push('-');
        }
    }
    slug.truncate(50);
    slug.truncate(slug.trim_end_matches('-').len());
    slug
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        for (name, slug) in [
            ("Klingel (Haustür)", "klingel-haustur"),
            ("  Front -- Door_1 ", "front-door_1"),
            ("門", ""),
            ("Größe & Maß", "groe-ma"),
        ] {
            assert_eq!(auto_slug(name), slug);
        }
    }

    #[test]
    fn times() {
        for (text, expected) in [
            ("2026-01-02T03:04:05Z", "2026-01-02T03:04:05Z"),
            (
                "2026-01-02T03:04:05.12+01:00",
                "2026-01-02T02:04:05.120000Z",
            ),
            ("2026-01-02T03:04:05.000001", "2026-01-02T03:04:05.000001Z"),
        ] {
            assert_eq!(Time::parse(text).unwrap().to_string(), expected);
        }
        assert_eq!(Time::parse("y"), None);
    }
}
