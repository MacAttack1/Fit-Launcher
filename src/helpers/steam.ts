import { confirm, message } from "@tauri-apps/plugin-dialog";
import { commands } from "../bindings";

/**
 * Add a game to Steam (non-Steam shortcut + Steam store artwork, Proton on Linux).
 *
 * Steam only reads its shortcut list and Proton settings when it starts, and
 * rewrites them when it exits. So if Steam is running we offer to restart it:
 * closing it first means the new game and its Proton setting actually stick.
 */
export async function addGameToSteam(
  title: string,
  exePath: string,
  coverUrl?: string | null,
): Promise<void> {
  const status = await commands.steamStatus();

  let restart = false;
  if (status.running && !status.game_mode) {
    restart = await confirm(
      `Steam needs to restart to add ${title} to your library (with Proton and artwork).\n\nRestart Steam now? Any game running in Steam will be closed.`,
      { title: "Add to Steam", kind: "info", okLabel: "Restart Steam", cancelLabel: "Later" },
    );
  }

  const res = await commands.steamAddShortcut(title, exePath, null, coverUrl || null, restart);
  if (res.status === "error") {
    await message(`Couldn't add ${title} to Steam: ${res.error}`, { title: "Add to Steam", kind: "error" });
    return;
  }

  const { added, artwork, restarted, steam_running } = res.data;
  const what = added > 0 ? `${title} was added to your Steam library` : `${title} is already in your Steam library`;
  const art = artwork > 0 ? " with artwork" : "";
  let next = "";
  if (restarted) next = " Steam is restarting now.";
  else if (status.game_mode) next = " Switch to Desktop Mode and back (or restart Steam) to see it.";
  else if (steam_running) next = " Restart Steam to see it. Until then Steam may undo the change, so restart before launching other games.";
  await message(`${what}${art}.${next}`, { title: "Add to Steam", kind: "info" });
}

/** Steam store artwork for every non-Steam game that's missing some. */
export async function fetchSteamArtwork(): Promise<void> {
  const res = await commands.steamFetchArtwork();
  if (res.status === "error") {
    await message(res.error, { title: "Steam artwork", kind: "warning" });
    return;
  }
  const { updated, checked, not_found } = res.data;
  let text = updated > 0
    ? `Added artwork for ${updated} of ${checked} non-Steam games. Restart Steam to see it.`
    : `All ${checked} non-Steam games already have artwork, or none matched the Steam store.`;
  if (not_found.length > 0) {
    text += `\n\nNo Steam store match for: ${not_found.slice(0, 10).join(", ")}${not_found.length > 10 ? "…" : ""}`;
  }
  await message(text, { title: "Steam artwork", kind: "info" });
}
