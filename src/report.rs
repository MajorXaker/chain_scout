//! Rendering: pretty terminal tables + JSON, for one address or many.

use anyhow::Result;
use colored::Colorize;
use comfy_table::{Cell, Color, ContentArrangement, Table};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde_json::json;

use crate::model::{Asset, Direction};
use crate::tracker::Analysis;

/// One address's worth of output. `result` is None if the address had no
/// transactions or failed to fetch — we still want to surface that in the
/// combined report.
#[derive(Debug, Clone)]
pub struct AddressReport {
    pub asset: Asset,
    pub address: String,
    pub state: ReportState,
}

#[derive(Debug, Clone)]
pub enum ReportState {
    Ok {
        spot_usd: Decimal,
        analysis: Analysis,
    },
    Empty,
    Failed(String),
}

impl AddressReport {
    pub fn ok(asset: Asset, address: String, spot_usd: Decimal, analysis: Analysis) -> Self {
        Self {
            asset,
            address,
            state: ReportState::Ok { spot_usd, analysis },
        }
    }
    pub fn empty(asset: Asset, address: String) -> Self {
        Self { asset, address, state: ReportState::Empty }
    }
    pub fn failed(asset: Asset, address: String, msg: String) -> Self {
        Self { asset, address, state: ReportState::Failed(msg) }
    }
    pub fn is_failed(&self) -> bool {
        matches!(self.state, ReportState::Failed(_))
    }
}

// ---------- multi-address entry points ----------

pub fn print_multi_table(reports: &[AddressReport]) {
    for (i, r) in reports.iter().enumerate() {
        if i > 0 {
            println!();
        }
        print_one_table(r);
    }

    if reports.len() > 1 {
        print_grand_total(reports);
    }
}

pub fn print_multi_json(reports: &[AddressReport]) -> Result<()> {
    let addresses: Vec<_> = reports.iter().map(address_to_json).collect();
    let totals = aggregate_totals(reports);

    let out = json!({
        "addresses": addresses,
        "grand_total": {
            "btc": {
                "spot_usd": totals.btc_spot.map(|v| v.to_string()),
                "holding_amount": totals.btc_holding.to_string(),
                "holding_market_value_usd": totals.btc_market_value.to_string(),
                "holding_cost_basis_usd": totals.btc_cost_basis.to_string(),
                "realized_usd": totals.btc_realized.to_string(),
                "unrealized_usd": totals.btc_unrealized.to_string(),
            },
            "eth": {
                "spot_usd": totals.eth_spot.map(|v| v.to_string()),
                "holding_amount": totals.eth_holding.to_string(),
                "holding_market_value_usd": totals.eth_market_value.to_string(),
                "holding_cost_basis_usd": totals.eth_cost_basis.to_string(),
                "realized_usd": totals.eth_realized.to_string(),
                "unrealized_usd": totals.eth_unrealized.to_string(),
            },
            "combined_usd": {
                "realized": totals.combined_realized().to_string(),
                "unrealized": totals.combined_unrealized().to_string(),
                "total_pnl": (totals.combined_realized() + totals.combined_unrealized()).to_string(),
                "total_market_value": (totals.btc_market_value + totals.eth_market_value).to_string(),
            }
        }
    });
    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(())
}

fn address_to_json(r: &AddressReport) -> serde_json::Value {
    match &r.state {
        ReportState::Ok { spot_usd, analysis } => {
            let txs: Vec<_> = analysis.txs.iter().map(|a| json!({
                "txid": a.tx.tx.txid,
                "timestamp": a.tx.tx.timestamp.to_rfc3339(),
                "direction": match a.tx.tx.direction {
                    Direction::Buy => "BUY",
                    Direction::Sell => "SELL",
                },
                "amount": a.tx.tx.amount.to_string(),
                "historical_price_usd": a.tx.historical_price_usd.to_string(),
                "historical_value_usd": a.tx.historical_value_usd().to_string(),
                "remaining_amount": a.remaining_amount.map(|v| v.to_string()),
                "realized_gain_usd": a.realized_gain_usd.map(|v| v.to_string()),
                "unrealized_gain_usd": a.unrealized_gain_usd.map(|v| v.to_string()),
                "avg_cost_basis_usd": a.avg_cost_basis_usd.map(|v| v.to_string()),
                "fee": a.tx.tx.fee.map(|v| v.to_string()),
            })).collect();
            json!({
                "asset": r.asset.ticker(),
                "address": r.address,
                "status": "ok",
                "current_spot_usd": spot_usd.to_string(),
                "summary": {
                    "total_realized_usd": analysis.summary.total_realized_usd.to_string(),
                    "total_unrealized_usd": analysis.summary.total_unrealized_usd.to_string(),
                    "holding_amount": analysis.summary.holding_amount.to_string(),
                    "holding_cost_basis_usd": analysis.summary.holding_cost_basis_usd.to_string(),
                    "holding_market_value_usd": analysis.summary.holding_market_value_usd.to_string(),
                },
                "transactions": txs,
            })
        }
        ReportState::Empty => json!({
            "asset": r.asset.ticker(),
            "address": r.address,
            "status": "empty",
        }),
        ReportState::Failed(msg) => json!({
            "asset": r.asset.ticker(),
            "address": r.address,
            "status": "failed",
            "error": msg,
        }),
    }
}

