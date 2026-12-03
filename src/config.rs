use std::path::Path;
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use crate::config::theme::Theme;
use std::path::PathBuf;

pub const SUPPORTED_LANGS: [(&'static str, &'static str); 2] = [
    ("en", "English"),
    ("ru", "Русский"),
];

pub mod theme;


#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub theme: Theme,
    pub lang: String,
    pub recent: Vec<String>,
    pub volume: i32,
    pub mute: bool,
}

impl Config {
    pub fn insert_recent(&mut self, s: String) {
        if let Some(idx) = self.recent.iter().position(|el| el == &s) {
            self.recent.remove(idx);
        }
        self.recent.insert(0, s);
        if self.recent.len() > 15 {self.recent.pop();}
    }

    pub fn set_lang(&mut self, lang: &str) {
        self.lang = lang.to_string();
    }
}

impl Default for Config {
    fn default() -> Self {
        let locale = sys_locale::get_locale().unwrap_or_default();
        let lang = locale.split(['-', '_']).next().unwrap_or("");
        Self {
            theme: Default::default(),
            lang: lang.to_string(),
            recent: Default::default(),
            volume: 0,
            mute: true,
        }
    }
}

pub struct ConfigStore {
    pub data: Config,
    path: Option<PathBuf>,
}

impl ConfigStore {
    pub fn load() -> Self {
        let path = ProjectDirs::from("", "livedox", "vexan")
            .map(|dirs| dirs.config_dir().join("config.toml"));

        let mut data: Config = path
            .as_deref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default();

        data.sound_volume = data.sound_volume.clamp(0, 100);

        Self { data, path }
    }

    pub fn save(&self) -> std::io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };

        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let content = toml::to_string_pretty(&self.data)
            .map_err(|e| std::io::Error::new(
                std::io::ErrorKind::InvalidData, e
            ))?;

        std::fs::write(path, content)
    }
}