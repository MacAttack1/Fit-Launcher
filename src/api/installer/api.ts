import { message } from "@tauri-apps/plugin-dialog";
import { addGameToSteam } from "../../helpers/steam";
import { DownloadSettingsApi, GlobalSettingsApi } from "../settings/api";
import { commands, ExclusionCleanupPolicy, Game, Job, Result } from "../../bindings";
import { listen, emit } from "@tauri-apps/api/event";
import { LibraryApi } from "../library/api";
import { handleInstallerError } from "../../helpers/installer-error";
import { clearInstallProgress, FolderInstalls, startInstallProgress } from "../../stores/installProgress";

/**
 * Event-driven installer service using WinEvents hooks.
 * Flow: setup::hook::started -> setup::hook::stopped (success: true/false)
 */
class InstallerService {
  private started = false;
  private installedGames = new Set<string>();
  private activeInstalls = new Map<string, Job>();
  private pendingJobs = new Map<string, Job>();
  private failedInstalls = new Set<string>();
  private installingJobs = new Set<string>();
  private lastErrors = new Map<string, string>();
  private folderErrors = new Map<string, string>();
  private folderHookIds = new Map<string, string>();

  async unexcludeFolder(installPath: string) {
    const settings = await DownloadSettingsApi.getDownloadSettings();
    if (
      settings.status === "ok" &&
      settings.data.general.folder_exclusion_cleanup
    ) {
      const exclusionPolicy: ExclusionCleanupPolicy = {
        RemoveAfterInstall: installPath,
      };
      const res = await commands.folderExclusionCleanup(exclusionPolicy);

      if (res.status === "ok") {
        console.log("Exclusion Folder Policy completed successfully");
        return;
      } else {
        console.error("Error in the Exclusion Folder Policy:", res.error);
      }
    }
  }

  start() {
    if (this.started) return;
    this.started = true;
    startInstallProgress();

    listen("setup::hook::started", (event) => {
      const payload = event.payload as { id: string; download_id?: string };
      if (payload.download_id && FolderInstalls.get(payload.download_id)) {
        this.folderHookIds.set(payload.id, payload.download_id);
        return;
      }
      const job = payload.download_id && this.pendingJobs.get(payload.download_id);
      if (!job) return;

      this.activeInstalls.set(payload.id, job);
      this.installingJobs.add(job.id);
      this.pendingJobs.delete(job.id);
      void emit("installer::state::changed", {
        jobId: job.id,
        state: "installing",
      });
    });

    listen("download::job_completed", async (event) => {
      const job = event.payload as Job;
      if (
        !job.id ||
        this.installedGames.has(job.id) ||
        !job.status ||
        job.status.total_length <= 0 ||
        job.status.completed_length <= 0
      )
        return;

      this.installedGames.add(job.id);
      await this.handle(job);
    });

    // Listen for error messages from the controller
    listen<string>("setup::progress::error", (event) => {
      for (const [hookId, job] of this.activeInstalls.entries()) {
        this.lastErrors.set(job.id, event.payload);
      }
      for (const tracking of this.folderHookIds.values()) {
        this.folderErrors.set(tracking, event.payload);
      }
    });

    listen("setup::hook::stopped", async (event) => {
      const payload = event.payload as {
        id: string;
        download_id?: string;
        success: boolean;
        install_path?: string;
        download_path?: string;
      };

      if (payload.download_id && FolderInstalls.get(payload.download_id)) {
        await this.finishFolderInstall(payload.download_id, payload);
        return;
      }

      const job = this.activeInstalls.get(payload.id)
        ?? (payload.download_id ? this.pendingJobs.get(payload.download_id) : undefined);
      if (!job) return;

      this.activeInstalls.delete(payload.id);
      this.pendingJobs.delete(job.id);

      console.log(
        `[Installer] Hook stopped: ${job.game.title}, success=${payload.success}`
      );
      this.installingJobs.delete(job.id);

      if (payload.success) {
        try {
          console.log(
            "[Installer] Processing successful installation:",
            job.game.title
          );

          const settings = await GlobalSettingsApi.getInstallationSettings();
          await this.registerInstalledGame(job.game, payload.install_path, payload.download_path ?? job.job_path);

          if (settings.auto_clean) {
            await commands.dmRemove(job.id);
          }
          await commands.dmCleanJob(job.id, payload.id);

          console.log("[Installer] Complete:", job.game.title);
          emit("installer::state::changed", {
            jobId: job.id,
            state: "success",
          });
          await this.unexcludeFolder(job.metadata.target_path);
        } catch (err) {
          console.error("[Installer] Error in success handler:", err);
        }
      } else {
        this.failedInstalls.add(job.id);
        const errorMsg = this.lastErrors.get(job.id);
        emit("installer::state::changed", {
          error: errorMsg,
          jobId: job.id,
          state: "failed",
        });
        this.lastErrors.delete(job.id);
      }

    });
  }

  /** After a successful install: add the game to the Library, then to Steam. */
  private async registerInstalledGame(game: Game, installPath: string | undefined, downloadPath: string) {
    const settings = await GlobalSettingsApi.getInstallationSettings();
    const lib_api = new LibraryApi();
    const dwlnd_game = lib_api.gameToDownloadedGame(game);

    dwlnd_game.installation_info = {
      download_folder: downloadPath,
      file_list: [],
      output_folder: installPath ?? "",
    };

    if (installPath) {
      try {
        const exePath = await commands.findGameExecutable(
          installPath
        );
        if (exePath) {
          const execInfo = await commands.executableInfoDiscovery(
            exePath,
            installPath
          );
          if (execInfo) {
            dwlnd_game.executable_info = execInfo;
          }
        }
      } catch (err) {
        console.error("[Installer] Error finding game executable:", err);
      }
    }

    const saved = await lib_api.addDownloadedGame(dwlnd_game);
    if (saved.status === "error") {
      await message(`The game installed, but could not be saved to the Library: ${saved.error}`, {
        title: "Fit Launcher",
        kind: "warning",
      });
    }

    if (
      saved.status !== "error" &&
      settings.add_to_steam !== false &&
      dwlnd_game.executable_info.executable_path
    ) {
      await this.addToSteam(
        dwlnd_game.title,
        dwlnd_game.executable_info.executable_path,
        dwlnd_game.img
      );
    }
  }

