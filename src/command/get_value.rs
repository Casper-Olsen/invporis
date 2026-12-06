use anyhow::{Context, Ok, anyhow};
use chrono::NaiveDate;
use indexmap::IndexMap;
use inquire::{Select, error::InquireError};
use log::{error, info};
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use reqwest_middleware::ClientBuilder;
use reqwest_retry::{
    RetryTransientMiddleware, Retryable, RetryableStrategy, policies::ExponentialBackoff,
};
use rust_decimal::{Decimal, dec};
use std::{
    collections::{HashMap, HashSet},
    env,
    ops::AddAssign,
    result::Result,
    time::Duration,
};
use tokio::time::sleep;

use crate::{
    data::{db::Db, trade_store},
    domain::{
        asset::{Asset, Crypto, Equity},
        figi::{EquityDetails, EquityListing, FigiData},
        trade::{EquityTrade, Provider as DomainProvider, Trade},
    },
};

const FIGI_API_KEY: &str = "INVPORIS_OPENFIGI_API_KEY";
const ALPHA_VANTAGE_API_KEY: &str = "INVPORIS_ALPHA_VANTAGE_API_KEY";

pub async fn run(db: Db) -> Result<(), anyhow::Error> {
    let figi_api_key = env::var(FIGI_API_KEY).ok();

    let trades = trade_store::list_trades(&db)?;
    if trades.is_empty() {
        return Err(anyhow!("no trades available"));
    }

    let figi_mappings: Vec<FigiMapping> = trades
        .iter()
        .filter_map(|t| match t {
            Trade::Equity(equity_trade) => Some(EquityTrade::to_figi_mapping(equity_trade)),
            Trade::Crypto(_) => None,
        })
        .collect();

    let instruments = fetch_instrument_metadata(figi_mappings, figi_api_key).await?;

    if !instruments.errors_by_index.is_empty() {
        if instruments.instruments_by_index.is_empty() {
            return Err(anyhow!("could not fetch instruments for any securities"));
        }

        return Err(anyhow!(
            "could not fetch instruments for {} securities",
            instruments.errors_by_index.len()
        ));
    }

    let open_positions = calculate_open_positions(trades, &instruments)?;
    let _total_value = total_value(open_positions).await?;

    Ok(())
}

#[derive(Debug, Clone, serde::Serialize)]
struct MappingJob {
    #[serde(rename = "idType")]
    id_type: String,

    #[serde(rename = "idValue")]
    id_value: String,

    #[serde(rename = "currency")]
    currency: String,

    #[serde(rename = "micCode", skip_serializing_if = "Option::is_none")]
    mic_code: Option<String>,
}

#[derive(serde::Deserialize)]
enum MappingResult {
    #[serde(rename = "data")]
    Data(Vec<InstrumentMetadata>),

    #[serde(rename = "error")]
    Error(String),

    #[serde(rename = "warning")]
    Warning(String),
}

// TODO: Remove allow dead_code when we use the fields
#[allow(dead_code)]
#[derive(Debug, serde::Deserialize)]
struct InstrumentMetadata {
    #[serde(rename = "figi")]
    figi: String,

    #[serde(rename = "compositeFIGI")]
    composite_figi: String,

    #[serde(rename = "exchCode")]
    exchange_code: String,

    #[serde(rename = "ticker")]
    ticker: String,
}

struct InstrumentFetchResult {
    instruments_by_index: HashMap<FigiMapping, Vec<InstrumentMetadata>>,
    errors_by_index: HashMap<FigiMapping, anyhow::Error>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct FigiMapping {
    isin: String,
    currency: String,
    market_identifier_code: Option<String>,
}

impl std::fmt::Display for FigiMapping {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ISIN: {}, Currency: {}, MIC: {}",
            self.isin,
            self.currency,
            self.market_identifier_code.as_deref().unwrap_or("N/A")
        )
    }
}

impl From<MappingJob> for FigiMapping {
    fn from(mapping_job: MappingJob) -> Self {
        Self {
            isin: mapping_job.id_value,
            currency: mapping_job.currency,
            market_identifier_code: mapping_job.mic_code,
        }
    }
}

