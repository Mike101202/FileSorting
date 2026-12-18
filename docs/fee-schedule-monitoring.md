# Exchange fee schedule monitoring

The fee register is maintained in `config/fees.json`. Its source-page monitor is
`src/bin/fee_watch.rs`.

## Run a check

From the repository root:

```bash
cargo run --bin fee_watch
```

Optional paths:

```bash
cargo run --bin fee_watch -- config/fees.json config/fee_source_checks.json
```

The first successful check records a baseline SHA-256 fingerprint for each
published source page. Later checks compare the page fingerprint with that
baseline. A changed page is marked `source_page_changed_review_required` and
`review_required: true` in `config/fee_source_checks.json`.

## Important safeguards

- The monitor never edits `config/fees.json`.
- A changed page means its content changed; it does not prove the commission
  rate changed. Websites can change layout, scripts, or unrelated text.
- Review the exchange's actual fee schedule and account tier before editing
  rates in the register.
- Keep estimated rates marked as estimated until confirmed against the actual
  account schedule or a reliable exchange API response.
- A failed request is reported as an error and does not replace the last
  successful fingerprint.

Run this command periodically using the operating system scheduler if automatic
checks are wanted. The interval is intentionally left under operator control.
