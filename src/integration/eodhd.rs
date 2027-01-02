//! EODHD market data provider.
//!
//! # Quota and billing
//!
//! - Once the daily limit is spent, extra API calls are used; after that
//!   requests return HTTP 402 (`API Rate Limit Exceeded`).
//! - Refused requests do not consume quota.
//! - Requests are charged all-or-nothing; multi-symbol and fundamental
//!   requests cost one call per symbol/query, regardless of filters.
//! - Failed lookups (e.g. unknown ticker, HTTP 404) are still charged.
//!
//! The usage endpoint reports consumption without costing a call:
//! `https://eodhd.com/api/user?api_token=...&fmt=json`

use anyhow::{Context, anyhow};
use chrono::NaiveDate;
use log::debug;
use reqwest_middleware::{ClientBuilder, ClientWithMiddleware};
use reqwest_retry::{RetryTransientMiddleware, policies::ExponentialBackoff};
use rust_decimal::Decimal;

use crate::{
    domain::asset::{Asset, Crypto, Equity},
    integration::market_data_provider::{DailyClose, FetchError, MarketDataProvider},
};

pub const EODHD_API_KEY: &str = "INVPORIS_EODHD_API_KEY";

const BASE_URL: &str = "https://eodhd.com/api";

pub struct EodhdApi {
    client: ClientWithMiddleware,
    api_key: String,
}

impl EodhdApi {
    pub fn new(api_key: String) -> Self {
        // TODO: Implement retry when status code 429
        let retry_policy = ExponentialBackoff::builder().build_with_max_retries(3);
        let client = ClientBuilder::new(reqwest::Client::new())
            .with(RetryTransientMiddleware::new_with_policy(retry_policy))
            .build();

        Self { client, api_key }
    }
}

impl MarketDataProvider for EodhdApi {
    async fn fetch_close(&mut self, asset: &Asset) -> Result<DailyClose, FetchError> {
        // Get asset based on ISIN
        // If multiple returned, pick the one based on the figi we have
        // Then get the closing price

        let result = match asset {
            Asset::Equity(equity) => request_equity_close(equity, self).await?,
            Asset::Crypto(crypto) => request_crypto_close(crypto, self).await?,
        };

        match result {
            EodhdResult::Success((date, close)) => Ok(DailyClose { date, close }),
            EodhdResult::NotFound => Err(FetchError::NotFound(String::from("asset not found"))),
            EodhdResult::DailyQuotaExhausted => Err(FetchError::QuotaExhausted(String::from(
                "daily quota exhausted",
            ))),
            EodhdResult::Error(err) => Err(FetchError::Other(err)),
        }
    }
}

#[expect(dead_code, reason = "All will be used later")]
enum EodhdResult {
    Success((NaiveDate, Decimal)),
    NotFound,
    DailyQuotaExhausted,
    Error(anyhow::Error),
}

async fn request_equity_close(equity: &Equity, api: &EodhdApi) -> Result<EodhdResult, FetchError> {
    let symbol = resolve_symbol(equity, api).await?;

    let end_of_day = fetch_end_of_day(symbol.as_str(), api).await?;

    Ok(EodhdResult::Success((end_of_day.date, end_of_day.close)))
}

async fn request_crypto_close(crypto: &Crypto, api: &EodhdApi) -> Result<EodhdResult, FetchError> {
    // Every crypto ticker follows the pattern BASE-QUOTE.CC.
    // For example BTC-USD.CC for Bitcoin priced in US dollars.
    let symbol = format!("{}-{}.CC", crypto.symbol, crypto.currency);

    // TODO: Should we take the previous day here? Since crypto never closes
    let end_of_day = fetch_end_of_day(symbol.as_str(), api).await?;

    Ok(EodhdResult::Success((end_of_day.date, end_of_day.close)))
}

