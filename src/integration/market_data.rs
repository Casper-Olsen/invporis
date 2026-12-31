use anyhow::anyhow;
use chrono::NaiveDate;
use log::debug;
use rust_decimal::Decimal;
use std::{collections::HashMap, env};

use crate::{
    domain::asset::Asset,
    integration::{
        alpha_vantage::{ALPHA_VANTAGE_API_KEY, AlphaVantageApi},
        eodhd::{EODHD_API_KEY, EodhdApi},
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

enum MarketDataApi {
    AlphaVantageApi(AlphaVantageApi),
    EodhdApi(EodhdApi),
    Both {
        alpha_vantage: AlphaVantageApi,
        eodhd: EodhdApi,
    },
}

impl MarketDataProvider for MarketDataApi {
    async fn fetch_close(&self, asset: &Asset) -> Result<DailyClose, FetchError> {
        match self {
            Self::AlphaVantageApi(alpha_vantage_api) => alpha_vantage_api.fetch_close(asset).await,
            Self::EodhdApi(eodhd_api) => eodhd_api.fetch_close(asset).await,
            Self::Both {
                alpha_vantage,
                eodhd,
            } => {
                let daily_close = eodhd.fetch_close(asset).await;
                if daily_close.is_ok() {
                    return daily_close;
                }

                debug!(
                    "EODHD fetch failed for {asset}, falling back to AlphaVantage: {daily_close:?}"
                );

                // TODO: Store state here, to make sure we don't keep calling eodhd after the
                // fallback to AlphaVantage. It depends on the error type though. For example if
                // it's not found we don't want to permanetly fall back.
                alpha_vantage.fetch_close(asset).await
            }
        }
    }
}

pub async fn resolve_position_closes(
    positions: HashMap<Asset, Decimal>,
    exchanges_rates: HashMap<Currency, ExchangeRate>,
) -> Result<Vec<PositionClose>, anyhow::Error> {
    let alpha_vantage_api = env::var(ALPHA_VANTAGE_API_KEY)
        .ok()
        .map(AlphaVantageApi::new);

    let eodhd_api = env::var(EODHD_API_KEY).ok().map(EodhdApi::new);

    let api = match (alpha_vantage_api, eodhd_api) {
        (Some(alpha_vantage), Some(eodhd)) => MarketDataApi::Both {
            alpha_vantage,
            eodhd,
        },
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
