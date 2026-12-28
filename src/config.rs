use std::collections::HashMap;
use std::env;
use std::error::Error;
use std::fmt;
use std::fs;
use std::io;

const ENV_FILE: &str = ".env";

pub struct Config {
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
}

#[derive(Debug)]
pub enum ConfigError {
    Missing(&'static str),
    Unreadable(io::Error),
    // Holds only the line number: the line itself may contain the API key.
    MalformedLine(usize),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(name) => {
                write!(f, "{name} is not set in the environment or in {ENV_FILE}")
            }
            Self::Unreadable(_) => write!(f, "cannot read {ENV_FILE}"),
            Self::MalformedLine(number) => {
                write!(f, "{ENV_FILE} line {number} is not in the form NAME=value")
            }
        }
    }
}

impl Error for ConfigError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Unreadable(error) => Some(error),
            Self::Missing(_) | Self::MalformedLine(_) => None,
        }
    }
}

impl Config {
    /// Reads the settings from the environment, then from `.env` in the current directory.
    pub fn load() -> Result<Self, ConfigError> {
        let mut file = read_env_file()?;
        let mut optional = |name| {
            env::var(name)
                .ok()
                .filter(|value| !value.is_empty())
                .or_else(|| file.remove(name))
                .filter(|value| !value.is_empty())
        };
        let api_key = optional("AGENT_API_KEY");
        let mut required = |name| optional(name).ok_or(ConfigError::Missing(name));

        Ok(Self {
            base_url: required("AGENT_BASE_URL")?,
            model: required("AGENT_MODEL")?,
            api_key,
        })
    }
}

fn read_env_file() -> Result<HashMap<String, String>, ConfigError> {
    match fs::read_to_string(ENV_FILE) {
        Ok(contents) => parse(&contents),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(HashMap::new()),
        Err(error) => Err(ConfigError::Unreadable(error)),
    }
}

fn parse(contents: &str) -> Result<HashMap<String, String>, ConfigError> {
    contents
        .lines()
        .enumerate()
        .map(|(index, line)| (index + 1, line.trim()))
        .filter(|(_, line)| !line.is_empty() && !line.starts_with('#'))
        .map(|(number, line)| {
            let (name, value) = line
                .split_once('=')
                .ok_or(ConfigError::MalformedLine(number))?;
            Ok((name.trim().to_string(), unquote(value.trim()).to_string()))
        })
        .collect()
}

fn unquote(value: &str) -> &str {
    ['"', '\'']
        .into_iter()
        .find_map(|quote| value.strip_prefix(quote)?.strip_suffix(quote))
        .unwrap_or(value)
}
