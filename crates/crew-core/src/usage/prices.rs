use std::collections::HashMap;

use serde::Deserialize;

use super::TokenCounts;

/// USD per million tokens.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelPrice {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write5m: f64,
    pub cache_write1h: f64,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub as_of: String,
    #[serde(default)]
    pub proxy_for: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Priced {
    pub input_micros: u64,
    pub cache_read_micros: u64,
    pub cache_write_micros: u64,
    pub output_micros: u64,
    /// What the cache reads would have cost as uncached input.
    pub savings_micros: u64,
    pub approximate: bool,
}

impl Priced {
    pub fn total_micros(&self) -> u64 {
        self.input_micros + self.cache_read_micros + self.cache_write_micros + self.output_micros
    }
}

#[derive(Clone, Debug, Default)]
pub struct PriceTable {
    models: HashMap<String, ModelPrice>,
}

#[derive(Deserialize)]
struct PriceFile {
    models: HashMap<String, ModelPrice>,
}

const BUNDLED: &str = include_str!("prices.json");

impl PriceTable {
    pub fn bundled() -> PriceTable {
        PriceTable::from_json(BUNDLED).expect("bundled prices.json is valid")
    }

    pub fn from_json(text: &str) -> Result<PriceTable, serde_json::Error> {
        let file: PriceFile = serde_json::from_str(text)?;
        Ok(PriceTable {
            models: file.models,
        })
    }

    /// Exact id, then the id without a trailing `-YYYYMMDD`.
    pub fn price(&self, model: &str) -> Option<&ModelPrice> {
        if let Some(p) = self.models.get(model) {
            return Some(p);
        }
        let (base, date) = model.rsplit_once('-')?;
        if date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()) {
            self.models.get(base)
        } else {
            None
        }
    }

    pub fn cost(&self, model: &str, tokens: &TokenCounts) -> Option<Priced> {
        let p = self.price(model)?;
        let micros = |n: u64, per_million: f64| (n as f64 * per_million).round() as u64;
        let cache_read_micros = micros(tokens.cache_read, p.cache_read);
        Some(Priced {
            input_micros: micros(tokens.input, p.input),
            cache_read_micros,
            cache_write_micros: micros(tokens.cache_write_5m, p.cache_write5m)
                + micros(tokens.cache_write_1h, p.cache_write1h),
            output_micros: micros(tokens.output, p.output),
            savings_micros: micros(tokens.cache_read, p.input).saturating_sub(cache_read_micros),
            approximate: p.proxy_for.is_some(),
        })
    }
}
