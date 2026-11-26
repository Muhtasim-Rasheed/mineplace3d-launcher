use std::collections::HashMap;
use std::path::PathBuf;

use image::{Rgba, RgbaImage};
use serde::Deserialize;

use crate::VersionChoice;
use crate::version::Version;

pub fn multiply_color(img: &mut RgbaImage, tint: Rgba<u8>) {
    let tr = tint[0] as f32 / 255.0;
    let tg = tint[1] as f32 / 255.0;
    let tb = tint[2] as f32 / 255.0;

    for pixel in img.pixels_mut() {
        pixel[0] = ((pixel[0] as f32 / 255.0) * tr * 255.0).round() as u8;
        pixel[1] = ((pixel[1] as f32 / 255.0) * tg * 255.0).round() as u8;
        pixel[2] = ((pixel[2] as f32 / 255.0) * tb * 255.0).round() as u8;
        // pixel[3] (alpha) stays unchanged
    }
}

pub fn copy_dir(src: &PathBuf, dst: &PathBuf) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let dest_path = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir(&entry.path(), &dest_path)?;
        } else {
            std::fs::copy(entry.path(), &dest_path)?;
        }
    }
    Ok(())
}

pub fn bytes_to_human_readable(bytes: f32) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut size = bytes;
    let mut unit_index = 0;
    while size >= 1024.0 && unit_index < UNITS.len() - 1 {
        size /= 1024.0;
        unit_index += 1;
    }
    format!("{:.2} {}", size, UNITS[unit_index])
}

pub fn platform_key() -> String {
    let os = if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "unknown"
    };

    let arch = if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "unknown"
    };

    format!("{os}_{arch}")
}

#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    pub latest: Latest,
    pub base: String,
    pub versions: HashMap<Version, VersionEntry>,
}

impl Manifest {
    pub fn get_chosen_version_entry<'a>(
        &'a self,
        choice: VersionChoice,
    ) -> Option<&'a VersionEntry> {
        self.versions.get(&self.get_chosen_version(choice)?)
    }

    pub fn get_chosen_version(&self, choice: VersionChoice) -> Option<Version> {
        match choice {
            VersionChoice::Latest => self.get_latest_version(),
            VersionChoice::Specific(v) => Some(v),
        }
    }

    pub fn get_latest_version(&self) -> Option<Version> {
        self.latest
            .stable
            .as_ref()
            .or(self.latest.gamma.as_ref())
            .or(self.latest.beta.as_ref())
            .or(self.latest.alpha.as_ref())
            .copied()
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Latest {
    pub gamma: Option<Version>,
    pub beta: Option<Version>,
    pub alpha: Option<Version>,
    pub stable: Option<Version>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VersionEntry {
    pub files: HashMap<String, String>,
    pub uploaded_on: String,
    pub real_name: Option<String>,
}
