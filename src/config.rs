use std::env;
use std::error::Error;
use std::fmt;

pub struct Config {
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
}

#[derive(Debug)]
pub enum ConfigError {
    Missing(&'static str),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(name) => write!(f, "{name} is not set"),
        }
    }
}

impl Error for ConfigError {}

impl Config {
    pub fn load() -> Result<Self, ConfigError> {
        let optional = |name| env::var(name).ok().filter(|value| !value.is_empty());
        let required = |name| optional(name).ok_or(ConfigError::Missing(name));

        Ok(Self {
            base_url: required("AGENT_BASE_URL")?,
            model: required("AGENT_MODEL")?,
            api_key: optional("AGENT_API_KEY"),
        })
    }
}