impl EquityTrade {
    fn to_figi_mapping(&self) -> FigiMapping {
        let isin = &self.isin;

        let mic = if self.provider == Some(DomainProvider::Saxo) {
            // Expected format like: "BRKb:xnys"
            self.symbol
                .as_ref()
                .and_then(|s| s.split_once(':'))
                .map(|(_, mic)| mic.to_owned().to_uppercase())
        } else {
            None
        };

        FigiMapping {
            isin: isin.clone(),
            currency: self.price.currency.clone(),
            market_identifier_code: mic,
        }
    }
}

async fn fetch_instrument_metadata(
    mut figi_mappings: Vec<FigiMapping>,
    figi_api_key: Option<String>,
) -> Result<InstrumentFetchResult, anyhow::Error> {
    const ID_ISIN: &str = "ID_ISIN";
    const FIGI_MAX_NO_API_KEY: usize = 10;
    const FIGI_MAX_WITH_API_KEY: usize = 100;

    let chunk_size = if figi_api_key.is_some() {
        FIGI_MAX_WITH_API_KEY
    } else {
        info!(
            "no {FIGI_API_KEY} provided. Using unauthenticated rate limit of {FIGI_MAX_NO_API_KEY}"
        );
        FIGI_MAX_NO_API_KEY
    };

    // Deduplicate to prevent redundant requests.
    figi_mappings.sort_unstable();
    figi_mappings.dedup_by(|a, b| {
        a.isin == b.isin
            && a.currency == b.currency
            && a.market_identifier_code == b.market_identifier_code
    });

    // Most jobs are expected to succeed, so preallocate for the expected number
    // of instrument entries.
    let mut instruments = HashMap::with_capacity(figi_mappings.len());

    let mut errors = HashMap::new();
    let mut identifiers_not_found = Vec::new();

    for trades_chunk in figi_mappings.chunks(chunk_size) {
        let mapping_jobs: Vec<MappingJob> = trades_chunk
            .iter()
            .map(|trade| MappingJob {
                id_type: String::from(ID_ISIN),
                id_value: trade.isin.clone(),
                currency: trade.currency.clone(),
                mic_code: trade.market_identifier_code.clone(),
            })
            .collect();

        let res = process_mapping_batch(&mapping_jobs, figi_api_key.as_ref())
            .await
            .context("failed to process mapping batch")?;

        instruments.extend(res.instruments);
        errors.extend(res.errors);
        identifiers_not_found.extend(res.identifiers_not_found);
    }

    if !identifiers_not_found.is_empty() {
        // Retry without the MIC in case that is what prevented OpenFIGI from finding a match
        for mapping_job in &mut identifiers_not_found {
            mapping_job.mic_code = None;
        }

        for mapping_jobs in identifiers_not_found.chunks(chunk_size) {
            let res = process_mapping_batch(mapping_jobs, figi_api_key.as_ref())
                .await
                .context("failed to process mapping batch")?;

            instruments.extend(res.instruments);
            errors.extend(res.errors);
            errors.extend(
                res.identifiers_not_found
                    .into_iter()
                    .map(|m| (FigiMapping::from(m), anyhow!("failed to get FIGI"))),
            );
        }
    }

    Ok(InstrumentFetchResult {
        instruments_by_index: instruments,
        errors_by_index: errors,
    })
}

struct MappingJobResult {
    instruments: HashMap<FigiMapping, Vec<InstrumentMetadata>>,
    errors: HashMap<FigiMapping, anyhow::Error>,
    identifiers_not_found: Vec<MappingJob>,
}

