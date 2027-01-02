# invporis

[![CI](https://img.shields.io/github/actions/workflow/status/Casper-Olsen/invporis/ci.yml?branch=master&label=CI)](https://github.com/Casper-Olsen/invporis/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

> **Work in progress:** invporis is in early development. Commands and output
> can change, and the database schema may change too, so don't rely on it for
> anything important yet.

## Overview

**invporis** (pronounced: *in-VOR-iss*) is a CLI investment portfolio tool for
Danish retail investors, with support for [Nordnet](https://www.nordnet.dk/),
[Saxo](https://www.home.saxo/), and [Coinbase](https://www.coinbase.com/).

Export your trades from your investment platform and import them into invporis
to calculate your portfolio's total value.

Your data is stored locally - see [Data storage](#data-storage).

## Installation

Requires:

- [Rust](https://rustup.rs) (latest stable)
- A C compiler to build the bundled SQLite and `aws-lc-rs`

Build from source:

```bash
git clone https://github.com/Casper-Olsen/invporis.git
cd invporis
cargo install --path .
```

This installs `invporis` into `~/.cargo/bin` (make sure it's on your `PATH`).  
Verify with `invporis --help`.

To run without installing:

```bash
cargo run --release -- --help
```

## Usage

Run `invporis --help` to see all available commands.

### Import trades

Import trades exported from your investment platform:

```bash
# Nordnet (CSV)
invporis import --provider nordnet --file nordnet.csv

# Saxo (XLSX)
invporis import --provider saxo --file saxo.xlsx

# Coinbase (CSV)
invporis import --provider coinbase --file coinbase.csv
```

Imported trades are stored in the local database - see
[Data storage](#data-storage).

### Portfolio value

To use `get-value`, you'll need an API key from one of the supported market-data providers - see [Configuration](#configuration).

Calculate the total value of your portfolio:

```bash
invporis get-value
```

The total is printed in your target currency (DKK by default) — see
[Configuration](#configuration).

### Logging

Set `RUST_LOG=debug` for verbose logging, e.g.:

```bash
RUST_LOG=debug invporis import --provider nordnet --file nordnet.csv
```

## Configuration

### Config file

Optional settings are read from `config.toml` in the system config directory:

- Linux: `~/.config/invporis/config.toml`
- macOS: `~/Library/Application Support/io.casperolsen.invporis/config.toml`
- Windows: `%APPDATA%\casperolsen\invporis\config\config.toml`

If the file is missing, defaults are used. Example:

```toml
# Currency used by `get-value` (default: DKK)
target_currency = "USD"
```

Supported values: `DKK`, `USD`, `EUR`.

### Environment variables

`get-value` fetches instrument metadata from
[OpenFIGI](https://www.openfigi.com/) and daily closing prices from
[EODHD](https://eodhd.com/) or [Alpha Vantage](https://www.alphavantage.co/).
API keys for these providers are read from environment variables.  
All three offer free API keys.

**At least one market-data API key must be set as an environment variable:**

- `INVPORIS_EODHD_API_KEY`
- `INVPORIS_ALPHA_VANTAGE_API_KEY`

If both market-data API keys are set, EODHD is used first, with Alpha Vantage as
fallback.

Optional:

- `INVPORIS_OPENFIGI_API_KEY` - gives you higher OpenFIGI rate limits.
Without it, OpenFIGI's unauthenticated limits apply.

## External APIs

invporis calls the following external services:

- [OpenFIGI](https://www.openfigi.com/) - instrument metadata (optional API key)
- [EODHD](https://eodhd.com/) - market data (only called when its API key is set)
- [Alpha Vantage](https://www.alphavantage.co/) - market data
  (only called when its API key is set)
- [Frankfurter](https://frankfurter.dev/) - exchange rates (no API key)

## Data storage

invporis stores your imported trades in a SQLite database (`invporis.db`) in
the system data directory:

- Linux: `~/.local/share/invporis/`
- macOS: `~/Library/Application Support/io.casperolsen.invporis/`
- Windows: `%APPDATA%\casperolsen\invporis\`

## License

MIT - see [LICENSE](LICENSE).
