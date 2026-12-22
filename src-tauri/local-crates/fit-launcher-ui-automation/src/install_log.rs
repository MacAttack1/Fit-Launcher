//! Per-game install logs, readable while an install is running.
//!
//! Each install writes `<logs>/installs/<slug>.log` (our own progress lines
//! plus everything Proton/Wine prints) and, for Inno Setup installers,
//! `<logs>/installs/<slug>-setup.log` (the installer's own log: every file it
//! unpacks, and any error it hit).

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::Serialize;
use specta::Type;

pub fn log_dir() -> PathBuf {
    directories::BaseDirs::new()
        .map(|b| b.config_dir().to_path_buf())
        .unwrap_or_else(std::env::temp_dir)
        .join("com.fitlauncher.carrotrub")
        .join("logs")
        .join("installs")
}

pub fn log_path(slug: &str) -> PathBuf {
    log_dir().join(format!("{slug}.log"))
}

pub fn setup_log_path(slug: &str) -> PathBuf {
    log_dir().join(format!("{slug}-setup.log"))
}

/// The last `max_lines` lines of a file (reads at most the last 256 KB).
pub fn tail(path: &Path, max_lines: usize) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(256 * 1024);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = text.lines().collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0); // probably cut mid-line
    }
    let from = lines.len().saturating_sub(max_lines);
    Some(lines[from..].join("\n"))
}

#[derive(Debug, Clone, Serialize, Type)]
pub struct InstallLog {
    pub game: String,
    pub path: String,
    /// Our log: progress lines + Proton/Wine output.
    pub text: String,
    /// The installer's own log (Inno Setup), if it wrote one.
    pub setup_text: Option<String>,
}

fn newest_log() -> Option<PathBuf> {
    std::fs::read_dir(log_dir())
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let n = p.file_name().unwrap_or_default().to_string_lossy();
            n.ends_with(".log") && !n.ends_with("-setup.log")
        })
        .max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok())
}

/// The newest install log, or `slug`'s if given.
pub fn read(slug: Option<&str>, max_lines: usize) -> Option<InstallLog> {
    let path = match slug {
        Some(s) if !s.is_empty() && !s.contains(['/', '\\']) => log_path(s),
        _ => newest_log()?,
    };
    let game = path.file_stem()?.to_string_lossy().to_string();
    Some(InstallLog {
        text: tail(&path, max_lines)?,
        setup_text: tail(&setup_log_path(&game), max_lines),
        path: path.display().to_string(),
        game,
    })
}

pub fn human_size(bytes: u64) -> String {
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else {
        format!("{:.0} MB", b / (1024.0 * 1024.0))
    }
}

/// Total size of everything under `dir`.
pub fn dir_size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_size(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map(|m| m.len()).unwrap_or(0),
            _ => 0,
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tails_and_sizes() {
        let d = std::env::temp_dir().join(format!("fl-log-{}", std::process::id()));
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let f = d.join("a.log");
        let body: String = (0..500).map(|i| format!("line {i}\n")).collect();
        std::fs::write(&f, &body).unwrap();
        let t = tail(&f, 3).unwrap();
        assert_eq!(t, "line 497\nline 498\nline 499");
        std::fs::write(d.join("sub/x.bin"), vec![0u8; 3000]).unwrap();
        assert_eq!(dir_size(&d), body.len() as u64 + 3000);
        assert_eq!(human_size(5 * 1024 * 1024 * 1024 + 300 * 1024 * 1024), "5.3 GB");
        assert_eq!(human_size(42 * 1024 * 1024), "42 MB");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