async fn resolve_symbol(equity: &Equity, api: &EodhdApi) -> Result<String, FetchError> {
    let id_mappings = fetch_id_mappings(equity, api).await?;

    let exchange_code = eodhd_exchange_code(equity.exchange_code.as_str());

    // EODHD symbols use the format "<Ticker>.<Exchange>", e.g. "BRK-B.US".
    let mappings = id_mappings
        .iter()
        .filter(|&mapping| {
            exchange_code.is_some_and(|exchange| {
                mapping
                    .symbol
                    .rsplit('.')
                    .next()
                    .is_some_and(|suffix| suffix.eq_ignore_ascii_case(exchange))
            })
        })
        .collect::<Vec<_>>();

    match mappings.as_slice() {
        [] => {
            debug!("No EODHD mapping found for {equity}; using search fallback");

            let search_records = fetch_search_records(equity, api).await?;
            let records: Vec<_> = search_records
                .iter()
                .filter(|&record| {
                    record.currency == equity.currency
                        && (record.code == equity.isin
                            || record.isin.as_deref() == Some(equity.isin.as_str()))
                })
                .collect();

            select_search_symbol(&records, equity)
        }
        [single_match] => Ok(single_match.symbol.clone()),
        _ => select_id_mapping_symbol(&mappings, equity),
    }
}

