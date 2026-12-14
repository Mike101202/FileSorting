# Initial setup catalogue

The first setup milestone is configured in `config/setup.json`.

1. Select exchanges in `exchanges`.
2. Select canonical asset tickers in `assets`.
3. Run `cargo run --release --bin arb_setup`.

The setup command reads the full normalised catalogue at
`normalized_market_data/markets.jsonl`, selects active spot crypto/crypto
markets involving at least one selected asset, and writes:

- `data/setup/selected_markets.jsonl`
- `data/setup/setup_report.json`

The report lists selected market counts by exchange and selected assets that
had no matching markets. The source catalogue is not modified.

This milestone filters an existing normalised catalogue. Automated exchange
catalogue downloads and authenticated account-balance discovery are subsequent
setup components; neither is claimed to be implemented by this command.
