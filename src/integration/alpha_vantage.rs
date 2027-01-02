use anyhow::{Context, anyhow};
use chrono::NaiveDate;
use indexmap::IndexMap;
use reqwest_middleware::{ClientBuilder, ClientWithMiddleware};
use reqwest_retry::{RetryTransientMiddleware, policies::ExponentialBackoff};
use rust_decimal::Decimal;
use std::{
    sync::atomic::{self, AtomicBool},
    time::Duration,
};
use tokio::time::sleep;

use crate::{
    domain::asset::{Asset, Crypto},
    integration::market_data_provider::{DailyClose, FetchError, MarketDataProvider},
};

pub const ALPHA_VANTAGE_API_KEY: &str = "INVPORIS_ALPHA_VANTAGE_API_KEY";

// AlphaVantage has a a limit of one request per second with a free Api-key
const ALPHA_VANTAGE_REQUEST_DELAY_MS: u64 = 1_200;

const BASE_URL: &str = "https://www.alphavantage.co/query";

pub struct AlphaVantageApi {
    client: ClientWithMiddleware,
    api_key: String,
    rate_limited: AtomicBool,
}

impl AlphaVantageApi {
    pub fn new(api_key: String) -> Self {
        let retry_policy = ExponentialBackoff::builder().build_with_max_retries(3);
        let client = ClientBuilder::new(reqwest::Client::new())
            .with(RetryTransientMiddleware::new_with_policy(retry_policy))
            .build();

        Self {
            client,
            api_key,
            rate_limited: AtomicBool::new(false),
        }
    }
}

impl MarketDataProvider for AlphaVantageApi {
    async fn fetch_close(&mut self, asset: &Asset) -> Result<DailyClose, FetchError> {
        // Retry on rate-limited responses until one comes back that isn't;
        // the next attempt is expected to succeed, so this shouldn't loop
        // more than once.
        loop {
            let alpha_vantage_result = match asset {
                Asset::Equity(equity) => {
                    let Some(symbol) =
                        alphavantage_symbol(equity.ticker.as_str(), equity.exchange_code.as_str())
                    else {
                        return Err(FetchError::NotSupported(format!(
                            "exchange code {} not supported by AlphaVantage",
                            equity.exchange_code,
                        )));
                    };
                    request_equity_close(symbol.as_str(), self).await?
                }
                Asset::Crypto(crypto) => request_crypto_close(crypto, self).await?,
            };

            let attempt = AttemptResult::from(alpha_vantage_result);
            match attempt {
                AttemptResult::Success(date, close) => return Ok(DailyClose { date, close }),
                AttemptResult::RateLimited => {
                    self.rate_limited.store(true, atomic::Ordering::Relaxed);
                }
                AttemptResult::Failed(fetch_error) => return Err(fetch_error),
            }
        }
    }
}

enum AlphaVantageResult {
    Success((NaiveDate, Decimal)),
    RateLimited,
    DailyQuotaExhausted,
    DemoKey,
    PremiumEndpoint,
    Error(String),
}

#[derive(Debug)]
enum DailyResponse {
    Data {
        time_series: IndexMap<NaiveDate, DailyBar>,
    },
    Error {
        message: String,
    },
    Information {
        message: String,
    },
    Note {
        message: String,
    },
}

impl From<EquityDailyResponse> for DailyResponse {
    fn from(response: EquityDailyResponse) -> Self {
        match response {
            EquityDailyResponse::Data { time_series } => Self::Data { time_series },
            EquityDailyResponse::Error { message } => Self::Error { message },
            EquityDailyResponse::Information { message } => Self::Information { message },
            EquityDailyResponse::Note { message } => Self::Note { message },
        }
    }
}

impl From<DigitalDailyResponse> for DailyResponse {
    fn from(response: DigitalDailyResponse) -> Self {
        match response {
            DigitalDailyResponse::Data { time_series } => Self::Data { time_series },
            DigitalDailyResponse::Error { message } => Self::Error { message },
            DigitalDailyResponse::Information { message } => Self::Information { message },
            DigitalDailyResponse::Note { message } => Self::Note { message },
        }
    }
}

#[derive(Debug, serde::Deserialize)]
#[serde(untagged)]
enum EquityDailyResponse {
    Data {
        #[serde(rename = "Time Series (Daily)")]
        time_series: IndexMap<NaiveDate, DailyBar>,
    },
    Error {
        #[serde(rename = "Error Message")]
        message: String,
    },
    Information {
        #[serde(rename = "Information")]
        message: String,
    },
    Note {
        #[serde(rename = "Note")]
        message: String,
    },
}

