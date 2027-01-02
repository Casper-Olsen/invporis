use std::env;

use figment::{
    Figment,
    providers::{Format, Toml},
};
use serde::Deserialize;

use crate::{domain::currency::TargetCurrency, path::config_directory};

pub const OPENFIGI_API_KEY: &str = "INVPORIS_OPENFIGI_API_KEY";
pub const ALPHA_VANTAGE_API_KEY: &str = "INVPORIS_ALPHA_VANTAGE_API_KEY";
pub const EODHD_API_KEY: &str = "INVPORIS_EODHD_API_KEY";

#[derive(Debug)]
pub struct Config {
    pub target_currency: TargetCurrency,
    pub openfigi_api_key: Option<String>,
    pub alpha_vantage_api_key: Option<String>,
    pub eodhd_api_key: Option<String>,
}

// We don't want API keys stored in the config file, so we only read
// target_currency from it and read the API keys from env instead.
#[derive(Debug, Deserialize)]
struct FileConfig {
    #[serde(default = "default_target_currency")]
    target_currency: TargetCurrency,
}

impl Config {
    pub fn load() -> Result<Self, anyhow::Error> {
        let config_file = config_directory()?.join("config.toml");

        let file_config: FileConfig = Figment::new()
            .merge(Toml::file(config_file).required(false))
            .extract()?;

        // We read API keys directly from env instead of using Figment's Env
        // provider because we want the env var names as constants (so we can
        // also use them in error messages) and explicit control over which env
        // vars are read.
        // TODO: Add a test for this. That they match
        Ok(Self {
            target_currency: file_config.target_currency,
            openfigi_api_key: env::var(OPENFIGI_API_KEY).ok(),
            alpha_vantage_api_key: env::var(ALPHA_VANTAGE_API_KEY).ok(),
            eodhd_api_key: env::var(EODHD_API_KEY).ok(),
        })
    }
}

const fn default_target_currency() -> TargetCurrency {
    TargetCurrency::Dkk
}
