use std::{cell::RefCell, path::Path};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use crate::config::theme::{Theme, ThemeColor, ThemeMode};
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
    pub muted: bool,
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
            volume: 50,
            muted: true,
        }
    }
}

pub struct ConfigStore {
    pub data: RefCell<Config>,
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

        data.volume = data.volume.clamp(0, 100);

        Self { data: RefCell::new(data), path }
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

    pub fn volume(&self) -> i32 {
        self.data.borrow().volume
    }

    pub fn volume_with_muted(&self) -> i32 {
        let data = self.data.borrow();
        if data.muted {0} else {data.volume} 
    }

    pub fn set_volume(&self, volume: i32) {
        {self.data.borrow_mut().volume = volume.clamp(0, 100);}
        let _ = self.save();
    }

    pub fn set_muted(&self, v: bool) {
        let mut data = self.data.borrow_mut();
        data.muted = v;
        drop(data);
        let _ = self.save();
    }

    pub fn toggle_muted(&self) {
        let mut data = self.data.borrow_mut();
        data.muted = !data.muted;
        drop(data);
        let _ = self.save();
    }

    pub fn insert_recent(&self, s: String) {
        {self.data.borrow_mut().insert_recent(s);}
        let _ = self.save();
    }

    pub fn set_lang(&self, lang: &str) {
        {self.data.borrow_mut().set_lang(lang);}
        let _ = self.save();
    }

    pub fn set_theme_mode(&self, m: ThemeMode) {
        let mut data = self.data.borrow_mut();
        data.theme.mode = m;
        drop(data);
        let _ = self.save();
    }

    pub fn set_theme_color(&self, c: ThemeColor) {
        let mut data = self.data.borrow_mut();
        data.theme.color = c;
        drop(data);
        let _ = self.save();
    }

    pub fn muted(&self) -> bool {self.data.borrow().muted}

    pub fn theme(&self) -> Theme {
        self.data.borrow().theme.clone()
    }

    pub fn lang(&self) -> String {
        self.data.borrow().lang.clone()
    }

    pub fn recent(&self) -> Vec<String> {
        self.data.borrow().recent.clone()
    }
}