// ---------- per-address table ----------

fn print_one_table(r: &AddressReport) {
    println!(
        "{}",
        format!("══ {} {} ══", r.asset.ticker(), r.address).bold()
    );
    match &r.state {
        ReportState::Empty => {
            println!("  {}", "(no transactions found)".dimmed());
        }
        ReportState::Failed(msg) => {
            println!("  {}: {}", "ERROR".red().bold(), msg);
        }
        ReportState::Ok { spot_usd, analysis } => {
            render_tx_table(analysis, r.asset);
            render_summary(analysis, *spot_usd, r.asset, "Address summary");
        }
    }
}

fn render_tx_table(analysis: &Analysis, asset: Asset) {
    let mut table = Table::new();
    table
        .set_content_arrangement(ContentArrangement::Dynamic)
        .set_header(vec![
            "Date (UTC)",
            "Side",
            &format!("Amount ({})", asset.ticker()),
            "Price at tx",
            "Value at tx (USD)",
            "Realized PnL",
            "Remaining",
            "Unrealized PnL",
            "Tx",
        ]);

    for a in &analysis.txs {
        let date = a.tx.tx.timestamp.format("%Y-%m-%d").to_string();
        let side_cell = match a.tx.tx.direction {
            Direction::Buy => Cell::new("BUY").fg(Color::Green),
            Direction::Sell => Cell::new("SELL").fg(Color::Red),
        };
        let amount = format!("{}", round(a.tx.tx.amount, 8));
        let price = format!("${}", format_money(a.tx.historical_price_usd));
        let value = format!("${}", format_money(a.tx.historical_value_usd()));

        let realized_cell = match a.realized_gain_usd {
            Some(v) => signed_money_cell(v),
            None => Cell::new("—"),
        };
        let remaining = match a.remaining_amount {
            Some(v) => format!("{}", round(v, 8)),
            None => "—".to_string(),
        };
        let unrealized_cell = match a.unrealized_gain_usd {
            Some(v) => signed_money_cell(v),
            None => Cell::new("—"),
        };
        let short_tx: String = a.tx.tx.txid.chars().take(12).collect::<String>() + "…";

        table.add_row(vec![
            Cell::new(date),
            side_cell,
            Cell::new(amount),
            Cell::new(price),
            Cell::new(value),
            realized_cell,
            Cell::new(remaining),
            unrealized_cell,
            Cell::new(short_tx),
        ]);
    }

    println!("{}", table);
}

fn render_summary(analysis: &Analysis, spot: Decimal, asset: Asset, heading: &str) {
    let s = &analysis.summary;
    println!();
    println!("  {}", format!("── {heading} ──").bold());
    println!(
        "    Current spot price:        ${} / {}",
        format_money(spot),
        asset.ticker()
    );
    println!(
        "    Current holdings:          {} {}  (market value ${})",
        round(s.holding_amount, 8),
        asset.ticker(),
        format_money(s.holding_market_value_usd)
    );
    println!(
        "    Holding cost basis:        ${}",
        format_money(s.holding_cost_basis_usd)
    );
    println!(
        "    Realized PnL (lifetime):   {}",
        colored_signed(s.total_realized_usd)
    );
    println!(
        "    Unrealized PnL (if sold):  {}",
        colored_signed(s.total_unrealized_usd)
    );
    let total = s.total_realized_usd + s.total_unrealized_usd;
    println!(
        "    Total PnL:                 {}",
        colored_signed(total).bold()
    );
}

// ---------- grand-total across many addresses ----------

#[derive(Default)]
struct Totals {
    btc_spot: Option<Decimal>,
    eth_spot: Option<Decimal>,
    btc_holding: Decimal,
    eth_holding: Decimal,
    btc_market_value: Decimal,
    eth_market_value: Decimal,
    btc_cost_basis: Decimal,
    eth_cost_basis: Decimal,
    btc_realized: Decimal,
    eth_realized: Decimal,
    btc_unrealized: Decimal,
    eth_unrealized: Decimal,
}

impl Totals {
    fn combined_realized(&self) -> Decimal {
        self.btc_realized + self.eth_realized
    }
    fn combined_unrealized(&self) -> Decimal {
        self.btc_unrealized + self.eth_unrealized
    }
}

