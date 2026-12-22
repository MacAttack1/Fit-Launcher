import { confirm, message, open } from "@tauri-apps/plugin-dialog";
import { commands, Game, InstallFolderInfo } from "../bindings";
import { installerService } from "../api/installer/api";

const TITLE = "Fit Launcher";

async function pickFolder(gameTitle?: string): Promise<string | null> {
  const picked = await open({
    directory: true,
    multiple: false,
    title: gameTitle
      ? `Folder with ${gameTitle}'s setup.exe`
      : "Folder with the game's setup.exe",
  });
  return typeof picked === "string" ? picked : null;
}

async function inspect(folder: string): Promise<InstallFolderInfo | null> {
  const info = await commands.inspectInstallFolder(folder);
  if (info.status === "error") {
    const e = info.error as unknown as Record<string, string>;
    await message(Object.values(e)[0] ?? String(info.error), { title: TITLE, kind: "error" });
    return null;
  }
  return info.data;
}

const normalize = (s: string) =>
  s.toLowerCase().replace(/[^a-z0-9]+/g, " ").trim();

/** Install `game` from a folder the user picks. Returns true once started. */
export async function installGameFromFolder(game: Game): Promise<boolean> {
  const folder = await pickFolder(game.title);
  if (!folder) return false;
  const info = await inspect(folder);
  if (!info) return false;

  const name = info.app_name;
  const looksDifferent =
    name && !normalize(game.title).startsWith(normalize(name).split(" ").slice(0, 2).join(" "));
  if (looksDifferent) {
    const go = await confirm(
      `This installer is for "${name}", not ${game.title}. Install it anyway?`,
      { title: TITLE, kind: "warning", okLabel: "Install anyway", cancelLabel: "Cancel" },
    );
    if (!go) return false;
  }
  return installerService.installFromFolder(game, folder);
}

/** Pick a folder, work out which game it holds from its installer, install it. */
export async function installFromFolderAuto(): Promise<boolean> {
  const folder = await pickFolder();
  if (!folder) return false;
  const info = await inspect(folder);
  if (!info) return false;

  const name = info.app_name;
  let game: Game | null = null;
  if (name) {
    const query = name.replace(/[^\p{L}\p{N} ]+/gu, " ").trim();
    const found = await commands.querySearchIndex(query);
    if (found.status === "ok" && found.data.length) {
      const want = normalize(name);
      const best =
        found.data.find((r) => normalize(r.title).startsWith(want)) ?? found.data[0];
      const full = await commands.getSingularGameLocal(best.href);
      if (full.status === "ok") game = full.data;
    }
  }

  if (!game) {
    await message(
      `Couldn't tell which game this folder holds${name ? ` (the installer says "${name}")` : ""}.\n\n` +
        `Open the game's page and use "Install from folder" there.`,
      { title: TITLE, kind: "warning" },
    );
    return false;
  }

  const go = await confirm(`Install ${game.title} from this folder?\n\n${folder}`, {
    title: TITLE,
    kind: "info",
    okLabel: "Install",
    cancelLabel: "Cancel",
  });
  if (!go) return false;
  return installerService.installFromFolder(game, folder);
}
