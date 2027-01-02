use anyhow::{Context, Ok, anyhow};
use chrono::NaiveDate;
use reqwest_middleware::ClientBuilder;
use reqwest_retry::{RetryTransientMiddleware, policies::ExponentialBackoff};
use rust_decimal::{Decimal, dec};
use std::collections::HashMap;

use crate::domain::currency::TargetCurrency;

#[expect(dead_code, reason = "All fields will be used later")]
#[derive(Debug, Clone)]
pub struct ExchangeRate {
    pub source: Currency,
    pub target: Currency,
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

impl From<TargetCurrency> for Currency {
    fn from(currency: TargetCurrency) -> Self {
        let code = match currency {
            TargetCurrency::Dkk => "DKK",
            TargetCurrency::Usd => "USD",
            TargetCurrency::Eur => "EUR",
        };

        Self(code.to_owned())
    }
}

impl std::fmt::Display for Currency {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{0}", self.0)
    }
}

#[derive(Debug, serde::Deserialize)]
struct ExchangeRateResponse {
    #[serde(rename = "date")]
    date: NaiveDate,
    #[serde(rename = "base")]
    base: String,
    #[serde(rename = "quote")]
    quote: String,
    #[serde(rename = "rate")]
    rate: Decimal,
}

pub async fn fetch_exchange_rates(
    target_currency: &Currency,
    source_currencies: impl IntoIterator<Item = Currency>,
) -> Result<HashMap<Currency, ExchangeRate>, anyhow::Error> {
    // TODO: Reuse the HTTP client and fetch rates in batches
    let retry_policy = ExponentialBackoff::builder().build_with_max_retries(3);
    let frankfurter_client = ClientBuilder::new(reqwest::Client::new())
        .with(RetryTransientMiddleware::new_with_policy(retry_policy))
        .build();

    let mut currency_rates = HashMap::new();
    for source_currency in source_currencies {
        if currency_rates.contains_key(&source_currency) {
            continue;
        }

        if *target_currency == source_currency {
            currency_rates.insert(
                source_currency.clone(),
                ExchangeRate {
                    source: source_currency,
                    target: target_currency.clone(),
                    rate: dec!(1),
                    date: chrono::Utc::now().date_naive(),
                },
            );
            continue;
        }

        let request = frankfurter_client.get(format!(
            // "https://api.frankfurter.dev/v2/rate/<base>/<quote>"
            "https://api.frankfurter.dev/v2/rate/{source_currency}/{target_currency}"
        ));

        let response = request.send().await?;
        if !response.status().is_success() {
            return Err(anyhow!(
                "failed to get exchange rate from frankfurter.dev. Status code: {}",
                response.status()
            ));
        }

        let response: ExchangeRateResponse = response
            .json()
            .await
            .context("failed to deserialize the response body as JSON")?;

        currency_rates.insert(
            response.base.clone().into(),
            ExchangeRate {
                source: response.base.into(),
                target: response.quote.into(),
                rate: response.rate,
                date: response.date,
            },
        );
    }

    Ok(currency_rates)
}
