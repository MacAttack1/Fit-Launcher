//! Linux / SteamOS: run a FitGirl (Inno Setup) installer through Steam's Proton.
//!
//! This automates what works by hand on SteamOS (add setup.exe to Steam, run it
//! with Proton, then add the game exe): the installer runs silently in its own
//! Proton prefix, straight into the install folder, then the normal success path
//! adds the game's exe to Steam with Proton.
//!
//! Inside the Flatpak the installer runs on the host (via `flatpak-spawn --host`),
//! where Steam, Proton and the Steam Linux Runtime live.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tracing::{info, warn};

use crate::install_log::{dir_size, human_size, tail};

/// Only one installer at a time (they share a Proton prefix and are heavy).
pub static INSTALL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn in_flatpak() -> bool {
    std::env::var_os("FLATPAK_ID").is_some()
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// Steam install roots on this machine (deduplicated).
pub fn steam_roots() -> Vec<PathBuf> {
    let h = home();
    let mut seen = Vec::new();
    [
        ".local/share/Steam",
        ".steam/steam",
        ".steam/root",
        ".var/app/com.valvesoftware.Steam/.local/share/Steam",
    ]
    .iter()
    .map(|r| h.join(r))
    .filter(|p| p.join("steamapps").is_dir())
    .filter(|p| {
        let c = std::fs::canonicalize(p).unwrap_or_else(|_| p.clone());
        if seen.contains(&c) {
            false
        } else {
            seen.push(c);
            true
        }
    })
    .collect()
}

/// Every Steam library folder (internal storage, SD card, extra drives).
fn library_folders(root: &Path) -> Vec<PathBuf> {
    let mut libs = vec![root.to_path_buf()];
    let vdf = root.join("steamapps/libraryfolders.vdf");
    if let Ok(text) = std::fs::read_to_string(vdf) {
        for line in text.lines() {
            let mut parts = line.split('"').filter(|s| !s.trim().is_empty());
            if parts.next() == Some("path")
                && let Some(p) = parts.next()
            {
                let p = PathBuf::from(p.replace("\\\\", "\\"));
                if p.join("steamapps").is_dir() && !libs.contains(&p) {
                    libs.push(p);
                }
            }
        }
    }
    libs
}

pub struct ProtonSetup {
    pub steam_root: PathBuf,
    pub proton_dir: PathBuf,
    /// SteamLinuxRuntime_sniper/_v2-entry-point, which Proton 8+ runs inside.
    pub runtime_entry: Option<PathBuf>,
}

/// Rank: Proton Experimental first, then the highest numbered Proton, then GE.
fn proton_rank(name: &str) -> (u8, Vec<u32>) {
    let nums: Vec<u32> = name
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|s| s.parse().ok())
        .collect();
    if name == "Proton - Experimental" {
        (3, nums)
    } else if name.starts_with("Proton ") && !name.contains("Hotfix") {
        (2, nums)
    } else {
        (1, nums)
    }
}

/// Value of `"key" "value"` lines in a Valve text file (first match).
fn vdf_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let mut parts = line.split('"').filter(|s| !s.trim().is_empty());
        (parts.next() == Some(key)).then(|| parts.next().map(str::to_string)).flatten()
    })
}

/// The Steam Linux Runtime this Proton runs inside, found the way Steam does
/// it: Proton's toolmanifest.vdf names the runtime's app id, whose
/// appmanifest gives its folder. Falls back to any SteamLinuxRuntime folder.
fn find_runtime(proton_dir: &Path, libs: &[PathBuf]) -> Option<PathBuf> {
    let manifest = std::fs::read_to_string(proton_dir.join("toolmanifest.vdf")).unwrap_or_default();
    if let Some(appid) = vdf_value(&manifest, "require_tool_appid") {
        for lib in libs {
            let acf = lib.join(format!("steamapps/appmanifest_{appid}.acf"));
            let Ok(text) = std::fs::read_to_string(&acf) else { continue };
            if let Some(dir) = vdf_value(&text, "installdir") {
                let entry = lib.join("steamapps/common").join(dir).join("_v2-entry-point");
                if entry.is_file() {
                    return Some(entry);
                }
            }
        }
        warn!(
            "proton: {} needs the Steam Linux Runtime (app {appid}), which isn't installed",
            proton_dir.display()
        );
    }
    // Fallback: by folder name, sniper first.
    let mut found: Vec<PathBuf> = libs
        .iter()
        .filter_map(|lib| std::fs::read_dir(lib.join("steamapps/common")).ok())
        .flat_map(|rd| rd.flatten().map(|e| e.path()))
        .filter(|p| {
            p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("SteamLinuxRuntime"))
                && p.join("_v2-entry-point").is_file()
        })
        .collect();
    found.sort_by_key(|p| !p.to_string_lossy().ends_with("_sniper"));
    found.into_iter().next().map(|p| p.join("_v2-entry-point"))
}