async fn process_mapping_batch(
    mapping_jobs: &[MappingJob],
    figi_api_key: Option<&String>,
) -> Result<MappingJobResult, anyhow::Error> {
    let response = post_mapping_jobs(mapping_jobs, figi_api_key).await?;

    if !response.status().is_success() {
        return Err(anyhow!(
            "failed to get mappings from OpenFigi. Status code: {}",
            response.status()
        ));
    }

    let mapping_results: Vec<MappingResult> = response
        .json()
        .await
        .context("failed to deserialize the response body as JSON")?;

    if mapping_results.is_empty() {
        return Err(anyhow!("no mapping results returned for batch"));
    }

    // Most jobs are expected to succeed, so preallocate for the expected number
    // of instrument entries.
    let mut instruments = HashMap::with_capacity(mapping_jobs.len());

    let mut errors = HashMap::new();
    let mut identifiers_not_found: Vec<MappingJob> = Vec::new();

    // The API preserves request order: the result at `index` corresponds to
    // `mapping_jobs[index]`.
    for (index, mapping) in mapping_results.into_iter().enumerate() {
        const NO_IDENTIFIER_FOUND: &str = "No identifier found.";

        let mapping_job = mapping_jobs[index].clone();

        let metadata = match mapping {
            MappingResult::Data(data) => data,
            MappingResult::Error(error) => {
                errors.insert(
                    mapping_job.into(),
                    anyhow!(error).context("failed to get FIGI"),
                );
                continue;
            }
            MappingResult::Warning(warning) => {
                if mapping_job.mic_code.is_some() && warning == NO_IDENTIFIER_FOUND {
                    identifiers_not_found.push(mapping_job);
                } else {
                    errors.insert(
                        mapping_job.into(),
                        anyhow!(warning).context("failed to get FIGI"),
                    );
                }

                continue;
            }
        };

        instruments.insert(mapping_job.into(), metadata);
    }

    Ok(MappingJobResult {
        instruments,
        errors,
        identifiers_not_found,
    })
}

async fn post_mapping_jobs(
    mapping_jobs: &[MappingJob],
    figi_api_key: Option<&String>,
) -> Result<reqwest::Response, anyhow::Error> {
    const OPENFIGI_APIKEY: &str = "X-OPENFIGI-APIKEY";
    const APPLICATION_JSON: &str = "application/json";

    let retry_policy = ExponentialBackoff::builder().build_with_max_retries(3);
    let client = ClientBuilder::new(reqwest::Client::new())
        .with(RetryTransientMiddleware::new_with_policy(retry_policy))
        .build();

    let mut request = client
        .post("https://api.openfigi.com/v3/mapping")
        .header(ACCEPT, APPLICATION_JSON)
        .header(CONTENT_TYPE, APPLICATION_JSON);

    if let Some(api_key) = figi_api_key {
        request = request.header(OPENFIGI_APIKEY, api_key);
    }

    let response = request
        .body(serde_json::to_vec(mapping_jobs)?)
        .send()
        .await?;

    Ok(response)
}

fn equity_listings_from_trade(
    trade: &EquityTrade,
    instruments: &HashMap<FigiMapping, Vec<InstrumentMetadata>>,
) -> Result<Vec<EquityListing>, anyhow::Error> {
    let mut mapping = EquityTrade::to_figi_mapping(trade);
    let metadata = instruments.get(&mapping);

    if let Some(metadata) = metadata {
        return equity_listings_from_metadata(metadata, &mapping);
    }

    // No MIC is available, so there is no further mapping we can try.
    if mapping.market_identifier_code.is_none() {
        return Err(anyhow!("could not find metadata for {mapping}"));
    }

    // The trade has a MIC. But no FIGI mapping was found with the ISIN/Currency/MIC combination.
    // Look up the mapping without the MIC. A mapping should exist.
    mapping.market_identifier_code = None;
    let metadata = instruments.get(&mapping);

    if let Some(metadata) = metadata {
        return equity_listings_from_metadata(metadata, &mapping);
    }

    Err(anyhow!("could not find metadata"))
}

impl From<(FigiMapping, &InstrumentMetadata)> for EquityListing {
    fn from(mapping_metadata: (FigiMapping, &InstrumentMetadata)) -> Self {
        Self {
            figi_data: FigiData {
                ticker: mapping_metadata.1.ticker.clone(),
                exchange_code: mapping_metadata.1.exchange_code.clone(),
                figi: mapping_metadata.1.figi.clone(),
            },
            details: EquityDetails {
                isin: mapping_metadata.0.isin,
                currency: mapping_metadata.0.currency,
                market_identifier_code: mapping_metadata.0.market_identifier_code,
            },
        }
    }
}

fn equity_listings_from_metadata(
    metadata: &[InstrumentMetadata],
    mapping: &FigiMapping,
) -> Result<Vec<EquityListing>, anyhow::Error> {
    assert!(!metadata.is_empty());

    Ok(metadata
        .iter()
        .map(|im| EquityListing::from((mapping.clone(), im)))
        .collect())
}