#[derive(Debug, serde::Deserialize)]
#[serde(untagged)]
enum DigitalDailyResponse {
    Data {
        #[serde(rename = "Time Series (Digital Currency Daily)")]
        time_series: IndexMap<NaiveDate, DailyBar>,
    },
    Error {
        #[serde(rename = "Error Message")]
        message: String,
    },
    Information {
        #[serde(rename = "Information")]
        message: String,
    },
    Note {
        #[serde(rename = "Note")]
        message: String,
    },
}

#[derive(Debug, serde::Deserialize)]
struct DailyBar {
    #[serde(rename = "4. close")]
    close: Decimal,
}

async fn request_equity_close(
    symbol: &str,
    api: &AlphaVantageApi,
) -> Result<AlphaVantageResult, FetchError> {
    let query = &[
        ("function", "TIME_SERIES_DAILY"),
        ("symbol", symbol),
        ("outputsize", "compact"),
        ("datatype", "json"),
        ("apikey", api.api_key.as_str()),
    ];

    let request = api.client.get(BASE_URL).query(query);

    // TODO: Check for rate limiting and sleep should not be duplicated
    if api.rate_limited.load(atomic::Ordering::Relaxed) {
        sleep(Duration::from_millis(ALPHA_VANTAGE_REQUEST_DELAY_MS)).await;
    }

    let response = request.send().await?;
    if !response.status().is_success() {
        return Err(FetchError::Other(anyhow!(
            "failed to get time series from AlphaVantage. Status code: {}",
            response.status()
        )));
    }

    let response: EquityDailyResponse = response
        .json()
        .await
        .context("failed to deserialize the response body as JSON")?;

    Ok(AlphaVantageResult::from(response))
}

async fn request_crypto_close(
    crypto: &Crypto,
    api: &AlphaVantageApi,
) -> Result<AlphaVantageResult, FetchError> {
    let request = api.client.get(BASE_URL).query(&[
        ("function", "DIGITAL_CURRENCY_DAILY"),
        ("symbol", crypto.symbol.as_str()),
        ("market", crypto.currency.as_str()),
        ("datatype", "json"),
        ("apikey", api.api_key.as_str()),
    ]);

    // TODO: Check for rate limiting and sleep should not be duplicated
    if api.rate_limited.load(atomic::Ordering::Relaxed) {
        sleep(Duration::from_millis(ALPHA_VANTAGE_REQUEST_DELAY_MS)).await;
    }

    let response = request.send().await?;
    if !response.status().is_success() {
        return Err(FetchError::Other(anyhow!(
            "failed to get digital currency from AlphaVantage. Status code: {}",
            response.status()
        )));
    }

    let response: DigitalDailyResponse = response
        .json()
        .await
        .context("failed to deserialize the response body as JSON")?;

    Ok(AlphaVantageResult::from(response))
}

enum AttemptResult {
    Success(NaiveDate, Decimal),
    RateLimited,
    Failed(FetchError),
}

impl From<AlphaVantageResult> for AttemptResult {
    fn from(result: AlphaVantageResult) -> Self {
        match result {
            AlphaVantageResult::Success((date, close)) => Self::Success(date, close),
            AlphaVantageResult::RateLimited => Self::RateLimited,
            AlphaVantageResult::DemoKey => Self::Failed(FetchError::NotSupported(String::from(
                "using the AlphaVantage demo key is not supported",
            ))),
            AlphaVantageResult::DailyQuotaExhausted => Self::Failed(FetchError::QuotaExhausted(
                String::from("daily AlphaVantage quota is exhausted"),
            )),
            AlphaVantageResult::PremiumEndpoint => {
                Self::Failed(FetchError::NotSupported(String::from(
                    "calling premium AlphaVantage endpoint not supported with free api-key",
                )))
            }
            AlphaVantageResult::Error(message) => Self::Failed(FetchError::Other(anyhow!(message))),
        }
    }
}

impl From<EquityDailyResponse> for AlphaVantageResult {
    fn from(response: EquityDailyResponse) -> Self {
        into_alpha_vantage_result(DailyResponse::from(response))
    }
}

impl From<DigitalDailyResponse> for AlphaVantageResult {
    fn from(response: DigitalDailyResponse) -> Self {
        into_alpha_vantage_result(DailyResponse::from(response))
    }
}

