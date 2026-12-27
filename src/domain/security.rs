use std::hash::Hash;

#[derive(Debug)]
pub struct Security {
    pub isin: String,
    pub name: Option<String>,
    pub currency: String,
}

// TODO: Decide how to handle `name` conflicts for the same ISIN + currency.
// Identity ignores `name`, so the first value wins in a HashSet, and imports
// skip existing DB keys, meaning a new name cannot fill a NULL/stale value.
impl PartialEq for Security {
    fn eq(&self, other: &Self) -> bool {
        self.isin == other.isin && self.currency == other.currency
    }
}

impl Hash for Security {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.isin.hash(state);
        self.currency.hash(state);
    }
}

impl Eq for Security {}
