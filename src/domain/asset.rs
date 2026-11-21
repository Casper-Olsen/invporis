#[derive(Debug, Eq, PartialEq, Hash)]
pub enum Asset {
    Equity(Equity),
    Crypto(Crypto),
}

// MIC is only needed for OpenFIGI lookup during import, so we discard it
// afterwards to avoid affecting equity equality and hashing.
#[derive(Debug, Eq, PartialEq, Hash)]
pub struct Equity {
    pub isin: String,
    pub currency: String,
    pub ticker: String,
    pub exchange_code: String,
}

#[derive(Debug, Eq, PartialEq, Hash)]
pub struct Crypto {
    pub symbol: String,
    pub currency: String,
}
