//! chain-scout — CLI entry point.
//!
//! Usage:
//!   chain-scout btc <address> [--limit N]
//!   chain-scout eth <address> [--limit N] [--etherscan-key KEY]
//!   chain-scout --json-in addresses.json [--limit N]

mod btc;
mod eth;
mod model;
mod prices;
mod report;
mod tracker;

use anyhow::{anyhow, Context, Result};
use clap::{Parser, Subcommand};
use rust_decimal::Decimal;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::PathBuf;

use crate::model::Asset;
use crate::report::AddressReport;

#[derive(Parser, Debug)]
#[command(
    name = "chain-scout",
    version,
    about = "Analyze BTC/ETH wallet transactions with FIFO-based realized and unrealized gains.",
    long_about = "Fetches on-chain history for one or many Bitcoin / Ethereum addresses, prices\n\
                  each net inflow/outflow at the historical USD rate at the time of the\n\
                  transaction, applies FIFO accounting to sells (oldest lot first), and reports\n\
                  per-tx realized gains (for sells) and unrealized gains at the current spot price.\n\
                  \n\
                  Pass a single address via the `btc` or `eth` subcommand, or batch many via\n\
                  --json-in pointing to a JSON file (see README for format)."
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,

    /// Read a JSON file containing many BTC and/or ETH addresses and analyze them in one run.
    /// Mutually exclusive with the `btc` / `eth` subcommands.
    #[arg(long = "json-in", short = 'J', value_name = "FILE")]
    json_in: Option<PathBuf>,

    /// Optional Etherscan V2 API key used for any ETH addresses loaded via --json-in.
    /// Reads ETHERSCAN_API_KEY from the environment if not provided.
    #[arg(long, env = "ETHERSCAN_API_KEY", global = true)]
    etherscan_key: Option<String>,

    /// Limit on how many transactions to fetch per address.
    /// Default: 100. Increase for very active wallets.
    #[arg(long, global = true, default_value_t = 100)]
    limit: usize,

    /// Output as JSON instead of a formatted table.
    #[arg(long, global = true, default_value_t = false)]
    json: bool,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Analyze a Bitcoin address (legacy / segwit / bech32 all supported by mempool.space).
    Btc {
        /// The BTC address, e.g. bc1q... or 1... or 3...
        address: String,
    },
    /// Analyze an Ethereum address (native ETH transfers only; ERC-20 not included).
    Eth {
        /// The 0x-prefixed Ethereum address.
        address: String,
    },
}

// ---------- input file format ----------

/// Schema for the file pointed at by `--json-in`. Two shapes are accepted:
///
/// 1. An object with an `addresses` array of `{asset, address}` entries.
///    ```json
///    { "addresses": [
///        { "asset": "btc", "address": "bc1q..." },
///        { "asset": "eth", "address": "0x..." }
///    ]}
///    ```
///
/// 2. A bare array of strings — asset is auto-detected by prefix
///    (`0x` -> ETH, anything else -> BTC).
///    ```json
///    [ "bc1q...", "0xabc...", "1A1zP1eP5..." ]
///    ```
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum InputFile {
    Tagged { addresses: Vec<TaggedAddress> },
    Bare(Vec<String>),
}

#[derive(Debug, Deserialize)]
struct TaggedAddress {
    asset: AssetTag,
    address: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum AssetTag {
    Btc,
    Eth,
}

impl From<AssetTag> for Asset {
    fn from(t: AssetTag) -> Self {
        match t {
            AssetTag::Btc => Asset::Btc,
            AssetTag::Eth => Asset::Eth,
        }
    }
}

#[derive(Debug, Clone)]
struct Job {
    asset: Asset,
    address: String,
}

fn parse_input_file(path: &PathBuf) -> Result<Vec<Job>> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("Reading {}", path.display()))?;
    let parsed: InputFile = serde_json::from_str(&raw)
        .with_context(|| format!("Parsing JSON from {}", path.display()))?;

    let jobs: Vec<Job> = match parsed {
        InputFile::Tagged { addresses } => addresses
            .into_iter()
            .map(|t| Job {
                asset: t.asset.into(),
                address: t.address,
            })
            .collect(),
        InputFile::Bare(list) => list
            .into_iter()
            .map(|addr| {
                let asset = detect_asset(&addr);
                Job { asset, address: addr }
            })
            .collect(),
    };

    if jobs.is_empty() {
        return Err(anyhow!("No addresses found in {}", path.display()));
    }
    Ok(jobs)
}

