use anyhow::{Ok, anyhow};
use log::debug;
use num_format::{Locale, ToFormattedString};
use rust_decimal::{Decimal, RoundingStrategy, dec};
use std::{collections::HashMap, ops::AddAssign, result::Result};

use crate::{
    config::Config,
    data::{db::Db, trade_store},
    domain::{
        asset::{Asset, Crypto},
        currency::TargetCurrency,
        trade::{CryptoTrade, EquityTrade, Trade},
    },
    integration::{
        exchange_rate::{Currency, fetch_exchange_rates},
        market_data::resolve_position_closes,
        open_figi::{
            FigiMapping, InstrumentFetchResult, equity_from_listings, equity_listings_from_trade,
            fetch_instrument_metadata,
        },
    },
};

pub async fn run(db: Db, config: Config) -> Result<(), anyhow::Error> {
    // We destructure so the API keys are moved into their calls instead of cloned
    let Config {
        target_currency,
        openfigi_api_key,
        alpha_vantage_api_key,
        eodhd_api_key,
    } = config;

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

    let instruments = fetch_instrument_metadata(figi_mappings, openfigi_api_key).await?;

    if !instruments.errors_by_index.is_empty() {
        if instruments.instruments_by_index.is_empty() {
            return Err(anyhow!("could not fetch instruments for any securities"));
        }

        return Err(anyhow!(
            "could not fetch instruments for {} securities",
            instruments.errors_by_index.len()
        ));
    }

    let open_positions = calculate_open_positions(&trades, &instruments)?;

    let total_value = calculate_portfolio_value(
        open_positions,
        target_currency,
        alpha_vantage_api_key,
        eodhd_api_key,
    )
    .await?;

    println!("{}", format_currency(total_value, target_currency));

    Ok(())
}

// For equities, the underlying security is identified by ISIN + currency; the
// provider-reported symbol is only used when resolving a specific OpenFIGI listing.
// Omitting `symbol` here therefore lets quantities from trade groups
// that differ by symbol be summed under one security.
#[derive(Debug, Eq, PartialEq, Hash)]
struct SecurityKey<'a> {
    identifier: &'a str,
    currency: &'a str,
}

impl<'a> SecurityKey<'a> {
    const fn from_trade(trade: &'a Trade) -> Self {
        match trade {
            Trade::Equity(equity_trade) => Self {
                identifier: equity_trade.isin.as_str(),
                currency: equity_trade.price.currency.as_str(),
            },
            Trade::Crypto(crypto_trade) => Self {
                identifier: crypto_trade.symbol.as_str(),
                currency: crypto_trade.price.currency.as_str(),
            },
        }
    }
}

// `symbol` is included because it can carry exchange or market information
// used when resolving a trade to an instrument. This means the same underlying
// equity will be treated as two distinct groups if different providers report
// different symbols (e.g. one supplies a symbol while another omits it).
#[derive(Debug, Eq, PartialEq, Hash)]
struct EquityGroupKey<'a> {
    isin: &'a str,
    currency: &'a str,
    symbol: Option<&'a str>,
}

impl<'a> EquityGroupKey<'a> {
    fn from_equity_trade(equity_trade: &'a EquityTrade) -> Self {
        Self {
            isin: equity_trade.isin.as_str(),
            currency: equity_trade.price.currency.as_str(),
            symbol: equity_trade.symbol.as_deref(),
        }
    }
}

#[derive(Debug, Eq, PartialEq, Hash)]
struct CryptoGroupKey<'a> {
    symbol: &'a str,
    price: &'a str,
}

impl<'a> CryptoGroupKey<'a> {
    const fn from_crypto_trade(crypto_trade: &'a CryptoTrade) -> Self {
        Self {
            symbol: crypto_trade.symbol.as_str(),
            price: crypto_trade.price.currency.as_str(),
        }
    }
}

