//! Internal Deepbrid API response types.
//!
//! Deepbrid's documented response shapes are loose (numbers sometimes arrive as
//! strings), so fields are parsed leniently.

use serde::{Deserialize, Deserializer};

fn de_string_or_number<'de, D>(d: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(d)?;
    Ok(match v {
        serde_json::Value::String(s) => s,
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    })
}

fn de_f64_lenient<'de, D>(d: D) -> Result<f64, D::Error>
where
    D: Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(d)?;
    Ok(match v {
        serde_json::Value::Number(n) => n.as_f64().unwrap_or(0.0),
        serde_json::Value::String(s) => s.trim().trim_end_matches('%').parse().unwrap_or(0.0),
        _ => 0.0,
    })
}

fn de_opt_u32_lenient<'de, D>(d: D) -> Result<Option<u32>, D::Error>
where
    D: Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(d)?;
    Ok(match v {
        serde_json::Value::Number(n) => n.as_u64().map(|n| n as u32),
        serde_json::Value::String(s) => s.trim().parse().ok(),
        _ => None,
    })
}

/// Single torrent from `GET /torrents/info?id=...`
#[derive(Debug, Clone, Deserialize)]
pub struct DeepbridTorrent {
    #[serde(default, deserialize_with = "de_string_or_number")]
    pub id: String,
    #[serde(default)]
    pub filename: String,
    #[serde(default, deserialize_with = "de_f64_lenient")]
    pub progress: f64,
    #[serde(default, deserialize_with = "de_opt_u32_lenient")]
    pub seeders: Option<u32>,
    #[serde(default, deserialize_with = "de_string_or_number")]
    pub speed: String,
    #[serde(default)]
    pub links: Vec<String>,
    #[serde(default)]
    pub status: String,
}

impl DeepbridTorrent {
    pub fn is_ready(&self) -> bool {
        self.status == "downloaded"
    }

    /// Statuses Deepbrid treats as terminal failures.
    pub fn is_failed(&self) -> bool {
        matches!(
            self.status.as_str(),
            "error" | "dead" | "magnet_error" | "virus"
        )
    }
}