  private async finishFolderInstall(
    tracking: string,
    payload: { id: string; success: boolean; install_path?: string; download_path?: string },
  ) {
    const entry = FolderInstalls.get(tracking);
    this.folderHookIds.delete(payload.id);
    const error = this.folderErrors.get(tracking);
    this.folderErrors.delete(tracking);
    clearInstallProgress(tracking);
    if (!entry) return;
    if (payload.success) {
      FolderInstalls.update(tracking, { state: "done", error: undefined, installPath: payload.install_path });
      try {
        await this.registerInstalledGame(entry.game, payload.install_path, payload.download_path ?? "");
      } catch (err) {
        console.error("[Installer] Error in success handler:", err);
      }
    } else {
      const stopped = !!error && /cancel/i.test(error);
      FolderInstalls.update(tracking, {
        state: stopped ? "stopped" : "failed",
        error: stopped ? undefined : (error ?? "The installer didn't finish"),
      });
    }
  }

  /**
   * Install a game from a folder that already holds its setup.exe (left in
   * place afterwards). It gets its own card in Downloads.
   */
  async installFromFolder(game: Game, folder: string): Promise<boolean> {
    const tracking = crypto.randomUUID();
    FolderInstalls.add({ tracking, game, folder, state: "installing" });
    const res = await commands.dmInstallFromFolder(game, folder, tracking);
    if (res.status === "error") {
      const e = res.error as unknown as Record<string, string>;
      FolderInstalls.update(tracking, { state: "failed", error: Object.values(e)[0] ?? String(res.error) });
      return false;
    }
    return true;
  }

  /** Run a folder install again (replaces its card). */
  async retryFolderInstall(tracking: string): Promise<boolean> {
    const entry = FolderInstalls.get(tracking);
    if (!entry) return false;
    FolderInstalls.remove(tracking);
    return this.installFromFolder(entry.game, entry.folder);
  }

  async stopFolderInstall(tracking: string): Promise<void> {
    const res = await commands.dmCancelInstall(tracking);
    // nothing running under this id any more (e.g. after a restart)
    if (res.status === "ok" && res.data === 0) {
      FolderInstalls.update(tracking, { state: "stopped" });
      clearInstallProgress(tracking);
    }
  }

  // Add an installed game to Steam as a non-Steam shortcut (never blocks the install flow)
  // Add an installed game to Steam (never blocks the install flow)
  async addToSteam(title: string, exePath: string, img?: string) {
    try {
      await addGameToSteam(title, exePath, img);
    } catch (err) {
      console.warn("[Installer] Could not add to Steam:", err);
    }
  }

  async startTrackedInstall<T, E>(
    job: Job,
    start: () => Promise<Result<T, E>>,
  ): Promise<Result<T, E>> {
    this.pendingJobs.set(job.id, job);
    try {
      const result = await start();
      if (result.status === "error") this.pendingJobs.delete(job.id);
      return result;
    } catch (err) {
      this.pendingJobs.delete(job.id);
      throw err;
    }
  }

  async handle(job: Job, manual = false) {
    const settings = await GlobalSettingsApi.getInstallationSettings();
    if (!manual && !settings.auto_install) return;

    try {
      if (job.source === "Torrent") {
        const result = await this.startTrackedInstall(job, () => commands.dmRunAutomateSetupInstall(job));
        if (result.status === "error") await handleInstallerError(result.error);
      } else {
        const result = await this.startTrackedInstall(
          job,
          () => commands.dmExtractAndInstall(job, settings.auto_clean),
        );
        if (result.status === "error") await handleInstallerError(result.error);
      }
    } catch (err) {
      console.error("[Installer] Could not start installation:", err);
    }
  }

  isInstallFailed(jobId: string): boolean {
    return this.failedInstalls.has(jobId);
  }

  isInstalling(jobId: string): boolean {
    return this.installingJobs.has(jobId);
  }

  clearFailedState(jobId: string): void {
    this.failedInstalls.delete(jobId);
    emit("installer::state::changed", { jobId, state: "cleared" });
  }

  /** Stop a running install. It then ends as failed ("cancelled") and can be retried. */
  async stopInstall(job: Job): Promise<boolean> {
    const res = await commands.dmCancelInstall(job.id);
    if (res.status === "error") {
      console.error("[Installer] Could not stop install:", res.error);
      return false;
    }
    // Nothing tracked for this download (e.g. app restarted mid-install):
    // leftovers were stopped, so drop the installing state here.
    if (res.data === 0 && this.installingJobs.has(job.id)) {
      this.installingJobs.delete(job.id);
      this.pendingJobs.delete(job.id);
      this.failedInstalls.add(job.id);
      emit("installer::state::changed", { jobId: job.id, state: "failed", error: "Installation was stopped" });
    }
    return true;
  }

  async retryInstall(job: Job): Promise<void> {
    this.clearFailedState(job.id);
    this.installedGames.delete(job.id);
    await this.handle(job, true);
  }
}

export const installerService = new InstallerService();
