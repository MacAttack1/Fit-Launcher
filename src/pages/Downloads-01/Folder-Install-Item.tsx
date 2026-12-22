import { Component, createSignal, onCleanup, Show } from "solid-js";
import { AlertTriangle, CheckCircle2, CircleStop, FileText, FolderInput, RefreshCw, X } from "lucide-solid";
import { confirm } from "@tauri-apps/plugin-dialog";
import Button from "../../components/UI/Button/Button";
import { commands, InstallLog } from "../../bindings";
import { installerService } from "../../api/installer/api";
import {
  FolderInstall,
  FolderInstalls,
  formatElapsed,
  installPercent,
  installProgress,
} from "../../stores/installProgress";
import { formatBytes } from "../../helpers/format";
import { parseGameSize } from "../../helpers/gameFilters";

const slugOf = (href: string) => href.split("/").filter(Boolean).pop() ?? "";

/** A game being installed with "Install from folder" (no download entry). */
const FolderInstallItem: Component<{ item: () => FolderInstall }> = (props) => {
  const [stopping, setStopping] = createSignal(false);
  const [showLog, setShowLog] = createSignal(false);
  const [log, setLog] = createSignal<InstallLog | null>(null);
  let logBox: HTMLDivElement | undefined;

  const p = () => installProgress(props.item().tracking);
  const pct = () => installPercent(props.item().game, p());
  const total = () => parseGameSize(props.item().game.details, "original");
  const state = () => props.item().state;

  const refreshLog = async () => {
    setLog(await commands.readInstallLog(slugOf(props.item().game.href)));
    queueMicrotask(() => logBox && (logBox.scrollTop = logBox.scrollHeight));
  };
  const timer = setInterval(() => showLog() && state() === "installing" && refreshLog(), 3000);
  onCleanup(() => clearInterval(timer));

  const stop = async () => {
    const ok = await confirm(
      `Stop installing ${props.item().game.title}? You can retry it afterwards.`,
      { title: "Fit Launcher", kind: "warning", okLabel: "Stop install", cancelLabel: "Keep installing" },
    );
    if (!ok) return;
    setStopping(true);
    await installerService.stopFolderInstall(props.item().tracking);
  };

  const statusText = () => {
    switch (state()) {
      case "done": return "Installed";
      case "stopped": return "Stopped";
      case "failed": return "Failed";
      default: {
        const pr = p();
        if (stopping()) return "Stopping…";
        if (!pr) return "Starting installer…";
        let t = `${pr.phase} · ${formatElapsed(pr.elapsedSecs)}`;
        if (pr.stalledSecs) t += ` · no new data for ${Math.floor(pr.stalledSecs / 60)} min`;
        return t;
      }
    }
  };

  const sizeText = () => {
    const pr = p();
    if (state() !== "installing" || !pr?.unpackedBytes) return "";
    return total()
      ? `${formatBytes(pr.unpackedBytes)} of ~${formatBytes(total())}`
      : `${formatBytes(pr.unpackedBytes)} unpacked`;
  };

  const barWidth = () =>
    state() === "done" ? 100 : state() === "installing" ? (pct() ?? 0) : (pct() ?? 0);

  return (
    <div class="@container bg-popup-background/80 rounded-xl border border-text/10 hover:border-text/20 transition-colors overflow-hidden group">
      <div class="grid grid-cols-1 items-center gap-4 p-4 @min-[680px]:grid-cols-[30%_minmax(0,1fr)]">
        <div class="flex items-center min-w-0">
          <img
            src={props.item().game.img}
            alt={props.item().game.title}
            class="size-14 @min-[940px]:size-16 rounded-lg object-cover shrink-0 mr-3 @min-[940px]:mr-4 border border-secondary-20/30"
          />
          <div class="flex-1 min-w-0">
            <h3 class="font-medium line-clamp-2 text-text">{props.item().game.title}</h3>
            <div class="flex items-center gap-1.5 mt-1.5 text-xs text-text/70 min-w-0" title={props.item().folder}>
              <FolderInput class="w-3.5 h-3.5 shrink-0 opacity-70" />
              <span class="truncate">From folder · {props.item().folder}</span>
            </div>
          </div>
        </div>

        <div class="min-w-0">
          <div class="flex flex-wrap items-center gap-3 @min-[940px]:gap-5">
            <div class="flex-1 min-w-40">
              <div class="flex justify-between text-xs text-text/70 mb-2 gap-2 tabular-nums">
                <span class="min-w-0 truncate">
                  <Show when={state() === "failed"} fallback={
                    <span class={state() === "done" ? "text-green-400 flex items-center gap-1" : state() === "installing" ? "text-accent" : ""}>
                      <Show when={state() === "done"}><CheckCircle2 class="w-3 h-3" /></Show>
                      {statusText()}
                    </span>
                  }>
                    <span class="flex items-center gap-1 text-red-400 font-medium" title={props.item().error}>
                      <AlertTriangle class="w-3 h-3 shrink-0" />
                      <span class="truncate">Failed{props.item().error ? `: ${props.item().error}` : ""}</span>
                    </span>
                  </Show>
                </span>
                <span class="font-medium text-text shrink-0">
                  <Show when={state() === "installing"} fallback={state() === "done" ? "100%" : ""}>
                    {pct() != null ? `${pct()!.toFixed(0)}%` : ""}
                  </Show>
                </span>
              </div>
              <div class="w-full h-1.5 bg-text/10 rounded-full overflow-hidden">
                <Show when={state() === "installing" && pct() == null} fallback={
                  <div
                    class={`h-full transition-all duration-500 ease-out ${state() === "failed"
                      ? "bg-gradient-to-r from-red-500 to-red-400"
                      : state() === "done" ? "bg-green-500" : "bg-accent"}`}
                    style={{ width: `${barWidth()}%` }}
                  />
                }>
                  {/* size unknown: show activity */}
                  <div class="h-full w-1/3 bg-accent/70 rounded-full animate-pulse" />
                </Show>
              </div>
              <Show when={sizeText()}>
                <p class="mt-1.5 text-[11px] text-text/60 tabular-nums">{sizeText()}</p>
              </Show>
            </div>

            <div class="flex items-center gap-2 ml-auto">
              <Show when={state() === "installing"}>
                <Button
                  size="sm" variant="bordered"
                  label={stopping() ? "Stopping…" : "Stop install"}
                  icon={<CircleStop class="size-4" />}
                  disabled={stopping()}
                  onClick={stop}
                  class="min-w-26 !border-amber-400/50 !text-amber-300 hover:!bg-amber-500/10"
                />
              </Show>
              <Show when={state() === "failed" || state() === "stopped"}>
                <Button
                  size="sm" variant="bordered"
                  label="Retry install"
                  icon={<RefreshCw class="size-4" />}
                  onClick={() => void installerService.retryFolderInstall(props.item().tracking)}
                  class="min-w-26 !border-red-400/50 !text-red-400 hover:!bg-red-500/10"
                />
              </Show>
              <Button
                variant="glass" size="sm"
                ariaLabel={showLog() ? "Hide install log" : "Show install log"}
                icon={<FileText class="w-4 h-4" />}
                onClick={async () => { const n = !showLog(); setShowLog(n); if (n) await refreshLog(); }}
              />
              <Show when={state() !== "installing"}>
                <Button
                  size="sm" variant="quiet"
                  ariaLabel={`Remove ${props.item().game.title} from this list`}
                  icon={<X class="size-4" />}
                  onClick={() => FolderInstalls.remove(props.item().tracking)}
                />
              </Show>
            </div>
          </div>
        </div>
      </div>

      <Show when={showLog()}>
        <div
          ref={logBox}
          class="border-t border-text/10 max-h-[45vh] overflow-auto bg-black/30 p-3 font-mono text-[11px] leading-relaxed text-muted select-text"
        >
          <Show when={log()} fallback={<p>No install log for this game yet (logs are written on SteamOS).</p>}>
            {(l) => (
              <>
                <pre class="whitespace-pre-wrap break-all">{l().text || "(empty)"}</pre>
                <Show when={l().setup_text}>
                  <p class="mt-3 mb-1 text-accent font-bold">Installer's own log</p>
                  <pre class="whitespace-pre-wrap break-all">{l().setup_text}</pre>
                </Show>
              </>
            )}
          </Show>
        </div>
      </Show>
    </div>
  );
};

export default FolderInstallItem;