fn aggregate_totals(reports: &[AddressReport]) -> Totals {
    let mut t = Totals::default();
    for r in reports {
        let ReportState::Ok { spot_usd, analysis } = &r.state else { continue };
        match r.asset {
            Asset::Btc => {
                t.btc_spot = Some(*spot_usd);
                t.btc_holding += analysis.summary.holding_amount;
                t.btc_market_value += analysis.summary.holding_market_value_usd;
                t.btc_cost_basis += analysis.summary.holding_cost_basis_usd;
                t.btc_realized += analysis.summary.total_realized_usd;
                t.btc_unrealized += analysis.summary.total_unrealized_usd;
            }
            Asset::Eth => {
                t.eth_spot = Some(*spot_usd);
                t.eth_holding += analysis.summary.holding_amount;
                t.eth_market_value += analysis.summary.holding_market_value_usd;
                t.eth_cost_basis += analysis.summary.holding_cost_basis_usd;
                t.eth_realized += analysis.summary.total_realized_usd;
                t.eth_unrealized += analysis.summary.total_unrealized_usd;
            }
        }
    }
    t
}

fn print_grand_total(reports: &[AddressReport]) {
    let t = aggregate_totals(reports);
    let n_ok = reports.iter().filter(|r| matches!(r.state, ReportState::Ok { .. })).count();
    let n_empty = reports.iter().filter(|r| matches!(r.state, ReportState::Empty)).count();
    let n_fail = reports.iter().filter(|r| matches!(r.state, ReportState::Failed(_))).count();

    println!();
    println!("{}", "════════════ Grand Total ════════════".bold());
    println!(
        "  Addresses: {} analyzed · {} empty · {} failed",
        n_ok, n_empty, n_fail
    );

    if t.btc_holding != dec!(0) || t.btc_realized != dec!(0) || t.btc_unrealized != dec!(0) {
        let spot = t.btc_spot.unwrap_or(dec!(0));
        println!();
        println!("  {}", "BTC".bold());
        println!("    Spot:                ${} / BTC", format_money(spot));
        println!(
            "    Total holdings:      {} BTC  (market value ${})",
            round(t.btc_holding, 8),
            format_money(t.btc_market_value)
        );
        println!("    Cost basis:          ${}", format_money(t.btc_cost_basis));
        println!("    Realized PnL:        {}", colored_signed(t.btc_realized));
        println!("    Unrealized PnL:      {}", colored_signed(t.btc_unrealized));
    }

    if t.eth_holding != dec!(0) || t.eth_realized != dec!(0) || t.eth_unrealized != dec!(0) {
        let spot = t.eth_spot.unwrap_or(dec!(0));
        println!();
        println!("  {}", "ETH".bold());
        println!("    Spot:                ${} / ETH", format_money(spot));
        println!(
            "    Total holdings:      {} ETH  (market value ${})",
            round(t.eth_holding, 8),
            format_money(t.eth_market_value)
        );
        println!("    Cost basis:          ${}", format_money(t.eth_cost_basis));
        println!("    Realized PnL:        {}", colored_signed(t.eth_realized));
        println!("    Unrealized PnL:      {}", colored_signed(t.eth_unrealized));
    }

    let combined_realized = t.combined_realized();
    let combined_unrealized = t.combined_unrealized();
    let combined_market = t.btc_market_value + t.eth_market_value;
    println!();
    println!("  {}", "Combined (USD)".bold());
    println!("    Total market value:  ${}", format_money(combined_market));
    println!("    Realized PnL:        {}", colored_signed(combined_realized));
    println!("    Unrealized PnL:      {}", colored_signed(combined_unrealized));
    println!(
        "    Total PnL:           {}",
        colored_signed(combined_realized + combined_unrealized).bold()
    );
    println!();
    println!(
        "  {}",
        "Selling everything across all wallets right now would realize the Unrealized PnL above.".dimmed()
    );
}

// ---------- formatting helpers ----------

fn round(d: Decimal, dp: u32) -> Decimal {
    d.round_dp(dp).normalize()
}

fn format_money(d: Decimal) -> String {
    let rounded = d.round_dp(2);
    let s = rounded.to_string();
    let (sign, rest) = if let Some(stripped) = s.strip_prefix('-') {
        ("-", stripped.to_string())
    } else {
        ("", s)
    };
    let (whole, frac) = match rest.split_once('.') {
        Some((w, f)) => (w.to_string(), format!(".{:0<2}", f)),
        None => (rest, ".00".to_string()),
    };
    let with_commas = insert_thousands(&whole);
    format!("{sign}{with_commas}{frac}")
}

fn insert_thousands(num: &str) -> String {
    let bytes = num.as_bytes();
    let mut out = String::with_capacity(num.len() + num.len() / 3);
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(*b as char);
    }
    out
}

fn signed_money_cell(v: Decimal) -> Cell {
    let txt = format!(
        "{}${}",
        if v < Decimal::ZERO { "-" } else { "+" },
        format_money(v.abs())
    );
    let color = if v < Decimal::ZERO {
        Color::Red
    } else if v > Decimal::ZERO {
        Color::Green
    } else {
        Color::White
    };
    Cell::new(txt).fg(color)
}

fn colored_signed(v: Decimal) -> colored::ColoredString {
    let s = format!(
        "{}${}",
        if v < Decimal::ZERO { "-" } else { "+" },
        format_money(v.abs())
    );
    if v < Decimal::ZERO {
        s.red()
    } else if v > Decimal::ZERO {
        s.green()
    } else {
        s.normal()
    }
}
