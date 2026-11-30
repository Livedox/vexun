use std::error::Error;

use image::ImageReader;
use image::imageops::FilterType;
use material_colors::{color::Rgb, theme::ThemeBuilder};
use material_colors::scheme::Scheme;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Theme {
    pub mode: ThemeMode,
    pub color: ThemeColor,
}

impl Theme {
    pub fn schema(&self) -> Scheme {
        if self.is_light() {
            match self.color {
                ThemeColor::Peach => PEACH.clone(),
                ThemeColor::Mint => MINT.clone(),
                ThemeColor::Hydrangea => HYDRANGEA.clone(),
                ThemeColor::Wallpaper(seed) => {
                    let theme = ThemeBuilder::with_source(seed).build();
                    theme.schemes.light
                },
            }
        } else {
            match self.color {
                ThemeColor::Peach => DARK_PEACH.clone(),
                ThemeColor::Mint => DARK_MINT.clone(),
                ThemeColor::Hydrangea => DARK_HYDRANGEA.clone(),
                ThemeColor::Wallpaper(seed) => {
                    let theme = ThemeBuilder::with_source(seed).build();
                    theme.schemes.dark
                },
            }
        }
    }


    pub fn is_light(&self) -> bool {
        match self.mode {
            ThemeMode::Light => true,
            ThemeMode::Dark => false,
            ThemeMode::System => {
                if let Ok(m) = dark_light::detect() {
                    match m {
                        dark_light::Mode::Dark => false,
                        dark_light::Mode::Light => true,
                        dark_light::Mode::Unspecified => true,
                    }
                } else {
                    true
                }
            },
        }
    }

    pub fn set_from_wallpaper(&mut self) -> Result<(), Box<dyn Error>> {
        let path = get_current_wallpaper().ok_or("No wallpapers found")?;
        let data = ImageReader::open(path)?
            .with_guessed_format()?
            .decode()?
            .resize(128, 128, FilterType::Nearest)
            .into_rgb8()
            .into_raw()
            .as_chunks::<3>()
            .0
            .iter()
            .map(|&[red, green, blue]| Rgb::new(red, green, blue))
            .collect::<Vec<_>>();
        
        let color = material_colors::image::extract_color(&data);
        self.color = ThemeColor::Wallpaper(color);
        Ok(())
    } 

    pub fn set_peach(&mut self) {self.color = ThemeColor::Peach}
    pub fn set_mint(&mut self) {self.color = ThemeColor::Mint}
    pub fn set_hydrangea(&mut self) {self.color = ThemeColor::Hydrangea}
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub enum ThemeMode {
    Light,
    Dark,
    #[default]
    System,
}

#[derive(Debug, Clone, Default, Copy, Serialize, Deserialize)]
pub enum ThemeColor {
    #[default]
    Peach,
    Mint,
    Hydrangea,
    Wallpaper(Rgb),
}

use std::path::PathBuf;
use std::process::Command;

pub fn get_current_wallpaper() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        return get_windows_wallpaper();
    }

    #[cfg(target_os = "macos")]
    {
        return get_macos_wallpaper();
    }

    #[cfg(target_os = "linux")]
    {
        return get_linux_wallpaper();
    }

    #[allow(unreachable_code)]
    None
}

