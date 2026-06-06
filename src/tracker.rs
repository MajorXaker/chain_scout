//! FIFO lot tracking.
//!
//! Every Buy creates a "lot" (amount + cost basis at the time). Every Sell
//! consumes lots from the oldest forward. We compute:
//!
//! * For a **Buy**, the *potential* (unrealized) gain assuming the wallet held
//!   it until now: `(current_spot - historical_price) * amount`. We also report
//!   it as a fraction of the remaining lot after later sells consumed part of it,
//!   so users can see how much of the original buy is still on the table.
//!
//! * For a **Sell**, the *realized* gain: for every lot slice consumed, we add
//!   `(sell_price - lot_price) * slice_amount` to that sell's realized PnL.
//!
//! All math uses `rust_decimal::Decimal` to avoid float drift on large
//! cost-basis numbers.

use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use std::collections::VecDeque;

use crate::model::{Direction, PricedTx};

#[derive(Debug, Clone)]
pub struct Lot {
    /// Index back into the original priced transactions list — used to attribute
    /// "remaining amount" stats to the originating Buy after sells have eaten it.
    pub buy_idx: usize,
    pub remaining_amount: Decimal,
    pub price_per_unit_usd: Decimal,
}

#[derive(Debug, Clone)]
pub struct AnalyzedTx {
    pub tx: PricedTx,
    /// Set on Buy txs: how much of the original amount is still un-sold.
    pub remaining_amount: Option<Decimal>,
    /// Set on Buy txs: unrealized gain on `remaining_amount` at current spot.
    pub unrealized_gain_usd: Option<Decimal>,
    /// Set on Sell txs: realized USD PnL summed over consumed FIFO lots.
    pub realized_gain_usd: Option<Decimal>,
    /// Set on Sell txs: average historical cost basis ($/unit) of the lots consumed.
    pub avg_cost_basis_usd: Option<Decimal>,
}

#[derive(Debug, Clone)]
pub struct Summary {
    pub total_realized_usd: Decimal,
    pub total_unrealized_usd: Decimal,
    pub holding_amount: Decimal,
    pub holding_cost_basis_usd: Decimal,
    pub holding_market_value_usd: Decimal,
}

#[derive(Debug, Clone)]
pub struct Analysis {
    pub txs: Vec<AnalyzedTx>,
    pub summary: Summary,
}

