use chrono::NaiveDate;
use reqwest_middleware::ClientBuilder;
use reqwest_retry::{RetryTransientMiddleware, policies::ExponentialBackoff};
use rust_decimal::Decimal;
use std::collections::{HashMap, HashSet};

#[expect(dead_code, reason = "All fields will be used later")]
#[derive(Debug, Clone)]
pub struct ExchangeRate {
    pub base: Currency,
    pub quote: Currency,
    pub rate: Decimal,
    pub date: NaiveDate,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Currency(String);

impl From<String> for Currency {
    fn from(currency: String) -> Self {
        Self(currency)
    }
}

// TODO: Better name for this fn
// TODO: Better name for quote_currencies
pub async fn fetch_exchange_rates(
    base: Currency,
    quote_currencies: impl IntoIterator<Item = String>,
) -> Result<HashMap<Currency, ExchangeRate>, anyhow::Error> {
    // TODO: Get exchange rate here for anything that is not DKK
    // Possibly: https://frankfurter.dev/
    // https://api.frankfurter.dev/v2/rate/usd/dkk
    // {"date":"2026-12-06","base":"USD","quote":"DKK","rate":6.9089}

    let retry_policy = ExponentialBackoff::builder().build_with_max_retries(3);
    let frankfurter_client = ClientBuilder::new(reqwest::Client::new())
        .with(RetryTransientMiddleware::new_with_policy(retry_policy))
        .build();

    let x = HashSet::new();
    let y = HashMap::new();
    for currency in quote_currencies {}

    // let mut request = client
    //     .post(format!("https://api.frankfurter.dev/v2/rate/{base}/{}")
    //     .header(ACCEPT, APPLICATION_JSON)
    //     .header(CONTENT_TYPE, APPLICATION_JSON);
    //
    // if let Some(api_key) = figi_api_key {
    //     request = request.header(OPENFIGI_APIKEY, api_key);
    // }
    //
    // let response = request
    //     .body(serde_json::to_vec(mapping_jobs)?)
    //     .send()
    //     .await?;
}

// Errors
//
// The API returns standard HTTP status codes with a JSON body.
//
// {
//   "status": 422,
//   "message": "invalid currency: ABC"
// }

// TODO: Better name for this
#[derive(Debug, serde::Serialize)]
struct RateResponse {
    date: NaiveDate,
    base: String,
    quote: String,
    rate: Decimal,
}