fn select_id_mapping_symbol(
    mappings: &[&IdMappingRecord],
    equity: &Equity,
) -> Result<String, FetchError> {
    debug_assert!(
        mappings.len() > 1,
        "expected multiple EODHD mappings for {equity}"
    );

    // Try FIGI across all exchange-matched mappings first; it is the strongest
    // match and can find rows whose EODHD ticker differs from the OpenFIGI ticker.
    let figi_matches: Vec<_> = mappings
        .iter()
        .copied()
        .filter(|record| record.figi.as_deref() == Some(equity.figi.as_str()))
        .collect();

    if let [single] = figi_matches.as_slice() {
        return Ok(single.symbol.clone());
    }

    // EODHD can return a composite FIGI while equity.figi is the
    // exchange-level figi, so fall back to matching the ticker.
    // OpenFIGI tickers use "/" for share classes (e.g. "BRK/B"); EODHD uses "-" (e.g. "BRK-B.US").
    let ticker = equity.ticker.replace('/', "-");

    let ticker_matches: Vec<_> = mappings
        .iter()
        .copied()
        .filter(|record| {
            record
                .symbol
                .rsplit_once('.')
                .is_some_and(|(symbol_ticker, _)| symbol_ticker.eq_ignore_ascii_case(&ticker))
        })
        .collect();

    if let [single] = ticker_matches.as_slice() {
        return Ok(single.symbol.clone());
    }

    let matching_both: Vec<_> = ticker_matches
        .iter()
        .copied()
        .filter(|record| figi_matches.contains(record))
        .collect();

    if let [single] = matching_both.as_slice() {
        return Ok(single.symbol.clone());
    }

    Err(FetchError::Other(anyhow!(
        "multiple EODHD id-mapping results matched {equity}: {}",
        mappings
            .iter()
            .map(|record| record.symbol.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    )))
}

fn select_search_symbol(
    search_records: &[&SearchRecord],
    equity: &Equity,
) -> Result<String, FetchError> {
    match search_records {
        [] => Err(FetchError::NotFound(format!(
            "no EODHD search result matched {equity}"
        ))),
        [single] => Ok(format!("{}.{}", single.code, single.exchange)),
        _ => {
            let primary = search_records
                .iter()
                .filter(|record| record.is_primary)
                .collect::<Vec<_>>();

            match primary.as_slice() {
                [single] => Ok(format!("{}.{}", single.code, single.exchange)),
                _ => Err(FetchError::Other(anyhow!(
                    "multiple EODHD search results matched {equity} with no single primary result: {}",
                    search_records
                        .iter()
                        .map(|record| format!("{}.{}", record.code, record.exchange))
                        .collect::<Vec<_>>()
                        .join(", ")
                ))),
            }
        }
    }
}

#[derive(Debug, serde::Deserialize)]
struct IdMappingResponse {
    #[serde(rename = "data")]
    data: Vec<IdMappingRecord>,
}

#[derive(Debug, PartialOrd, Ord, Eq, PartialEq, serde::Deserialize)]
struct IdMappingRecord {
    #[serde(rename = "symbol")]
    symbol: String,
    #[serde(rename = "figi")]
    figi: Option<String>,
}

async fn fetch_id_mappings(
    equity: &Equity,
    api: &EodhdApi,
) -> Result<Vec<IdMappingRecord>, FetchError> {
    let query = &[
        ("filter[isin]", equity.isin.as_str()),
        ("api_token", api.api_key.as_str()),
    ];

    let request = api
        .client
        .get(format!("{BASE_URL}/id-mapping"))
        .query(query);

    let response = request.send().await?;
    if !response.status().is_success() {
        return Err(FetchError::Other(anyhow!(
            "EODHD id-mapping request failed for ISIN {}: status {}",
            equity.isin,
            response.status()
        )));
    }
    let mut response: IdMappingResponse = response
        .json()
        .await
        .context("failed to deserialize the response body as JSON")?;

    // EODHD can return duplicate (symbol, figi) records. Sort and deduplicate
    // so duplicate rows aren't treated as separate mappings.
    response.data.sort_unstable();
    response.data.dedup();

    Ok(response.data)
}

#[derive(Debug, serde::Deserialize)]
struct SearchRecord {
    #[serde(rename = "Code")]
    code: String,
    #[serde(rename = "Exchange")]
    exchange: String,
    #[serde(rename = "ISIN")]
    isin: Option<String>,
    #[serde(rename = "Currency")]
    currency: String,
    #[serde(rename = "isPrimary")]
    is_primary: bool,
}

async fn fetch_search_records(
    equity: &Equity,
    api: &EodhdApi,
) -> Result<Vec<SearchRecord>, FetchError> {
    let query = &[("api_token", api.api_key.as_str())];

    let request = api
        .client
        .get(format!("{BASE_URL}/search/{}", equity.isin))
        .query(query);

    let response = request.send().await?;
    if !response.status().is_success() {
        return Err(FetchError::Other(anyhow!(
            "EODHD search request failed for ISIN {}: status {}",
            equity.isin,
            response.status()
        )));
    }

    let response: Vec<SearchRecord> = response
        .json()
        .await
        .context("failed to deserialize the response body as JSON")?;

    Ok(response)
}

#[derive(Debug, serde::Deserialize)]
struct EndOfDayRecord {
    #[serde(rename = "date")]
    date: NaiveDate,
    #[serde(rename = "close")]
    close: Decimal,
}

async fn fetch_end_of_day(symbol: &str, api: &EodhdApi) -> Result<EndOfDayRecord, FetchError> {
    // TODO: Optimize request using "period", so we don't fetch data we don't need
    let query = &[
        ("api_token", api.api_key.as_str()),
        ("fmt", "json"),
        ("order", "d"), // Decending (newest first)
    ];

    let request = api
        .client
        .get(format!("{BASE_URL}/eod/{symbol}"))
        .query(query);

    let response = request.send().await?;
    if !response.status().is_success() {
        return Err(FetchError::Other(anyhow!(
            "EODHD end-of-day request failed for symbol {}: status {}",
            symbol,
            response.status()
        )));
    }

    let response: Vec<EndOfDayRecord> = response
        .json()
        .await
        .context("failed to deserialize the response body as JSON")?;

    response.into_iter().next().ok_or_else(|| {
        FetchError::NotFound(format!("no EODHD end-of-day data for symbol {symbol}"))
    })
}

fn eodhd_exchange_code(openfigi_exchange_code: &str) -> Option<&'static str> {
    match openfigi_exchange_code.to_ascii_uppercase().as_str() {
        "UN" | "UW" => Some("US"),
        "DC" => Some("CO"),
        "LN" => Some("LSE"),
        // Xetra (GY) and Frankfurt (GF) list the same instruments (same ISIN,
        // same EUR price). Xetra is EODHD's primary German venue; not every
        // instrument has a Frankfurt line (e.g. VGLA), so use Xetra for both.
        "GY" | "GF" => Some("XETRA"),
        _ => {
            log::warn!(
                "no EODHD exchange mapping for OpenFIGI exchange code {openfigi_exchange_code:?}"
            );
            None
        }
    }
}
