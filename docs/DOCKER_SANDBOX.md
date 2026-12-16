# Key-free Docker sandbox

The Docker setup runs the Rust market-data and opportunity monitor in an isolated
container. It is deliberately **key-free**: it does not mount
`account_connections.json`, does not pass API credentials, and does not enable
private account endpoints. The current engine has no live order-placement path.
It connects to public market-data feeds only.

## Host requirements

Recommended host for one sandboxed engine:

- 16 GB RAM
- 512 GB NVMe SSD
- modern 4–6 core CPU
- Linux with Docker Engine and the Docker Compose plugin

Compose limits the engine container to 4 CPU cores and 8 GB RAM. These are
initial resource ceilings, not measured minimum requirements. The host retains
resources for Linux, Docker and monitoring. A 32 GB / 1 TB host is preferable
if historical replay and development tools will run alongside the engine.

## Required input data

Before starting the container, the host project directory must contain:

- `normalized_market_data/markets.jsonl`
- `normalized_market_data/exchange_asset_registry.jsonl`
- `config/fees.json`
- `config/trade_control.json`
- `config/treasury.json`

The curated `normalized_market_data/verified_asset_registry.jsonl` is optional
for per-market monitoring, but verified identities are required for
cross-exchange asset joins. The supplied fee and treasury files are empty
examples, so profitability and inventory-funded opportunities remain disabled
until reviewed data is supplied. The supplied trade-control file is monitor
mode with the stop-new-trades switch engaged.

## Build and start

From the repository root:

```sh
mkdir -p data
ARB_UID="$(id -u)" ARB_GID="$(id -g)" docker compose up -d --build
```

View startup and feed logs:

```sh
docker compose logs -f arb-engine
```

Stop the container:

```sh
docker compose down
```

The host `data/` directory is mounted read/write and survives container
rebuilds and replacement. Normalized market data and configuration files are
mounted read-only. The container filesystem itself is read-only apart from a
small temporary filesystem and the persistent data mount.

If Docker creates `data/` with the wrong owner, stop the container and correct
the directory ownership before restarting:

```sh
sudo chown -R "$(id -u):$(id -g)" data
```

## Safety boundary

- Do not add API keys or secrets to the image, Compose file, repository, or
  environment for this stage.
- `config/account_connections.json` is not mounted.
- The container has no exchange account credentials and uses public market
  feeds only.
- Live order placement, transfers and withdrawals are not implemented.
- Do not treat paper balances or research-depth assumptions as real funds.

The image is built from the locked Rust dependencies and contains only the
compiled `arb_engine` binary plus system CA certificates. It runs as a
non-root user, drops Linux capabilities, and has CPU and memory limits.