fn detect_asset(address: &str) -> Asset {
    let trimmed = address.trim();
    if trimmed.starts_with("0x") || trimmed.starts_with("0X") {
        Asset::Eth
    } else {
        Asset::Btc
    }
}

// ---------- main ----------

fn main() -> Result<()> {
    let cli = Cli::parse();

    let client = reqwest::blocking::Client::builder()
        .user_agent("chain-scout/0.2 (+https://github.com/)")
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .context("Failed to build HTTP client")?;

    // Collect the list of (asset, address) jobs from either source.
    let jobs: Vec<Job> = match (&cli.cmd, &cli.json_in) {
        (Some(Cmd::Btc { address }), None) => vec![Job {
            asset: Asset::Btc,
            address: address.clone(),
        }],
        (Some(Cmd::Eth { address }), None) => vec![Job {
            asset: Asset::Eth,
            address: address.clone(),
        }],
        (None, Some(path)) => parse_input_file(path)?,
        (None, None) => {
            return Err(anyhow!(
                "Specify either a subcommand (btc / eth) or --json-in <FILE>. Try --help."
            ));
        }
        (Some(_), Some(_)) => {
            // clap's conflicts_with should prevent this, but be defensive.
            return Err(anyhow!(
                "--json-in cannot be combined with the btc / eth subcommands."
            ));
        }
    };

    // Cache the current spot price per asset so a batch of N addresses costs at
    // most 2 spot lookups regardless of N.
    let mut spot_cache: HashMap<Asset, Decimal> = HashMap::new();
    let mut reports: Vec<AddressReport> = Vec::with_capacity(jobs.len());

    let total = jobs.len();
    for (i, job) in jobs.iter().enumerate() {
        if total > 1 {
            eprintln!(
                "[{}/{}] {} {}",
                i + 1,
                total,
                job.asset.ticker(),
                job.address
            );
        }
        match analyze_one(&client, job, &mut spot_cache, cli.limit, cli.etherscan_key.as_deref()) {
            Ok(report) => reports.push(report),
            Err(e) => {
                // Don't abort the whole batch on a single failed address — record it and move on.
                eprintln!("  ! failed: {e:#}");
                reports.push(AddressReport::failed(job.asset, job.address.clone(), format!("{e:#}")));
            }
        }
    }

    if reports.iter().all(|r| r.is_failed()) {
        return Err(anyhow!("Every address failed; aborting."));
    }

    if cli.json {
        report::print_multi_json(&reports)?;
    } else {
        report::print_multi_table(&reports);
    }

    Ok(())
}

fn analyze_one(
    client: &reqwest::blocking::Client,
    job: &Job,
    spot_cache: &mut HashMap<Asset, Decimal>,
    limit: usize,
    etherscan_key: Option<&str>,
) -> Result<AddressReport> {
    let txs = match job.asset {
        Asset::Btc => btc::fetch_transactions(client, &job.address, limit)
            .with_context(|| format!("Fetching BTC transactions for {}", job.address))?,
        Asset::Eth => eth::fetch_transactions(client, &job.address, limit, etherscan_key)
            .with_context(|| format!("Fetching ETH transactions for {}", job.address))?,
    };

    if txs.is_empty() {
        return Ok(AddressReport::empty(job.asset, job.address.clone()));
    }

    let priced = prices::price_transactions(client, job.asset, &txs)?;
    let spot = if let Some(p) = spot_cache.get(&job.asset) {
        *p
    } else {
        let p = prices::current_price(client, job.asset)?;
        spot_cache.insert(job.asset, p);
        p
    };
    let analysis = tracker::analyze(&priced, spot);
    Ok(AddressReport::ok(
        job.asset,
        job.address.clone(),
        spot,
        analysis,
    ))
}
