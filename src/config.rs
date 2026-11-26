use crate::config::theme::Theme;


pub mod theme;


#[derive(Debug, Clone, Default)]
pub struct Config {
    pub theme: Theme,
}