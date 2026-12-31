use std::hash::Hash;

#[derive(Debug, Eq, PartialEq, Hash)]
pub enum Asset {
    Equity(Equity),
    Crypto(Crypto),
}

impl std::fmt::Display for Asset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Equity(equity) => write!(f, "{equity}"),
            Self::Crypto(crypto) => write!(f, "{crypto}"),
        }
    }
}

// MIC is only needed for OpenFIGI lookup during import, so we discard it afterwards
/// An equity, identified by its ISIN and trading currency
#[derive(Debug)]
pub struct Equity {
    /// International Securities Identification Number (ISIN)
    pub isin: String,
    /// Bloomberg exchange code
    pub exchange_code: String,
    /// Financial Instrument Global Identifier (FIGI)
    pub figi: String,
    /// Ticker symbol on the exchange identified by [`Self::exchange_code`],
    /// in Bloomberg/OpenFIGI format (e.g. share classes use a slash, `BRK/B`).
    pub ticker: String,
    /// Currency in which the equity is quoted on the exchange identified by
    /// [`Self::exchange_code`].
    pub currency: String,
}

impl std::fmt::Display for Equity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} (ISIN: {}, currency: {}, exchange: {}, FIGI: {})",
            self.ticker, self.isin, self.currency, self.exchange_code, self.figi
        )
    }
}

impl PartialEq for Equity {
    fn eq(&self, other: &Self) -> bool {
        self.isin == other.isin && self.currency == other.currency
    }
}

impl Hash for Equity {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.isin.hash(state);
        self.currency.hash(state);
    }
}

impl Eq for Equity {}

#[derive(Debug, Eq, PartialEq, Hash)]
pub struct Crypto {
    pub symbol: String,
    pub currency: String,
}

impl std::fmt::Display for Crypto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} (currency: {})", self.symbol, self.currency)
    }
}