fn into_alpha_vantage_result(response: DailyResponse) -> AlphaVantageResult {
    match response {
        DailyResponse::Data { time_series } => {
            let Some((date, daily)) = time_series.into_iter().next() else {
                return AlphaVantageResult::Error(String::from(
                    "AlphaVantage returned TimeSeries, but no data in it",
                ));
            };
            AlphaVantageResult::Success((date, daily.close))
        }
        DailyResponse::Information { message } => {
            // Response from AlphaVantage when rate limited using the free api-key:
            //   "Thank you for using Alpha Vantage! Please consider spreading out your free API requests more sparingly (1 request per second).
            //   You may subscribe to any of the premium plans at https://www.alphavantage.co/premium/ to lift the free key rate limit (25 requests per day),
            //   raise the per-second burst limit, and instantly unlock all premium endpoints"
            if message.contains("Please consider spreading out") {
                AlphaVantageResult::RateLimited
            }
            // Response from AlphaVantage when using demo api-key to call a non-demo endpoint or symbol:
            //   "The **demo** API key is for demo purposes only.
            //   Please claim your free API key at (https://www.alphavantage.co/support/#api-key) to explore our full API offerings.
            //   It takes fewer than 20 seconds."
            else if message.contains("for demo purposes only") {
                AlphaVantageResult::DemoKey
            // Responses from AlphaVantage when a premium plan is required:
            //   1. "Thank you for using Alpha Vantage! The outputsize=full parameter value is a premium feature for the TIME_SERIES_DAILY endpoint.
            //   You may subscribe to any of the premium plans at https://www.alphavantage.co/premium/ to instantly unlock all premium features"
            //   2. "Thank you for using Alpha Vantage! This is a premium endpoint.
            //   You may subscribe to any of the premium plans at https://www.alphavantage.co/premium/ to instantly unlock all premium endpoints"
            } else if message.contains("is a premium") {
                AlphaVantageResult::PremiumEndpoint
            // Only data-returning responses count against the 25/day quota
            // (one pool per key, all endpoints); throttled/invalid responses are free.
            // When you hit a rate limit you still get HTTP 200, just no data.
            // Response from AlphaVantage the daily quota has been reached:
            //   "We have detected your API key as <api-key> and our standard API rate limit is 25 requests per day.
            //   Please subscribe to any of the premium plans at https://www.alphavantage.co/premium/ to instantly remove all daily rate limits."
            } else if message.contains("limit is 25 requests per day") {
                AlphaVantageResult::DailyQuotaExhausted
            } else {
                AlphaVantageResult::Error(message)
            }
        }
        DailyResponse::Note { message } | DailyResponse::Error { message } => {
            AlphaVantageResult::Error(message)
        }
    }
}

/// Maps an `OpenFIGI` ticker + exchange code to an `AlphaVantage` symbol.
///
/// `AlphaVantage` uses its own exchange suffixes, which differ from the
/// Bloomberg exchange codes used by `OpenFIGI`
/// <https://www.alphavantage.co/documentation>
fn alphavantage_symbol(ticker: &str, exchange_code: &str) -> Option<String> {
    // Bloomberg/OpenFIGI write share classes as "BRK/B"; AlphaVantage expects "BRK.B"
    let ticker = ticker.replace('/', ".");

    match exchange_code.to_ascii_uppercase().as_str() {
        // New York (XNYS) and Nasdaq (XNAS) have no suffix in AlphaVantage
        "UN" | "UW" => Some(ticker),
        "LN" => Some(format!("{ticker}.LON")), // London - XLON
        // Xetra (GY) and Frankfurt (GF) list the same instruments (same ISIN,
        // same EUR price). Xetra is AlphaVantage's primary German venue; not
        // every instrument has a Frankfurt line (e.g. VGLA), so use Xetra for both
        "GY" | "GF" => Some(format!("{ticker}.DEX")),
        // Verified 2026-11-29: AlphaVantage does not cover the Copenhagen exchange
        // (XCSE), not even on premium plans (premium adds rate limits/endpoints,
        // not symbols). Danish stocks only exist as DKK lines on the London exchange
        // (LSE international order book) under synthetic tickers (e.g. 0QIU.LON =
        // Novo Nordisk B), which cannot be derived from the Copenhagen ticker.
        "DC" => None,
        _ => {
            log::warn!(
                "no AlphaVantage suffix for exchange code {exchange_code:?} and ticker {ticker:?}"
            );
            None
        }
    }
}
