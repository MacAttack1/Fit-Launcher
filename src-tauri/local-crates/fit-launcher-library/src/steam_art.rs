//! Library artwork for non-Steam shortcuts.
//!
//! Steam never fetches artwork for non-Steam games, so their game page is
//! blank. Repacks are almost always real Steam games, so look the game up on
//! the Steam store and use its own library art: cover (portrait), hero banner
//! and logo (the game page), and the wide header (recent games shelf).
//! Falls back to the repack's cover image for the portrait.

use std::fs;
use std::path::Path;
use tracing::{info, warn};

const UA: &str = "Mozilla/5.0 (X11; Linux x86_64) FitLauncher";
const CDN: &str = "https://shared.akamai.steamstatic.com/store_item_assets/";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// 600x900 cover: `<appid>p`
    Portrait,
    /// game page background: `<appid>_hero`
    Hero,
    /// game page logo: `<appid>_logo`
    Logo,
    /// wide header: `<appid>`
    Header,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Portrait, Kind::Hero, Kind::Logo, Kind::Header];

    fn stem(self, appid: u32) -> String {
        match self {
            Kind::Portrait => format!("{appid}p"),
            Kind::Hero => format!("{appid}_hero"),
            Kind::Logo => format!("{appid}_logo"),
            Kind::Header => format!("{appid}"),
        }
    }

    /// Keys in Steam's asset list, best first.
    fn asset_keys(self) -> &'static [&'static str] {
        match self {
            Kind::Portrait => &["library_capsule_2x", "library_capsule"],
            Kind::Hero => &["library_hero", "library_hero_2x"],
            Kind::Logo => &["library_logo", "library_logo_2x"],
            Kind::Header => &["header", "main_capsule"],
        }
    }

    /// Classic CDN file names (older games; newer ones use hashed names).
    fn legacy_files(self) -> &'static [&'static str] {
        match self {
            Kind::Portrait => &["library_600x900_2x.jpg", "library_600x900.jpg"],
            Kind::Hero => &["library_hero.jpg"],
            Kind::Logo => &["logo.png"],
            Kind::Header => &["header.jpg"],
        }
    }
}

pub struct Image {
    pub bytes: Vec<u8>,
    pub ext: &'static str,
}

#[derive(Default)]
pub struct ArtSet {
    pub steam_appid: Option<u32>,
    pub images: Vec<(Kind, Image)>,
}

fn image_ext(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0xFF, 0xD8, 0xFF, ..] => Some("jpg"),
        [0x89, b'P', b'N', b'G', ..] => Some("png"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("webp"),
        _ => None,
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(UA)
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .unwrap_or_default()
}

/// Download an image, only accepting real JPEG/PNG/WebP data.
async fn get_image(c: &reqwest::Client, url: &str) -> Option<Image> {
    let r = c.get(url).send().await.ok()?;
    if !r.status().is_success() {
        return None;
    }
    let bytes = r.bytes().await.ok()?.to_vec();
    let ext = image_ext(&bytes)?;
    (bytes.len() > 1024).then_some(Image { bytes, ext })
}