pub fn analyze(priced: &[PricedTx], current_spot_usd: Decimal) -> Analysis {
    let mut lots: VecDeque<Lot> = VecDeque::new();
    let mut analyzed: Vec<AnalyzedTx> = priced
        .iter()
        .map(|p| AnalyzedTx {
            tx: p.clone(),
            remaining_amount: None,
            unrealized_gain_usd: None,
            realized_gain_usd: None,
            avg_cost_basis_usd: None,
        })
        .collect();

    let mut total_realized = dec!(0);

    for (i, p) in priced.iter().enumerate() {
        match p.tx.direction {
            Direction::Buy => {
                lots.push_back(Lot {
                    buy_idx: i,
                    remaining_amount: p.tx.amount,
                    price_per_unit_usd: p.historical_price_usd,
                });
            }
            Direction::Sell => {
                let mut to_sell = p.tx.amount;
                let mut realized = dec!(0);
                let mut consumed_amount = dec!(0);
                let mut consumed_cost = dec!(0);

                while to_sell > dec!(0) {
                    let Some(front) = lots.front_mut() else { break };
                    let take = if front.remaining_amount <= to_sell {
                        front.remaining_amount
                    } else {
                        to_sell
                    };
                    let slice_realized = (p.historical_price_usd - front.price_per_unit_usd) * take;
                    realized += slice_realized;
                    consumed_amount += take;
                    consumed_cost += take * front.price_per_unit_usd;
                    front.remaining_amount -= take;
                    to_sell -= take;
                    if front.remaining_amount == dec!(0) {
                        lots.pop_front();
                    }
                }
                // `to_sell > 0` here means the wallet sent out coins we never
                // saw arrive (e.g. limit cutoff or pre-fetch funding). We treat
                // those as zero-cost-basis for realized math — the alternative
                // would be to silently drop them, which hides PnL.
                if to_sell > dec!(0) {
                    realized += p.historical_price_usd * to_sell;
                    consumed_amount += to_sell;
                }

                total_realized += realized;
                analyzed[i].realized_gain_usd = Some(realized);
                if consumed_amount > dec!(0) {
                    analyzed[i].avg_cost_basis_usd =
                        Some(consumed_cost / consumed_amount);
                }
            }
        }
    }

    // Pass 2: attribute remaining lots back to their originating Buy.
    let mut total_unrealized = dec!(0);
    let mut holding_amount = dec!(0);
    let mut holding_cost = dec!(0);
    // Aggregate by buy_idx since a single buy may have been partially consumed
    // but the remainder is still a single lot in our deque.
    for lot in &lots {
        let entry = &mut analyzed[lot.buy_idx];
        let rem = entry.remaining_amount.unwrap_or(dec!(0)) + lot.remaining_amount;
        let unreal = (current_spot_usd - lot.price_per_unit_usd) * lot.remaining_amount;
        let prev_unreal = entry.unrealized_gain_usd.unwrap_or(dec!(0));
        entry.remaining_amount = Some(rem);
        entry.unrealized_gain_usd = Some(prev_unreal + unreal);
        total_unrealized += unreal;
        holding_amount += lot.remaining_amount;
        holding_cost += lot.remaining_amount * lot.price_per_unit_usd;
    }

    // For buys that have been fully sold, surface a remaining_amount of zero
    // and an unrealized of zero, so the table is unambiguous.
    for (i, p) in priced.iter().enumerate() {
        if p.tx.direction == Direction::Buy && analyzed[i].remaining_amount.is_none() {
            analyzed[i].remaining_amount = Some(dec!(0));
            analyzed[i].unrealized_gain_usd = Some(dec!(0));
        }
    }

    Analysis {
        txs: analyzed,
        summary: Summary {
            total_realized_usd: total_realized,
            total_unrealized_usd: total_unrealized,
            holding_amount,
            holding_cost_basis_usd: holding_cost,
            holding_market_value_usd: holding_amount * current_spot_usd,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Asset, Direction, WalletTx};
    use chrono::TimeZone;
    use rust_decimal_macros::dec;

    fn buy(amount: Decimal, price: Decimal, ts: i64) -> PricedTx {
        PricedTx {
            tx: WalletTx {
                txid: format!("buy@{ts}"),
                timestamp: chrono::Utc.timestamp_opt(ts, 0).unwrap(),
                direction: Direction::Buy,
                amount,
                fee: None,
            },
            historical_price_usd: price,
        }
    }
    fn sell(amount: Decimal, price: Decimal, ts: i64) -> PricedTx {
        PricedTx {
            tx: WalletTx {
                txid: format!("sell@{ts}"),
                timestamp: chrono::Utc.timestamp_opt(ts, 0).unwrap(),
                direction: Direction::Sell,
                amount,
                fee: None,
            },
            historical_price_usd: price,
        }
    }

    #[test]
    fn example_from_spec() {
        // Buy 10 BTC @ 50k, sell 5 BTC @ 40k, current spot 60k.
        // Realized: 5 * (40k - 50k) = -50,000
        // Remaining lot: 5 BTC @ 50k cost basis
        // Unrealized: 5 * (60k - 50k) = +50,000
        let txs = vec![
            buy(dec!(10), dec!(50000), 1),
            sell(dec!(5), dec!(40000), 2),
        ];
        let a = analyze(&txs, dec!(60000));
        assert_eq!(a.summary.total_realized_usd, dec!(-50000));
        assert_eq!(a.summary.total_unrealized_usd, dec!(50000));
        assert_eq!(a.summary.holding_amount, dec!(5));
        assert_eq!(a.txs[0].remaining_amount, Some(dec!(5)));
        assert_eq!(a.txs[0].unrealized_gain_usd, Some(dec!(50000)));
        assert_eq!(a.txs[1].realized_gain_usd, Some(dec!(-50000)));
    }

    #[test]
    fn fifo_eats_oldest_first() {
        // Two buys at different prices, then a sell that crosses the boundary.
        let _ = Asset::Btc; // suppress unused import warning if Asset becomes unused
        let txs = vec![
            buy(dec!(2), dec!(10000), 1),  // lot 1: 2 @ 10k
            buy(dec!(3), dec!(20000), 2),  // lot 2: 3 @ 20k
            sell(dec!(4), dec!(30000), 3), // eats all of lot1 (2) + 2 of lot2
        ];
        let a = analyze(&txs, dec!(40000));
        // Realized = 2 * (30k - 10k) + 2 * (30k - 20k) = 40k + 20k = 60k
        assert_eq!(a.summary.total_realized_usd, dec!(60000));
        // Remaining = 1 @ 20k, unrealized = 1 * (40k - 20k) = 20k
        assert_eq!(a.summary.total_unrealized_usd, dec!(20000));
        assert_eq!(a.summary.holding_amount, dec!(1));
        // The first buy is fully sold.
        assert_eq!(a.txs[0].remaining_amount, Some(dec!(0)));
        assert_eq!(a.txs[0].unrealized_gain_usd, Some(dec!(0)));
        // The second buy has 1 remaining.
        assert_eq!(a.txs[1].remaining_amount, Some(dec!(1)));
        assert_eq!(a.txs[1].unrealized_gain_usd, Some(dec!(20000)));
    }
}
