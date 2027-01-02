use anyhow::anyhow;
use chrono::NaiveDate;
use log::debug;
use rust_decimal::Decimal;
use std::collections::HashMap;

use crate::{
    config::{ALPHA_VANTAGE_API_KEY, EODHD_API_KEY},
    domain::asset::Asset,
    integration::{
        alpha_vantage::AlphaVantageApi,
        eodhd::EodhdApi,
        exchange_rate::{Currency, ExchangeRate},
        market_data_provider::{DailyClose, FetchError, MarketDataProvider},
    },
};

#[derive(Debug)]
pub struct PositionClose {
    asset: Asset,
    pub quantity: Decimal,
    pub close: Decimal,
    date: NaiveDate,
    pub exchange_rate: ExchangeRate,
}

impl std::fmt::Display for PositionClose {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}: quantity {}, close {}, date {}, exchange rate {} -> {}: {}",
            self.asset,
            self.quantity,
            self.close,
            self.date,
            self.exchange_rate.source,
            self.exchange_rate.target,
            self.exchange_rate.rate
        )
    }
}

#[derive(PartialEq, Clone, Copy)]
enum ProviderKind {
    Eodhd,
    AlphaVantage,
}

impl ProviderKind {
    const fn other(self) -> Self {
        match self {
            Self::Eodhd => Self::AlphaVantage,
            Self::AlphaVantage => Self::Eodhd,
        }
    }
}

impl std::fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Eodhd => write!(f, "Eodhd"),
            Self::AlphaVantage => write!(f, "AlphaVantage"),
        }
    }
}

struct ProviderSet {
    eodhd_api: EodhdApi,
    alpha_vantage_api: AlphaVantageApi,
    primary: ProviderKind,
    active: ProviderKind,
}

enum MarketDataApi {
    EodhdApi(EodhdApi),
    AlphaVantageApi(AlphaVantageApi),
    Both(ProviderSet),
}

impl MarketDataApi {
    pub const fn both(
        eodhd_api: EodhdApi,
        alpha_vantage_api: AlphaVantageApi,
        primary: ProviderKind,
    ) -> Self {
        Self::Both(ProviderSet {
            eodhd_api,
            alpha_vantage_api,
            primary,
            active: primary,
        })
    }
}

impl MarketDataProvider for MarketDataApi {
    async fn fetch_close(&mut self, asset: &Asset) -> Result<DailyClose, FetchError> {
        match self {
            Self::AlphaVantageApi(alpha_vantage_api) => alpha_vantage_api.fetch_close(asset).await,
            Self::EodhdApi(eodhd_api) => eodhd_api.fetch_close(asset).await,
            Self::Both(provider_set) => {
                let err = match provider_set.active {
                    ProviderKind::Eodhd => match provider_set.eodhd_api.fetch_close(asset).await {
                        Ok(daily_close) => return Ok(daily_close),
                        Err(err) => err,
                    },
                    ProviderKind::AlphaVantage => {
                        match provider_set.alpha_vantage_api.fetch_close(asset).await {
                            Ok(daily_close) => return Ok(daily_close),
                            Err(err) => err,
                        }
                    }
                };

                if provider_set.primary != provider_set.active {
                    // Already on the fallback provider and it failed too, so return the error.
                    return Err(err);
                }

                let provider_called = provider_set.active;
                let fallback = provider_called.other();

                if err.should_switch_provider() {
                    provider_set.active = fallback;
                    debug!(
                        "{provider_called} fetch failed for {asset}: {err}; switching permanently to {fallback}"
                    );
                } else {
                    debug!(
                        "{provider_called} fetch failed for {asset}: {err}; trying {fallback} for this asset only"
                    );
                }

                match fallback {
                    ProviderKind::Eodhd => provider_set.eodhd_api.fetch_close(asset).await,
                    ProviderKind::AlphaVantage => {
                        provider_set.alpha_vantage_api.fetch_close(asset).await
                    }
                }
            }
        }
    }
}

pub async fn resolve_position_closes(
    positions: HashMap<Asset, Decimal>,
    exchanges_rates: HashMap<Currency, ExchangeRate>,
    alpha_vantage_api_key: Option<String>,
    eodhd_api_key: Option<String>,
) -> Result<Vec<PositionClose>, anyhow::Error> {
    let alpha_vantage_api = alpha_vantage_api_key.map(AlphaVantageApi::new);
    let eodhd_api = eodhd_api_key.map(EodhdApi::new);

    let mut api = match (alpha_vantage_api, eodhd_api) {
        (Some(alpha_vantage), Some(eodhd)) => {
            MarketDataApi::both(eodhd, alpha_vantage, ProviderKind::Eodhd)
        }
        (None, Some(eodhd)) => MarketDataApi::EodhdApi(eodhd),
        (Some(alpha_vantage), None) => MarketDataApi::AlphaVantageApi(alpha_vantage),
        (None, None) => {
            return Err(anyhow!(
                "neither {ALPHA_VANTAGE_API_KEY} nor {EODHD_API_KEY} is set"
            ));
        }
    };

    let mut position_closes = Vec::new();
    for (asset, quantity) in positions {
        let currency = match &asset {
            Asset::Equity(equity) => &equity.currency,
            Asset::Crypto(crypto) => &crypto.currency,
        };

        let exchange_rate = exchanges_rates
            .get(&Currency::from(currency.clone()))
            .cloned()
            .ok_or_else(|| anyhow!("missing exchange rate for {currency}"))?;

        let daily_close = api.fetch_close(&asset).await?;

        position_closes.push(PositionClose {
            asset,
            quantity,
            close: daily_close.close,
            date: daily_close.date,
            exchange_rate,
        });
    }

    Ok(position_closes)
}