fn equity_from_listings(
    trade: &EquityTrade,
    listings: &[EquityListing],
) -> Result<Equity, anyhow::Error> {
    // https://www.inforeachinc.com/bloomberg-exchange-code-mapping
    // TODO: Make list configurable
    const EXCHANGES: [&str; 6] = [
        "DC", // Copenhagen - XCSE
        "LN", // London - XLON
        "UN", // New york - XNYS
        "UW", // Nasdaq Global Select Market - XNAS
        "GY", // Xetra (Deutsche Börse AG) - XETR
        "GF", // Frankfurt (Deutsche Börse AG) - XFRA
    ];

    assert_ne!(listings, []);

    let allowed_exchanges = HashSet::from(EXCHANGES);
    let allowed_listings = listings
        .iter()
        .filter(|&el| {
            allowed_exchanges.contains(el.figi_data.exchange_code.to_ascii_uppercase().as_str())
        })
        .collect::<Vec<_>>();

    match allowed_listings.as_slice() {
        [] => {
            // TODO: Implement Display trait for EquityTrade
            error!(
                "no match for {trade:?} in allowed exchanges. Allowed exchanges: {allowed_exchanges:?}"
            );
            Err(anyhow!("no matches for {trade:?} in allowed exchanges "))
        }
        [single_match] => Ok(Equity {
            isin: single_match.details.isin.clone(),
            currency: single_match.details.currency.clone(),
            ticker: single_match.figi_data.ticker.clone(),
            exchange_code: single_match.figi_data.exchange_code.clone(),
        }),
        _ => {
            let mut options = Vec::new();

            for listing in &allowed_listings {
                options.push(format!(
                    "Ticker: {}, Exchange code: {}, FIGI: {}",
                    listing.figi_data.ticker,
                    listing.figi_data.exchange_code,
                    listing.figi_data.figi,
                ));
            }

            // TODO: Improve the UX for selecting between multiple exchanges
            let answer: Result<String, InquireError> = Select::new(
                format!(
                    "Multiple exchanges found for ISIN: {}, Currency: {}. Choose the one to use:",
                    trade.isin, trade.price.currency
                )
                .as_str(),
                options,
            )
            .with_vim_mode(true)
            .prompt();

            let Result::Ok(choice) = answer else {
                return Err(anyhow!("error making a choice"));
            };

            // TODO: Write this better and don't use "expect"
            let chosen_figi = choice
                .rsplit_once("FIGI: ")
                .expect("FIGI is expected here")
                .1
                .trim();

            log::debug!("FIGI: {chosen_figi:?}");

            let chosen_match = allowed_listings
                .iter()
                .find(|el| el.figi_data.figi == chosen_figi)
                .expect("match not found based on FIGI");

            Ok(Equity {
                isin: chosen_match.details.isin.clone(),
                currency: chosen_match.details.currency.clone(),
                ticker: chosen_match.figi_data.ticker.clone(),
                exchange_code: chosen_match.figi_data.exchange_code.clone(),
            })
        }
    }
}

/// Identifies the security of a trade without the symbol, which differs between providers.
const fn security_key(trade: &Trade) -> (&str, &str) {
    match trade {
        Trade::Equity(equity_trade) => (
            equity_trade.isin.as_str(),
            equity_trade.price.currency.as_str(),
        ),
        Trade::Crypto(crypto_trade) => (
            crypto_trade.symbol.as_str(),
            crypto_trade.price.currency.as_str(),
        ),
    }
}

fn calculate_open_positions(
    trades: Vec<Trade>,
    instruments: &InstrumentFetchResult,
) -> Result<HashMap<Asset, Decimal>, anyhow::Error> {
    let mut trade_quantities: HashMap<Trade, Decimal> = HashMap::new();
    for trade in trades {
        let quantity = match &trade {
            Trade::Equity(e) => e.quantity,
            Trade::Crypto(c) => c.quantity,
        };

        trade_quantities
            .entry(trade)
            .or_insert_with(|| dec!(0))
            .add_assign(quantity);
    }

    // A security can be in several groups because providers report different
    // symbols, so a position is closed only if its groups total zero.
    let mut security_quantities: HashMap<(&str, &str), Decimal> = HashMap::new();
    for (trade, quantity) in &trade_quantities {
        security_quantities
            .entry(security_key(trade))
            .or_insert_with(|| dec!(0))
            .add_assign(*quantity);
    }

    let mut positions: HashMap<Asset, Decimal> = HashMap::new();
    for trade_quantity in &trade_quantities {
        // Closed positions are skipped before resolving the listing, which would
        // otherwise prompt for an exchange or fail for a position of zero.
        if security_quantities[&security_key(trade_quantity.0)] <= Decimal::ZERO {
            continue;
        }

        let asset = match trade_quantity.0 {
            Trade::Equity(equity_trade) => {
                let equity_listings =
                    equity_listings_from_trade(equity_trade, &instruments.instruments_by_index)?;

                let equity = equity_from_listings(equity_trade, &equity_listings)?;
                Asset::Equity(equity)
            }
            Trade::Crypto(crypto_trade) => Asset::Crypto(Crypto {
                symbol: crypto_trade.symbol.clone(),
                currency: crypto_trade.price.currency.clone(),
            }),
        };

        positions
            .entry(asset)
            .or_insert_with(|| dec!(0))
            .add_assign(trade_quantity.1);
    }

    Ok(positions)
}

