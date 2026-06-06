//! Core data model shared across fetchers, pricing, and the tracker.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub enum Asset {
    Btc,
    Eth,
}

impl Asset {
    pub fn ticker(self) -> &'static str {
        match self {
            Asset::Btc => "BTC",
            Asset::Eth => "ETH",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Direction {
    /// Net inflow to the wallet (acquisition).
    Buy,
    /// Net outflow from the wallet (disposal).
    Sell,
}

/// A normalized, asset-agnostic transaction *from the wallet's point of view*.
///
/// `amount` is the net signed change of the wallet's balance, but we store
/// it as positive together with `direction` to keep math obvious.
#[derive(Debug, Clone, Serialize)]
pub struct WalletTx {
    pub txid: String,
    pub timestamp: DateTime<Utc>,
    pub direction: Direction,
    /// Net asset amount in whole units (BTC or ETH), always positive.
    pub amount: Decimal,
    /// Optional fee in asset units (only set for outflows where we can attribute it).
    pub fee: Option<Decimal>,
}

/// A WalletTx enriched with the historical USD spot price at the moment of the tx.
#[derive(Debug, Clone, Serialize)]
pub struct PricedTx {
    pub tx: WalletTx,
    /// USD per 1 unit of the asset at the historical timestamp.
    pub historical_price_usd: Decimal,
}

impl PricedTx {
    /// USD value of the asset amount at the historical price.
    pub fn historical_value_usd(&self) -> Decimal {
        self.tx.amount * self.historical_price_usd
    }
}
