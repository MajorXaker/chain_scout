# chain-scout

A small Rust CLI that pulls the on-chain history of a Bitcoin or Ethereum
address, prices every transaction at the historical USD spot rate, and
walks the lots through FIFO accounting so you can see — at a glance — how
much of the value sitting in the wallet is **realized**, how much is
**unrealized**, and how much you could actually take home if you sold
everything right now.

## Why

Looking at a wallet balance in BTC or ETH doesn't tell you whether the
holder is up or down. This tool answers two questions:

1. **What were the gains/losses on every disposal so far?** (realized PnL)
2. **If I sold everything still in the wallet today, how much would I make
   or lose on top of what I already realized?** (unrealized PnL)

The headline number — *realized + unrealized* — is the total USD value the
wallet has extracted (or could extract) versus its historical cost basis.

## Install

You need a recent Rust toolchain (1.75+). Then:

```bash
cargo build --release
# binary will land in ./target/release/chain-scout
```

## Usage

```bash
# Single Bitcoin address
chain-scout btc bc1qxy2kgdygjrsqtzq2n0yrf2493p83kkfjhx0wlh --limit 200

# Single Ethereum address (default backend: Blockscout, no key required)
chain-scout eth 0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045 --limit 200

# Ethereum with an Etherscan V2 key for higher rate limits
ETHERSCAN_API_KEY=YOURKEY chain-scout eth 0xd8dA6BF... --limit 1000

# Batch: many addresses in one shot (BTC and ETH mixed)
chain-scout --json-in wallets.json --limit 200
chain-scout -J wallets.json --limit 200          # short form

# Pipe machine-readable output into jq
chain-scout btc 1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa --json | jq .summary
chain-scout -J wallets.json --json | jq .grand_total.combined_usd
```

### Flags

| Flag                 | Default | Meaning |
|----------------------|---------|---------|
| `--json-in FILE`, `-J` | —     | Read a JSON file with many addresses and analyze them in one run. See *Batch input file* below. Mutually exclusive with the `btc` / `eth` subcommands. |
| `--limit N`          | 100     | Maximum number of transactions to fetch **per address** (newest-first then sorted oldest-first for FIFO). |
| `--json`             | off     | Emit a JSON document instead of a colored terminal table. |
| `--etherscan-key K`  | —       | (ETH only) Use Etherscan V2 instead of Blockscout. Reads `ETHERSCAN_API_KEY` env var. Applies to every ETH address in a batch. |

### Batch input file (`--json-in`)

Most wallets generate a fresh receiving address per incoming transaction, so a
single "wallet" in the user-facing sense is really a *set* of on-chain
addresses. `--json-in` takes a JSON file listing them and analyzes every
address as if you'd invoked the CLI N times — plus a grand-total summary at
the end that aggregates realized + unrealized PnL across all addresses, broken
out by asset and combined in USD.

The file supports two shapes:

**1. Tagged (explicit, recommended for clarity):**

```json
{
  "addresses": [
    { "asset": "btc", "address": "bc1qxy2kgdygjrsqtzq2n0yrf2493p83kkfjhx0wlh" },
    { "asset": "btc", "address": "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa" },
    { "asset": "eth", "address": "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045" }
  ]
}
```

**2. Bare list (asset auto-detected from prefix — `0x...` = ETH, else BTC):**

```json
[
  "bc1qxy2kgdygjrsqtzq2n0yrf2493p83kkfjhx0wlh",
  "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa",
  "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045"
]
```

Examples for both shapes are in `examples/wallets.json` and
`examples/wallets-bare.json`.

Batch behavior:

* A failure on one address (network error, unknown address, etc.) is reported
  inline and the rest of the batch continues. Only an *all-failed* batch
  exits non-zero.
* Each asset's current spot price is fetched **once** for the whole batch,
  not once per address. Historical prices are still day-bucketed and cached.
* FIFO lots are tracked **per address**, not globally — that keeps each
  address's PnL attributable. The grand total simply sums the per-address
  realized and unrealized USD numbers.

## How the math works

* Every confirmed transaction touching the address is reduced to a single
  *net delta*: positive net → **BUY** (the wallet acquired coins),
  negative net → **SELL** (the wallet disposed of coins). Self-transfers
  and zero-value txs are filtered out.

* Each BUY creates a **lot** at the historical spot price on its day
  (00:00 UTC bucket — CryptoCompare's `pricehistorical` returns the daily
  close, and bucketing means two txs on the same day share one API call).

* Each SELL walks lots from the oldest forward (FIFO). For every slice
  consumed, realized gain is `(sell_price − lot_price) × slice`. If a
  sell exceeds known buys (e.g. funded outside our --limit window), the
  overflow is treated as zero-cost-basis rather than silently dropped.

* After all txs are processed, every lot still in the deque is attributed
  back to the originating BUY: that row shows the remaining amount and
  the unrealized PnL `(current_spot − lot_price) × remaining`.

* The summary at the bottom is the sum across all txs.

### Worked example (matches the unit test)

> Buy 10 BTC at $50,000. Later sell 5 BTC at $40,000. Spot today $60,000.

```
Realized PnL  = 5 × ($40,000 − $50,000) = −$50,000
Remaining lot = 5 BTC @ $50,000 cost basis
Unrealized    = 5 × ($60,000 − $50,000) = +$50,000
Total PnL     = $0  ← net even
```

## Data sources

| What         | Source                                                              | Key needed |
|--------------|---------------------------------------------------------------------|------------|
| BTC history  | `https://mempool.space/api`                                         | no         |
| ETH history  | `https://eth.blockscout.com/api/v2` (default) / Etherscan V2        | optional   |
| Prices       | `https://min-api.cryptocompare.com/data` (`pricehistorical`, `price`)| no        |

All three are queried over HTTPS with rustls (no system OpenSSL needed).

## Source layout

```
src/
  main.rs       CLI plumbing (clap), HTTP client setup
  model.rs      Asset, Direction, WalletTx, PricedTx
  btc.rs        mempool.space fetcher
  eth.rs        Blockscout + Etherscan V2 fetcher
  prices.rs     CryptoCompare historical + spot, with day-bucket caching
  tracker.rs    FIFO engine + unit tests
  report.rs     Pretty table + JSON output
```

Run the tests with `cargo test`.

## License

MIT.
