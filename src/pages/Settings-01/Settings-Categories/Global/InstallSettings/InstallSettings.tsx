import { Show, createEffect, createSignal } from "solid-js";
import LabelPathInputSettings from "../../Components/UI/LabelPathInput/LabelPathInput";
import { SettingsSectionProps } from "../../../../../types/settings/types";
import { InstallationSettings } from "../../../../../bindings";
import PageGroup from "../../Components/PageGroup";
import LoadingPage from "../../../../LoadingPage-01/LoadingPage";
import LabelCheckboxSettings from "../../Components/UI/LabelCheckbox/LabelCheckbox";
import LabelButtonSettings from "../../Components/UI/LabelButton/LabelButton";
import { fetchSteamArtwork } from "../../../../../helpers/steam";
import { commands } from "../../../../../bindings";
import { message } from "@tauri-apps/plugin-dialog";

/**
 * Installation settings component.
 * Following SolidJS best practices: props accessed as props.X, not destructured.
 */
export default function InstallSettingsPart(props: SettingsSectionProps<InstallationSettings>) {
    const [fetchingArt, setFetchingArt] = createSignal(false);
    const getArtwork = async () => {
        setFetchingArt(true);
        try {
            await fetchSteamArtwork();
        } finally {
            setFetchingArt(false);
        }
    };
    // Default install folder ("" = next to the download)
    const [installDir, setInstallDir] = createSignal("");
    const [installDirValid, setInstallDirValid] = createSignal(true);
    let synced = false;
    createEffect(() => {
        const s = props.settings?.();
        if (s && !synced) {
            synced = true;
            setInstallDir(s.install_folder ?? "");
        }
    });

    return (
        <Show when={props.settings} fallback={<LoadingPage />}>
            <PageGroup title="Installation Settings">
                <LabelPathInputSettings
                    text="Default install folder"
                    typeText="Games install here, each in its own folder (the installer gets it as the install path). Leave empty to install next to the download."
                    value={installDir()}
                    placeholder="Next to the download folder"
                    isDirectory={true}
                    isValidPath={installDir() === "" || installDirValid()}
                    onPathChange={(newPath, isValid) => {
                        setInstallDir(newPath);
                        setInstallDirValid(isValid);
                        if (isValid || newPath.trim() === "") {
                            props.handleTextCheckChange?.("installation_settings.install_folder", newPath.trim());
                        }
                    }}
                />
                <LabelCheckboxSettings
                    text="Enable Auto-Install"
                    typeText="Will install the game directly after downloading"
                    checked={props.settings().auto_install}
                    action={() => props.handleSwitchCheckChange?.("installation_settings.auto_install")}
                />
                <LabelCheckboxSettings
                    text="Enable Auto-Clean"
                    typeText="Will clean the game's setup after installing and introducing the path in library"
                    checked={props.settings().auto_clean}
                    action={() => props.handleSwitchCheckChange?.("installation_settings.auto_clean")}
                />
                <LabelCheckboxSettings
                    text="Add to Steam after install"
                    typeText="Adds each installed game to your Steam library with artwork (and Proton on SteamOS)"
                    checked={props.settings().add_to_steam ?? true}
                    action={() => props.handleSwitchCheckChange?.("installation_settings.add_to_steam")}
                />
                <LabelButtonSettings
                    text="Steam artwork for non-Steam games"
                    typeText="Downloads cover, banner and logo from the Steam store for non-Steam games missing them, including ones you added by hand"
                    buttonLabel={fetchingArt() ? "Fetching..." : "Get artwork"}
                    disabled={fetchingArt()}
                    action={getArtwork}
                />
                <LabelButtonSettings
                    text="Install logs"
                    typeText="One log per game install (SteamOS): what the installer did, how much was unpacked, and any errors. The live log is also in the install queue."
                    buttonLabel="Open folder"
                    disabled={false}
                    action={async () => {
                        const r = await commands.openInstallLogs();
                        if (r.status === "error") {
                            await message(r.error.message, { title: "FitLauncher", kind: "error" });
                        }
                    }}
                />
                <LabelCheckboxSettings
                    text="Enable 2GB Limit for installation"
                    typeText="Will be automatically enabled if you have 8GB or less"
                    checked={props.settings().two_gb_limit}
                    action={() => props.handleSwitchCheckChange?.("installation_settings.two_gb_limit")}
                />
                <LabelCheckboxSettings
                    text="Enable installation of DirectX"
                    typeText="It's only useful once if you have never installed fitgirl repacks"
                    checked={props.settings().directx_install}
                    action={() => props.handleSwitchCheckChange?.("installation_settings.directx_install")}
                />
                <LabelCheckboxSettings
                    text="Enable installation of Microsoft C++"
                    typeText="It's only useful once if you have never installed fitgirl repacks"
                    checked={props.settings().microsoftcpp_install}
                    action={() => props.handleSwitchCheckChange?.("installation_settings.microsoftcpp_install")}
                />
            </PageGroup>
        </Show>
    );
}
