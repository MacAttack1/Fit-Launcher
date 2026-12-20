//! Deepbrid API client. Returns unified DebridTypes.
//!
//! API docs: https://www.deepbrid.com/api-docs
//!
//! Deepbrid has no instant-availability (cache) endpoint, so it follows the same
//! flow as Real-Debrid in the UI: add magnet -> poll status -> fetch links once
//! the torrent reaches `downloaded`. Torrent files are exposed only as a list of
//! direct links, so file names / sizes are resolved with a HEAD request per link.

use super::types::*;
use crate::debrid::types::{
    DebridCacheStatus, DebridDirectLink, DebridError, DebridFile, DebridTorrentInfo,
    DebridTorrentStatus,
};
use reqwest::{Client, Method, RequestBuilder, Response};
use serde_json::Value;
use std::time::Duration;
use tracing::{debug, error, instrument, warn};

const BASE_URL: &str = "https://www.deepbrid.com/api/v1";
const HEAD_TIMEOUT: Duration = Duration::from_secs(15);
const HEAD_CONCURRENCY: usize = 8;

#[derive(Clone)]
pub struct DeepbridClient {
    api_key: String,
    client: Client,
}

impl DeepbridClient {
    pub fn new(api_key: String) -> Self {
        Self {
            api_key,
            client: Client::new(),
        }
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.client
            .request(method, format!("{}{}", BASE_URL, path))
            .header("Authorization", format!("Bearer {}", self.api_key))
            .header("Accept", "application/json")
    }

    /// Send a request, map HTTP + body-level errors, and return the JSON body.
    async fn send(&self, req: RequestBuilder) -> Result<Value, DebridError> {
        let response: Response = req
            .send()
            .await
            .map_err(|e| DebridError::NetworkError(e.to_string()))?;

        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        let body: Option<Value> = serde_json::from_str(&text).ok();
        let message = body
            .as_ref()
            .and_then(|b| b.get("message"))
            .and_then(Value::as_str)
            .unwrap_or(&text)
            .to_string();

        match status {
            401 => return Err(DebridError::InvalidApiKey),
            429 => return Err(DebridError::RateLimited),
            403 => {
                return Err(DebridError::ApiError(format!(
                    "Deepbrid refused the request (premium required or account locked): {}",
                    message
                )));
            }
            503 => {
                return Err(DebridError::ApiError(
                    "Deepbrid is in maintenance mode, try again later".to_string(),
                ));
            }
            s if !(200..300).contains(&s) => {
                error!("Deepbrid request failed with status {}: {}", s, text);
                return Err(DebridError::ApiError(format!("Status {}: {}", s, message)));
            }
            _ => {}
        }

        let body = body.ok_or_else(|| {
            DebridError::ApiError(format!("Unexpected response from Deepbrid: {}", text))
        })?;

        // Application-level error code in the body: 0 = success.
        let code = body
            .get("error")
            .and_then(|e| e.as_i64().or_else(|| e.as_str()?.parse().ok()))
            .unwrap_or(0);
        match code {
            0 => Ok(body),
            2 => Err(DebridError::ApiError(
                "A Deepbrid premium account is required for torrents".to_string(),
            )),
            11 => Err(DebridError::RateLimited),
            401 => Err(DebridError::InvalidApiKey),
            _ => Err(DebridError::ApiError(if message.is_empty() {
                format!("Deepbrid error code {}", code)
            } else {
                message
            })),
        }
    }

    async fn get_raw_torrent(&self, torrent_id: &str) -> Result<DeepbridTorrent, DebridError> {
        let body = self
            .send(self.request(Method::GET, "/torrents/info").query(&[("id", torrent_id)]))
            .await?;
        let mut torrent: DeepbridTorrent = serde_json::from_value(body)
            .map_err(|e| DebridError::ApiError(format!("Bad torrent info: {}", e)))?;
        if torrent.id.is_empty() {
            torrent.id = torrent_id.to_string();
        }
        Ok(torrent)
    }

    /// Deepbrid has no cache-check endpoint; the UI never calls this because
    /// `supports_cache_check` is false, but keep a clear error just in case.
    pub async fn check_cache(&self, hash: &str) -> Result<DebridCacheStatus, DebridError> {
        Ok(DebridCacheStatus {
            is_cached: false,
            name: None,
            size: None,
            hash: hash.to_string(),
        })
    }

    #[instrument(skip(self, magnet))]
    pub async fn add_torrent(&self, magnet: &str) -> Result<String, DebridError> {
        debug!("Adding magnet to Deepbrid");
        let body = self
            .send(
                self.request(Method::POST, "/torrents/add")
                    .form(&[("magnet", magnet)]),
            )
            .await?;

        if let Some(id) = extract_id(&body) {
            debug!("Deepbrid torrent added with id {}", id);
            return Ok(id);
        }

        // The docs don't show the add response body; if no id came back, find
        // the torrent in the account list by its magnet display name.
        warn!("Deepbrid add response had no id, falling back to list lookup: {}", body);
        let wanted = magnet_display_name(magnet);
        let list = self
            .send(self.request(Method::GET, "/torrents/info"))
            .await?;
        let mut candidates: Vec<(u64, DeepbridTorrent)> = list
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| {
                let t: DeepbridTorrent = serde_json::from_value(v.clone()).ok()?;
                if t.id.is_empty() {
                    return None;
                }
                Some((k.parse().unwrap_or(0), t))
            })
            .collect();
        candidates.sort_by(|a, b| b.0.cmp(&a.0));

