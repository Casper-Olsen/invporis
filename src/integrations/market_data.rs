use anyhow::{Context, Ok, anyhow};
use chrono::NaiveDate;
use indexmap::IndexMap;
use reqwest_middleware::{ClientBuilder, ClientWithMiddleware};
use reqwest_retry::{RetryTransientMiddleware, policies::ExponentialBackoff};
use rust_decimal::Decimal;
use std::{
    collections::HashMap,
    env,
    sync::atomic::{self, AtomicBool},
    time::Duration,
};
use tokio::time::sleep;

use crate::{
    domain::asset::{Asset, Crypto, Equity},
    integrations::exchange_rates::{Currency, ExchangeRate},
};

const ALPHA_VANTAGE_API_KEY: &str = "INVPORIS_ALPHA_VANTAGE_API_KEY";

// AlphaVantage has a a limit of one request per second with a free Api-key
const ALPHA_VANTAGE_REQUEST_DELAY_MS: u64 = 1_200;

#[expect(dead_code, reason = "Asset and date will be used later")]
#[derive(Debug)]
pub struct PositionClose {
    asset: Asset,
    pub quantity: Decimal,
    pub close: Decimal,
    date: NaiveDate,
    pub exchange_rate: ExchangeRate,
}

pub async fn resolve_position_closes(
    positions: HashMap<Asset, Decimal>,
    exchanges_rates: HashMap<Currency, ExchangeRate>,
) -> Result<Vec<PositionClose>, anyhow::Error> {
    let retry_policy = ExponentialBackoff::builder().build_with_max_retries(3);
    let alpha_vantage_client = ClientBuilder::new(reqwest::Client::new())
        .with(RetryTransientMiddleware::new_with_policy(retry_policy))
        .build();

    let api_key =
        env::var(ALPHA_VANTAGE_API_KEY).context(format!("{ALPHA_VANTAGE_API_KEY} not set"))?;

    let api = AlphaVantageApi {
        client: alpha_vantage_client,
        api_key,
        free_tier: AtomicBool::new(false),
    };

    let mut position_closes = Vec::new();
    for (asset, quantity) in positions {
        match asset {
            Asset::Equity(equity) => {
                let exchange_rate = exchanges_rates
                    .get(&Currency::from(equity.currency.clone()))
                    .cloned()
                    .ok_or_else(|| anyhow!("missing exchange rate for {}", equity.currency))?;

                let (date, close) = resolve_equity_close(&equity, &api).await?;

                position_closes.push(PositionClose {
                    asset: Asset::Equity(equity),
                    quantity,
                    close,
                    date,
                    exchange_rate,
                });
            }
            Asset::Crypto(crypto) => {
                let exchange_rate = exchanges_rates
                    .get(&Currency::from(crypto.currency.clone()))
                    .cloned()
                    .ok_or_else(|| anyhow!("missing exchange rate for {}", crypto.currency))?;

                let (date, close) = resolve_crypto_close(&crypto, &api).await?;

                position_closes.push(PositionClose {
                    asset: Asset::Crypto(crypto),
                    quantity,
                    close,
                    date,
                    exchange_rate,
                });
            }
        }
    }

    Ok(position_closes)
}

struct AlphaVantageApi {
    client: ClientWithMiddleware,
    api_key: String,
    free_tier: AtomicBool,
}