// TODO: Remove allow dead_code when we use the fields
#[allow(dead_code)]
#[derive(Debug, serde::Deserialize)]
#[serde(untagged)]
enum DailyResponse {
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

// TODO: Remove allow dead_code when we use the fields
#[allow(dead_code)]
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

// TODO: Remove allow dead_code when we use the fields
#[allow(dead_code)]
// TODO: Can the API returns errors?
#[derive(Debug, serde::Deserialize)]
struct DailyBar {
    #[serde(rename = "4. close")]
    close: Decimal,
}

/// Maps an `OpenFIGI` ticker + exchange code to an `AlphaVantage` symbol.
///
/// `AlphaVantage` uses its own exchange suffixes, which differ from the
/// Bloomberg exchange codes used by `OpenFIGI`
/// <https://www.alphavantage.co/documentation>
// TODO: Remove allow dead_code when the AlphaVantage request uses this mapping
#[allow(dead_code)]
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

// TODO: Better name for this struct

#[derive(Debug)]
struct Response {
    asset: Asset,
    quantity: Decimal,
    close: Decimal,
    date: NaiveDate,
}

async fn get_asset_closes(
    positions: HashMap<Asset, Decimal>,
) -> Result<Vec<Response>, anyhow::Error> {
    let retry_policy = ExponentialBackoff::builder().build_with_max_retries(3);
    let alpha_vantage_client = ClientBuilder::new(reqwest::Client::new())
        .with(RetryTransientMiddleware::new_with_policy(retry_policy))
        .build();

    let api_key =
        env::var(ALPHA_VANTAGE_API_KEY).context(format!("{ALPHA_VANTAGE_API_KEY} not set"))?;

    let mut responses = Vec::new();
    for (asset, quantity) in positions {
        // TODO: Very naive sleep to get around: Please consider spreading out your free API requests more sparingly (1 request per second).
        sleep(Duration::from_secs(2)).await;

        match asset {
            Asset::Equity(equity) => {
                let (date, close) =
                    get_equity_close(&equity, &alpha_vantage_client, &api_key).await?;

                responses.push(Response {
                    asset: Asset::Equity(equity),
                    quantity,
                    close,
                    date,
                });
            }
            Asset::Crypto(crypto) => {
                let (date, close) =
                    get_crypto_close(&crypto, &alpha_vantage_client, &api_key).await?;

                responses.push(Response {
                    asset: Asset::Crypto(crypto),
                    quantity,
                    close,
                    date,
                });
            }
        }
    }

    Ok(responses)
}

async fn get_equity_close(
    equity: &Equity,
    alpha_vantage_client: &reqwest_middleware::ClientWithMiddleware,
    api_key: &str,
) -> Result<(NaiveDate, Decimal), anyhow::Error> {
    // TODO: Handle return of: "Information", "Error" and "Message"

    let Some(symbol) = alphavantage_symbol(equity.ticker.as_str(), equity.exchange_code.as_str())
    else {
        // TODO: Implement call to OEDHD here
        return Ok((NaiveDate::MIN, Decimal::ZERO));
    };

    let (date, close) = fetch_equity_close(symbol, alpha_vantage_client, api_key).await?;
    Ok((date, close))
}

// TODO: Better name
async fn fetch_equity_close(
    symbol: String,
    alpha_vantage_client: &reqwest_middleware::ClientWithMiddleware,
    api_key: &str,
) -> Result<(NaiveDate, Decimal), anyhow::Error> {
    let query = &[
        ("function", "TIME_SERIES_DAILY"),
        ("symbol", symbol.as_str()),
        ("outputsize", "compact"),
        ("datatype", "json"),
        ("apikey", api_key),
    ];
    let request = alpha_vantage_client
        .get("https://www.alphavantage.co/query")
        .query(query);

    let response = request.send().await?;
    if !response.status().is_success() {
        return Err(anyhow!(
            "failed to get time series from AlphaVantage. Status code: {}",
            response.status()
        ));
    }

    // Alpha Vantage: only data-returning responses count against the 25/day quota
    // (one pool per key, all endpoints); throttled/invalid responses are free.
    // When you hit a rate limit you still get HTTP 200, just no data — instead of
    // the payload there's an "Information" field. Two variants:
    //   "Please consider spreading out..." -> fired too fast: wait ~1s and retry
    //   "We have detected your API key..." -> daily quota spent: stop for today

    // enum AlphaVantageResult {
    //     /// Data returned
    //     Success((NaiveDate, Decimal)),
    //     /// Per-second limit hit, wait ~1s and retry
    //     ShortBurst(String),
    //     /// Per-minute limit hit, longer wait before retry
    //     WindowBurst(String),
    //     /// Daily quota exhausted
    //     RateLimited(String),
    //     /// Demo apikey in use
    //     DemoKey(String),
    //     /// Premium plan required
    //     PremiumEndpoint(String),
    //     /// Invalid call or missing apikey
    //     Error(String),
    // }

    let response: DailyResponse = response
        .json()
        .await
        .context("failed to deserialize the response body as JSON")?;

    match response {
        DailyResponse::Data { time_series } => {
            let Some((date, daily)) = time_series.into_iter().next() else {
                return Err(anyhow!("BETTER ERROR MESSAGE"));
            };
            Ok((date, daily.close))
        }
        DailyResponse::Error { message } => Err(anyhow!(message)),
        DailyResponse::Information { message } => Err(anyhow!(message)),
        DailyResponse::Note { message } => Err(anyhow!(message)),
    }
}

async fn get_crypto_close(
    crypto: &Crypto,
    alpha_vantage_client: &reqwest_middleware::ClientWithMiddleware,
    api_key: &str,
) -> Result<(NaiveDate, Decimal), anyhow::Error> {
    // TODO: Handle return of: "Information", "Error" and "Message"

    // TODO: Change so this can get equity and crypto. Use DIGITAL_CURRENCY_DAILY to get BTC price (use market=USD)
    let request = alpha_vantage_client
        .get("https://www.alphavantage.co/query")
        .query(&[
            ("function", "DIGITAL_CURRENCY_DAILY"),
            ("symbol", crypto.symbol.as_str()),
            // TODO: Don't hardcode "USD" here
            ("market", crypto.currency.as_str()),
            ("datatype", "json"),
            ("apikey", api_key),
        ]);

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

    match response {
        DigitalDailyResponse::Data { time_series } => {
            let Some((date, daily)) = time_series.into_iter().next() else {
                return Err(anyhow!("BETTER ERROR MESSAGE"));
            };
            Ok((date, daily.close))
        }
        DigitalDailyResponse::Error { message } => Err(anyhow!(message)),
        DigitalDailyResponse::Information { message } => Err(anyhow!(message)),
        DigitalDailyResponse::Note { message } => Err(anyhow!(message)),
    }
}

// TODO: Name for this func? Rust way
async fn total_value(open_positions: HashMap<Asset, Decimal>) -> Result<Decimal, anyhow::Error> {
    for (position, quantity) in &open_positions {
        println!("{position:?}: {quantity}");
    }

    let responses = get_asset_closes(open_positions).await?;

    let mut value = dec!(0);
    for response in responses {
        println!("{response:?}");

        // TODO: Get exchange rate here for anything that is not DKK
        // Possibly: https://frankfurter.dev/
        // https://api.frankfurter.dev/v2/rate/usd/dkk
        // {"date":"2026-12-06","base":"USD","quote":"DKK","rate":6.9089}
        value += response.close * response.quantity;
    }

    println!("Value: {value:?}");

    // TODO: Get current asset prices and calculate total value for portfolio.
    Ok(dec!(0))
}
