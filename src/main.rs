#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{collections::HashSet, path::PathBuf};

use iced::futures::channel::mpsc::Sender;
use iced::futures::{SinkExt, StreamExt};
use iced::widget::{
    Column, button, column, container, grid, pick_list, progress_bar, responsive, row, rule, space,
    stack, text, text_input,
};
use iced::{Subscription, Task, Theme};
use serde::ser::SerializeStruct;
use tokio::io::AsyncWriteExt;

use crate::utils::{Manifest, bytes_to_human_readable, copy_dir, multiply_color};
use crate::version::{Version, VersionChoice};

mod utils;
mod version;

#[derive(Debug, Clone)]
enum ButtonMessage {
    DownloadVersion,
    RunVersion,

    SwitchTab(View),
    SaveSettings,
}

#[derive(Debug, Clone)]
enum InputMessage {
    GameDirContentChanged(String),
}

#[derive(Debug, Clone)]
enum PickListMessage {
    SelectedPlayingVersion(VersionChoice),
    SelectedDownloadVersion(VersionChoice),
}

#[derive(Debug, Clone)]
enum Message {
    Button(ButtonMessage),
    Input(InputMessage),
    PickList(PickListMessage),
    ManifestFetched(Manifest),
    ManifestFetchFailed(String),
    VersionDownloaded(Version),
    VersionDownloadFailed(String),
    VersionDownloadUpdateReady(Sender<Message>),
    VersionDownloadUpdate(DownloadUpdate),
    VersionDownloadClear,
}

#[derive(Debug, Default, Clone)]
enum DownloadUpdate {
    Progress {
        progress: f32,
        /// Bytes per second
        speed: f32,
    },
    Finished,
    Failed {
        last_progress: Option<f32>,
    },
    #[default]
    None,
}

impl DownloadUpdate {
    fn new(progress: f32, speed: f32) -> Self {
        Self::Progress { progress, speed }
    }
}

#[derive(Debug)]
struct LauncherSettings {
    game_dir: PathBuf,
}

impl serde::Serialize for LauncherSettings {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let mut state = serializer.serialize_struct("LauncherSettings", 1)?;
        state.serialize_field("game_dir", self.game_dir.to_str().unwrap())?;
        state.end()
    }
}

impl<'de> serde::Deserialize<'de> for LauncherSettings {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let helper = serde_json::Value::deserialize(deserializer)?;
        let game_dir = helper
            .get("game_dir")
            .and_then(|v| v.as_str())
            .map(PathBuf::from)
            .or_else(|| dirs::data_dir().map(|data_dir| data_dir.join("mineplace3d")))
            .ok_or_else(|| serde::de::Error::custom("game_dir is required"))?;

        Ok(LauncherSettings { game_dir })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    Play,
    Download,
    Settings,
}

impl View {
    const ALL: [View; 3] = [View::Play, View::Download, View::Settings];
}

impl std::fmt::Display for View {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            View::Play => write!(f, "Play"),
            View::Download => write!(f, "Download"),
            View::Settings => write!(f, "Settings"),
        }
    }
}

struct Launcher {
    launcher_settings: LauncherSettings,
    manifest: Option<Manifest>,
    versions: HashSet<Version>,
    chosen_playing_version: VersionChoice,
    chosen_download_version: VersionChoice,
    input_game_dir_content: String,
    version_downloading: bool,
    version_download_update: DownloadUpdate,
    version_update_sender: Option<Sender<Message>>,
    background_handles: [iced::widget::image::Handle; 4],
    icon_handle: iced::widget::image::Handle,
    view: View,
}

