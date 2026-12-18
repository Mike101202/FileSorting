# Local HTTP control dashboard

The local dashboard supervises the discovery engine process. It is a monitoring/control surface for the current non-live milestone; it does not place orders or enable withdrawals/transfers.

## Build and run

From the repository root:

```bash
cargo build --release --locked --bins
cargo run --release --locked --bin arb_control
```

Open:

```
http://127.0.0.1:8766
```

The dashboard starts the sibling `arb_engine` executable built by the first command. The engine runs with the repository root as its working directory and `ARB_DATA_DIR`. Stop the dashboard with Ctrl-C. The Stop button terminates the engine process it started.

## Dashboard functions

- Start and stop the discovery engine.
- Show process state, PID and uptime.
- Display the latest direct, same-exchange cycle and multi-venue opportunity records.
- Display the tail of `data/logs/arb_engine.log`.

The HTTP service binds to loopback only. It refuses a non-local bind address, and should not be exposed through a router, reverse proxy or public tunnel. The service has no login or TLS because it is intentionally local-only.

## Current limitations

This is the first operational dashboard milestone, not the final trading control centre. It currently has no dynamic pause/resume control inside the running engine, no editable risk settings, no live feed/venue health telemetry, no inventory view, no rebalancing controls, and no trade/fee reconciliation panels. Start/Stop controls the scanner process itself. The engine's existing execution safety settings remain in force; live order placement is not enabled.

Opportunity panels show the latest records written by the engine. Empty panels do not necessarily mean no market opportunities exist; they can also mean that market feeds, verified asset identities, fee policies or other prerequisites are not yet configured.
