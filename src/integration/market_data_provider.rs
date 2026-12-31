use std::fmt;

use chrono::NaiveDate;
use rust_decimal::Decimal;

use crate::domain::asset::Asset;

#[derive(Debug)]
pub struct DailyClose {
    pub date: NaiveDate,
    pub close: Decimal,
}

pub trait MarketDataProvider {
    async fn fetch_close(&self, asset: &Asset) -> Result<DailyClose, FetchError>;
}

#[derive(Debug)]
pub enum FetchError {
    NotFound(String),
    NotSupported(String),
    QuotaExhausted(String),
    Other(anyhow::Error),
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(reason) => write!(f, "asset not found: {reason}"),
            Self::NotSupported(reason) => write!(f, "asset not supported: {reason}"),
            Self::QuotaExhausted(reason) => write!(f, "quota exhausted: {reason}"),
            // TODO: Better word here than "provider"
            Self::Other(err) => write!(f, "provider error: {err}"),
        }
    }
}

impl std::error::Error for FetchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Other(err) => Some(err.as_ref()),
            Self::NotFound(_) | Self::NotSupported(_) | Self::QuotaExhausted(_) => None,
        }
    }
}

impl From<anyhow::Error> for FetchError {
    fn from(err: anyhow::Error) -> Self {
        Self::Other(err)
    }
}

impl From<reqwest::Error> for FetchError {
    fn from(err: reqwest::Error) -> Self {
        Self::Other(err.into())
    }
}

impl From<serde_json::Error> for FetchError {
    fn from(err: serde_json::Error) -> Self {
        Self::Other(err.into())
    }
}

impl From<reqwest_middleware::Error> for FetchError {
    fn from(err: reqwest_middleware::Error) -> Self {
        Self::Other(err.into())
    }
}