impl Launcher {
    fn new() -> (Self, Task<Message>) {
        let launcher_settings_file = dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("mineplace3d-launcher")
            .join("launcher_settings.json");
        let launcher_settings = if launcher_settings_file.exists() {
            let config_data = std::fs::read_to_string(launcher_settings_file)
                .expect("launcher configuration file should be readable");
            serde_json::from_str(&config_data)
                .expect("launcher configuration file syntax should be correct")
        } else {
            LauncherSettings {
                game_dir: dirs::data_dir()
                    .map(|data_dir| data_dir.join("mineplace3d"))
                    .expect("data directory should exist"),
            }
        };

        Self::setup_folder_structure(&launcher_settings.game_dir);

        let game_dir = launcher_settings.game_dir.clone();

        let bg00 = image::load_from_memory(include_bytes!("assets/stone.png"))
            .expect("background file should be valid");
        let bg01 = bg00.fliph();
        let bg10 = bg00.flipv();
        let bg11 = bg01.flipv();
        let background_handles = [bg00, bg01, bg10, bg11].map(|img| {
            let mut img = img.to_rgba8();
            multiply_color(&mut img, image::Rgba([60, 60, 92, 255]));
            iced::widget::image::Handle::from_rgba(img.width(), img.height(), img.into_raw())
        });
        let icon = image::load_from_memory(include_bytes!("assets/icon.png"))
            .expect("icon file should be valid");
        let icon_handle = iced::widget::image::Handle::from_rgba(
            icon.width(),
            icon.height(),
            icon.to_rgba8().into_raw(),
        );

        let mut launcher = Self {
            launcher_settings,
            manifest: None,
            versions: HashSet::new(),
            chosen_playing_version: VersionChoice::Latest,
            chosen_download_version: VersionChoice::Latest,
            input_game_dir_content: game_dir.to_string_lossy().to_string(),
            version_downloading: false,
            version_download_update: DownloadUpdate::default(),
            version_update_sender: None,
            background_handles,
            icon_handle,
            view: View::Play,
        };

        launcher.load_versions();

        (
            launcher,
            Task::perform(Self::fetch_manifest(), |m| match m {
                Ok(m) => Message::ManifestFetched(m),
                Err(e) => Message::ManifestFetchFailed(e),
            }),
        )
    }

    fn setup_folder_structure(game_dir: &PathBuf) {
        std::fs::create_dir_all(game_dir).expect("Failed to create game directory");
        std::fs::create_dir_all(game_dir.join("versions"))
            .expect("Failed to create versions directory");
    }

    async fn fetch_manifest() -> Result<Manifest, String> {
        reqwest::Client::new()
            .get("https://muhtasim-rasheed.github.io/mineplace3d/manifest.json")
            .header("User-Agent", "mineplace3d-launcher")
            .send()
            .await
            .map_err(|e| e.to_string())?
            .json()
            .await
            .map_err(|e| e.to_string())
    }

    fn load_versions(&mut self) {
        let full_path = self
            .launcher_settings
            .game_dir
            .join("versions")
            .join("versions.json");
        if let Ok(versions_data) = std::fs::read_to_string(full_path) {
            let versions: HashSet<Version> =
                serde_json::from_str(&versions_data).expect("Failed to parse versions data");
            self.versions = versions;
        } else {
            self.versions = HashSet::new();
        }
    }

    fn get_latest_downloaded(&self) -> Option<Version> {
        self.versions.iter().copied().max()
    }

    fn get_chosen_downloaded(&self) -> Option<Version> {
        match self.chosen_playing_version {
            VersionChoice::Latest => self.get_latest_downloaded(),
            VersionChoice::Specific(v) => Some(v),
        }
    }

