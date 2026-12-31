# Spot fee research register — 2027-01-01

This document explains the live registry in `config/fees.json`. All rates are decimal fractions (for example, `0.001` means 0.10%). The scanner uses **taker** rates because it evaluates immediate execution against the order book. Maker rates are retained for reference/reconciliation only.

## Application rules

- A venue-wide rate is used only when its published product and region are applicable and a conservative entry-tier rate is known.
- Optional BNB, BGB, KCS, CRO, MX, BTR, GT, TRX/HTX and similar discounts are **not** assumed. The account must actually qualify and the fee token must be available before a discount can be used.
- Where published pair classes differ, a conservative upper published rate is used when one is available. This can reject a real opportunity, but must not make a losing trade appear profitable.
- A venue or pair with `taker_rate: null` is deliberately unavailable to two-leg scoring until a reliable pair-specific rate is supplied. Do not replace null with a guessed default.
- BTC Markets has only three explicitly priced native-market overrides (ETHBTC, LTCBTC, XRPBTC); its other markets remain unavailable.
- A source URL is not proof that the user's account is entitled to the public rate. Account-specific rates and actual fill fees remain the final authority.

## Registry status

| Venue | Taker rate used | Status / basis |
|---|---:|---|
| Binance | 0.10% | Regular spot; no BNB discount |
| Bybit | 0.20% ceiling | VIP 0 conservative ceiling across regular and Adventure Zone spot; no VIP discount |
| Bitstamp | 0.40% | Published standard spot entry tier below USD 10,000 30-day volume; account API can return exact pair fees |
| Bitget | 0.10% | VIP 0; no BGB discount |
| Coinbase | — | AU help confirms account/tier/pair-specific pricing; exact account tier not public |
| OKX | 0.70% | AU retail Regular spot tier |
| Kraken | 0.80% | AU Kraken Pro Tier 1 |
| MEXC | — | Standard, Innovation, Assessment and promotional pairs have different fees; exact API pair classification not mapped |
| Gate | 0.10% | Gate Australia VIP 0 |
| KuCoin | 0.30% ceiling | VIP 0 Class C upper rate until each market's fee class is mapped |
| Crypto.com | 0.50% | Level 1 without CRO balance discount |
| CoinJar | 0.06% | Exchange crypto-crypto / crypto-stablecoin; GST included; not CoinJar app conversions |
| BTC Markets | 0.20% | Only ETHBTC, LTCBTC and XRPBTC overrides |
| BingX | 0.05% | Regular-user crypto spot fee table |
| Bitfinex | 0.00% | Official zero-fee spot schedule |
| Bitrue | 0.28% ceiling | Highest published spot pair-class rate; no BTR discount |
| Bitvavo | 0.25% | Standard 30-day volume, EUR Category A spot market |
| LBank | — | Official docs direct users to pair-specific in-account spot rates |
| Phemex | 0.10% | VIP 0 standard spot rate |
| Poloniex | 0.20% | VIP 0; no TRX/HTX deduction |
| Toobit | 0.10% | VIP 0 standard pairs; zero-fee promotions not assumed |
| Upbit | — | Fee depends on market type and market-specific schedule; exact catalogue venue applicability not verified |
| WhiteBIT | — | Official schedule warns some spot pairs vary; exact pair exceptions not mapped |

A dash means no rate is supplied to the scanner. It is an intentional block, not a zero-fee assumption.

## Official sources

- Binance — https://www.binance.com/en/fee/trading
- Bybit — https://www.bybit.com/en/help-center/article/Trading-Fee-Structure
- Bitstamp — https://www.bitstamp.net/fee-schedule/ and authenticated per-market fee API documented at https://www.bitstamp.net/api/
- Bitget — https://www.bitget.com/fee/
- Coinbase AU — https://help.coinbase.com/en-au/coinbase/trading-and-funding/advanced-trade/advanced-trade-fees
- OKX AU — https://www.okx.com/en-au/fees/spot-fee-schedule
- Kraken AU — https://www.kraken.com/au/pro/fees
- MEXC — https://www.mexc.com/fee ; pair-zone/API differences: https://www.mexc.com/announcements/article/adjustment-to-trading-fees-for-innovation-zone-assessment-zone-and-meme-17827791538769
- Gate AU — https://www.gate.com/en-au/fee
- KuCoin — https://www.kucoin.com/support/48142946141635
- Crypto.com — https://crypto.com/exchange/document/fees-limits
- CoinJar AU — https://www.coinjar.com/au/fees
- BTC Markets AU — https://www.btcmarkets.net/fees
- BingX — https://bingx.com/en/vip/introduction/
- Bitfinex — https://www.bitfinex.com/fees/?locale=en
- Bitrue — https://support.bitrue.com/hc/en-001/articles/360045151354-Trading-Fees-on-Bitrue
- Bitvavo — https://www.bitvavo.com/en/fees
- LBank — https://www.lbank.com/support/articles/1990256481399734272
- Phemex — https://phemex.com/help-center/phemex-trading-fee-structure
- Poloniex — https://www.poloniex.com/fee
- Toobit — https://www.toobit.com/en-US/support/spot-trading-fees-faqs
- Upbit — https://support.upbit.com/hc/ko/articles/900006143046-%EA%B1%B0%EB%9E%98-%EC%88%98%EC%88%98%EB%A3%8C%EB%8A%94-%EC%96%BC%EB%A7%88%EC%9D%B8%EA%B0%80%EC%9A%94
- WhiteBIT — https://whitebit.com/trading-data/trading-fees

## Two-leg retention gate

The Explorer now requires verified taker rates for both exact native markets before it can display a qualifying live gap, trigger PaperTrade bounce testing, rank a two-leg result, or retain an awarded opportunity. It calculates compounded net return after both taker fees, then applies the configured minimum-gap threshold to that net result. Gross spreads that do not clear both fees are not written to the historical awarded-opportunity list or scoreboard and cannot trigger PaperTrade bounce tests.

This does not make the public base schedule identical to a user's actual account rate. The registry intentionally avoids assuming volume tiers, fee-token balances, promotions or account-specific negotiated rates.