enum AlphaVantageResult {
    Success((NaiveDate, Decimal)),
    RateLimitedShort,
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

async fn resolve_equity_close(
    equity: &Equity,
    api: &AlphaVantageApi,
) -> Result<(NaiveDate, Decimal), anyhow::Error> {
    let Some(symbol) = alphavantage_symbol(equity.ticker.as_str(), equity.exchange_code.as_str())
    else {
        // TODO: Implement call to OEDHD here
        return Ok((NaiveDate::MIN, Decimal::ZERO));
    };

    loop {
        let alpha_vantage_result = fetch_equity_close(symbol.as_str(), api).await?;

        if let Some(value) = handle_alpha_vantage_result(alpha_vantage_result, api) {
            return value;
        }
    }
}

async fn resolve_crypto_close(
    crypto: &Crypto,
    api: &AlphaVantageApi,
) -> Result<(NaiveDate, Decimal), anyhow::Error> {
    loop {
        let alpha_vantage_result = fetch_crypto_close(crypto, api).await?;

        if let Some(value) = handle_alpha_vantage_result(alpha_vantage_result, api) {
            return value;
        }
    }
}

async fn fetch_equity_close(
    symbol: &str,
    api: &AlphaVantageApi,
) -> Result<AlphaVantageResult, anyhow::Error> {
    let query = &[
        ("function", "TIME_SERIES_DAILY"),
        ("symbol", symbol),
        ("outputsize", "compact"),
        ("datatype", "json"),
        ("apikey", api.api_key.as_str()),
    ];

    let request = api
        .client
        .get("https://www.alphavantage.co/query")
        .query(query);

    if api.free_tier.load(atomic::Ordering::Relaxed) {
        sleep(Duration::from_millis(ALPHA_VANTAGE_REQUEST_DELAY_MS)).await;
    }

    let response = request.send().await?;
    if !response.status().is_success() {
        return Err(anyhow!(
            "failed to get time series from AlphaVantage. Status code: {}",
            response.status()
        ));
    }

    let response: EquityDailyResponse = response
        .json()
        .await
        .context("failed to deserialize the response body as JSON")?;

    into_alpha_vantage_result(response.into())
}

async fn fetch_crypto_close(
    crypto: &Crypto,
    api: &AlphaVantageApi,
) -> Result<AlphaVantageResult, anyhow::Error> {
    let request = api.client.get("https://www.alphavantage.co/query").query(&[
        ("function", "DIGITAL_CURRENCY_DAILY"),
        ("symbol", crypto.symbol.as_str()),
        ("market", crypto.currency.as_str()),
        ("datatype", "json"),
        ("apikey", api.api_key.as_str()),
    ]);

    if api.free_tier.load(atomic::Ordering::Relaxed) {
        sleep(Duration::from_millis(ALPHA_VANTAGE_REQUEST_DELAY_MS)).await;
    }

    let response = request.send().await?;
    if !response.status().is_success() {
        return Err(anyhow!(
            "failed to get digital currency from AlphaVantage. Status code: {}",
            response.status()
        ));
    }

    let response: DigitalDailyResponse = response
        .json()
        .await
        .context("failed to deserialize the response body as JSON")?;

    into_alpha_vantage_result(response.into())
}

fn handle_alpha_vantage_result(
    result: AlphaVantageResult,
    api: &AlphaVantageApi,
) -> Option<Result<(NaiveDate, Decimal), anyhow::Error>> {
    match result {
        AlphaVantageResult::Success((date, close)) => return Some(Ok((date, close))),
        AlphaVantageResult::RateLimitedShort => {
            api.free_tier.store(true, atomic::Ordering::Relaxed);
        }
        AlphaVantageResult::DemoKey => {
            return Some(Err(anyhow!(
                "using the AlphaVantage demo key is not supported"
            )));
        }
        AlphaVantageResult::DailyQuotaExhausted => {
            return Some(Err(anyhow!("daily AlphaVantage quota exceeded")));
        }
        AlphaVantageResult::PremiumEndpoint => {
            return Some(Err(anyhow!(
                "calling premium AlphaVantage endpoint not supported with free api-key"
            )));
        }
        AlphaVantageResult::Error(message) => return Some(Err(anyhow!(message))),
    }
    None
}

fn into_alpha_vantage_result(response: DailyResponse) -> Result<AlphaVantageResult, anyhow::Error> {
    match response {
        DailyResponse::Data { time_series } => {
            let Some((date, daily)) = time_series.into_iter().next() else {
                return Ok(AlphaVantageResult::Error(String::from(
                    "AlphaVantage returned TimeSeries, but no data in it",
                )));
            };
            Ok(AlphaVantageResult::Success((date, daily.close)))
        }
        DailyResponse::Information { message } => {
            // Response from AlphaVantage when rate limited using the free api-key:
            //   "Thank you for using Alpha Vantage! Please consider spreading out your free API requests more sparingly (1 request per second).
            //   You may subscribe to any of the premium plans at https://www.alphavantage.co/premium/ to lift the free key rate limit (25 requests per day),
            //   raise the per-second burst limit, and instantly unlock all premium endpoints"
            if message.contains("Please consider spreading out") {
                Ok(AlphaVantageResult::RateLimitedShort)
            }
            // Response from AlphaVantage when using demo api-key to call a non-demo endpoint or symbol:
            //   "The **demo** API key is for demo purposes only.
            //   Please claim your free API key at (https://www.alphavantage.co/support/#api-key) to explore our full API offerings.
            //   It takes fewer than 20 seconds."
            else if message.contains("for demo purposes only") {
                Ok(AlphaVantageResult::DemoKey)
            // Responses from AlphaVantage when a premium plan is required:
            //   1. "Thank you for using Alpha Vantage! The outputsize=full parameter value is a premium feature for the TIME_SERIES_DAILY endpoint.
            //   You may subscribe to any of the premium plans at https://www.alphavantage.co/premium/ to instantly unlock all premium features"
            //   2. "Thank you for using Alpha Vantage! This is a premium endpoint.
            //   You may subscribe to any of the premium plans at https://www.alphavantage.co/premium/ to instantly unlock all premium endpoints"
            } else if message.contains("is a premium") {
                Ok(AlphaVantageResult::PremiumEndpoint)
            // Only data-returning responses count against the 25/day quota
            // (one pool per key, all endpoints); throttled/invalid responses are free.
            // When you hit a rate limit you still get HTTP 200, just no data.
            // Response from AlphaVantage the daily quota has been reached:
            //   "We have detected your API key as <api-key> and our standard API rate limit is 25 requests per day.
            //   Please subscribe to any of the premium plans at https://www.alphavantage.co/premium/ to instantly remove all daily rate limits."
            } else if message.contains("limit is 25 requests per day") {
                Ok(AlphaVantageResult::DailyQuotaExhausted)
            } else {
                Ok(AlphaVantageResult::Error(message))
            }
        }
        DailyResponse::Note { message } | DailyResponse::Error { message } => {
            Ok(AlphaVantageResult::Error(message))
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
