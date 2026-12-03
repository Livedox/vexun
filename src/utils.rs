use std::path::PathBuf;
use std::process::Command;
use std::error::Error;
use image::ImageReader;
use image::imageops::FilterType;

pub fn fit_dimensions(src_w: u32, src_h: u32, max_size: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 || max_size == 0 {
        return (1, 1);
    }
    if src_w <= max_size && src_h <= max_size {
        return (src_w, src_h);
    }
    if src_w >= src_h {
        let dst_w = max_size;
        let dst_h = ((src_h as f64 / src_w as f64) * max_size as f64).round().max(1.0) as u32;
        (dst_w, dst_h)
    } else {
        let dst_h = max_size;
        let dst_w = ((src_w as f64 / src_h as f64) * max_size as f64).round().max(1.0) as u32;
        (dst_w, dst_h)
    }
}


pub fn fit_size(w0: u32, h0: u32, w: u32, h: u32) -> (u32, u32) {
    if w0 == 0 || h0 == 0 { return (w, h); }
    let scale = f64::min(w as f64 / w0 as f64, h as f64 / h0 as f64);
    (
        ((w0 as f64 * scale).round() as u32).max(1),
        ((h0 as f64 * scale).round() as u32).max(1),
    )
}


pub fn get_wallpaper_theme_color()
    -> Result<material_colors::color::Rgb, Box<dyn Error>>
{
    let path = get_current_wallpaper()
        .ok_or("No wallpapers found")?;
    let data = ImageReader::open(path)?
        .with_guessed_format()?
        .decode()?
        .resize(128, 128, FilterType::Nearest)
        .into_rgb8()
        .into_raw()
        .as_chunks::<3>()
        .0
        .iter()
        .map(|&[red, green, blue]| material_colors::color::Rgb::new(red, green, blue))
        .collect::<Vec<_>>();
    
    Ok(material_colors::image::extract_color(&data))
}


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