/// Lowercase letters and digits only ("ELDEN RING®" -> "eldenring").
pub fn normalize(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Search terms for a repack title, most specific first:
/// "Titanfall 2: Ultimate Edition – v2.0.11.0 + DLC" ->
/// ["Titanfall 2: Ultimate Edition", "Titanfall 2", ...]
pub fn search_terms(title: &str) -> Vec<String> {
    let cut_re = regex::Regex::new(
        r"(?i)(\s+[–—]\s+|\s+-\s+|,\s*v\s?\d|\s+v\d|\s+\+\s+|\s*\(|\s*\[|,\s*build\b|\s+build\s+\d|\s+repack\b)",
    )
    .unwrap();
    let base = cut_re.split(title).next().unwrap_or(title).trim().trim_end_matches(',').trim();
    let edition_re = regex::Regex::new(
        r"(?i)[:\-–]?\s*\b(digital\s+|deluxe\s+|gold\s+|ultimate\s+|complete\s+|definitive\s+|game of the year\s+|goty\s+|premium\s+|collector'?s\s+|enhanced\s+|anniversary\s+|special\s+|standard\s+|legendary\s+|royal\s+)*edition\b",
    )
    .unwrap();
    let no_edition = edition_re.replace_all(base, "").trim().trim_end_matches(':').trim().to_string();

    let mut terms = vec![base.to_string()];
    if !no_edition.is_empty() {
        terms.push(no_edition.clone());
    }
    // exe-style names from hand-added shortcuts: "EldenRing" / "elden_ring"
    let spaced = base.replace(['_', '.'], " ");
    terms.push(spaced);
    if let Some((before, _)) = no_edition.split_once(':') {
        terms.push(before.trim().to_string());
    }
    let mut seen = std::collections::HashSet::new();
    terms.retain(|t| !t.is_empty() && seen.insert(t.to_lowercase()));
    terms
}

/// Does a store result name match what we searched for?
pub fn names_match(query: &str, result: &str) -> bool {
    let (q, r) = (normalize(query), normalize(result));
    if q.is_empty() || r.is_empty() {
        return false;
    }
    if q == r {
        return true;
    }
    // one is the other plus a small suffix (e.g. "titanfall2" / "titanfall2digitaldeluxe")
    let (short, long) = if q.len() <= r.len() { (&q, &r) } else { (&r, &q) };
    if !long.starts_with(short.as_str()) || short.len() * 10 < long.len() * 7 {
        return false;
    }
    // ...but a sequel number is a different game ("hades" vs "hadesii" / "hades2")
    let extra = &long[short.len()..];
    let is_roman = !extra.is_empty() && extra.chars().all(|c| matches!(c, 'i' | 'v' | 'x'));
    let is_number = extra.chars().next().is_some_and(|c| c.is_ascii_digit());
    !(is_roman || is_number)
}

async fn find_steam_appid(c: &reqwest::Client, title: &str) -> Option<u32> {
    #[derive(serde::Deserialize)]
    struct Item {
        #[serde(default, rename = "type")]
        kind: String,
        name: String,
        id: u32,
    }
    #[derive(serde::Deserialize)]
    struct Search {
        #[serde(default)]
        items: Vec<Item>,
    }
    for term in search_terms(title) {
        let res: Search = match c
            .get("https://store.steampowered.com/api/storesearch/")
            .query(&[("term", term.as_str()), ("l", "english"), ("cc", "US")])
            .send()
            .await
        {
            Ok(r) => match r.json().await {
                Ok(s) => s,
                Err(e) => {
                    warn!("steam art: bad search response for {term:?}: {e}");
                    continue;
                }
            },
            Err(e) => {
                warn!("steam art: search failed for {term:?}: {e}");
                return None;
            }
        };
        if let Some(hit) = res
            .items
            .iter()
            .filter(|i| i.kind.is_empty() || i.kind == "app")
            .find(|i| names_match(&term, &i.name))
        {
            info!("steam art: {title:?} -> {} ({})", hit.name, hit.id);
            return Some(hit.id);
        }
    }
    info!("steam art: no Steam store match for {title:?}");
    None
}

/// Exact (possibly hashed) asset URLs from the store's item API.
async fn asset_urls(c: &reqwest::Client, appid: u32) -> Vec<(Kind, String)> {
    let input = serde_json::json!({
        "ids": [{ "appid": appid }],
        "context": { "language": "english", "country_code": "US" },
        "data_request": { "include_assets": true },
    });
    let Ok(r) = c
        .get("https://api.steampowered.com/IStoreBrowseService/GetItems/v1/")
        .query(&[("input_json", input.to_string())])
        .send()
        .await
    else {
        return vec![];
    };
    let Ok(v) = r.json::<serde_json::Value>().await else {
        return vec![];
    };
    let Some(assets) = v.pointer("/response/store_items/0/assets") else {
        return vec![];
    };
    let Some(format) = assets.get("asset_url_format").and_then(|f| f.as_str()) else {
        return vec![];
    };
    let mut out = vec![];
    for kind in Kind::ALL {
        for key in kind.asset_keys() {
            if let Some(file) = assets.get(*key).and_then(|f| f.as_str()) {
                out.push((kind, format!("{CDN}{}", format.replace("{filename}", file))));
            }
        }
    }
    out
}

/// Gather artwork for `title`. `fallback_cover` (the repack's cover image) is
/// used for the portrait when the Steam store has no match.
pub async fn fetch(title: &str, fallback_cover: Option<&str>) -> ArtSet {
    let c = client();
    let mut set = ArtSet::default();

    if let Some(appid) = find_steam_appid(&c, title).await {
        set.steam_appid = Some(appid);
        let mut urls = asset_urls(&c, appid).await;
        for kind in Kind::ALL {
            for file in kind.legacy_files() {
                urls.push((kind, format!("{CDN}steam/apps/{appid}/{file}")));
                urls.push((kind, format!("https://cdn.akamai.steamstatic.com/steam/apps/{appid}/{file}")));
            }
        }
        for kind in Kind::ALL {
            for (_, url) in urls.iter().filter(|(k, _)| *k == kind) {
                if let Some(img) = get_image(&c, url).await {
                    set.images.push((kind, img));
                    break;
                }
            }
        }
    }

    if !set.images.iter().any(|(k, _)| *k == Kind::Portrait)
        && let Some(url) = fallback_cover.filter(|u| !u.is_empty())
        && let Some(img) = get_image(&c, url).await
    {
        set.images.push((Kind::Portrait, img));
    }
    set
}

pub fn has_art(grid_dir: &Path, appid: u32, kind: Kind) -> bool {
    let stem = kind.stem(appid);
    ["png", "jpg", "jpeg", "webp"]
        .iter()
        .any(|ext| grid_dir.join(format!("{stem}.{ext}")).exists())
}

/// Save artwork into a Steam user's `config/grid` folder, never replacing art
/// that's already there (it may be the user's own choice). Returns how many
/// images were written.
pub fn write(grid_dir: &Path, appid: u32, set: &ArtSet) -> usize {
    if set.images.is_empty() || fs::create_dir_all(grid_dir).is_err() {
        return 0;
    }
    let mut written = 0;
    for (kind, img) in &set.images {
        if has_art(grid_dir, appid, *kind) {
            continue;
        }
        let path = grid_dir.join(format!("{}.{}", kind.stem(appid), img.ext));
        match fs::write(&path, &img.bytes) {
            Ok(()) => written += 1,
            Err(e) => warn!("Could not save Steam artwork {}: {e}", path.display()),
        }
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repack_titles_to_search_terms() {
        assert_eq!(
            search_terms("Titanfall 2: Digital Deluxe Edition – v2.0.11.0 + DLC")[..2],
            ["Titanfall 2: Digital Deluxe Edition".to_string(), "Titanfall 2".to_string()]
        );
        assert_eq!(search_terms("ELDEN RING, v1.16 + DLC")[0], "ELDEN RING");
        assert_eq!(search_terms("Hades II (v1.0)")[0], "Hades II");
        assert_eq!(search_terms("The Witcher 3: Wild Hunt – Complete Edition, v4.04")[0], "The Witcher 3: Wild Hunt");
        assert!(search_terms("eldenring").contains(&"eldenring".to_string()));
        assert!(search_terms("Cyberpunk_2077").contains(&"Cyberpunk 2077".to_string()));
    }

    #[test]
    fn store_name_matching() {
        assert!(names_match("ELDEN RING", "ELDEN RING"));
        assert!(names_match("Titanfall 2", "Titanfall® 2"));
        assert!(names_match("eldenring", "ELDEN RING"));
        assert!(!names_match("ELDEN RING", "ELDEN RING NIGHTREIGN"));
        assert!(!names_match("Hades", "Hades II"));
        assert!(!names_match("Doom", "DOOM Eternal"));
        assert!(!names_match("Titanfall", "Titanfall 2"));
        assert!(names_match("Hades II", "Hades II"));
    }

    #[test]
    fn writes_only_missing_art() {
        let d = std::env::temp_dir().join(format!("fl-art-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("123p.png"), b"user's own cover").unwrap();
        let jpg = |n: u8| Image { bytes: [vec![0xFF, 0xD8, 0xFF], vec![n; 2000]].concat(), ext: "jpg" };
        let set = ArtSet {
            steam_appid: Some(1),
            images: vec![(Kind::Portrait, jpg(1)), (Kind::Hero, jpg(2)), (Kind::Logo, jpg(3))],
        };
        assert_eq!(write(&d, 123, &set), 2);
        assert_eq!(fs::read(d.join("123p.png")).unwrap(), b"user's own cover");
        assert!(d.join("123_hero.jpg").exists() && d.join("123_logo.jpg").exists());
        assert!(!d.join("123p.jpg").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn sniffs_image_types() {
        assert_eq!(image_ext(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("jpg"));
        assert_eq!(image_ext(b"\x89PNG\r\n"), Some("png"));
        assert_eq!(image_ext(b"<html>"), None);
    }
}
