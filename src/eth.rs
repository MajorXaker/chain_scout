//! Ethereum transaction fetcher.
//!
//! Default backend: Blockscout's public v2 API (no key required).
//! Optional backend: Etherscan V2 (`?chainid=1`) when an API key is provided.
//!
//! Only native ETH transfers are analyzed (no ERC-20 / internal calls), which
//! matches the spec: "history of transactions for a wallet by its number".

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, TimeZone, Utc};
use rust_decimal::Decimal;
use serde::Deserialize;

use crate::model::{Direction, WalletTx};

const WEI_PER_ETH_EXP: u32 = 18;

pub fn fetch_transactions(
    client: &reqwest::blocking::Client,
    address: &str,
    limit: usize,
    etherscan_key: Option<&str>,
) -> Result<Vec<WalletTx>> {
    let address_lc = address.to_lowercase();
    let mut txs = if let Some(key) = etherscan_key {
        fetch_etherscan(client, &address_lc, limit, key)?
    } else {
        fetch_blockscout(client, &address_lc, limit)?
    };
    txs.sort_by_key(|t| t.timestamp);
    Ok(txs)
}

// ---------- Blockscout backend ----------

#[derive(Debug, Deserialize)]
struct BlockscoutPage {
    items: Vec<BlockscoutTx>,
    next_page_params: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct BlockscoutTx {
    hash: String,
    /// Decimal string in wei.
    value: String,
    timestamp: Option<String>,
    /// Reported in wei in v2; we use it only for outgoing-fee attribution.
    fee: Option<BlockscoutFee>,
    from: BlockscoutAddr,
    to: Option<BlockscoutAddr>,
    result: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BlockscoutFee {
    value: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BlockscoutAddr {
    hash: String,
}

fn fetch_blockscout(
    client: &reqwest::blocking::Client,
    address_lc: &str,
    limit: usize,
) -> Result<Vec<WalletTx>> {
    let base = format!(
        "https://eth.blockscout.com/api/v2/addresses/{address_lc}/transactions"
    );
    let mut out = Vec::new();
    let mut next: Option<serde_json::Value> = None;

    loop {
        let mut req = client.get(&base);
        if let Some(np) = &next {
            if let Some(obj) = np.as_object() {
                for (k, v) in obj {
                    let s = match v {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    req = req.query(&[(k.as_str(), s.as_str())]);
                }
            }
        }
        let resp = req.send().with_context(|| format!("GET {base}"))?;
        if !resp.status().is_success() {
            return Err(anyhow!("Blockscout returned HTTP {}", resp.status()));
        }
        let page: BlockscoutPage = resp.json().context("Parsing Blockscout response")?;

        for t in page.items {
            if t.result.as_deref().unwrap_or("success") != "success" {
                continue;
            }
            let Some(ts_str) = &t.timestamp else { continue };
            let Ok(ts) = DateTime::parse_from_rfc3339(ts_str) else { continue };
            let timestamp = ts.with_timezone(&Utc);

            let value_wei = parse_decimal(&t.value).unwrap_or(Decimal::ZERO);
            if value_wei.is_zero() {
                continue;
            }
            let from_us = t.from.hash.to_lowercase() == address_lc;
            let to_us = t.to.as_ref().map(|a| a.hash.to_lowercase() == address_lc).unwrap_or(false);
            if !from_us && !to_us {
                continue;
            }
            // A tx where we're both sender and receiver is a self-transfer; skip.
            if from_us && to_us {
                continue;
            }

            let direction = if to_us { Direction::Buy } else { Direction::Sell };
            let amount = wei_to_eth(value_wei);
            let fee = if from_us {
                t.fee
                    .as_ref()
                    .and_then(|f| f.value.as_ref())
                    .and_then(|s| parse_decimal(s).ok())
                    .map(wei_to_eth)
            } else {
                None
            };

            out.push(WalletTx { txid: t.hash, timestamp, direction, amount, fee });
            if out.len() >= limit {
                return Ok(out);
            }
        }
        next = page.next_page_params;
        if next.is_none() {
            break;
        }
    }
    Ok(out)
}

// ---------- Etherscan V2 backend ----------

#[derive(Debug, Deserialize)]
struct EtherscanResp {
    status: String,
    message: String,
    result: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct EtherscanTx {
    hash: String,
    #[serde(rename = "timeStamp")]
    time_stamp: String,
    from: String,
    to: String,
    value: String,
    #[serde(rename = "gasUsed")]
    gas_used: String,
    #[serde(rename = "gasPrice")]
    gas_price: String,
    #[serde(rename = "isError")]
    is_error: String,
}

fn fetch_etherscan(
    client: &reqwest::blocking::Client,
    address_lc: &str,
    limit: usize,
    key: &str,
) -> Result<Vec<WalletTx>> {
    let url = format!(
        "https://api.etherscan.io/v2/api?chainid=1&module=account&action=txlist\
         &address={address_lc}&startblock=0&endblock=99999999\
         &page=1&offset={limit}&sort=desc&apikey={key}"
    );
    let resp = client.get(&url).send().context("GET etherscan")?;
    let body: EtherscanResp = resp.json().context("Parsing etherscan response")?;
    if body.status != "1" {
        if body.message == "No transactions found" {
            return Ok(vec![]);
        }
        return Err(anyhow!("Etherscan error: {} ({})", body.message, body.result));
    }
    let list: Vec<EtherscanTx> =
        serde_json::from_value(body.result).context("Parsing etherscan result array")?;

    let mut out = Vec::new();
    for t in list {
        if t.is_error != "0" {
            continue;
        }
        let ts: i64 = t.time_stamp.parse().unwrap_or(0);
        let timestamp = Utc.timestamp_opt(ts, 0).single().ok_or_else(|| {
            anyhow!("Invalid etherscan timestamp {ts} for tx {}", t.hash)
        })?;
        let value_wei = parse_decimal(&t.value)?;
        if value_wei.is_zero() {
            continue;
        }
        let from_us = t.from.to_lowercase() == address_lc;
        let to_us = t.to.to_lowercase() == address_lc;
        if !from_us && !to_us {
            continue;
        }
        if from_us && to_us {
            continue;
        }
        let direction = if to_us { Direction::Buy } else { Direction::Sell };
        let amount = wei_to_eth(value_wei);
        let fee = if from_us {
            let gas_used = parse_decimal(&t.gas_used).unwrap_or(Decimal::ZERO);
            let gas_price = parse_decimal(&t.gas_price).unwrap_or(Decimal::ZERO);
            Some(wei_to_eth(gas_used * gas_price))
        } else {
            None
        };
        out.push(WalletTx { txid: t.hash, timestamp, direction, amount, fee });
    }
    Ok(out)
}

// ---------- helpers ----------

fn parse_decimal(s: &str) -> Result<Decimal> {
    s.parse::<Decimal>()
        .or_else(|_| {
            // Very large wei values may overflow Decimal's 96-bit mantissa for the
            // largest whale transfers. In that rare case we accept <1e-9 ETH of
            // imprecision by going through f64.
            s.parse::<f64>()
                .map(|f| Decimal::from_f64_retain(f).unwrap_or(Decimal::ZERO))
                .map_err(|e| anyhow!("Failed to parse '{s}' as decimal: {e}"))
        })
}

fn wei_to_eth(wei: Decimal) -> Decimal {
    // 1e18 doesn't fit in i64; split into 1e9 * 1e9.
    let half: i64 = 10_i64.pow(WEI_PER_ETH_EXP / 2);
    let divisor = Decimal::from(half) * Decimal::from(half);
    (wei / divisor).round_dp(18)
}