pub fn find_proton() -> Option<ProtonSetup> {
    for root in steam_roots() {
        let mut candidates: Vec<(String, PathBuf)> = Vec::new();
        let libs = library_folders(&root);
        for lib in &libs {
            let common = lib.join("steamapps/common");
            if let Ok(entries) = std::fs::read_dir(&common) {
                for e in entries.flatten() {
                    let name = e.file_name().to_string_lossy().to_string();
                    if name.starts_with("Proton") && e.path().join("proton").is_file() {
                        candidates.push((name, e.path()));
                    }
                }
            }
        }
        if let Ok(entries) = std::fs::read_dir(root.join("compatibilitytools.d")) {
            for e in entries.flatten() {
                if e.path().join("proton").is_file() {
                    candidates.push((e.file_name().to_string_lossy().to_string(), e.path()));
                }
            }
        }
        candidates.sort_by(|a, b| proton_rank(&b.0).cmp(&proton_rank(&a.0)));
        if let Some((name, dir)) = candidates.into_iter().next() {
            let runtime_entry = find_runtime(&dir, &libs);
            info!(
                "proton: using {name} at {}, runtime: {:?}",
                dir.display(),
                runtime_entry
            );
            return Some(ProtonSetup {
                steam_root: root,
                proton_dir: dir,
                runtime_entry,
            });
        }
    }
    None
}

/// Linux path -> the same file as Wine/Proton sees it (Z: is the root filesystem).
pub fn wine_path(p: &Path) -> String {
    format!("Z:{}", p.to_string_lossy().replace('/', "\\"))
}

/// Prefix the installers run in (shared, like a single "setup.exe" shortcut in Steam).
fn installer_prefix() -> PathBuf {
    home().join(".local/share/fit-launcher/proton-installer")
}

fn silent_args(install_dir: &Path, setup_log: &Path) -> Vec<String> {
    vec![
        "/VERYSILENT".into(),
        "/SP-".into(),
        "/SUPPRESSMSGBOXES".into(),
        "/NORESTART".into(),
        "/NOCANCEL".into(),
        format!("/DIR={}", wine_path(install_dir)),
        format!("/LOG={}", wine_path(setup_log)),
    ]
}

/// The installer's own (Inno Setup) log, next to ours: `<slug>-setup.log`.
fn setup_log_for(log: &Path) -> PathBuf {
    let stem = log.file_stem().unwrap_or_default().to_string_lossy();
    log.with_file_name(format!("{stem}-setup.log"))
}

/// Append a timestamped line to the install log.
fn note(log: &Path, msg: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let (h, m, sec) = ((now / 3600) % 24, (now / 60) % 60, now % 60);
        let _ = writeln!(f, "[{h:02}:{m:02}:{sec:02} UTC] {msg}");
    }
}

fn fmt_elapsed(t: Duration) -> String {
    let s = t.as_secs();
    format!("{}m {:02}s", s / 60, s % 60)
}

