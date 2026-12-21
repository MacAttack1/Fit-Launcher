//! Add installed games to Steam as non-Steam shortcuts.
//!
//! Steam keeps non-Steam games in `userdata/<account>/config/shortcuts.vdf`
//! (binary VDF). We parse it, append an entry if the game isn't already there,
//! write it back (keeping a `.bak`), and drop the game's cover into
//! `config/grid/` so it shows artwork in the library / Big Picture / Game Mode.
//!
//! Steam only reads this file at startup, so a running Steam needs a restart
//! to show new entries.

use serde::Serialize;
use specta::{Type, specta};
use std::fs;
use std::path::{Path, PathBuf};
use tracing::{info, warn};

// ---------------------------------------------------------------- binary VDF

#[derive(Debug, Clone, PartialEq)]
enum Node {
    Map(Vec<(String, Node)>),
    Str(String),
    Int(u32),
    Float(f32),
    U64(u64),
}

const T_MAP: u8 = 0x00;
const T_STR: u8 = 0x01;
const T_INT: u8 = 0x02;
const T_FLOAT: u8 = 0x03;
const T_U64: u8 = 0x07;
const T_END: u8 = 0x08;

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn byte(&mut self) -> Result<u8, String> {
        let b = *self.buf.get(self.pos).ok_or("unexpected end of shortcuts.vdf")?;
        self.pos += 1;
        Ok(b)
    }

    fn take(&mut self, n: usize) -> Result<&[u8], String> {
        let s = self
            .buf
            .get(self.pos..self.pos + n)
            .ok_or("unexpected end of shortcuts.vdf")?;
        self.pos += n;
        Ok(s)
    }

    fn cstr(&mut self) -> Result<String, String> {
        let rest = &self.buf[self.pos..];
        let end = rest
            .iter()
            .position(|&b| b == 0)
            .ok_or("unterminated string in shortcuts.vdf")?;
        let s = String::from_utf8_lossy(&rest[..end]).into_owned();
        self.pos += end + 1;
        Ok(s)
    }

    /// Reads key/value pairs until the map's end marker.
    fn map(&mut self) -> Result<Vec<(String, Node)>, String> {
        let mut out = Vec::new();
        loop {
            let t = self.byte()?;
            if t == T_END {
                return Ok(out);
            }
            let key = self.cstr()?;
            let val = match t {
                T_MAP => Node::Map(self.map()?),
                T_STR => Node::Str(self.cstr()?),
                T_INT => Node::Int(u32::from_le_bytes(self.take(4)?.try_into().unwrap())),
                T_FLOAT => Node::Float(f32::from_le_bytes(self.take(4)?.try_into().unwrap())),
                T_U64 => Node::U64(u64::from_le_bytes(self.take(8)?.try_into().unwrap())),
                other => return Err(format!("unknown VDF field type 0x{other:02x}")),
            };
            out.push((key, val));
        }
    }
}

fn parse_vdf(buf: &[u8]) -> Result<Vec<(String, Node)>, String> {
    let mut r = Reader { buf, pos: 0 };
    let root = r.map()?;
    Ok(root)
}

fn write_map(out: &mut Vec<u8>, map: &[(String, Node)]) {
    for (k, v) in map {
        let t = match v {
            Node::Map(_) => T_MAP,
            Node::Str(_) => T_STR,
            Node::Int(_) => T_INT,
            Node::Float(_) => T_FLOAT,
            Node::U64(_) => T_U64,
        };
        out.push(t);
        out.extend_from_slice(k.as_bytes());
        out.push(0);
        match v {
            Node::Map(m) => write_map(out, m),
            Node::Str(s) => {
                out.extend_from_slice(s.as_bytes());
                out.push(0);
            }
            Node::Int(i) => out.extend_from_slice(&i.to_le_bytes()),
            Node::Float(f) => out.extend_from_slice(&f.to_le_bytes()),
            Node::U64(u) => out.extend_from_slice(&u.to_le_bytes()),
        }
    }
    out.push(T_END);
}

fn serialize_vdf(root: &[(String, Node)]) -> Vec<u8> {
    let mut out = Vec::new();
    write_map(&mut out, root);
    out
}

fn get<'a>(entry: &'a [(String, Node)], key: &str) -> Option<&'a Node> {
    entry
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v)
}

// ---------------------------------------------------------------- shortcut id

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

