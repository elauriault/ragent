use std::collections::HashMap;
use std::env;
use std::fs;
use std::io;

use thiserror::Error;

use crate::calibration::{self, CalibrationError};
use crate::context::ContextLimit;

const ENV_FILE: &str = ".env";
const MAX_IMAGES: &str = "AGENT_MAX_IMAGES";
const DEFAULT_MAX_IMAGES: usize = 8;
const CONTEXT_SIZE: &str = "AGENT_CONTEXT_SIZE";

pub struct Config {
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    /// How many images the model accepts in one request.
    pub max_images: usize,
    /// How many tokens fit in the model's context, if the user said so.
    pub context_size: Option<usize>,
    pub context_limit: ContextLimit,
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("{0} is not set in the environment or in {ENV_FILE}")]
    Missing(&'static str),
    #[error("cannot read {ENV_FILE}")]
    Unreadable(#[source] io::Error),
    // Holds only the line number: the line itself may contain the API key.
    #[error("{ENV_FILE} line {0} is not in the form NAME=value")]
    MalformedLine(usize),
    #[error("{0} is not a whole number")]
    NotANumber(&'static str),
    #[error("{CONTEXT_SIZE} must be at least 1000 tokens")]
    TinyContext,
    #[error(transparent)]
    Calibration(#[from] CalibrationError),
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
        let max_images = match optional(MAX_IMAGES) {
            Some(number) => number
                .parse()
                .map_err(|_| ConfigError::NotANumber(MAX_IMAGES))?,
            None => DEFAULT_MAX_IMAGES,
        };
        let context_size = match optional(CONTEXT_SIZE) {
            Some(number) => Some(
                number
                    .parse()
                    .map_err(|_| ConfigError::NotANumber(CONTEXT_SIZE))?,
            ),
            None => None,
        };
        if context_size.is_some_and(|size: usize| size < 1000) {
            return Err(ConfigError::TinyContext);
        }
        let mut required = |name| optional(name).ok_or(ConfigError::Missing(name));

        let base_url = required("AGENT_BASE_URL")?;
        let model = required("AGENT_MODEL")?;
        let context_limit = match calibration::saved(&base_url, &model)? {
            Some(tokens) => ContextLimit::calibrated(tokens, context_size),
            None => ContextLimit::default_for(context_size),
        };

        Ok(Self {
            base_url,
            model,
            api_key,
            max_images,
            context_size,
            context_limit,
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