/// The full host command for running `setup` through Proton.
fn build_command(
    px: &ProtonSetup,
    setup: &Path,
    args: &[String],
    install_dir: &Path,
    log: &Path,
) -> Result<Command, String> {
    let prefix = installer_prefix();
    let setup_dir = setup.parent().unwrap_or(Path::new("/"));
    let mounts = format!(
        "{}:{}:{}",
        setup_dir.display(),
        install_dir.parent().unwrap_or(install_dir).display(),
        log.parent().unwrap_or(log).display()
    );
    let env: Vec<(String, String)> = vec![
        ("STEAM_COMPAT_DATA_PATH".into(), prefix.display().to_string()),
        ("STEAM_COMPAT_CLIENT_INSTALL_PATH".into(), px.steam_root.display().to_string()),
        ("STEAM_COMPAT_INSTALL_PATH".into(), setup_dir.display().to_string()),
        // let the runtime container see download + install folders (incl. SD card)
        ("STEAM_COMPAT_MOUNTS".into(), mounts),
        ("SteamAppId".into(), "0".into()),
        ("SteamGameId".into(), "0".into()),
        // Wine errors only: enough to see why an installer died, without the
        // gigabytes PROTON_LOG would write for a big game
        ("WINEDEBUG".into(), "-all,err+all".into()),
    ];

    let mut program: Vec<String> = Vec::new();
    if let Some(entry) = &px.runtime_entry {
        program.extend([
            entry.display().to_string(),
            "--verb=waitforexitandrun".into(),
            "--".into(),
        ]);
    }
    program.extend([
        px.proton_dir.join("proton").display().to_string(),
        "waitforexitandrun".into(),
        setup.display().to_string(),
    ]);
    program.extend(args.iter().cloned());

    let mut cmd = if in_flatpak() {
        let mut c = Command::new("flatpak-spawn");
        c.arg("--host").arg(format!("--directory={}", setup_dir.display()));
        for (k, v) in &env {
            c.arg(format!("--env={k}={v}"));
        }
        c.args(&program);
        c
    } else {
        let mut c = Command::new(&program[0]);
        c.args(&program[1..]).current_dir(setup_dir).envs(env);
        c
    };
    // Everything Proton/Wine prints goes straight into the install log, so it
    // can be read while the installer runs.
    let out = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .map_err(|e| format!("Couldn't open install log {}: {e}", log.display()))?;
    let err = out.try_clone().map_err(|e| e.to_string())?;
    cmd.stdin(Stdio::null()).stdout(Stdio::from(out)).stderr(Stdio::from(err));
    Ok(cmd)
}

/// Stop the installer's Wine processes (used on cancel).
fn kill_prefix(px: &ProtonSetup) {
    let pfx = installer_prefix().join("pfx");
    for bin in ["files/bin/wineserver", "dist/bin/wineserver"] {
        let ws = px.proton_dir.join(bin);
        if !ws.is_file() {
            continue;
        }
        let status = if in_flatpak() {
            Command::new("flatpak-spawn")
                .arg("--host")
                .arg(format!("--env=WINEPREFIX={}", pfx.display()))
                .arg(&ws)
                .arg("-k")
                .status()
        } else {
            Command::new(&ws).arg("-k").env("WINEPREFIX", &pfx).status()
        };
        info!("proton: wineserver -k -> {status:?}");
        return;
    }
}

/// Stop any installer still running in our Proton prefix, e.g. one left
/// behind when the app was closed or updated mid-install.
pub fn stop_leftovers() {
    if let Some(px) = find_proton() {
        kill_prefix(&px);
    }
}

pub fn dir_has_exe(dir: &Path) -> bool {
    fn walk(d: &Path, depth: u32) -> bool {
        if depth > 3 {
            return false;
        }
        let Ok(entries) = std::fs::read_dir(d) else {
            return false;
        };
        entries.flatten().any(|e| {
            let p = e.path();
            if p.is_dir() {
                walk(&p, depth + 1)
            } else {
                let n = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
                n.ends_with(".exe") && !n.starts_with("unins")
            }
        })
    }
    walk(dir, 0)
}

/// What `install` reports while an installer runs.
pub struct Progress<'a> {
    pub phase: &'a str,
    pub elapsed: Duration,
    /// Size of the install folder so far.
    pub unpacked: u64,
    /// How long the install folder has not grown (only when it is a while).
    pub idle: Option<Duration>,
}

/// When to decide a silent installer is stuck.
#[derive(Clone, Copy)]
pub struct Watchdog {
    /// How often folder sizes are measured.
    pub measure_every: Duration,
    /// No new data for this long: stuck.
    pub stall_after: Duration,
    /// No new data for this long while Wine reports a stuck lock: stuck.
    pub deadlock_after: Duration,
}

impl Default for Watchdog {
    fn default() -> Self {
        Self {
            measure_every: Duration::from_secs(10),
            stall_after: Duration::from_secs(25 * 60),
            deadlock_after: Duration::from_secs(5 * 60),
        }
    }
}

enum PassEnd {
    Exited(i32),
    /// Killed by the watchdog: no progress.
    Stalled,
}

/// Wine prints this every minute while a thread waits on a lock that will
/// never be released (seen with FitGirl unpackers hanging under Proton).
const WINE_DEADLOCK: &str = "RtlpWaitForCriticalSection";