    fn run_version(&self, version: Version) -> Result<(), String> {
        if !self.versions.contains(&version) {
            return Err(format!("Version v{} is not available", version));
        }

        #[cfg(target_os = "windows")]
        if !Self::check_sdl2(&self.launcher_settings.game_dir) {
            return Err(format!(
                "SDL2 library is not installed. Please put the correct SDL2.dll depending on your architecture into {} to run the game.",
                self.launcher_settings.game_dir.join("versions").display()
            ));
        }
        #[cfg(target_os = "linux")]
        if !Self::check_sdl2() {
            return Err("SDL2 library is not installed. Please install sdl2-compat using your package manager to run the game.".to_string());
        }

        #[cfg(target_os = "linux")]
        let exec_path = self
            .launcher_settings
            .game_dir
            .join("versions")
            .join(version.to_string());

        #[cfg(target_os = "windows")]
        let exec_path = self
            .launcher_settings
            .game_dir
            .join("versions")
            .join(format!("{}.exe", version));

        #[cfg(target_os = "macos")]
        let exec_path = self
            .launcher_settings
            .game_dir
            .join("versions")
            .join(format!("{}.app", version));

        #[cfg(not(target_os = "macos"))]
        std::process::Command::new(&exec_path)
            .env("MINEPLACE3D_GAME_DIR", &self.launcher_settings.game_dir)
            .spawn()
            .map_err(|e| {
                format!(
                    "Failed to launch version v{} at {:?}: {}",
                    version, exec_path, e
                )
            })?;

        #[cfg(target_os = "macos")]
        std::process::Command::new("open")
            .arg(&exec_path)
            .env("MINEPLACE3D_GAME_DIR", &self.launcher_settings.game_dir)
            .spawn()
            .map_err(|e| {
                format!(
                    "Failed to launch version v{} at {:?}: {}",
                    version, exec_path, e
                )
            })?;

        Ok(())
    }

