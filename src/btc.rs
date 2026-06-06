//! Bitcoin transaction fetcher backed by mempool.space's public REST API.
//!
//! For each confirmed tx that touches the address we compute the *net* delta
//! in BTC (sum of outputs to the address minus sum of inputs from it). Positive
//! delta -> Buy (inflow); negative -> Sell (outflow). Fees aren't part of the
//! delta math because they're already included in the on-chain values.

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, TimeZone, Utc};
use rust_decimal::Decimal;
use serde::Deserialize;

use crate::model::{Direction, WalletTx};

const SATS_PER_BTC: i64 = 100_000_000;
const API_BASE: &str = "https://mempool.space/api";

#[derive(Debug, Deserialize)]
struct MempoolTx {
    txid: String,
    status: TxStatus,
    vin: Vec<Vin>,
    vout: Vec<Vout>,
    fee: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct TxStatus {
    confirmed: bool,
    block_time: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct Vin {
    prevout: Option<Prevout>,
}

#[derive(Debug, Deserialize)]
struct Prevout {
    scriptpubkey_address: Option<String>,
    value: i64,
}

#[derive(Debug, Deserialize)]
struct Vout {
    scriptpubkey_address: Option<String>,
    value: i64,
}

pub fn fetch_transactions(
    client: &reqwest::blocking::Client,
    address: &str,
    limit: usize,
) -> Result<Vec<WalletTx>> {
    let mut out: Vec<WalletTx> = Vec::new();
    let mut last_seen_txid: Option<String> = None;

    while out.len() < limit {
        let url = match &last_seen_txid {
            None => format!("{API_BASE}/address/{address}/txs/chain"),
            Some(tx) => format!("{API_BASE}/address/{address}/txs/chain/{tx}"),
        };

        let resp = client.get(&url).send().with_context(|| format!("GET {url}"))?;
        if !resp.status().is_success() {
            return Err(anyhow!(
                "mempool.space returned HTTP {} for {url}",
                resp.status()
            ));
        }
        let page: Vec<MempoolTx> = resp.json().context("Parsing mempool.space response")?;
        if page.is_empty() {
            break;
        }
        let page_last_txid = page.last().map(|t| t.txid.clone());

        for tx in page {
            if !tx.status.confirmed {
                continue;
            }
            let Some(ts) = tx.status.block_time else { continue };
            let timestamp = Utc.timestamp_opt(ts, 0).single().ok_or_else(|| {
                anyhow!("Invalid block_time {ts} for tx {}", tx.txid)
            })?;

            let (direction, amount_sats, fee_sats) = compute_net(&tx, address);
            if amount_sats == 0 {
                // Self-transfer or address not actually affected: skip.
                continue;
            }
            out.push(WalletTx {
                txid: tx.txid,
                timestamp,
                direction,
                amount: sats_to_btc(amount_sats.unsigned_abs() as i64),
                fee: fee_sats.map(|f| sats_to_btc(f)),
            });
            if out.len() >= limit {
                break;
            }
        }

        // mempool.space pages have 25 entries; if we got fewer we're done.
        match page_last_txid {
            Some(t) if out.len() < limit => last_seen_txid = Some(t),
            _ => break,
        }
    }

    // Oldest first — easier to reason about for FIFO downstream.
    out.sort_by_key(|t| t.timestamp);
    Ok(out)
}

/// Returns (direction, signed_amount_sats, attributed_fee_sats_if_outflow)
fn compute_net(tx: &MempoolTx, address: &str) -> (Direction, i64, Option<i64>) {
    let inflow: i64 = tx
        .vout
        .iter()
        .filter(|v| v.scriptpubkey_address.as_deref() == Some(address))
        .map(|v| v.value)
        .sum();
    let outflow: i64 = tx
        .vin
        .iter()
        .filter_map(|v| v.prevout.as_ref())
        .filter(|p| p.scriptpubkey_address.as_deref() == Some(address))
        .map(|p| p.value)
        .sum();

    let net = inflow - outflow;
    if net >= 0 {
        (Direction::Buy, net, None)
    } else {
        // The fee was effectively paid out of the spent inputs; attribute it
        // proportionally if this address contributed all inputs, otherwise leave None.
        let attribute_fee = outflow > 0
            && tx
                .vin
                .iter()
                .filter_map(|v| v.prevout.as_ref())
                .all(|p| p.scriptpubkey_address.as_deref() == Some(address));
        (Direction::Sell, net, if attribute_fee { tx.fee } else { None })
    }
}

fn sats_to_btc(sats: i64) -> Decimal {
    Decimal::new(sats, 0) / Decimal::new(SATS_PER_BTC, 0)
}

#[allow(dead_code)]
fn parse_ts(ts: i64) -> Result<DateTime<Utc>> {
    Utc.timestamp_opt(ts, 0)
        .single()
        .ok_or_else(|| anyhow!("Invalid timestamp {ts}"))
}
