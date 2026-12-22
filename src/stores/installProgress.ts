import { createStore, produce } from "solid-js/store";
import { listen } from "@tauri-apps/api/event";
import { Game } from "../bindings";
import { parseGameSize } from "../helpers/gameFilters";

/** Live progress of a running install (SteamOS / Proton installs report it). */
export type InstallProgress = {
  phase: string;
  elapsedSecs: number;
  unpackedBytes: number;
  stalledSecs: number | null;
};

const [progress, setProgress] = createStore<Record<string, InstallProgress>>({});

let listening = false;
export function startInstallProgress() {
  if (listening) return;
  listening = true;
  void listen<{
    download_id: string | null;
    phase: string;
    elapsed_secs: number;
    unpacked_bytes: number;
    stalled_secs: number | null;
  }>("setup::progress::status", (e) => {
    const id = e.payload.download_id;
    if (!id) return;
    setProgress(id, {
      phase: e.payload.phase,
      elapsedSecs: e.payload.elapsed_secs,
      unpackedBytes: e.payload.unpacked_bytes,
      stalledSecs: e.payload.stalled_secs,
    });
  });
}

export const installProgress = (id: string): InstallProgress | undefined => progress[id];
export const clearInstallProgress = (id: string) =>
  setProgress(produce((p) => { delete p[id]; }));

/** Percent done, from bytes unpacked vs the game's "Original Size" (null if unknown). */
export function installPercent(game: Game, p?: InstallProgress): number | null {
  if (!p) return null;
  const total = parseGameSize(game.details, "original");
  if (!total || p.unpackedBytes <= 0) return null;
  return Math.min(99, (p.unpackedBytes / total) * 100);
}

export function formatElapsed(secs: number): string {
  const h = Math.floor(secs / 3600), m = Math.floor((secs % 3600) / 60), s = secs % 60;
  return h ? `${h}h ${m}m` : `${m}m ${String(s).padStart(2, "0")}s`;
}

// ---------------------------------------------------------------------------
// Installs started with "Install from folder" (they have no download entry)

export type FolderInstall = {
  tracking: string;
  game: Game;
  folder: string;
  state: "installing" | "failed" | "stopped" | "done";
  error?: string;
  installPath?: string;
};

const KEY = "folder-installs";
function load(): FolderInstall[] {
  try {
    const list = JSON.parse(localStorage.getItem(KEY) ?? "[]") as FolderInstall[];
    // an install can't survive an app restart
    return list.map((f) =>
      f.state === "installing"
        ? { ...f, state: "stopped", error: "Fit Launcher was closed during the install" }
        : f,
    );
  } catch {
    return [];
  }
}

const [folderInstalls, setFolderInstalls] = createStore<FolderInstall[]>(load());
const save = () => {
  try {
    localStorage.setItem(KEY, JSON.stringify(folderInstalls));
  } catch { /* storage unavailable: keep in memory */ }
};

export const FolderInstalls = {
  list: () => folderInstalls,
  add(f: FolderInstall) {
    setFolderInstalls((l) => [f, ...l.filter((x) => x.tracking !== f.tracking)]);
    save();
  },
  update(tracking: string, patch: Partial<FolderInstall>) {
    setFolderInstalls((f) => f.tracking === tracking, patch);
    save();
  },
  remove(tracking: string) {
    setFolderInstalls((l) => l.filter((f) => f.tracking !== tracking));
    clearInstallProgress(tracking);
    save();
  },
  get: (tracking: string) => folderInstalls.find((f) => f.tracking === tracking),
};