#[cfg(target_os = "windows")]
fn get_windows_wallpaper() -> Option<PathBuf> {
    if let Ok(appdata) = std::env::var("APPDATA") {
        let transcoded = PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Themes")
            .join("TranscodedWallpaper");
        if transcoded.is_file() {
            return Some(transcoded);
        }
    }

    let output = Command::new("reg")
        .args(["query", r"HKCU\Control Panel\Desktop", "/v", "WallPaper"])
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        if let Some((_, val)) = line.split_once("REG_SZ") {
            let p = PathBuf::from(val.trim());
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn get_macos_wallpaper() -> Option<PathBuf> {
    let output = Command::new("osascript")
        .args([
            "-e",
            "tell application \"System Events\" to POSIX path of (picture of current desktop as alias)",
        ])
        .output()
        .ok()?;

    if output.status.success() {
        let raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let p = PathBuf::from(raw);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn get_linux_wallpaper() -> Option<PathBuf> {
    let color_scheme = Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "color-scheme"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();

    let keys = if color_scheme.contains("prefer-dark") {
        ["picture-uri-dark", "picture-uri"]
    } else {
        ["picture-uri", "picture-uri-dark"]
    };

    for key in keys {
        if let Ok(out) = Command::new("gsettings")
            .args(["get", "org.gnome.desktop.background", key])
            .output()
        {
            if out.status.success() {
                let raw = String::from_utf8_lossy(&out.stdout)
                    .trim()
                    .trim_matches('\'')
                    .to_string();
                let cleaned = raw.strip_prefix("file://").unwrap_or(&raw);
                let p = PathBuf::from(cleaned.replace("%20", " "));
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }

    if let Ok(home) = std::env::var("HOME") {
        let kde_cfg = PathBuf::from(&home).join(".config/plasma-org.kde.plasma.desktop-appletsrc");
        if let Ok(content) = std::fs::read_to_string(kde_cfg) {
            for line in content.lines() {
                if let Some(val) = line.strip_prefix("Image=") {
                    let cleaned = val.trim().strip_prefix("file://").unwrap_or(val.trim());
                    let p = PathBuf::from(cleaned.replace("%20", " "));
                    if p.is_file() {
                        return Some(p);
                    }
                }
            }
        }
    }

    if let Ok(out) = Command::new("xfconf-query")
        .args([
            "-c",
            "xfce4-desktop",
            "-p",
            "/backdrop/screen0/monitor0/workspace0/last-image",
        ])
        .output()
    {
        if out.status.success() {
            let p = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
            if p.is_file() {
                return Some(p);
            }
        }
    }

    None
}


pub const PEACH: Scheme = Scheme::new(
    Rgb::new(0xE0, 0x7A, 0x5F), // primary
    Rgb::new(0xFF, 0xFF, 0xFF), // on_primary
    Rgb::new(0xFF, 0xDB, 0xCF), // primary_container
    Rgb::new(0x3D, 0x1A, 0x10), // on_primary_container
    Rgb::new(0xFF, 0xB5, 0x9F), // inverse_primary
    Rgb::new(0xFF, 0xDB, 0xCF), // primary_fixed
    Rgb::new(0xFF, 0xB5, 0x9F), // primary_fixed_dim
    Rgb::new(0x3D, 0x1A, 0x10), // on_primary_fixed
    Rgb::new(0x7D, 0x3B, 0x2A), // on_primary_fixed_variant
    Rgb::new(0xF2, 0xA6, 0x8A), // secondary
    Rgb::new(0x3D, 0x1A, 0x10), // on_secondary
    Rgb::new(0xFF, 0xE8, 0xDF), // secondary_container
    Rgb::new(0x3D, 0x1A, 0x10), // on_secondary_container
    Rgb::new(0xFF, 0xE8, 0xDF), // secondary_fixed
    Rgb::new(0xF2, 0xA6, 0x8A), // secondary_fixed_dim
    Rgb::new(0x3D, 0x1A, 0x10), // on_secondary_fixed
    Rgb::new(0x7D, 0x3B, 0x2A), // on_secondary_fixed_variant
    Rgb::new(0xD9, 0x8E, 0x73), // tertiary
    Rgb::new(0xFF, 0xFF, 0xFF), // on_tertiary
    Rgb::new(0xFF, 0xD8, 0xC9), // tertiary_container
    Rgb::new(0x3D, 0x1A, 0x10), // on_tertiary_container
    Rgb::new(0xFF, 0xD8, 0xC9), // tertiary_fixed
    Rgb::new(0xD9, 0x8E, 0x73), // tertiary_fixed_dim
    Rgb::new(0x3D, 0x1A, 0x10), // on_tertiary_fixed
    Rgb::new(0x7D, 0x3B, 0x2A), // on_tertiary_fixed_variant
    Rgb::new(0xBA, 0x1A, 0x1A), // error
    Rgb::new(0xFF, 0xFF, 0xFF), // on_error
    Rgb::new(0xFF, 0xDA, 0xD6), // error_container
    Rgb::new(0x41, 0x00, 0x02), // on_error_container
    Rgb::new(0xE8, 0xD6, 0xCF), // surface_dim
    Rgb::new(0xFF, 0xF8, 0xF5), // surface
    Rgb::new(0xE0, 0x7A, 0x5F), // surface_tint
    Rgb::new(0xFF, 0xF8, 0xF5), // surface_bright
    Rgb::new(0xFF, 0xFF, 0xFF), // surface_container_lowest
    Rgb::new(0xFF, 0xF1, 0xEB), // surface_container_low
    Rgb::new(0xFC, 0xEA, 0xE2), // surface_container
    Rgb::new(0xF6, 0xE4, 0xDC), // surface_container_high
    Rgb::new(0xF0, 0xDE, 0xD6), // surface_container_highest
    Rgb::new(0x20, 0x1A, 0x18), // on_surface
    Rgb::new(0x53, 0x43, 0x3E), // on_surface_variant
    Rgb::new(0x85, 0x73, 0x6D), // outline
    Rgb::new(0xD8, 0xC2, 0xB9), // outline_variant
    Rgb::new(0x36, 0x2F, 0x2C), // inverse_surface
    Rgb::new(0xFB, 0xEE, 0xE9), // inverse_on_surface
    Rgb::new(0xF5, 0xDE, 0xD4), // surface_variant
    Rgb::new(0xFF, 0xF8, 0xF5), // background
    Rgb::new(0x20, 0x1A, 0x18), // on_background
    Rgb::new(0x00, 0x00, 0x00), // shadow
    Rgb::new(0x00, 0x00, 0x00), // scrim
);


pub const DARK_PEACH: Scheme = Scheme::new(
    Rgb::new(0xFF, 0xB5, 0x9F), // primary
    Rgb::new(0x5C, 0x19, 0x00), // on_primary
    Rgb::new(0x7D, 0x3B, 0x2A), // primary_container
    Rgb::new(0xFF, 0xDB, 0xCF), // on_primary_container
    Rgb::new(0xE0, 0x7A, 0x5F), // inverse_primary
    Rgb::new(0xFF, 0xDB, 0xCF), // primary_fixed
    Rgb::new(0xFF, 0xB5, 0x9F), // primary_fixed_dim
    Rgb::new(0x3D, 0x1A, 0x10), // on_primary_fixed
    Rgb::new(0x7D, 0x3B, 0x2A), // on_primary_fixed_variant
    Rgb::new(0xE0, 0xC0, 0xB5), // secondary
    Rgb::new(0x3D, 0x2A, 0x22), // on_secondary
    Rgb::new(0x5C, 0x40, 0x36), // secondary_container
    Rgb::new(0xFF, 0xE8, 0xDF), // on_secondary_container
    Rgb::new(0xFF, 0xE8, 0xDF), // secondary_fixed
    Rgb::new(0xE0, 0xC0, 0xB5), // secondary_fixed_dim
    Rgb::new(0x3D, 0x1A, 0x10), // on_secondary_fixed
    Rgb::new(0x5C, 0x40, 0x36), // on_secondary_fixed_variant
    Rgb::new(0xE8, 0xC0, 0xB0), // tertiary
    Rgb::new(0x3D, 0x1A, 0x10), // on_tertiary
    Rgb::new(0x5C, 0x3A, 0x2A), // tertiary_container
    Rgb::new(0xFF, 0xD8, 0xC9), // on_tertiary_container
    Rgb::new(0xFF, 0xD8, 0xC9), // tertiary_fixed
    Rgb::new(0xE8, 0xC0, 0xB0), // tertiary_fixed_dim
    Rgb::new(0x3D, 0x1A, 0x10), // on_tertiary_fixed
    Rgb::new(0x5C, 0x3A, 0x2A), // on_tertiary_fixed_variant
    Rgb::new(0xFF, 0xB4, 0xAB), // error
    Rgb::new(0x69, 0x00, 0x05), // on_error
    Rgb::new(0x93, 0x00, 0x0A), // error_container
    Rgb::new(0xFF, 0xDA, 0xD6), // on_error_container
    Rgb::new(0x1A, 0x12, 0x10), // surface_dim
    Rgb::new(0x1A, 0x12, 0x10), // surface
    Rgb::new(0xFF, 0xB5, 0x9F), // surface_tint
    Rgb::new(0x42, 0x30, 0x2A), // surface_bright
    Rgb::new(0x14, 0x0D, 0x0B), // surface_container_lowest
    Rgb::new(0x22, 0x1A, 0x17), // surface_container_low
    Rgb::new(0x26, 0x1E, 0x1B), // surface_container
    Rgb::new(0x31, 0x28, 0x25), // surface_container_high
    Rgb::new(0x3C, 0x33, 0x2F), // surface_container_highest
    Rgb::new(0xF0, 0xDE, 0xD6), // on_surface
    Rgb::new(0xD8, 0xC2, 0xB9), // on_surface_variant
    Rgb::new(0xA0, 0x8C, 0x85), // outline
    Rgb::new(0x53, 0x43, 0x3E), // outline_variant
    Rgb::new(0xF0, 0xDE, 0xD6), // inverse_surface
    Rgb::new(0x36, 0x2F, 0x2C), // inverse_on_surface
    Rgb::new(0x53, 0x43, 0x3E), // surface_variant
    Rgb::new(0x1A, 0x12, 0x10), // background
    Rgb::new(0xF0, 0xDE, 0xD6), // on_background
    Rgb::new(0x00, 0x00, 0x00), // shadow
    Rgb::new(0x00, 0x00, 0x00), // scrim
);


pub const MINT: Scheme = Scheme::new(
    Rgb::new(0x4C, 0xAF, 0x7D), // primary
    Rgb::new(0xFF, 0xFF, 0xFF), // on_primary
    Rgb::new(0xB8, 0xF0, 0xD0), // primary_container
    Rgb::new(0x00, 0x21, 0x0F), // on_primary_container
    Rgb::new(0x00, 0x7D, 0x4E), // inverse_primary
    Rgb::new(0xB8, 0xF0, 0xD0), // primary_fixed
    Rgb::new(0x8F, 0xD4, 0xAE), // primary_fixed_dim
    Rgb::new(0x00, 0x21, 0x0F), // on_primary_fixed
    Rgb::new(0x00, 0x53, 0x33), // on_primary_fixed_variant
    Rgb::new(0x7A, 0x9E, 0x89), // secondary
    Rgb::new(0xFF, 0xFF, 0xFF), // on_secondary
    Rgb::new(0xD9, 0xF2, 0xE1), // secondary_container
    Rgb::new(0x0C, 0x1F, 0x14), // on_secondary_container
    Rgb::new(0xD9, 0xF2, 0xE1), // secondary_fixed
    Rgb::new(0x7A, 0x9E, 0x89), // secondary_fixed_dim
    Rgb::new(0x0C, 0x1F, 0x14), // on_secondary_fixed
    Rgb::new(0x2E, 0x4F, 0x3A), // on_secondary_fixed_variant
    Rgb::new(0x5C, 0xB8, 0xB0), // tertiary
    Rgb::new(0xFF, 0xFF, 0xFF), // on_tertiary
    Rgb::new(0xC0, 0xF0, 0xEB), // tertiary_container
    Rgb::new(0x00, 0x24, 0x22), // on_tertiary_container
    Rgb::new(0xC0, 0xF0, 0xEB), // tertiary_fixed
    Rgb::new(0x5C, 0xB8, 0xB0), // tertiary_fixed_dim
    Rgb::new(0x00, 0x24, 0x22), // on_tertiary_fixed
    Rgb::new(0x00, 0x4F, 0x4A), // on_tertiary_fixed_variant
    Rgb::new(0xBA, 0x1A, 0x1A), // error
    Rgb::new(0xFF, 0xFF, 0xFF), // on_error
    Rgb::new(0xFF, 0xDA, 0xD6), // error_container
    Rgb::new(0x41, 0x00, 0x02), // on_error_container
    Rgb::new(0xD4, 0xE8, 0xDC), // surface_dim
    Rgb::new(0xF2, 0xFB, 0xF5), // surface
    Rgb::new(0x4C, 0xAF, 0x7D), // surface_tint
    Rgb::new(0xF2, 0xFB, 0xF5), // surface_bright
    Rgb::new(0xFF, 0xFF, 0xFF), // surface_container_lowest
    Rgb::new(0xEC, 0xF7, 0xF0), // surface_container_low
    Rgb::new(0xE6, 0xF3, 0xEA), // surface_container
    Rgb::new(0xE0, 0xEE, 0xE5), // surface_container_high
    Rgb::new(0xDA, 0xE8, 0xDF), // surface_container_highest
    Rgb::new(0x19, 0x1C, 0x1A), // on_surface
    Rgb::new(0x3F, 0x49, 0x44), // on_surface_variant
    Rgb::new(0x6F, 0x79, 0x72), // outline
    Rgb::new(0xBE, 0xC9, 0xC0), // outline_variant
    Rgb::new(0x2E, 0x31, 0x30), // inverse_surface
    Rgb::new(0xEF, 0xF1, 0xEF), // inverse_on_surface
    Rgb::new(0xD4, 0xE8, 0xDC), // surface_variant
    Rgb::new(0xF2, 0xFB, 0xF5), // background
    Rgb::new(0x19, 0x1C, 0x1A), // on_background
    Rgb::new(0x00, 0x00, 0x00), // shadow
    Rgb::new(0x00, 0x00, 0x00), // scrim
);


pub const DARK_MINT: Scheme = Scheme::new(
    Rgb::new(0x8F, 0xD4, 0xAE), // primary
    Rgb::new(0x00, 0x3A, 0x25), // on_primary
    Rgb::new(0x00, 0x53, 0x33), // primary_container
    Rgb::new(0xB8, 0xF0, 0xD0), // on_primary_container
    Rgb::new(0x4C, 0xAF, 0x7D), // inverse_primary
    Rgb::new(0xB8, 0xF0, 0xD0), // primary_fixed
    Rgb::new(0x8F, 0xD4, 0xAE), // primary_fixed_dim
    Rgb::new(0x00, 0x21, 0x0F), // on_primary_fixed
    Rgb::new(0x00, 0x53, 0x33), // on_primary_fixed_variant
    Rgb::new(0x9E, 0xC0, 0xAD), // secondary
    Rgb::new(0x0C, 0x1F, 0x14), // on_secondary
    Rgb::new(0x2E, 0x4F, 0x3A), // secondary_container
    Rgb::new(0xD9, 0xF2, 0xE1), // on_secondary_container
    Rgb::new(0xD9, 0xF2, 0xE1), // secondary_fixed
    Rgb::new(0x9E, 0xC0, 0xAD), // secondary_fixed_dim
    Rgb::new(0x0C, 0x1F, 0x14), // on_secondary_fixed
    Rgb::new(0x2E, 0x4F, 0x3A), // on_secondary_fixed_variant
    Rgb::new(0x88, 0xD8, 0xD0), // tertiary
    Rgb::new(0x00, 0x3A, 0x36), // on_tertiary
    Rgb::new(0x00, 0x4F, 0x4A), // tertiary_container
    Rgb::new(0xC0, 0xF0, 0xEB), // on_tertiary_container
    Rgb::new(0xC0, 0xF0, 0xEB), // tertiary_fixed
    Rgb::new(0x88, 0xD8, 0xD0), // tertiary_fixed_dim
    Rgb::new(0x00, 0x24, 0x22), // on_tertiary_fixed
    Rgb::new(0x00, 0x4F, 0x4A), // on_tertiary_fixed_variant
    Rgb::new(0xFF, 0xB4, 0xAB), // error
    Rgb::new(0x69, 0x00, 0x05), // on_error
    Rgb::new(0x93, 0x00, 0x0A), // error_container
    Rgb::new(0xFF, 0xDA, 0xD6), // on_error_container
    Rgb::new(0x0F, 0x15, 0x11), // surface_dim
    Rgb::new(0x0F, 0x15, 0x11), // surface
    Rgb::new(0x8F, 0xD4, 0xAE), // surface_tint
    Rgb::new(0x35, 0x3B, 0x37), // surface_bright
    Rgb::new(0x0A, 0x0F, 0x0C), // surface_container_lowest
    Rgb::new(0x17, 0x1D, 0x19), // surface_container_low
    Rgb::new(0x1B, 0x21, 0x1D), // surface_container
    Rgb::new(0x25, 0x2B, 0x27), // surface_container_high
    Rgb::new(0x30, 0x36, 0x32), // surface_container_highest
    Rgb::new(0xDF, 0xE4, 0xDF), // on_surface
    Rgb::new(0xBE, 0xC9, 0xC0), // on_surface_variant
    Rgb::new(0x89, 0x93, 0x8B), // outline
    Rgb::new(0x3F, 0x49, 0x44), // outline_variant
    Rgb::new(0xDF, 0xE4, 0xDF), // inverse_surface
    Rgb::new(0x2E, 0x31, 0x30), // inverse_on_surface
    Rgb::new(0x3F, 0x49, 0x44), // surface_variant
    Rgb::new(0x0F, 0x15, 0x11), // background
    Rgb::new(0xDF, 0xE4, 0xDF), // on_background
    Rgb::new(0x00, 0x00, 0x00), // shadow
    Rgb::new(0x00, 0x00, 0x00), // scrim
);


pub const HYDRANGEA: Scheme = Scheme::new(
    Rgb::new(0x5B, 0x8D, 0xEF), // primary
    Rgb::new(0xFF, 0xFF, 0xFF), // on_primary
    Rgb::new(0xD8, 0xE2, 0xFF), // primary_container
    Rgb::new(0x00, 0x1A, 0x41), // on_primary_container
    Rgb::new(0xAD, 0xC6, 0xFF), // inverse_primary
    Rgb::new(0xD8, 0xE2, 0xFF), // primary_fixed
    Rgb::new(0xAD, 0xC6, 0xFF), // primary_fixed_dim
    Rgb::new(0x00, 0x1A, 0x41), // on_primary_fixed
    Rgb::new(0x00, 0x45, 0x93), // on_primary_fixed_variant
    Rgb::new(0x8F, 0xA5, 0xC8), // secondary
    Rgb::new(0xFF, 0xFF, 0xFF), // on_secondary
    Rgb::new(0xDA, 0xE2, 0xFF), // secondary_container
    Rgb::new(0x0B, 0x1B, 0x36), // on_secondary_container
    Rgb::new(0xDA, 0xE2, 0xFF), // secondary_fixed
    Rgb::new(0x8F, 0xA5, 0xC8), // secondary_fixed_dim
    Rgb::new(0x0B, 0x1B, 0x36), // on_secondary_fixed
    Rgb::new(0x2B, 0x40, 0x5F), // on_secondary_fixed_variant
    Rgb::new(0x6E, 0xA8, 0xD8), // tertiary
    Rgb::new(0xFF, 0xFF, 0xFF), // on_tertiary
    Rgb::new(0xD0, 0xE4, 0xFF), // tertiary_container
    Rgb::new(0x00, 0x1D, 0x35), // on_tertiary_container
    Rgb::new(0xD0, 0xE4, 0xFF), // tertiary_fixed
    Rgb::new(0x6E, 0xA8, 0xD8), // tertiary_fixed_dim
    Rgb::new(0x00, 0x1D, 0x35), // on_tertiary_fixed
    Rgb::new(0x00, 0x45, 0x6B), // on_tertiary_fixed_variant
    Rgb::new(0xBA, 0x1A, 0x1A), // error
    Rgb::new(0xFF, 0xFF, 0xFF), // on_error
    Rgb::new(0xFF, 0xDA, 0xD6), // error_container
    Rgb::new(0x41, 0x00, 0x02), // on_error_container
    Rgb::new(0xD5, 0xE3, 0xFA), // surface_dim
    Rgb::new(0xF8, 0xF9, 0xFF), // surface
    Rgb::new(0x5B, 0x8D, 0xEF), // surface_tint
    Rgb::new(0xF8, 0xF9, 0xFF), // surface_bright
    Rgb::new(0xFF, 0xFF, 0xFF), // surface_container_lowest
    Rgb::new(0xF2, 0xF3, 0xFB), // surface_container_low
    Rgb::new(0xEC, 0xEE, 0xF5), // surface_container
    Rgb::new(0xE6, 0xE8, 0xF0), // surface_container_high
    Rgb::new(0xE0, 0xE2, 0xEA), // surface_container_highest
    Rgb::new(0x18, 0x1B, 0x21), // on_surface
    Rgb::new(0x44, 0x47, 0x51), // on_surface_variant
    Rgb::new(0x74, 0x77, 0x81), // outline
    Rgb::new(0xC4, 0xC6, 0xD0), // outline_variant
    Rgb::new(0x2E, 0x30, 0x36), // inverse_surface
    Rgb::new(0xEF, 0xF0, 0xF7), // inverse_on_surface
    Rgb::new(0xD5, 0xE3, 0xFA), // surface_variant
    Rgb::new(0xF8, 0xF9, 0xFF), // background
    Rgb::new(0x18, 0x1B, 0x21), // on_background
    Rgb::new(0x00, 0x00, 0x00), // shadow
    Rgb::new(0x00, 0x00, 0x00), // scrim
);


pub const DARK_HYDRANGEA: Scheme = Scheme::new(
    Rgb::new(0xAD, 0xC6, 0xFF), // primary
    Rgb::new(0x00, 0x2E, 0x6B), // on_primary
    Rgb::new(0x00, 0x45, 0x93), // primary_container
    Rgb::new(0xD8, 0xE2, 0xFF), // on_primary_container
    Rgb::new(0x5B, 0x8D, 0xEF), // inverse_primary
    Rgb::new(0xD8, 0xE2, 0xFF), // primary_fixed
    Rgb::new(0xAD, 0xC6, 0xFF), // primary_fixed_dim
    Rgb::new(0x00, 0x1A, 0x41), // on_primary_fixed
    Rgb::new(0x00, 0x45, 0x93), // on_primary_fixed_variant
    Rgb::new(0xB8, 0xC6, 0xE3), // secondary
    Rgb::new(0x21, 0x31, 0x4B), // on_secondary
    Rgb::new(0x2B, 0x40, 0x5F), // secondary_container
    Rgb::new(0xDA, 0xE2, 0xFF), // on_secondary_container
    Rgb::new(0xDA, 0xE2, 0xFF), // secondary_fixed
    Rgb::new(0xB8, 0xC6, 0xE3), // secondary_fixed_dim
    Rgb::new(0x0B, 0x1B, 0x36), // on_secondary_fixed
    Rgb::new(0x2B, 0x40, 0x5F), // on_secondary_fixed_variant
    Rgb::new(0x9C, 0xC8, 0xF0), // tertiary
    Rgb::new(0x00, 0x32, 0x51), // on_tertiary
    Rgb::new(0x00, 0x45, 0x6B), // tertiary_container
    Rgb::new(0xD0, 0xE4, 0xFF), // on_tertiary_container
    Rgb::new(0xD0, 0xE4, 0xFF), // tertiary_fixed
    Rgb::new(0x9C, 0xC8, 0xF0), // tertiary_fixed_dim
    Rgb::new(0x00, 0x1D, 0x35), // on_tertiary_fixed
    Rgb::new(0x00, 0x45, 0x6B), // on_tertiary_fixed_variant
    Rgb::new(0xFF, 0xB4, 0xAB), // error
    Rgb::new(0x69, 0x00, 0x05), // on_error
    Rgb::new(0x93, 0x00, 0x0A), // error_container
    Rgb::new(0xFF, 0xDA, 0xD6), // on_error_container
    Rgb::new(0x10, 0x13, 0x19), // surface_dim
    Rgb::new(0x10, 0x13, 0x19), // surface
    Rgb::new(0xAD, 0xC6, 0xFF), // surface_tint
    Rgb::new(0x36, 0x39, 0x3F), // surface_bright
    Rgb::new(0x0B, 0x0E, 0x14), // surface_container_lowest
    Rgb::new(0x18, 0x1B, 0x21), // surface_container_low
    Rgb::new(0x1C, 0x1F, 0x25), // surface_container
    Rgb::new(0x27, 0x2A, 0x30), // surface_container_high
    Rgb::new(0x31, 0x35, 0x3B), // surface_container_highest
    Rgb::new(0xE2, 0xE2, 0xE9), // on_surface
    Rgb::new(0xC4, 0xC6, 0xD0), // on_surface_variant
    Rgb::new(0x8E, 0x90, 0x99), // outline
    Rgb::new(0x44, 0x47, 0x51), // outline_variant
    Rgb::new(0xE2, 0xE2, 0xE9), // inverse_surface
    Rgb::new(0x2E, 0x30, 0x36), // inverse_on_surface
    Rgb::new(0x44, 0x47, 0x51), // surface_variant
    Rgb::new(0x10, 0x13, 0x19), // background
    Rgb::new(0xE2, 0xE2, 0xE9), // on_background
    Rgb::new(0x00, 0x00, 0x00), // shadow
    Rgb::new(0x00, 0x00, 0x00), // scrim
);