    async fn download_version(
        manifest: Manifest,
        game_dir: PathBuf,
        version: Version,
        mut progress_tx: Sender<Message>,
    ) -> Result<Version, String> {
        async fn download_to_file(
            content_length: Option<u64>,
            mut stream: impl iced::futures::Stream<Item = reqwest::Result<bytes::Bytes>> + Unpin,
            path: std::path::PathBuf,
            progress_tx: &mut Sender<Message>,
        ) -> Result<(), String> {
            let mut file = tokio::fs::File::create(&path)
                .await
                .map_err(|e| e.to_string())?;

            let mut downloaded = 0u64;
            let mut last_progress = 0.0;

            let mut last_tick = std::time::Instant::now();
            let mut downloaded_since_last = 0u64;

            let stall_timeout = std::time::Duration::from_secs(10);
            let mut last_chunk_at = std::time::Instant::now();

            loop {
                tokio::select! {
                    chunk = stream.next() => {
                        match chunk {
                            Some(Ok(bytes)) => {
                                last_chunk_at = std::time::Instant::now();

                                file.write_all(&bytes)
                                    .await
                                    .map_err(|e| e.to_string())?;

                                let len = bytes.len() as u64;
                                downloaded += len;
                                downloaded_since_last += len;

                                let elapsed = last_tick.elapsed();

                                if elapsed >= std::time::Duration::from_millis(250) {
                                    if let Some(total) = content_length {
                                        let progress = downloaded as f32 / total as f32;
                                        last_progress = progress;

                                        let speed = downloaded_since_last as f32 / elapsed.as_secs_f32();

                                        let _ = progress_tx.try_send(Message::VersionDownloadUpdate(
                                            DownloadUpdate::new(progress, speed),
                                        ));
                                    }

                                    downloaded_since_last = 0;
                                    last_tick = std::time::Instant::now();
                                }
                            }
                            Some(Err(e)) => {
                                let _ = progress_tx.try_send(Message::VersionDownloadUpdate(
                                    DownloadUpdate::Failed {
                                        last_progress: Some(last_progress),
                                    }
                                ));
                                return Err(e.to_string());
                            }
                            None => break,
                        }
                    }

                    _ = tokio::time::sleep(stall_timeout) => {
                        if last_chunk_at.elapsed() >= stall_timeout {
                            let _ = progress_tx.try_send(Message::VersionDownloadUpdate(
                                DownloadUpdate::Failed {
                                    last_progress: Some(last_progress),
                                }
                            ));
                            return Err("Download stalled".to_string());
                        }
                    }
                }
            }

            Ok(())
        }

        let client = reqwest::Client::new();

        let entry = manifest
            .versions
            .get(&version)
            .ok_or_else(|| format!("Version v{} not found in manifest", version))?;

        let platform = utils::platform_key();

        let file = entry
            .files
            .get(&platform)
            .ok_or_else(|| format!("No binary for platform: {}", platform))?;

        let download_url = format!(
            "{}v{}/{}",
            manifest.base,
            entry.real_name.clone().unwrap_or(version.to_string()),
            file
        );

        let download_response = client
            .get(&download_url)
            .header("User-Agent", "mineplace3d-launcher")
            .send()
            .await
            .map_err(|e| format!("Failed to download asset: {}", e))?;

        if !download_response.status().is_success() {
            return Err(format!("Failed to download version v{}", version));
        }

        let exec_path = game_dir
            .join("versions")
            .join(if cfg!(target_os = "windows") {
                format!("{}.exe", version)
            } else if cfg!(target_os = "macos") {
                format!("{}.app", version)
            } else {
                version.to_string().clone()
            });

        let total_size = download_response.content_length();
        let stream = download_response.bytes_stream();

        download_to_file(total_size, stream, exec_path.clone(), &mut progress_tx).await?;

        let _ = progress_tx.try_send(Message::VersionDownloadUpdate(DownloadUpdate::Finished));

        // Are we on windows? If so, install SDL2.dll if not present
        #[cfg(target_os = "windows")]
        {
            let sdl2_path = game_dir.join("versions").join("SDL2.dll");
            if !sdl2_path.exists() {
                #[cfg(target_arch = "x86_64")]
                let sdl2_url = "https://www.libsdl.org/release/SDL2-2.32.10-win32-x64.zip";

                // SDL doesn't provide official arm64 builds, so we use a community build
                #[cfg(target_arch = "aarch64")]
                let sdl2_url = "https://www.github.com/mmozeiko/build-sdl2/releases/download/2025-12-28/SDL2-arm64-2025-12-28.zip";

                let sdl2_response = client
                    .get(sdl2_url)
                    .header("User-Agent", "mineplace3d-launcher")
                    .send()
                    .await
                    .map_err(|e| format!("Failed to download SDL2.dll: {}", e))?;

                if !sdl2_response.status().is_success() {
                    return Err("Failed to download SDL2.dll".to_string());
                }

                let temp_zip_path = game_dir.join("versions").join("sdl2_temp.zip");

                let _ = progress_tx.try_send(Message::VersionDownloadUpdate(DownloadUpdate::new(
                    0.0, 0.0,
                )));

                let total_size = sdl2_response.content_length();
                let stream = sdl2_response.bytes_stream();

                download_to_file(total_size, stream, temp_zip_path.clone(), &mut progress_tx)
                    .await
                    .map_err(|e| format!("Failed to download SDL2.dll: {}", e))?;

                let _ =
                    progress_tx.try_send(Message::VersionDownloadUpdate(DownloadUpdate::Finished));

                let mut zip = zip::ZipArchive::new(
                    std::fs::File::open(&temp_zip_path)
                        .map_err(|e| format!("Failed to open SDL2.dll zip file: {}", e))?,
                )
                .map_err(|e| format!("Failed to read SDL2.dll zip archive: {}", e))?;

                let mut sdl2_file = zip
                    .by_name("SDL2.dll")
                    .map_err(|e| format!("Failed to find SDL2.dll in zip archive: {}", e))?;

                let mut sdl2_out = std::fs::File::create(&sdl2_path)
                    .map_err(|e| format!("Failed to create SDL2.dll file: {}", e))?;
                std::io::copy(&mut sdl2_file, &mut sdl2_out)
                    .map_err(|e| format!("Failed to write SDL2.dll file: {}", e))?;

                std::fs::remove_file(&temp_zip_path)
                    .map_err(|e| format!("Failed to remove temporary SDL2.dll zip file: {}", e))?;

                let _ =
                    progress_tx.try_send(Message::VersionDownloadUpdate(DownloadUpdate::Finished));
            }
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&exec_path)
                .map_err(|e| format!("Failed to get metadata for {}: {}", exec_path.display(), e))?
                .permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&exec_path, perms).map_err(|e| {
                format!(
                    "Failed to set permissions for {}: {}",
                    exec_path.display(),
                    e
                )
            })?;
        }

        Ok(version)
    }

    #[cfg(target_os = "linux")]
    fn check_sdl2() -> bool {
        use std::process::Command;

        let output = Command::new("ldconfig")
            .arg("-p")
            .output()
            .expect("Failed to execute ldconfig");

        if !output.status.success() {
            return false;
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        stdout.contains("libSDL2")
    }

    #[cfg(target_os = "windows")]
    fn check_sdl2(game_dir: &PathBuf) -> bool {
        let sdl2_path = game_dir.join("versions").join("SDL2.dll");
        sdl2_path.exists()
    }

    #[cfg(target_os = "macos")]
    fn check_sdl2() -> bool {
        // On macOS, SDL2 is included in the app bundle, so we assume it's always present
        true
    }

    /// Subscription to handle download progress updates.
    ///
    /// This subscription sets up a channel to receive progress updates from the
    /// asynchronous download task and simply forwards them as messages to the main application.
    fn subscription(&self) -> Subscription<Message> {
        Subscription::run(|| {
            iced::stream::channel(100, async |mut sender| {
                let (tx, mut rx) = iced::futures::channel::mpsc::channel(100);

                // Notify the main application that the progress update channel is ready and give
                // it a way to send progress updates.
                sender
                    .send(Message::VersionDownloadUpdateReady(tx))
                    .await
                    .unwrap();

                // Forward progress updates from the download task to the main application
                loop {
                    if let Some(Message::VersionDownloadUpdate(update)) = rx.next().await {
                        sender
                            .send(Message::VersionDownloadUpdate(update))
                            .await
                            .unwrap();
                    }
                }
            })
        })
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Button(button_msg) => match button_msg {
                ButtonMessage::DownloadVersion => {
                    let Some(manifest) = self.manifest.clone() else {
                        eprintln!("Wait for the manifest to finish downloading");
                        return Task::none();
                    };

                    let Some(version) = manifest.get_chosen_version(self.chosen_download_version)
                    else {
                        eprintln!("Invalid version {}", self.chosen_download_version);
                        return Task::none();
                    };

                    self.version_downloading = true;

                    let game_dir = self.launcher_settings.game_dir.clone();
                    let sender = self
                        .version_update_sender
                        .clone()
                        .expect("Download update sender not set");

                    Task::perform(
                        Self::download_version(manifest, game_dir, version, sender),
                        |res| match res {
                            Ok(v) => Message::VersionDownloaded(v),
                            Err(e) => Message::VersionDownloadFailed(e),
                        },
                    )
                }
                ButtonMessage::RunVersion => {
                    if let Some(version) = self.get_chosen_downloaded() {
                        if !self.versions.contains(&version) {
                            eprintln!("You have not installed this version");
                        } else {
                            self.run_version(version).unwrap_or_else(|e| {
                                eprintln!("Error running version: {}", e);
                            });
                        }
                    } else {
                        eprintln!("You have no versions downloaded");
                    }
                    Task::none()
                }
                ButtonMessage::SwitchTab(new) => {
                    self.view = new;
                    Task::none()
                }
                ButtonMessage::SaveSettings => {
                    let new_game_dir = PathBuf::from(&self.input_game_dir_content);

                    if new_game_dir != self.launcher_settings.game_dir {
                        if new_game_dir.exists() {
                            eprintln!("New game directory already exists: {:?}", new_game_dir);
                        } else {
                            std::fs::create_dir_all(&new_game_dir)
                                .expect("Failed to create new game directory");
                            if self.launcher_settings.game_dir.exists() {
                                copy_dir(&self.launcher_settings.game_dir, &new_game_dir)
                                    .expect("Failed to copy old game directory to new one");
                            }
                        }
                    }

                    self.launcher_settings.game_dir = new_game_dir;

                    let launcher_settings_file = dirs::config_dir()
                        .unwrap_or_else(|| PathBuf::from("."))
                        .join("mineplace3d-launcher")
                        .join("launcher_settings.json");
                    let settings_data = serde_json::to_string_pretty(&self.launcher_settings)
                        .expect("Failed to serialize launcher settings");
                    std::fs::create_dir_all(launcher_settings_file.parent().unwrap())
                        .expect("Failed to create launcher settings directory");
                    std::fs::write(launcher_settings_file, settings_data)
                        .expect("Failed to write launcher settings file");

                    self.view = View::Play;
                    self.input_game_dir_content = self
                        .launcher_settings
                        .game_dir
                        .to_string_lossy()
                        .to_string();
                    println!(
                        "Settings saved successfully. New game directory: {:?}",
                        self.launcher_settings.game_dir
                    );
                    self.load_versions();

                    Task::none()
                }
            },
            Message::Input(input_msg) => match input_msg {
                InputMessage::GameDirContentChanged(new) => {
                    self.input_game_dir_content = new;
                    Task::none()
                }
            },
            Message::PickList(pick_list_msg) => match pick_list_msg {
                PickListMessage::SelectedPlayingVersion(new) => {
                    self.chosen_playing_version = new;
                    Task::none()
                }
                PickListMessage::SelectedDownloadVersion(new) => {
                    self.chosen_download_version = new;
                    Task::none()
                }
            },
            Message::ManifestFetched(m) => {
                self.manifest = Some(m);
                Task::none()
            }
            Message::ManifestFetchFailed(e) => {
                panic!("Could not get manifest: {}", e);
            }
            Message::VersionDownloaded(version) => {
                self.versions.insert(version);
                self.version_downloading = false;
                let versions_str: HashSet<String> =
                    self.versions.iter().map(|v| v.to_string()).collect();
                let versions_data = serde_json::to_string_pretty(&versions_str)
                    .expect("Failed to serialize versions");
                let versions_file_path = self
                    .launcher_settings
                    .game_dir
                    .join("versions")
                    .join("versions.json");
                std::fs::write(versions_file_path, versions_data)
                    .expect("Failed to write versions file");
                Task::perform(
                    async {
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    },
                    |_| Message::VersionDownloadClear,
                )
            }
            Message::VersionDownloadClear => {
                self.version_download_update = DownloadUpdate::default();
                Task::none()
            }
            Message::VersionDownloadFailed(error) => {
                eprintln!("Version download failed: {}", error);
                self.version_downloading = false;
                if let DownloadUpdate::Progress { progress, .. } = self.version_download_update {
                    self.version_download_update = DownloadUpdate::Failed {
                        last_progress: Some(progress),
                    };
                } else {
                    self.version_download_update = DownloadUpdate::Failed {
                        last_progress: None,
                    };
                }
                Task::perform(
                    async {
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    },
                    |_| Message::VersionDownloadClear,
                )
            }
            Message::VersionDownloadUpdateReady(sender) => {
                self.version_update_sender = Some(sender);
                Task::none()
            }
            Message::VersionDownloadUpdate(update) => {
                self.version_download_update = update;
                Task::none()
            }
        }
    }

    fn play_view(&self) -> iced::Element<'_, Message> {
        let mut installed_versions = Column::new();
        let mut versions: Vec<Version> = self.versions.iter().copied().collect();
        versions.sort();
        versions.reverse();
        for (dark, version) in versions
            .into_iter()
            .enumerate()
            .map(|(i, v)| (i % 2 == 1, v))
        {
            installed_versions = installed_versions.push(
                container(text(format!("v{}", version)).size(16))
                    .padding(5)
                    .width(iced::Length::Fill)
                    .style(move |theme: &Theme| {
                        let palette = theme.extended_palette();
                        if dark {
                            iced::widget::container::Style {
                                background: Some(palette.success.weak.color.into()),
                                text_color: Some(palette.success.weak.text),
                                ..iced::widget::container::Style::default()
                            }
                        } else {
                            iced::widget::container::Style {
                                background: Some(palette.success.base.color.into()),
                                text_color: Some(palette.success.base.text),
                                ..iced::widget::container::Style::default()
                            }
                        }
                    }),
            );
        }

        let mut version_options: Vec<VersionChoice> = vec![VersionChoice::Latest];
        let mut versions = self
            .versions
            .iter()
            .map(|v| VersionChoice::Specific(*v))
            .collect::<Vec<VersionChoice>>();
        versions.sort_by(|a, b| b.cmp(a));
        version_options.extend_from_slice(&versions);
        let version_picker = pick_list(version_options, Some(self.chosen_playing_version), |c| {
            Message::PickList(PickListMessage::SelectedPlayingVersion(c))
        })
        .padding(10);
        let version_row = row![text("Version: "), version_picker].align_y(iced::Alignment::Center);

        let run_button = button(text("Run Version").width(iced::Fill).center())
            .padding(10)
            .width(iced::Fill)
            .on_press(Message::Button(ButtonMessage::RunVersion));

        let panel_info = column![text("Installed Versions:").size(20), installed_versions]
            .spacing(10)
            .height(iced::Fill);

        let panel_play = row![version_row, run_button].spacing(10);

        column![
            text("Play").size(30),
            panel_info,
            rule::horizontal(1),
            panel_play
        ]
        .spacing(20)
        .into()
    }

    fn download_view(&self) -> iced::Element<'_, Message> {
        let mut version_options: Vec<VersionChoice> = vec![VersionChoice::Latest];
        if let Some(manifest) = self.manifest.as_ref() {
            let mut versions = manifest
                .versions
                .keys()
                .filter_map(|v| {
                    (!self.versions.contains(&v)).then_some(VersionChoice::Specific(*v))
                })
                .collect::<Vec<VersionChoice>>();
            versions.sort_by(|a, b| b.cmp(a));
            version_options.extend_from_slice(&versions);
        }
        let version_picker = pick_list(version_options, Some(self.chosen_download_version), |c| {
            Message::PickList(PickListMessage::SelectedDownloadVersion(c))
        })
        .padding(10);
        let version_row = row![text("Version: "), version_picker].align_y(iced::Alignment::Center);

        let mut download_button = button(
            text(if self.version_downloading {
                "Downloading..."
            } else {
                "Download Version"
            })
            .width(iced::Fill)
            .center(),
        )
        .padding(10)
        .width(iced::Fill);

        if !self.version_downloading && self.manifest.is_some() {
            download_button =
                download_button.on_press(Message::Button(ButtonMessage::DownloadVersion));
        }

        let panel_select = column![version_row, space().height(iced::Fill), download_button]
            .spacing(10)
            .width(iced::FillPortion(1));

        let mut info = String::new();
        if let Some(manifest) = self.manifest.as_ref()
            && let Some(ve) = manifest.get_chosen_version_entry(self.chosen_download_version)
        {
            use std::fmt::Write;
            if let Ok(uploaded_on) = chrono::DateTime::parse_from_rfc3339(&ve.uploaded_on) {
                writeln!(info, "Uploaded on: {}", uploaded_on.to_utc()).unwrap();
            }
        }
        let info = text(info);

        let mut panel_download = column![info, space().height(iced::Fill)]
            .spacing(10)
            .width(iced::FillPortion(2));

        if let DownloadUpdate::Progress { progress, speed } = self.version_download_update {
            let progress_bar = iced::widget::progress_bar(0.0..=1.0, progress)
                .length(iced::Length::Fill)
                .girth(20);
            panel_download = panel_download.push(progress_bar);
            let progress_text = text(format!(
                "Download Progress: {:.2}%, Speed: {}/s",
                progress * 100.0,
                bytes_to_human_readable(speed),
            ))
            .size(16);
            panel_download = panel_download.push(progress_text);
        } else if let DownloadUpdate::Finished = self.version_download_update {
            let progress_bar = iced::widget::progress_bar(0.0..=1.0, 1.0)
                .length(iced::Length::Fill)
                .girth(20);
            panel_download = panel_download.push(progress_bar);
            let progress_text = text("Download Complete!").size(16);
            panel_download = panel_download.push(progress_text);
        } else if let DownloadUpdate::Failed { last_progress } = self.version_download_update {
            if let Some(progress) = last_progress {
                let progress_bar = iced::widget::progress_bar(0.0..=1.0, progress)
                    .length(iced::Length::Fill)
                    .girth(20)
                    .style(progress_bar::danger);
                panel_download = panel_download.push(progress_bar);
            }
            let progress_text = text("Download Failed!").size(16);
            panel_download = panel_download.push(progress_text);
        }

        let content = row![panel_select, rule::vertical(1), panel_download].spacing(20);

        column![text("Download").size(30), content]
            .spacing(20)
            .into()
    }

    fn settings_view(&self) -> iced::Element<'_, Message> {
        let game_dir_input = text_input("Game Directory", &self.input_game_dir_content)
            .on_input(|value| Message::Input(InputMessage::GameDirContentChanged(value)))
            .padding(10)
            .size(20);

        let save_button = button("Save Settings")
            .padding(10)
            .on_press(Message::Button(ButtonMessage::SaveSettings));

        column![
            text("Settings").size(30),
            text("Game Directory:").size(20),
            game_dir_input,
            save_button,
            text("Advanced").size(30),
            text!(
                "To manually change the game directory, edit the launcher_settings.json file located in {}.",
                dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("mineplace3d-launcher").display()
            ).size(16),
        ]
        .spacing(20)
        .into()
    }

    fn view(&self) -> iced::Element<'_, Message> {
        let background = responsive(|size| {
            let cols = (size.width / 64.0).ceil() as usize;
            let rows = (size.height / 64.0).ceil() as usize;

            grid((0..cols * rows).map(|i| {
                let mut rand = (i as u32).wrapping_add(0x9e3779b9);
                let mut z = (rand ^ (rand >> 16)).wrapping_mul(0x85ebca6b);
                z = (z ^ (z >> 13)).wrapping_mul(0xc2b2ae35);
                rand = (z ^ (z >> 16)) >> 30;
                iced::widget::image(&self.background_handles[rand as usize])
                    .filter_method(iced::widget::image::FilterMethod::Nearest)
                    .into()
            }))
            .columns(cols)
            .into()
        });
        let mut tab_bar = row![].spacing(5).align_y(iced::Center);
        for view in View::ALL {
            let btn = button(text(format!("{}", view)).center())
                .width(100)
                .padding(5)
                .style(|theme: &Theme, status: button::Status| {
                    let palette = theme.extended_palette();

                    match status {
                        button::Status::Disabled => iced::widget::button::Style {
                            background: Some(palette.secondary.weak.color.into()),
                            text_color: palette.secondary.weak.text,
                            ..iced::widget::button::Style::default()
                        },
                        _ => iced::widget::button::Style {
                            background: Some(palette.primary.base.color.into()),
                            text_color: palette.primary.base.text,
                            ..iced::widget::button::Style::default()
                        },
                    }
                })
                .on_press_maybe(
                    (view != self.view).then_some(Message::Button(ButtonMessage::SwitchTab(view))),
                );
            tab_bar = tab_bar.push(btn);
        }
        tab_bar = tab_bar.push(space().width(iced::Length::Fill));
        tab_bar = tab_bar.push(iced::widget::image(&self.icon_handle).height(36));
        tab_bar = tab_bar.push(text("Mineplace3D").size(24));
        let content = match self.view {
            View::Play => self.play_view(),
            View::Download => self.download_view(),
            View::Settings => self.settings_view(),
        };
        let more_content = column![tab_bar, rule::horizontal(1), content]
            .spacing(20)
            .padding(20);
        stack![background, more_content]
            .width(iced::Length::Fill)
            .height(iced::Length::Fill)
            .into()
    }
}

fn main() -> iced::Result {
    rustls::crypto::ring::default_provider()
        .install_default()
        .unwrap();

    iced::application(Launcher::new, Launcher::update, Launcher::view)
        .theme(iced::theme::Theme::CatppuccinMocha)
        .font(include_bytes!("assets/mineplace3d.ttf"))
        .default_font(iced::Font::with_name("Mineplace3D"))
        .title("Mineplace3D Launcher")
        .subscription(Launcher::subscription)
        .window_size((1280, 720))
        .run()
}