/// Same id Steam (and Steam ROM Manager) derives for a shortcut; used for
/// the `appid` field and for grid artwork file names.
fn shortcut_appid(exe_quoted: &str, name: &str) -> u32 {
    crc32(format!("{exe_quoted}{name}").as_bytes()) | 0x8000_0000
}

// ---------------------------------------------------------------- Steam paths

fn steam_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();

    #[cfg(windows)]
    {
        // HKCU\Software\Valve\Steam\SteamPath
        if let Ok(out) = std::process::Command::new("reg")
            .args(["query", r"HKCU\Software\Valve\Steam", "/v", "SteamPath"])
            .output()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            if let Some(line) = text.lines().find(|l| l.contains("SteamPath")) {
                if let Some(idx) = line.find("REG_SZ") {
                    let p = line[idx + "REG_SZ".len()..].trim();
                    if !p.is_empty() {
                        roots.push(PathBuf::from(p.replace('/', "\\")));
                    }
                }
            }
        }
        for p in [r"C:\Program Files (x86)\Steam", r"C:\Program Files\Steam"] {
            roots.push(PathBuf::from(p));
        }
    }

    #[cfg(not(windows))]
    if let Some(home) = directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf()) {
        for rel in [
            ".steam/steam",
            ".local/share/Steam",
            ".steam/root",
            ".var/app/com.valvesoftware.Steam/.local/share/Steam",
        ] {
            roots.push(home.join(rel));
        }
    }

    // De-duplicate (symlinks like ~/.steam/steam -> ~/.local/share/Steam)
    let mut seen = Vec::new();
    roots
        .into_iter()
        .filter(|p| p.join("userdata").is_dir())
        .filter(|p| {
            let canon = fs::canonicalize(p).unwrap_or_else(|_| p.clone());
            if seen.contains(&canon) {
                false
            } else {
                seen.push(canon);
                true
            }
        })
        .collect()
}

/// `userdata/<id>/config` folders for every real Steam account on this machine.
fn user_config_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for root in steam_roots() {
        let Ok(entries) = fs::read_dir(root.join("userdata")) else {
            continue;
        };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name == "0" || name == "ac" || !name.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            let cfg = e.path().join("config");
            if cfg.is_dir() {
                dirs.push(cfg);
            }
        }
    }
    dirs
}

/// Run a command on the host system (outside the Flatpak sandbox when in one).
#[cfg(not(windows))]
fn host(program: &str) -> std::process::Command {
    if std::env::var_os("FLATPAK_ID").is_some() {
        let mut c = std::process::Command::new("flatpak-spawn");
        c.args(["--host", program]);
        c
    } else {
        std::process::Command::new(program)
    }
}