/// Where the installer may unpack before moving files into the game folder.
fn installer_temp() -> PathBuf {
    installer_prefix().join("pfx/drive_c/users/steamuser/AppData/Local/Temp")
}

/// Run one installer pass and wait.
fn run_pass(
    px: &ProtonSetup,
    setup: &Path,
    args: &[String],
    install_dir: &Path,
    log: &Path,
    phase: &str,
    watchdog: Option<&Watchdog>,
    cancel: &tokio_util::sync::CancellationToken,
    tick: &mut dyn FnMut(&Progress),
) -> Result<PassEnd, String> {
    let mut cmd = build_command(px, setup, args, install_dir, log)?;
    info!("proton: running {cmd:?}");
    note(log, &format!("{phase}: running {cmd:?}"));
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Couldn't start Proton: {e}"))?;

    let started = Instant::now();
    let mut last_measure: Option<Instant> = None;
    let mut last_note = Instant::now();
    let measure_every = watchdog.map_or(Duration::from_secs(10), |w| w.measure_every);
    let (mut size, mut grew_at, mut activity) = (0u64, Instant::now(), 0u64);
    let status = loop {
        if cancel.is_cancelled() {
            let _ = child.kill();
            kill_prefix(px);
            let _ = child.wait();
            note(log, "Cancelled; installer stopped.");
            return Err("Installation was cancelled".into());
        }
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {}
            Err(e) => return Err(format!("Lost track of the installer: {e}")),
        }
        std::thread::sleep(Duration::from_millis(500));

        // Walking a big game folder isn't free: measure every 10s.
        let mut measured = false;
        if last_measure.is_none_or(|t| t.elapsed() >= measure_every) {
            last_measure = Some(Instant::now());
            measured = true;
            size = dir_size(install_dir);
            // unpacking into the installer's temp folder counts as progress too
            let now = size.wrapping_add(dir_size(&installer_temp()));
            if now != activity {
                activity = now;
                grew_at = Instant::now();
            }
        }
        let idle = grew_at.elapsed();

        if let (Some(w), true) = (watchdog, measured) {
            let deadlocked = idle >= w.deadlock_after
                && tail(log, 6).is_some_and(|t| t.contains(WINE_DEADLOCK));
            if deadlocked || idle >= w.stall_after {
                note(log, &format!(
                    "{phase}: stuck: no new data for {}{}. Stopping the installer.",
                    fmt_elapsed(idle),
                    if deadlocked { " and Wine reports a deadlock" } else { "" }
                ));
                warn!("proton: installer stalled ({}), killing it", fmt_elapsed(idle));
                let _ = child.kill();
                kill_prefix(px);
                let _ = child.wait();
                return Ok(PassEnd::Stalled);
            }
        }
        if last_note.elapsed() >= Duration::from_secs(30) {
            last_note = Instant::now();
            note(log, &format!(
                "{phase}: {} in game folder after {}{}",
                human_size(size),
                fmt_elapsed(started.elapsed()),
                if idle >= Duration::from_secs(120) {
                    format!(" (no new data for {})", fmt_elapsed(idle))
                } else {
                    String::new()
                }
            ));
        }
        tick(&Progress {
            phase,
            elapsed: started.elapsed(),
            unpacked: size,
            idle: (idle >= Duration::from_secs(300)).then_some(idle),
        });
    };
    let code = status.code().unwrap_or(-1);
    let size = dir_size(install_dir);
    note(log, &format!(
        "{phase}: installer exited with code {code} after {}; {} in game folder",
        fmt_elapsed(started.elapsed()),
        human_size(size)
    ));
    if code != 0 {
        warn!(
            "proton: installer exited {code}; last output:\n{}",
            tail(log, 30).unwrap_or_default()
        );
    }
    Ok(PassEnd::Exited(code))
}

/// Install `setup` into `install_dir` with Proton: silently first; if that
/// doesn't produce a game, once more with the installer's window shown
/// (folder already filled in) so it can be finished by hand.
///
/// Progress goes to `log` (plus the installer's own `<log stem>-setup.log`).
pub fn install(
    setup: &Path,
    install_dir: &Path,
    log: &Path,
    cancel: &tokio_util::sync::CancellationToken,
    tick: &mut dyn FnMut(&Progress),
) -> Result<(), String> {
    install_with(setup, install_dir, log, &Watchdog::default(), cancel, tick)
}

