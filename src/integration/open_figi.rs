use anyhow::{Context, anyhow};
use inquire::{InquireError, Select};
use log::{error, info};
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use reqwest_middleware::ClientBuilder;
use reqwest_retry::{RetryTransientMiddleware, policies::ExponentialBackoff};
use std::collections::{HashMap, HashSet};

use crate::domain::{asset::Equity, trade::EquityTrade};

pub const FIGI_API_KEY: &str = "INVPORIS_OPENFIGI_API_KEY";

/// A FIGI match returned by `OpenFigi` for an equity.
#[derive(Debug, Eq, PartialEq, Hash)]
pub struct FigiData {
    pub ticker: String,
    pub exchange_code: String,
    pub figi: String,
}

/// Equity details associated with a trade or set of trades.
#[derive(Debug, Eq, PartialEq, Hash)]
pub struct EquityDetails {
    pub isin: String,
    pub currency: String,
    pub market_identifier_code: Option<String>,
}

#[derive(Debug, Eq, PartialEq, Hash)]
pub struct EquityListing {
    pub figi_data: FigiData,
    pub details: EquityDetails,
}

impl EquityListing {
    pub fn from_mapping_and_metadata(
        figi_mapping: &FigiMapping,
        instrument_metadata: &InstrumentMetadata,
    ) -> Self {
        Self {
            figi_data: FigiData {
                ticker: instrument_metadata.ticker.clone(),
                exchange_code: instrument_metadata.exchange_code.clone(),
                figi: instrument_metadata.figi.clone(),
            },
            details: EquityDetails {
                isin: figi_mapping.isin.clone(),
                currency: figi_mapping.currency.clone(),
                market_identifier_code: figi_mapping.market_identifier_code.clone(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FigiMapping {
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

impl crate::domain::trade::EquityTrade {
    pub fn to_figi_mapping(&self) -> FigiMapping {
        let isin = &self.isin;

        let mic = if self.provider == Some(crate::domain::trade::Provider::Saxo) {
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

#[expect(
    dead_code,
    reason = "composite_figi will be used later when persisting metadata"
)]
#[derive(Debug, serde::Deserialize)]
pub struct InstrumentMetadata {
    #[serde(rename = "figi")]
    figi: String,

    #[serde(rename = "compositeFIGI")]
    composite_figi: String,

    #[serde(rename = "exchCode")]
    exchange_code: String,

    #[serde(rename = "ticker")]
    ticker: String,
}

pub struct InstrumentFetchResult {
    pub instruments_by_index: HashMap<FigiMapping, Vec<InstrumentMetadata>>,
    pub errors_by_index: HashMap<FigiMapping, anyhow::Error>,
}

pub async fn fetch_instrument_metadata(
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

pub fn equity_listings_from_trade(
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

#[derive(Debug)]
struct ListingOption<'a> {
    ticker: &'a str,
    exchange_code: &'a str,
    figi: &'a str,
}

impl<'a> From<&'a EquityListing> for ListingOption<'a> {
    fn from(equity_listing: &'a EquityListing) -> Self {
        Self {
            ticker: &equity_listing.figi_data.ticker,
            exchange_code: &equity_listing.figi_data.exchange_code,
            figi: &equity_listing.figi_data.figi,
        }
    }
}

impl std::fmt::Display for ListingOption<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Ticker: {}, Exchange code: {}, FIGI: {}",
            self.ticker, self.exchange_code, self.figi
        )
    }
}

pub fn equity_from_listings(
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

    anyhow::ensure!(!listings.is_empty(), "no equity listings for {trade}");

    let allowed_exchanges = HashSet::from(EXCHANGES);
    let allowed_listings = listings
        .iter()
        .filter(|&el| {
            allowed_exchanges.contains(el.figi_data.exchange_code.to_ascii_uppercase().as_str())
        })
        .collect::<Vec<_>>();

    match allowed_listings.as_slice() {
        [] => {
            error!(
                "no match for {trade} in allowed exchanges. Allowed exchanges: {allowed_exchanges:?}"
            );
            Err(anyhow!("no matches for {trade} in allowed exchanges"))
        }
        [single_match] => Ok(Equity {
            isin: single_match.details.isin.clone(),
            figi: single_match.figi_data.figi.clone(),
            currency: single_match.details.currency.clone(),
            ticker: single_match.figi_data.ticker.clone(),
            exchange_code: single_match.figi_data.exchange_code.clone(),
        }),
        _ => {
            // TODO: Improve the UX for selecting between multiple exchanges
            let answer: Result<ListingOption, InquireError> = Select::new(
                format!(
                    "Multiple exchanges found for ISIN: {}, Currency: {}. Choose the one to use:",
                    trade.isin, trade.price.currency
                )
                .as_str(),
                allowed_listings
                    .iter()
                    .map(|&e| ListingOption::from(e))
                    .collect(),
            )
            .with_vim_mode(true)
            .prompt();

            let Ok(choice) = answer else {
                return Err(anyhow!("error making a choice"));
            };

            log::debug!("FIGI: {choice:?}");

            let chosen_match = allowed_listings
                .iter()
                .find(|el| el.figi_data.figi == choice.figi)
                .ok_or_else(|| anyhow!("match not found based on FIGI"))?;

            Ok(Equity {
                isin: chosen_match.details.isin.clone(),
                figi: chosen_match.figi_data.figi.clone(),
                currency: chosen_match.details.currency.clone(),
                ticker: chosen_match.figi_data.ticker.clone(),
                exchange_code: chosen_match.figi_data.exchange_code.clone(),
            })
        }
    }
}

fn equity_listings_from_metadata(
    metadata: &[InstrumentMetadata],
    mapping: &FigiMapping,
) -> Result<Vec<EquityListing>, anyhow::Error> {
    anyhow::ensure!(!metadata.is_empty(), "no instrument metadata for {mapping}");

    Ok(metadata
        .iter()
        .map(|im| EquityListing::from_mapping_and_metadata(mapping, im))
        .collect())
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

struct MappingJobResult {
    instruments: HashMap<FigiMapping, Vec<InstrumentMetadata>>,
    errors: HashMap<FigiMapping, anyhow::Error>,
    identifiers_not_found: Vec<MappingJob>,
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