        if let Some(name) = wanted {
            let name = normalize(&name);
            if let Some((_, t)) = candidates
                .iter()
                .find(|(_, t)| normalize(&t.filename) == name)
            {
                return Ok(t.id.clone());
            }
        }

        Err(DebridError::ApiError(
            "Torrent was added to Deepbrid but its id could not be determined".to_string(),
        ))
    }

    #[instrument(skip(self), fields(torrent_id = %torrent_id))]
    pub async fn get_torrent_status(
        &self,
        torrent_id: &str,
    ) -> Result<DebridTorrentStatus, DebridError> {
        let t = self.get_raw_torrent(torrent_id).await?;
        if t.is_failed() {
            return Err(DebridError::ApiError(format!(
                "Deepbrid torrent failed with status '{}'",
                t.status
            )));
        }
        Ok(DebridTorrentStatus {
            id: t.id.clone(),
            is_ready: t.is_ready(),
            progress: t.progress,
            speed: parse_speed(&t.speed),
            seeders: t.seeders,
            name: t.filename.clone(),
            size: 0,
            status: t.status,
        })
    }

    #[instrument(skip(self), fields(torrent_id = %torrent_id))]
    pub async fn get_torrent_info(&self, torrent_id: &str) -> Result<DebridTorrentInfo, DebridError> {
        let t = self.get_raw_torrent(torrent_id).await?;
        if !t.is_ready() {
            return Err(DebridError::ApiError(format!(
                "Torrent status is '{}', expected 'downloaded'",
                t.status
            )));
        }

        let resolved = self.resolve_links(&t.links).await;
        let files: Vec<DebridFile> = resolved
            .into_iter()
            .enumerate()
            .map(|(i, (name, size))| DebridFile {
                id: i.to_string(),
                short_name: name.clone(),
                name,
                size,
            })
            .collect();
        let total = files.iter().map(|f| f.size).sum();

        Ok(DebridTorrentInfo {
            id: t.id,
            name: t.filename,
            size: total,
            hash: String::new(),
            files,
        })
    }

    #[instrument(skip(self, file), fields(torrent_id = %torrent_id))]
    pub async fn get_download_link(
        &self,
        torrent_id: &str,
        file: &DebridFile,
    ) -> Result<DebridDirectLink, DebridError> {
        let mut links = self
            .get_download_links(torrent_id, std::slice::from_ref(file))
            .await?;
        links
            .pop()
            .ok_or_else(|| DebridError::ApiError("No link for that file".to_string()))
    }

    /// Links are re-read from Deepbrid each time since they expire after a few hours.
    #[instrument(skip(self, files), fields(torrent_id = %torrent_id))]
    pub async fn get_download_links(
        &self,
        torrent_id: &str,
        files: &[DebridFile],
    ) -> Result<Vec<DebridDirectLink>, DebridError> {
        let t = self.get_raw_torrent(torrent_id).await?;
        if !t.is_ready() {
            return Err(DebridError::ApiError(format!(
                "Torrent status is '{}', not 'downloaded' - links may not be ready",
                t.status
            )));
        }

        files
            .iter()
            .map(|f| {
                let idx: usize = f.id.parse().map_err(|_| {
                    DebridError::ApiError(format!("Invalid Deepbrid file id: {}", f.id))
                })?;
                let url = t.links.get(idx).ok_or_else(|| {
                    DebridError::ApiError(format!("Deepbrid has no link #{}", idx))
                })?;
                Ok(DebridDirectLink {
                    url: url.clone(),
                    filename: f.short_name.clone(),
                    size: f.size,
                })
            })
            .collect()
    }

    #[instrument(skip(self), fields(torrent_id = %torrent_id))]
    pub async fn delete_torrent(&self, torrent_id: &str) -> Result<(), DebridError> {
        self.send(self.request(Method::DELETE, &format!("/torrents/delete/{}", torrent_id)))
            .await
            .map(|_| ())
    }

    /// HEAD each link (a few at a time) to learn its file name and size.
    async fn resolve_links(&self, links: &[String]) -> Vec<(String, u64)> {
        let mut out = Vec::with_capacity(links.len());
        for chunk in links.chunks(HEAD_CONCURRENCY) {
            let handles: Vec<_> = chunk
                .iter()
                .cloned()
                .map(|url| {
                    let client = self.client.clone();
                    tauri::async_runtime::spawn(async move { head_file_info(&client, &url).await })
                })
                .collect();
            for (h, url) in handles.into_iter().zip(chunk) {
                out.push(
                    h.await
                        .unwrap_or_else(|_| (filename_from_url(url), 0)),
                );
            }
        }
        out
    }
}

