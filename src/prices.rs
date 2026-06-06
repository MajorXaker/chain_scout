//! Price lookups against CryptoCompare's free public API.
//!
//! * `pricehistorical` returns the daily-close USD price for any historical
//!   unix timestamp, all the way back to 2010. No API key required for the
//!   free tier; rate limit is generous (~300/min, ~7500/day) and well within
//!   what a single-wallet analysis needs.
//! * `price` returns the current spot USD price.
//!
//! We cache historical lookups by UTC date — two txs on the same day will only
//! cost one API call.

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde_json::Value;
use std::collections::HashMap;
use std::thread::sleep;
use std::time::Duration;

use crate::model::{Asset, PricedTx, WalletTx};

const HIST_URL: &str = "https://min-api.cryptocompare.com/data/pricehistorical";
const SPOT_URL: &str = "https://min-api.cryptocompare.com/data/price";

pub fn current_price(client: &reqwest::blocking::Client, asset: Asset) -> Result<Decimal> {
    let resp: Value = client
        .get(SPOT_URL)
        .query(&[("fsym", asset.ticker()), ("tsyms", "USD")])
        .send()
        .context("GET CryptoCompare spot price")?
        .json()
        .context("Parsing spot price JSON")?;
    extract_usd(&resp).ok_or_else(|| anyhow!("Spot price missing USD field: {resp}"))
}

pub fn price_transactions(
    client: &reqwest::blocking::Client,
    asset: Asset,
    txs: &[WalletTx],
) -> Result<Vec<PricedTx>> {
    let mut cache: HashMap<i64, Decimal> = HashMap::new();
    let mut out = Vec::with_capacity(txs.len());
    let mut first = true;

    for tx in txs {
        let day_ts = day_bucket(tx.timestamp);
        let price = if let Some(p) = cache.get(&day_ts) {
            *p
        } else {
            // Be gentle with the free tier; first call has no delay.
            if !first {
                sleep(Duration::from_millis(250));
            }
            first = false;
            let p = historical_price(client, asset, day_ts)
                .with_context(|| format!("Pricing tx {} at ts {}", tx.txid, day_ts))?;
            cache.insert(day_ts, p);
            p
        };
        out.push(PricedTx {
            tx: tx.clone(),
            historical_price_usd: price,
        });
    }
    Ok(out)
}

fn historical_price(
    client: &reqwest::blocking::Client,
    asset: Asset,
    ts: i64,
) -> Result<Decimal> {
    let resp: Value = client
        .get(HIST_URL)
        .query(&[
            ("fsym", asset.ticker()),
            ("tsyms", "USD"),
            ("ts", &ts.to_string()),
        ])
        .send()
        .context("GET CryptoCompare historical price")?
        .json()
        .context("Parsing historical price JSON")?;

    if resp.get("Response").and_then(|v| v.as_str()) == Some("Error") {
        return Err(anyhow!(
            "CryptoCompare error: {}",
            resp.get("Message").and_then(|v| v.as_str()).unwrap_or("unknown")
        ));
    }
    resp.get(asset.ticker())
        .and_then(|v| v.get("USD"))
        .and_then(decimal_from_json)
        .ok_or_else(|| anyhow!("No USD price in response: {resp}"))
}

fn extract_usd(v: &Value) -> Option<Decimal> {
    v.get("USD").and_then(decimal_from_json)
}

fn decimal_from_json(v: &Value) -> Option<Decimal> {
    match v {
        Value::Number(n) => {
            if let Some(f) = n.as_f64() {
                Decimal::from_f64_retain(f)
            } else if let Some(i) = n.as_i64() {
                Some(Decimal::from(i))
            } else {
                None
            }
        }
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// Bucket a tx timestamp to 00:00 UTC of that day. CryptoCompare's
/// pricehistorical with a daily bucket is stable across calls.
fn day_bucket(ts: DateTime<Utc>) -> i64 {
    let secs_per_day = 86_400;
    (ts.timestamp() / secs_per_day) * secs_per_day
}