#[derive(Debug, Eq, PartialEq, Hash)]
enum TradeGroupKey<'a> {
    Equity(EquityGroupKey<'a>),
    Crypto(CryptoGroupKey<'a>),
}

impl<'a> TradeGroupKey<'a> {
    fn from_trade(trade: &'a Trade) -> Self {
        match trade {
            Trade::Equity(equity_trade) => {
                Self::Equity(EquityGroupKey::from_equity_trade(equity_trade))
            }
            Trade::Crypto(crypto_trade) => {
                Self::Crypto(CryptoGroupKey::from_crypto_trade(crypto_trade))
            }
        }
    }
}

struct TradeGroup<'a> {
    trade: &'a Trade,
    quantity: Decimal,
}

impl AddAssign<Decimal> for TradeGroup<'_> {
    fn add_assign(&mut self, rhs: Decimal) {
        self.quantity += rhs;
    }
}

fn calculate_open_positions(
    trades: &[Trade],
    instruments: &InstrumentFetchResult,
) -> Result<HashMap<Asset, Decimal>, anyhow::Error> {
    let mut trade_groups: HashMap<TradeGroupKey, TradeGroup> = HashMap::new();
    for trade in trades {
        let quantity = match &trade {
            Trade::Equity(e) => e.quantity,
            Trade::Crypto(c) => c.quantity,
        };

        trade_groups
            .entry(TradeGroupKey::from_trade(trade))
            .or_insert_with(|| TradeGroup {
                trade,
                quantity: dec!(0),
            })
            .add_assign(quantity);
    }

    // A security can be in several groups because providers report different
    // symbols, so a position is closed only if its groups total zero.
    let mut security_quantities: HashMap<SecurityKey, Decimal> = HashMap::new();
    for trade_group in &trade_groups {
        security_quantities
            .entry(SecurityKey::from_trade(trade_group.1.trade))
            .or_insert_with(|| dec!(0))
            .add_assign(trade_group.1.quantity);
    }

    let mut positions: HashMap<Asset, Decimal> = HashMap::new();
    for trade_group in &trade_groups {
        // Closed positions are skipped before resolving the listing, which would
        // otherwise prompt for an exchange or fail for a position of zero.
        if security_quantities[&SecurityKey::from_trade(trade_group.1.trade)] <= Decimal::ZERO {
            continue;
        }

        let asset = match trade_group.1.trade {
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
            .add_assign(trade_group.1.quantity);
    }

    Ok(positions)
}

async fn calculate_portfolio_value(
    open_positions: HashMap<Asset, Decimal>,
    target_currency: TargetCurrency,
    alpha_vantage_api_key: Option<String>,
    eodhd_api_key: Option<String>,
) -> Result<Decimal, anyhow::Error> {
    for (position, quantity) in &open_positions {
        debug!("Position: {position}. Quantity: {quantity}");
    }

    let target = Currency::from(target_currency);
    let exchange_rates = fetch_exchange_rates(
        &target,
        open_positions.keys().map(|asset| match asset {
            Asset::Equity(equity) => Currency::from(equity.currency.clone()),
            Asset::Crypto(crypto) => Currency::from(crypto.currency.clone()),
        }),
    )
    .await?;

    let position_closes = resolve_position_closes(
        open_positions,
        exchange_rates,
        alpha_vantage_api_key,
        eodhd_api_key,
    )
    .await?;

    let mut total_value = dec!(0);
    for position_close in position_closes {
        let position_value =
            position_close.close * position_close.quantity * position_close.exchange_rate.rate;
        total_value += position_value;

        debug!("Position: {position_close}. Value ({target}): {position_value}");
    }

    debug!("Portfolio value: {total_value}");
    Ok(total_value)
}

fn format_currency(value: Decimal, currency: TargetCurrency) -> String {
    // No EU locale, so EUR uses the German one
    let locale = match currency {
        TargetCurrency::Dkk => Locale::da,
        TargetCurrency::Usd => Locale::en,
        TargetCurrency::Eur => Locale::de,
    };

    let rounded = format!(
        "{:.2}",
        value.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero)
    );
    let (integer, fraction) = rounded.split_once('.').unwrap_or((rounded.as_str(), "00"));
    let integer = integer
        .parse::<u128>()
        .map_or_else(|_| integer.to_owned(), |n| n.to_formatted_string(&locale));

    format!("{integer}{}{fraction} {currency}", locale.decimal())
}