async fn head_file_info(client: &Client, url: &str) -> (String, u64) {
    let fallback = filename_from_url(url);
    let resp = match client.head(url).timeout(HEAD_TIMEOUT).send().await {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            warn!("HEAD {} returned {}", url, r.status());
            return (fallback, 0);
        }
        Err(e) => {
            warn!("HEAD {} failed: {}", url, e);
            return (fallback, 0);
        }
    };

    let size = resp
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let name = resp
        .headers()
        .get(reqwest::header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .and_then(filename_from_disposition)
        // after redirects the final URL usually carries the real file name
        .unwrap_or_else(|| {
            let final_name = filename_from_url(resp.url().as_str());
            if final_name.contains('.') { final_name } else { fallback }
        });
    (name, size)
}

fn extract_id(body: &Value) -> Option<String> {
    let as_id = |v: &Value| match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    };
    for key in ["id", "torrent_id", "torrentId"] {
        if let Some(id) = body.get(key).and_then(as_id) {
            return Some(id);
        }
    }
    for nest in ["data", "torrent", "result"] {
        if let Some(inner) = body.get(nest) {
            if let Some(id) = extract_id(inner) {
                return Some(id);
            }
        }
    }
    None
}

fn magnet_display_name(magnet: &str) -> Option<String> {
    magnet
        .split(['?', '&'])
        .find_map(|p| p.strip_prefix("dn="))
        .map(|v| percent_decode(&v.replace('+', " ")))
}

fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn filename_from_url(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let last = path.trim_end_matches('/').rsplit('/').next().unwrap_or("file");
    let name = percent_decode(last);
    if name.is_empty() { "file".to_string() } else { name }
}

fn filename_from_disposition(header: &str) -> Option<String> {
    // Prefer RFC 5987 `filename*=UTF-8''...`
    for part in header.split(';').map(str::trim) {
        if let Some(v) = part.strip_prefix("filename*=") {
            let v = v.trim_matches('"');
            let encoded = v.split("''").nth(1).unwrap_or(v);
            let name = percent_decode(encoded);
            if !name.is_empty() {
                return Some(name);
            }
        }
    }
    for part in header.split(';').map(str::trim) {
        if let Some(v) = part.strip_prefix("filename=") {
            let name = v.trim_matches('"').to_string();
            if !name.is_empty() {
                return Some(name);
            }
        }
    }
    None
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(b) = u8::from_str_radix(hex, 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse speeds like "1.5 MB/s", "512KB/s", "0 B/s" or a bare number into bytes/sec.
fn parse_speed(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(n) = s.parse::<f64>() {
        return Some(n as u64);
    }
    let s = s.trim_end_matches("/s").trim();
    let split = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == ','))
        .unwrap_or(s.len());
    let num: f64 = s[..split].replace(',', ".").trim().parse().ok()?;
    let unit = s[split..].trim().to_ascii_uppercase();
    let mult: f64 = match unit.as_str() {
        "" | "B" => 1.0,
        "KB" | "KIB" | "K" => 1024.0,
        "MB" | "MIB" | "M" => 1024.0 * 1024.0,
        "GB" | "GIB" | "G" => 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((num * mult) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_speed() {
        assert_eq!(parse_speed("1.5 MB/s"), Some(1_572_864));
        assert_eq!(parse_speed("512KB/s"), Some(524_288));
        assert_eq!(parse_speed("0 B/s"), Some(0));
        assert_eq!(parse_speed("2048"), Some(2048));
        assert_eq!(parse_speed(""), None);
    }

    #[test]
    fn parses_disposition() {
        assert_eq!(
            filename_from_disposition("attachment; filename=\"setup-fitgirl-01.bin\""),
            Some("setup-fitgirl-01.bin".into())
        );
        assert_eq!(
            filename_from_disposition("attachment; filename*=UTF-8''My%20Game.part1.rar"),
            Some("My Game.part1.rar".into())
        );
    }

    #[test]
    fn extracts_ids() {
        assert_eq!(extract_id(&serde_json::json!({"error":0,"id":"abc"})), Some("abc".into()));
        assert_eq!(extract_id(&serde_json::json!({"data":{"id":42}})), Some("42".into()));
        assert_eq!(extract_id(&serde_json::json!({"error":0})), None);
    }

    #[test]
    fn magnet_name() {
        let m = "magnet:?xt=urn:btih:ABC&dn=Some+Game+%5BFitGirl%5D&tr=x";
        assert_eq!(magnet_display_name(m), Some("Some Game [FitGirl]".into()));
        assert_eq!(filename_from_url("https://x.y/dl/a%20b.rar?t=1"), "a b.rar");
    }
}