pub fn install_with(
    setup: &Path,
    install_dir: &Path,
    log: &Path,
    watchdog: &Watchdog,
    cancel: &tokio_util::sync::CancellationToken,
    tick: &mut dyn FnMut(&Progress),
) -> Result<(), String> {
    let px = find_proton().ok_or(
        "Proton isn't installed. In Steam, install \"Proton Experimental\" \
         (Library > Tools), then retry the install.",
    )?;
    std::fs::create_dir_all(installer_prefix()).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(install_dir).map_err(|e| e.to_string())?;
    if let Some(dir) = log.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    // An installer from an earlier session may still hold the prefix.
    kill_prefix(&px);
    // fresh log per install attempt
    let setup_log = setup_log_for(log);
    let _ = std::fs::remove_file(log);
    let _ = std::fs::remove_file(&setup_log);
    note(log, &format!("Installer: {}", setup.display()));
    note(log, &format!("Installing to: {}", install_dir.display()));
    note(log, &format!("Proton: {}", px.proton_dir.display()));
    note(log, &match &px.runtime_entry {
        Some(r) => format!("Steam Linux Runtime: {}", r.display()),
        None => "Steam Linux Runtime: not found (running Proton without it). \
                 If installs hang, install \"Steam Linux Runtime 3.0 (sniper)\" in Steam > Library > Tools."
            .to_string(),
    });
    note(log, &format!("Installer's own log: {}", setup_log.display()));

    let silent = run_pass(
        &px,
        setup,
        &silent_args(install_dir, &setup_log),
        install_dir,
        log,
        "Installing with Proton",
        Some(watchdog),
        cancel,
        tick,
    )?;
    match silent {
        PassEnd::Exited(0) if dir_has_exe(install_dir) => {
            note(log, "Done: game installed.");
            return Ok(());
        }
        PassEnd::Exited(code) => {
            warn!("proton: silent install gave exit {code}, game present: {}", dir_has_exe(install_dir));
            note(log, &format!(
                "Silent install didn't produce a game (exit code {code}). Showing the installer window."
            ));
        }
        PassEnd::Stalled => note(
            log,
            "Silent install got stuck. Showing the installer window instead; if the \
             installer offers \"Limit installer to 2 GB of RAM usage\", tick it.",
        ),
    }

    // Show the installer so it can be completed by hand, folder preset.
    let interactive = vec![
        "/SP-".to_string(),
        format!("/DIR={}", wine_path(install_dir)),
        format!("/LOG={}", wine_path(&setup_log)),
    ];
    // No watchdog here: the window may be waiting on the player.
    let code = match run_pass(
        &px,
        setup,
        &interactive,
        install_dir,
        log,
        "Finish the installer window to continue",
        None,
        cancel,
        tick,
    )? {
        PassEnd::Exited(c) => c,
        PassEnd::Stalled => -1,
    };
    if dir_has_exe(install_dir) {
        note(log, "Done: game installed.");
        Ok(())
    } else {
        let msg = format!(
            "The installer finished (exit code {code}) but no game was found in {}. \
             Details are in the install log.",
            install_dir.display()
        );
        note(log, &msg);
        Err(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wine_paths() {
        assert_eq!(wine_path(Path::new("/home/deck/Games/elden-ring")), "Z:\\home\\deck\\Games\\elden-ring");
        assert_eq!(wine_path(Path::new("/run/media/mmcblk0p1/Games/x")), "Z:\\run\\media\\mmcblk0p1\\Games\\x");
    }

    #[test]
    fn proton_preference() {
        let mut names = vec!["GE-Proton9-20", "Proton 9.0 (Beta)", "Proton - Experimental", "Proton 10.0", "Proton Hotfix"];
        names.sort_by(|a, b| proton_rank(b).cmp(&proton_rank(a)));
        assert_eq!(names[0], "Proton - Experimental");
        assert_eq!(names[1], "Proton 10.0");
    }

    #[test]
    fn finds_proton_in_fake_steam() {
        let home = std::env::temp_dir().join(format!("fl-proton-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let sd = home.join("sdcard");
        let steam = home.join(".local/share/Steam");
        for d in [
            steam.join("steamapps/common/Proton 9.0 (Beta)"),
            sd.join("steamapps/common/Proton - Experimental"),
            steam.join("steamapps/common/SteamLinuxRuntime_sniper"),
        ] {
            std::fs::create_dir_all(&d).unwrap();
        }
        std::fs::write(steam.join("steamapps/common/Proton 9.0 (Beta)/proton"), "").unwrap();
        std::fs::write(sd.join("steamapps/common/Proton - Experimental/proton"), "").unwrap();
        std::fs::write(steam.join("steamapps/common/SteamLinuxRuntime_sniper/_v2-entry-point"), "").unwrap();
        std::fs::write(
            steam.join("steamapps/libraryfolders.vdf"),
            format!("\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n}}\n", steam.display(), sd.display()),
        )
        .unwrap();
        // SAFETY: test-only, single-threaded use of HOME
        unsafe { std::env::set_var("HOME", &home) };
        let px = find_proton().expect("proton");
        assert!(px.proton_dir.ends_with("Proton - Experimental"), "{:?}", px.proton_dir);
        assert!(px.runtime_entry.is_some());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn finds_runtime_from_toolmanifest() {
        let home = std::env::temp_dir().join(format!("fl-rt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let steam = home.join("Steam");
        let sd = home.join("sd");
        let proton = steam.join("steamapps/common/Proton - Experimental");
        std::fs::create_dir_all(&proton).unwrap();
        std::fs::write(
            proton.join("toolmanifest.vdf"),
            "\"manifest\"\n{\n  \"version\" \"2\"\n  \"commandline\" \"/proton %verb%\"\n  \"require_tool_appid\" \"1628350\"\n}\n",
        )
        .unwrap();
        let libs = vec![steam.clone(), sd.clone()];
        // not installed anywhere -> none
        assert_eq!(find_runtime(&proton, &libs), None);
        // installed on the SD card under its appmanifest's installdir
        let rt = sd.join("steamapps/common/SteamLinuxRuntime_sniper");
        std::fs::create_dir_all(&rt).unwrap();
        std::fs::write(rt.join("_v2-entry-point"), "").unwrap();
        std::fs::write(
            sd.join("steamapps/appmanifest_1628350.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\t\"1628350\"\n\t\"installdir\"\t\t\"SteamLinuxRuntime_sniper\"\n}\n",
        )
        .unwrap();
        assert_eq!(find_runtime(&proton, &libs), Some(rt.join("_v2-entry-point")));
        // no manifest info: fall back to folder name
        std::fs::remove_file(sd.join("steamapps/appmanifest_1628350.acf")).unwrap();
        assert_eq!(find_runtime(&proton, &libs), Some(rt.join("_v2-entry-point")));
        let _ = std::fs::remove_dir_all(&home);
    }

    /// End-to-end against a fake Steam: fake Proton + runtime scripts that act
    /// like the real ones (run "setup.exe", which "installs" into /DIR=).
    /// MODE in the setup file controls the fake installer's behavior.
    #[test]
    fn installs_through_fake_proton() {
        use std::os::unix::fs::PermissionsExt;
        let home = std::env::temp_dir().join(format!("fl-proton-e2e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let steam = home.join(".local/share/Steam");
        let proton_dir = steam.join("steamapps/common/Proton - Experimental");
        let sniper = steam.join("steamapps/common/SteamLinuxRuntime_sniper");
        std::fs::create_dir_all(&proton_dir).unwrap();
        std::fs::create_dir_all(&sniper).unwrap();
        let log = home.join("calls.log");
        let exec = |p: &Path, body: String| {
            std::fs::write(p, body).unwrap();
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        // runtime entry: drop options up to "--", run the rest
        exec(&sniper.join("_v2-entry-point"), format!(
            "#!/bin/sh\nprintf 'runtime %s\\n' \"$*\" >> {log}\nwhile [ \"$1\" != \"--\" ]; do shift; done; shift\nexec \"$@\"\n",
            log = log.display()));
        // proton: "waitforexitandrun setup.exe args" -> run the fake setup with args
        exec(&proton_dir.join("proton"), format!(
            "#!/bin/sh\nprintf 'proton %s | PFX=%s CLIENT=%s MOUNTS=%s\\n' \"$*\" \"$STEAM_COMPAT_DATA_PATH\" \"$STEAM_COMPAT_CLIENT_INSTALL_PATH\" \"$STEAM_COMPAT_MOUNTS\" >> {log}\nshift\nsetup=$1; shift\nexec sh \"$setup\" \"$@\"\n",
            log = log.display()));
        std::fs::create_dir_all(proton_dir.join("files/bin")).unwrap();
        exec(&proton_dir.join("files/bin/wineserver"), format!("#!/bin/sh\necho \"wineserver $* WINEPREFIX=$WINEPREFIX\" >> {}\n", log.display()));

        // fake FitGirl setup.exe (a shell script): honours /DIR=Z:\..., /VERYSILENT
        let dl = home.join("Downloads/Game");
        std::fs::create_dir_all(&dl).unwrap();
        let setup = dl.join("setup.exe");
        let make_setup = |mode: &str| exec(&setup, format!(r#"#!/bin/sh
MODE={mode}
silent=0; dir=""
for a in "$@"; do
  case "$a" in
    /VERYSILENT) silent=1 ;;
    /DIR=*) dir=$(printf '%s' "${{a#/DIR=Z:}}" | tr '\\' '/') ;;
    /LOG=*) slog=$(printf '%s' "${{a#/LOG=Z:}}" | tr '\\' '/') ;;
  esac
done
printf 'setup silent=%s dir=%s\n' "$silent" "$dir" >> {log}
[ -n "$slog" ] && printf 'Inno log: extracting files\n' > "$slog"
echo "wine err:module:something on stderr" >&2
echo "installer stdout line"
if [ "$MODE" = hang ]; then sleep 30; fi
if [ $silent = 1 ] && [ "$MODE" = deadlock ]; then
  mkdir -p "$dir" && echo part > "$dir/data.bin"
  while :; do echo '0198:err:sync:RtlpWaitForCriticalSection section 00150078 wait timed out' >&2; sleep 0.2; done
fi
if [ $silent = 1 ] && [ "$MODE" = quiet_hang ]; then
  mkdir -p "$dir" && echo part > "$dir/data.bin"; while :; do sleep 0.2; done
fi
if [ "$MODE" = silent_noop ] && [ $silent = 1 ]; then exit 0; fi
if [ "$MODE" = fail ]; then exit 5; fi
mkdir -p "$dir/bin" && echo game > "$dir/bin/Game.exe" && echo u > "$dir/unins000.exe"
exit 0
"#, log = log.display()));

        // SAFETY: test-only; this test owns HOME / PATH for its duration
        unsafe { std::env::set_var("HOME", &home) };
        let cancel = tokio_util::sync::CancellationToken::new();
        let phases = std::cell::RefCell::new(Vec::<String>::new());
        let mut tick = |p: &Progress| {
            let mut ph = phases.borrow_mut();
            if ph.last().map(String::as_str) != Some(p.phase) {
                ph.push(p.phase.to_string())
            }
        };
        let ilog = home.join("logs/installs/game.log");

        // 1. silent install works first time
        make_setup("ok");
        let target = home.join("Games/elden-ring");
        install(&setup, &target, &ilog, &cancel, &mut tick).expect("silent install");
        assert!(target.join("bin/Game.exe").is_file());
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(calls.contains("runtime --verb=waitforexitandrun --"), "{calls}");
        assert!(calls.contains(&format!("setup silent=1 dir={}", target.display())), "{calls}");
        assert!(calls.contains(&format!("PFX={}", home.join(".local/share/fit-launcher/proton-installer").display())), "{calls}");
        assert!(calls.contains(&format!("CLIENT={}", steam.display())), "{calls}");
        assert!(calls.contains(&format!("MOUNTS={}:{}", dl.display(), home.join("Games").display())), "{calls}");
        // live logs: Proton/Wine output + our notes in the game's log, Inno's own log beside it
        let text = std::fs::read_to_string(&ilog).unwrap();
        for want in ["Installing to:", "installer stdout line", "on stderr", "exited with code 0", "Done: game installed."] {
            assert!(text.contains(want), "missing {want:?} in:\n{text}");
        }
        let slog = home.join("logs/installs/game-setup.log");
        assert_eq!(std::fs::read_to_string(&slog).unwrap(), "Inno log: extracting files\n");
        let read = crate::install_log::tail(&ilog, 200).unwrap();
        assert!(read.contains("installer stdout line"));

        // 2. silent run installs nothing -> installer window shown, then succeeds
        std::fs::remove_file(&log).unwrap();
        make_setup("silent_noop");
        let target2 = home.join("Games/hades");
        install(&setup, &target2, &ilog, &cancel, &mut tick).expect("interactive fallback");
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(calls.contains("setup silent=1") && calls.contains("setup silent=0"), "{calls}");
        assert!(phases.borrow().iter().any(|p| p.contains("Finish the installer window")), "{phases:?}");

        // 3. installer fails both times -> clear error, nothing claimed installed
        make_setup("fail");
        let e = install(&setup, &home.join("Games/broken"), &ilog, &cancel, &mut tick).unwrap_err();
        assert!(e.contains("no game was found"), "{e}");
        let text = std::fs::read_to_string(&ilog).unwrap();
        assert!(text.contains("Showing the installer window") && text.contains("exited with code 5"), "{text}");
        assert!(!text.contains("hades"), "log starts fresh per install:\n{text}");

        // 4. cancel while running -> stops and kills the prefix's wineserver
        make_setup("hang");
        let c2 = tokio_util::sync::CancellationToken::new();
        let c3 = c2.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            c3.cancel();
        });
        let started = std::time::Instant::now();
        let e = install(&setup, &home.join("Games/slow"), &ilog, &c2, &mut |_| {}).unwrap_err();
        assert!(e.contains("cancelled") && started.elapsed() < Duration::from_secs(10), "{e}");
        assert!(std::fs::read_to_string(&log).unwrap().contains("wineserver -k"));

        // 4b. silent installer hangs (Wine deadlock, or just silence) -> the
        //     watchdog stops it and the installer window is shown instead
        let quick = Watchdog {
            measure_every: Duration::from_millis(200),
            stall_after: Duration::from_secs(3),
            deadlock_after: Duration::from_secs(1),
        };
        for (mode, why) in [("deadlock", "Wine reports a deadlock"), ("quiet_hang", "no new data")] {
            make_setup(mode);
            std::fs::remove_file(&log).unwrap();
            let t = home.join(format!("Games/{mode}"));
            let started = std::time::Instant::now();
            install_with(&setup, &t, &ilog, &quick, &cancel, &mut |_| {}).expect(mode);
            assert!(started.elapsed() < Duration::from_secs(20), "{mode} took {:?}", started.elapsed());
            let calls = std::fs::read_to_string(&log).unwrap();
            assert!(calls.contains("setup silent=1") && calls.contains("setup silent=0"), "{calls}");
            assert!(calls.contains("wineserver -k"), "{calls}");
            let text = std::fs::read_to_string(&ilog).unwrap();
            assert!(text.contains("stuck") && text.contains(why), "{mode}:\n{text}");
            assert!(text.contains("Limit installer to 2 GB"), "{text}");
            assert!(t.join("bin/Game.exe").is_file());
        }
        // a deadlock right away isn't "stuck" until deadlock_after has passed
        // with no data; a slow but growing install must never be killed
        assert!(quick.deadlock_after < quick.stall_after);

        // 5. inside the Flatpak: same thing through flatpak-spawn --host
        let fakebin = home.join("fakebin");
        std::fs::create_dir_all(&fakebin).unwrap();
        exec(&fakebin.join("flatpak-spawn"), format!(r#"#!/bin/sh
printf 'flatpak-spawn %s\n' "$*" >> {log}
[ "$1" = --host ] || exit 99; shift
while :; do case "$1" in
  --directory=*) cd "${{1#--directory=}}"; shift ;;
  --env=*) export "${{1#--env=}}"; shift ;;
  *) break ;;
esac; done
exec "$@"
"#, log = log.display()));
        make_setup("ok");
        std::fs::remove_file(&log).unwrap();
        let old_path = std::env::var("PATH").unwrap_or_default();
        unsafe {
            std::env::set_var("PATH", format!("{}:{old_path}", fakebin.display()));
            std::env::set_var("FLATPAK_ID", "com.fitlauncher.carrotrub");
        }
        let target5 = home.join("Games/flatpak-game");
        let r = install(&setup, &target5, &ilog, &cancel, &mut tick);
        unsafe {
            std::env::set_var("PATH", old_path);
            std::env::remove_var("FLATPAK_ID");
        }
        r.expect("flatpak install");
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(calls.contains("flatpak-spawn --host --directory="), "{calls}");
        assert!(calls.contains("--env=STEAM_COMPAT_DATA_PATH="), "{calls}");
        assert!(target5.join("bin/Game.exe").is_file());

        let _ = std::fs::remove_dir_all(&home);
    }
}