#[cfg(not(windows))]
fn host_running(name: &str) -> bool {
    host("pgrep")
        .args(["-x", name])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn steam_is_running() -> bool {
    #[cfg(windows)]
    {
        std::process::Command::new("tasklist")
            .args(["/FI", "IMAGENAME eq steam.exe", "/NH"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_lowercase().contains("steam.exe"))
            .unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        host_running("steam")
    }
}

/// SteamOS Game Mode: Steam is run (and restarted) by the gamescope session.
fn in_game_mode() -> bool {
    #[cfg(windows)]
    {
        false
    }
    #[cfg(not(windows))]
    {
        host_running("gamescope") || host_running("gamescope-session")
    }
}

/// Ask Steam to exit and wait (up to ~45s) until it has.
fn steam_shutdown() -> bool {
    #[cfg(windows)]
    let sent = steam_roots()
        .into_iter()
        .map(|r| r.join("steam.exe"))
        .find(|p| p.is_file())
        .map(|exe| std::process::Command::new(exe).arg("-shutdown").spawn().is_ok())
        .unwrap_or(false);
    #[cfg(not(windows))]
    let sent = host("steam").arg("-shutdown").spawn().is_ok();
    if !sent {
        return false;
    }
    for _ in 0..90 {
        std::thread::sleep(std::time::Duration::from_millis(500));
        if !steam_is_running() {
            // let Steam finish writing its files
            std::thread::sleep(std::time::Duration::from_secs(2));
            return true;
        }
    }
    warn!("Steam didn't exit within 45s");
    false
}

fn steam_start() {
    #[cfg(windows)]
    if let Some(exe) = steam_roots().into_iter().map(|r| r.join("steam.exe")).find(|p| p.is_file()) {
        let _ = std::process::Command::new(exe).spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = host("sh").args(["-c", "setsid steam >/dev/null 2>&1 &"]).status();
    }
}

#[derive(Debug, Serialize, Type)]
pub struct SteamStatus {
    pub running: bool,
    /// SteamOS Game Mode: Steam can't be restarted from here.
    pub game_mode: bool,
}

/// Lets the UI decide whether to offer a Steam restart before adding games.
#[tauri::command]
#[specta]
pub fn steam_status() -> SteamStatus {
    let running = steam_is_running();
    SteamStatus {
        running,
        game_mode: running && in_game_mode(),
    }
}

// ---------------------------------------------------------------- core logic

fn quote(p: &str) -> String {
    format!("\"{}\"", p.trim_matches('"'))
}

fn normalize_exe(p: &str) -> String {
    p.trim().trim_matches('"').replace('\\', "/").to_lowercase()
}

/// Adds the shortcut to one `shortcuts.vdf`. Returns (appid, added?).
fn add_to_file(
    vdf_path: &Path,
    name: &str,
    exe: &str,
    start_dir: &str,
) -> Result<(u32, bool), String> {
    let exe_q = quote(exe);
    let appid = shortcut_appid(&exe_q, name);

    let mut root = if vdf_path.is_file() {
        let bytes = fs::read(vdf_path).map_err(|e| e.to_string())?;
        if bytes.is_empty() { Vec::new() } else { parse_vdf(&bytes)? }
    } else {
        Vec::new()
    };

    if !root.iter().any(|(k, _)| k.eq_ignore_ascii_case("shortcuts")) {
        root.push(("shortcuts".into(), Node::Map(Vec::new())));
    }
    let shortcuts = root
        .iter_mut()
        .find(|(k, _)| k.eq_ignore_ascii_case("shortcuts"))
        .map(|(_, v)| v)
        .unwrap();
    let Node::Map(list) = shortcuts else {
        return Err("shortcuts.vdf has an unexpected layout".into());
    };

    // Already there? Match on the executable, or on the name + same id.
    let wanted = normalize_exe(exe);
    for (_, entry) in list.iter() {
        if let Node::Map(fields) = entry {
            if let Some(Node::Str(e)) = get(fields, "Exe") {
                if normalize_exe(e) == wanted {
                    let id = match get(fields, "appid") {
                        Some(Node::Int(i)) => *i,
                        _ => appid,
                    };
                    return Ok((id, false));
                }
            }
        }
    }

    let next_index = list
        .iter()
        .filter_map(|(k, _)| k.parse::<u32>().ok())
        .max()
        .map_or(0, |m| m + 1);

    let entry = vec![
        ("appid".into(), Node::Int(appid)),
        ("AppName".into(), Node::Str(name.to_string())),
        ("Exe".into(), Node::Str(exe_q)),
        ("StartDir".into(), Node::Str(quote(start_dir))),
        ("icon".into(), Node::Str(exe.trim_matches('"').to_string())),
        ("ShortcutPath".into(), Node::Str(String::new())),
        ("LaunchOptions".into(), Node::Str(String::new())),
        ("IsHidden".into(), Node::Int(0)),
        ("AllowDesktopConfig".into(), Node::Int(1)),
        ("AllowOverlay".into(), Node::Int(1)),
        ("OpenVR".into(), Node::Int(0)),
        ("Devkit".into(), Node::Int(0)),
        ("DevkitGameID".into(), Node::Str(String::new())),
        ("DevkitOverrideAppID".into(), Node::Int(0)),
        ("LastPlayTime".into(), Node::Int(0)),
        ("FlatpakAppID".into(), Node::Str(String::new())),
        (
            "tags".into(),
            Node::Map(vec![("0".into(), Node::Str("Fit Launcher".into()))]),
        ),
    ];
    list.push((next_index.to_string(), Node::Map(entry)));

    if let Some(parent) = vdf_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    if vdf_path.is_file() {
        let _ = fs::copy(vdf_path, vdf_path.with_extension("vdf.bak"));
    }
    // Write to a temp file then rename, so a crash never leaves a half file.
    let tmp = vdf_path.with_extension("vdf.tmp");
    fs::write(&tmp, serialize_vdf(&root)).map_err(|e| e.to_string())?;
    fs::rename(&tmp, vdf_path).map_err(|e| e.to_string())?;
    Ok((appid, true))
}

/// On Linux/SteamOS a Windows .exe needs Proton. Adds a CompatToolMapping
/// entry to Steam's text config.vdf if one isn't already set for this id.
#[cfg(not(windows))]
fn set_proton(config_dir: &Path, appid: u32) {
    // userdata/<id>/config -> <steam root>/config/config.vdf
    let Some(root) = config_dir.parent().and_then(Path::parent).and_then(Path::parent) else {
        return;
    };
    let cfg = root.join("config").join("config.vdf");
    let Ok(text) = fs::read_to_string(&cfg) else {
        return;
    };
    if text.contains(&format!("\"{appid}\"")) {
        return;
    }
    let Some(pos) = text.find("\"CompatToolMapping\"") else {
        warn!("config.vdf has no CompatToolMapping; skipping Proton setup");
        return;
    };
    let Some(brace) = text[pos..].find('{').map(|i| pos + i + 1) else {
        return;
    };
    let entry = format!(
        "\n\t\t\t\t\t\"{appid}\"\n\t\t\t\t\t{{\n\t\t\t\t\t\t\"name\"\t\t\"proton_experimental\"\n\t\t\t\t\t\t\"config\"\t\t\"\"\n\t\t\t\t\t\t\"priority\"\t\t\"250\"\n\t\t\t\t\t}}"
    );
    let mut new_text = text.clone();
    new_text.insert_str(brace, &entry);
    let _ = fs::copy(&cfg, cfg.with_extension("vdf.bak"));
    if let Err(e) = fs::write(&cfg, new_text) {
        warn!("Could not set Proton for shortcut {appid}: {e}");
    }
}

#[derive(Debug, Serialize, Type)]
pub struct SteamShortcutResult {
    /// Number of Steam accounts the game was newly added to.
    pub added: u32,
    /// Number of Steam accounts that already had it.
    pub already_present: u32,
    /// Steam is still running with the old list: it must be restarted before
    /// the game (and its Proton setting) appears.
    pub steam_running: bool,
    /// Steam was restarted to pick the game up.
    pub restarted: bool,
    /// Artwork images saved (cover, hero, logo, header).
    pub artwork: u32,
}

/// Add a game to Steam as a non-Steam shortcut for every Steam account on this
/// machine, with library artwork from the Steam store (cover, banner, logo).
/// On Linux, Windows games are set to run with Proton.
///
/// Steam only reads (and overwrites) its shortcut and Proton settings while it
/// starts and exits, so with `restart_steam` a running Steam is closed first,
/// the files are written, and Steam is started again.
#[tauri::command]
#[specta]
pub async fn steam_add_shortcut(
    name: String,
    exe_path: String,
    start_dir: Option<String>,
    image_url: Option<String>,
    restart_steam: bool,
) -> Result<SteamShortcutResult, String> {
    let exe = exe_path.trim().trim_matches('"').to_string();
    if exe.is_empty() || !Path::new(&exe).is_file() {
        return Err(format!("Game executable not found: {exe}"));
    }
    let start_dir = start_dir
        .filter(|s| !s.trim().is_empty())
        .or_else(|| Path::new(&exe).parent().map(|p| p.to_string_lossy().to_string()))
        .unwrap_or_default();

    let configs = user_config_dirs();
    if configs.is_empty() {
        return Err("Steam isn't installed, or hasn't been signed into yet".into());
    }

    // Download artwork before touching Steam, so it's closed as briefly as possible.
    let art = crate::steam_art::fetch(&name, image_url.as_deref()).await;

    let was_running = steam_is_running();
    let restart = restart_steam && was_running && !in_game_mode();
    let shut_down = restart && tauri::async_runtime::spawn_blocking(steam_shutdown).await.unwrap_or(false);

    let mut result = SteamShortcutResult {
        added: 0,
        already_present: 0,
        steam_running: was_running && !shut_down,
        restarted: shut_down,
        artwork: 0,
    };

    for cfg in configs {
        let vdf = cfg.join("shortcuts.vdf");
        match add_to_file(&vdf, &name, &exe, &start_dir) {
            Ok((appid, added)) => {
                if added {
                    result.added += 1;
                    info!("Added {name:?} to Steam ({}) as {appid}", vdf.display());
                } else {
                    result.already_present += 1;
                }
                #[cfg(not(windows))]
                if exe.to_lowercase().ends_with(".exe") {
                    set_proton(&cfg, appid);
                }
                result.artwork += crate::steam_art::write(&cfg.join("grid"), appid, &art) as u32;
            }
            Err(e) => warn!("Could not update {}: {e}", vdf.display()),
        }
    }

    if shut_down {
        tauri::async_runtime::spawn_blocking(steam_start).await.ok();
    }
    if result.added == 0 && result.already_present == 0 {
        return Err("Could not update Steam's shortcuts file".into());
    }
    Ok(result)
}

/// Every non-Steam shortcut in every Steam account: (grid dir, appid, name).
fn all_shortcuts() -> Vec<(PathBuf, u32, String)> {
    let mut out = vec![];
    for cfg in user_config_dirs() {
        let Ok(bytes) = fs::read(cfg.join("shortcuts.vdf")) else {
            continue;
        };
        let Ok(root) = parse_vdf(&bytes) else {
            continue;
        };
        let Some(Node::Map(list)) = get(&root, "shortcuts") else {
            continue;
        };
        for (_, entry) in list {
            if let Node::Map(fields) = entry
                && let (Some(Node::Int(appid)), Some(Node::Str(name))) =
                    (get(fields, "appid"), get(fields, "AppName"))
            {
                out.push((cfg.join("grid"), *appid, name.clone()));
            }
        }
    }
    out
}

#[derive(Debug, Serialize, Type)]
pub struct SteamArtworkResult {
    /// Non-Steam games that got new artwork.
    pub updated: u32,
    /// Non-Steam games checked.
    pub checked: u32,
    /// Names that had no match on the Steam store.
    pub not_found: Vec<String>,
}

/// Fetch Steam store artwork for every non-Steam game that's missing some,
/// including games added to Steam by hand. Existing artwork is never replaced.
/// Steam shows the new images after it restarts.
#[tauri::command]
#[specta]
pub async fn steam_fetch_artwork() -> Result<SteamArtworkResult, String> {
    let shortcuts = all_shortcuts();
    if shortcuts.is_empty() {
        return Err("No non-Steam games found in Steam".into());
    }
    let mut res = SteamArtworkResult { updated: 0, checked: 0, not_found: vec![] };
    for (grid, appid, name) in shortcuts {
        res.checked += 1;
        if crate::steam_art::Kind::ALL
            .iter()
            .all(|k| crate::steam_art::has_art(&grid, appid, *k))
        {
            continue;
        }
        let art = crate::steam_art::fetch(&name, None).await;
        if art.steam_appid.is_none() {
            res.not_found.push(name);
            continue;
        }
        if crate::steam_art::write(&grid, appid, &art) > 0 {
            res.updated += 1;
        }
    }
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_reference() {
        // Standard CRC-32 check value
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn roundtrip_and_add() {
        let dir = std::env::temp_dir().join(format!("fl-steam-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let vdf = dir.join("shortcuts.vdf");

        let (id, added) = add_to_file(&vdf, "Game A", "/games/a/a.exe", "/games/a").unwrap();
        assert!(added);
        assert!(id & 0x8000_0000 != 0);
        let (_, added_again) = add_to_file(&vdf, "Game A", "\"/games/a/a.exe\"", "/games/a").unwrap();
        assert!(!added_again);
        let (_, added_b) = add_to_file(&vdf, "Game B", "/games/b/b.exe", "/games/b").unwrap();
        assert!(added_b);

        let bytes = fs::read(&vdf).unwrap();
        let root = parse_vdf(&bytes).unwrap();
        assert_eq!(serialize_vdf(&root), bytes);
        let Node::Map(list) = get(&root, "shortcuts").unwrap() else { panic!() };
        assert_eq!(list.len(), 2);
        assert_eq!(list[1].0, "1");
        let Node::Map(b) = &list[1].1 else { panic!() };
        assert_eq!(get(b, "AppName"), Some(&Node::Str("Game B".into())));
        assert_eq!(get(b, "Exe"), Some(&Node::Str("\"/games/b/b.exe\"".into())));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_existing_steam_layout() {
        // shortcuts { "0" { appid, AppName, Exe, tags { } } }
        let mut b = vec![0u8];
        b.extend(b"shortcuts\0");
        b.push(0);
        b.extend(b"0\0");
        b.push(2);
        b.extend(b"appid\0");
        b.extend(&0x8123_4567u32.to_le_bytes());
        b.push(1);
        b.extend(b"AppName\0Existing\0");
        b.push(1);
        b.extend(b"Exe\0\"C:\\x.exe\"\0");
        b.push(0);
        b.extend(b"tags\0");
        b.push(8);
        b.push(8);
        b.push(8);
        b.push(8);
        let root = parse_vdf(&b).unwrap();
        assert_eq!(serialize_vdf(&root), b);
    }

    #[cfg(not(windows))]
    #[test]
    fn sets_proton_mapping_once() {
        let root = std::env::temp_dir().join(format!("fl-steam-proton-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let user_cfg = root.join("userdata/123/config");
        fs::create_dir_all(&user_cfg).unwrap();
        fs::create_dir_all(root.join("config")).unwrap();
        let cfg = root.join("config/config.vdf");
        fs::write(&cfg, "\"InstallConfigStore\"\n{\n\t\"CompatToolMapping\"\n\t{\n\t}\n}\n").unwrap();

        set_proton(&user_cfg, 3_000_000_001);
        set_proton(&user_cfg, 3_000_000_001);
        let text = fs::read_to_string(&cfg).unwrap();
        assert_eq!(text.matches("\"3000000001\"").count(), 1);
        assert!(text.contains("proton_experimental"));
        let _ = fs::remove_dir_all(&root);
    }

    /// Fake running Steam: `steam -shutdown` makes it exit after a second,
    /// `steam` starts it; the log records the order of events.
    #[cfg(not(windows))]
    #[test]
    fn restarts_steam_around_writing_shortcuts() {
        use std::os::unix::fs::PermissionsExt;
        let home = std::env::temp_dir().join(format!("fl-steam-restart-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        let steam = home.join(".local/share/Steam");
        let cfg = steam.join("userdata/12345/config");
        fs::create_dir_all(&cfg).unwrap();
        fs::create_dir_all(steam.join("config")).unwrap();
        fs::write(steam.join("config/config.vdf"), "\"InstallConfigStore\"\n{\n\t\"CompatToolMapping\"\n\t{\n\t}\n}\n").unwrap();
        let game = home.join("Games/hades/Hades.exe");
        fs::create_dir_all(game.parent().unwrap()).unwrap();
        fs::write(&game, b"MZ").unwrap();

        let bin = home.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let (state, log) = (home.join("steam.running"), home.join("events.log"));
        let exec = |name: &str, body: String| {
            let p = bin.join(name);
            fs::write(&p, body).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        };
        exec("pgrep", format!("#!/bin/sh\n[ \"$2\" = steam ] && [ -f {st} ] && exit 0\nexit 1\n", st = state.display()));
        exec("steam", format!(
            "#!/bin/sh\nif [ \"$1\" = -shutdown ]; then printf 'shutdown-requested\\n' >> {log}; (sleep 1; rm -f {st}; printf 'steam-exited vdf=%s\\n' \"$(test -f {vdf} && echo yes || echo no)\" >> {log}) & exit 0; fi\ntouch {st}; printf 'steam-started vdf=%s\\n' \"$(test -f {vdf} && echo yes || echo no)\" >> {log}\n",
            log = log.display(), st = state.display(), vdf = cfg.join("shortcuts.vdf").display()));
        fs::write(&state, "").unwrap();

        let old_path = std::env::var("PATH").unwrap_or_default();
        // SAFETY: test-only; owns HOME/PATH while it runs
        unsafe {
            std::env::set_var("HOME", &home);
            std::env::set_var("PATH", format!("{}:{old_path}", bin.display()));
        }
        assert!(steam_status().running);
        let res = tauri::async_runtime::block_on(steam_add_shortcut(
            "Hades".into(), game.display().to_string(), None, None, true,
        ));
        // `setsid steam ... &` is detached; give it a moment to log
        std::thread::sleep(std::time::Duration::from_millis(800));
        unsafe { std::env::set_var("PATH", old_path) };

        let res = res.expect("add shortcut");
        assert_eq!((res.added, res.restarted, res.steam_running), (1, true, false), "{res:?}");
        let events = fs::read_to_string(&log).unwrap();
        // Steam exits BEFORE shortcuts.vdf exists, and is started AFTER it's written
        assert_eq!(events.lines().collect::<Vec<_>>(), ["shutdown-requested", "steam-exited vdf=no", "steam-started vdf=yes"], "{events}");
        let config = fs::read_to_string(steam.join("config/config.vdf")).unwrap();
        assert!(config.contains("proton_experimental"), "{config}");
        let _ = fs::remove_dir_all(&home);
    }
}

