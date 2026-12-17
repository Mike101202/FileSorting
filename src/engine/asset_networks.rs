use anyhow::{Context, Result};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::File,
    io::{BufRead, BufReader},
    path::Path,
    str::FromStr,
};

use super::{assets::AssetRegistry, transfer::TransferRoute};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AssetNetworkRecord {
    pub venue: String,
    pub asset_code: String,
    pub name: Option<String>,
    pub network: Option<String>,
    pub chain_id: Option<String>,
    pub contract_address: Option<String>,
    pub deposit_enabled: Option<bool>,
    pub withdraw_enabled: Option<bool>,
    pub withdrawal_fee: Option<Decimal>,
    pub minimum_withdrawal: Option<Decimal>,
    pub maximum_withdrawal: Option<Decimal>,
    pub confirmations: Option<u64>,
    pub processing_time_seconds: Option<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct AssetNetworkRegistry {
    pub records: Vec<AssetNetworkRecord>,
}

fn venue_id(value: &str) -> String {
    match value.to_ascii_lowercase().as_str() {
        "btc markets" | "btcmarkets" => "btcmarkets".into(),
        "gate.io" | "gateio" => "gate".into(),
        "crypto.com" | "cryptocom" => "cryptocom".into(),
        "coinbase exchange" | "coinbase" => "coinbase".into(),
        other => other.replace(' ', "").replace('.', ""),
    }
}

fn first<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    let object = value.as_object()?;
    keys.iter()
        .find_map(|key| object.get(*key).filter(|v| !v.is_null()))
}

fn text(value: Option<&Value>) -> Option<String> {
    value
        .and_then(|v| {
            v.as_str()
                .map(str::to_owned)
                .or_else(|| v.as_number().map(|n| n.to_string()))
        })
        .filter(|s| !s.trim().is_empty())
}

fn decimal(value: Option<&Value>) -> Option<Decimal> {
    Decimal::from_str(&text(value)?).ok()
}

fn flag(value: Option<&Value>) -> Option<bool> {
    let value = value?;
    if let Some(b) = value.as_bool() {
        return Some(b);
    }
    let s = value.as_str()?.to_ascii_lowercase();
    match s.as_str() {
        "true" | "enabled" | "online" | "active" | "1" | "yes" => Some(true),
        "false" | "disabled" | "offline" | "inactive" | "0" | "no" => Some(false),
        _ => None,
    }
}

fn status_flag(
    raw: &Value,
    direct: Option<&Value>,
    positive: &[&str],
    negative: &[&str],
) -> Option<bool> {
    if let Some(v) = flag(direct) {
        return Some(v);
    }
    if let Some(v) = first(raw, negative).and_then(|v| flag(Some(v))) {
        if v {
            return Some(false);
        }
    }
    first(raw, positive).and_then(|v| flag(Some(v)))
}

fn parse_record(value: &Value) -> Option<AssetNetworkRecord> {
    let venue = text(value.get("exchange"))?;
    let asset_code = text(value.get("asset_code"))?;
    if asset_code.starts_with("$[") {
        return None;
    }
    let raw = value.get("raw_record").unwrap_or(&Value::Null);
    // The committed metadata normalizer writes network_name/network_code,
    // while raw collectors may provide network/chainName/chainId fields.
    let network = text(value.get("network"))
        .or_else(|| text(value.get("network_name")))
        .or_else(|| text(first(raw, &["network", "chain", "chainName"])));
    let contract_address = text(value.get("contract_address")).or_else(|| {
        text(first(
            raw,
            &["contract_address", "contractAddress", "address", "addr"],
        ))
    });
    let chain_id = text(value.get("chain_id"))
        .or_else(|| text(value.get("network_code")))
        .or_else(|| text(first(raw, &["chain_id", "chainId", "network_id"])));
    let deposit_enabled = status_flag(
        raw,
        value.get("deposit_enabled"),
        &[
            "deposit",
            "isDepositEnabled",
            "rechargeable",
            "deposit_enabled",
        ],
        &["deposit_disabled"],
    );
    let withdraw_enabled = status_flag(
        raw,
        value.get("withdraw_enabled"),
        &[
            "withdrawal",
            "isWithdrawEnabled",
            "withdrawable",
            "withdraw_enabled",
        ],
        &["withdraw_disabled"],
    );
    let withdrawal_fee = decimal(first(
        raw,
        &[
            "withdrawal_fee",
            "withdrawalFee",
            "withdrawFee",
            "withdraw_fee",
            "withdrawal_fee_amount",
            "withdrawMinFee",
        ],
    ));
    let minimum_withdrawal = decimal(first(
        raw,
        &[
            "withdrawal_minimum_amount",
            "minWithdrawAmount",
            "minWithdrawalAmount",
            "withdrawMinSize",
            "withdrawalMinSize",
            "min_withdrawal_amount",
        ],
    ));
    let maximum_withdrawal = decimal(first(
        raw,
        &[
            "maxWithdrawAmount",
            "maxWithdrawalAmount",
            "maxWithdraw",
            "max_withdrawal_amount",
        ],
    ));
    let confirmations = first(
        raw,
        &[
            "withdrawConfirm",
            "withdrawalConfirmations",
            "network_confirmations",
        ],
    )
    .and_then(|v| {
        v.as_u64()
            .or_else(|| text(Some(v)).and_then(|s| s.parse().ok()))
    });
    let processing_time_seconds = first(
        raw,
        &[
            "processing_time_seconds",
            "processingTimeSeconds",
            "estimatedWithdrawalSeconds",
        ],
    )
    .and_then(|v| {
        v.as_u64()
            .or_else(|| text(Some(v)).and_then(|s| s.parse().ok()))
    });

    Some(AssetNetworkRecord {
        venue: venue_id(&venue),
        asset_code,
        name: text(value.get("name")),
        network,
        chain_id,
        contract_address,
        deposit_enabled,
        withdraw_enabled,
        withdrawal_fee,
        minimum_withdrawal,
        maximum_withdrawal,
        confirmations,
        processing_time_seconds,
    })
}

fn normalised_chain_id(value: &str) -> String {
    let value = value.trim().to_ascii_lowercase();
    match value.as_str() {
        "erc20" | "eth" | "ethereum" | "ethereum mainnet" | "1" => "eip155:1".into(),
        "bep20" | "bsc" | "bnb smart chain" | "56" => "eip155:56".into(),
        "polygon" | "matic" | "137" => "eip155:137".into(),
        "arbitrum one" | "arb" | "42161" => "eip155:42161".into(),
        "base" | "8453" => "eip155:8453".into(),
        "avaxc" | "avalanche c-chain" | "43114" => "eip155:43114".into(),
        "optimism" | "10" => "eip155:10".into(),
        "sol" | "solana" => "solana".into(),
        "trc20" | "trx" | "tron" => "tron".into(),
        // Do not assume every numeric network identifier is an EVM chain ID.
        _ => value,
    }
}

fn recognised_network_identity(value: &str) -> bool {
    matches!(
        normalised_chain_id(value).as_str(),
        "eip155:1"
            | "eip155:56"
            | "eip155:137"
            | "eip155:42161"
            | "eip155:8453"
            | "eip155:43114"
            | "eip155:10"
            | "solana"
            | "tron"
    ) || value.trim().to_ascii_lowercase().starts_with("eip155:")
}

fn usable_chain_identifier(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty()
        && (value.chars().all(|character| character.is_ascii_digit())
            || recognised_network_identity(value)
            || value.contains(':'))
}

fn record_network_is_consistent(record: &AssetNetworkRecord) -> bool {
    match (record.network.as_deref(), record.chain_id.as_deref()) {
        (Some(label), Some(chain_id)) if recognised_network_identity(label) => {
            normalised_chain_id(label) == normalised_chain_id(chain_id)
        }
        _ => true,
    }
}

fn same_network(source: &AssetNetworkRecord, destination: &AssetNetworkRecord) -> bool {
    if !record_network_is_consistent(source) || !record_network_is_consistent(destination) {
        return false;
    }

    match (&source.chain_id, &destination.chain_id) {
        (Some(source_id), Some(destination_id))
            if usable_chain_identifier(source_id)
                && usable_chain_identifier(destination_id) =>
        {
            normalised_chain_id(source_id) == normalised_chain_id(destination_id)
        }
        _ => source
            .network
            .as_deref()
            .zip(destination.network.as_deref())
            .is_some_and(|(a, b)| {
                recognised_network_identity(a)
                    && recognised_network_identity(b)
                    && normalised_chain_id(a) == normalised_chain_id(b)
            }),
    }
}

impl AssetNetworkRegistry {
    pub fn load_jsonl(path: impl AsRef<Path>) -> Result<Self> {
        let file = File::open(path.as_ref())
            .with_context(|| format!("open asset network metadata {}", path.as_ref().display()))?;
        let mut registry = Self::default();
        for (index, line) in BufReader::new(file).lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let value: Value = serde_json::from_str(&line)
                .with_context(|| format!("decode asset metadata line {}", index + 1))?;
            if let Some(record) = parse_record(&value) {
                registry.records.push(record);
            }
        }
        Ok(registry)
    }

    /// Only produce a transfer route when both venues explicitly support the
    /// same network, asset identity is verified, and fee/minimum data is present.
    /// Similar network labels or matching tickers alone are never sufficient.
    pub fn verified_transfer_routes(&self, assets: &AssetRegistry) -> Vec<TransferRoute> {
        let mut routes = Vec::new();
        for source in &self.records {
            if source.withdraw_enabled != Some(true) {
                continue;
            }
            // Some venues publish a chain ID without a display network label.
            // The canonical chain identity is sufficient for matching and route reporting.
            let network = source
                .network
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| source.chain_id.as_deref().map(normalised_chain_id));
            let Some(network) = network else {
                continue;
            };
            let Some(canonical) = assets.canonical_crypto(&source.venue, &source.asset_code) else {
                continue;
            };
            let source_scale = assets
                .get(&source.venue, &source.asset_code)
                .map(|mapping| mapping.unit_scale)
                .unwrap_or(Decimal::ONE);
            // Network fees and limits arrive in exchange-native asset units;
            // transfer edges in the route graph use canonical asset units.
            let Some(fee) = source.withdrawal_fee.map(|value| value * source_scale) else {
                continue;
            };
            let Some(minimum) = source.minimum_withdrawal.map(|value| value * source_scale) else {
                continue;
            };
            let maximum = source.maximum_withdrawal.map(|value| value * source_scale);
            let Some(estimated_seconds) = source.processing_time_seconds else {
                continue;
            };
            for destination in self.records.iter().filter(|candidate| {
                candidate.venue != source.venue
                    && candidate.deposit_enabled == Some(true)
                    && same_network(source, candidate)
                    && match (&source.contract_address, &candidate.contract_address) {
                        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                        (None, None) => true,
                        _ => false,
                    }
            }) {
                let Some(destination_canonical) =
                    assets.canonical_crypto(&destination.venue, &destination.asset_code)
                else {
                    continue;
                };
                if destination_canonical != canonical {
                    continue;
                }
                routes.push(TransferRoute {
                    source_venue: source.venue.clone(),
                    destination_venue: destination.venue.clone(),
                    asset: canonical.into(),
                    network: network.clone(),
                    withdrawal_fee: fee,
                    minimum,
                    maximum,
                    estimated_seconds,
                    enabled: true,
                    verified: true,
                });
            }
        }
        routes.sort_by(|a, b| {
            (&a.asset, &a.source_venue, &a.destination_venue, &a.network).cmp(&(
                &b.asset,
                &b.source_venue,
                &b.destination_venue,
                &b.network,
            ))
        });
        routes.dedup_by(|a, b| {
            a.asset == b.asset
                && a.source_venue == b.source_venue
                && a.destination_venue == b.destination_venue
                && a.network == b.network
        });
        routes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(network: &str, chain_id: &str) -> AssetNetworkRecord {
        AssetNetworkRecord {
            venue: "test".into(),
            asset_code: "TOKEN".into(),
            name: None,
            network: Some(network.into()),
            chain_id: (!chain_id.is_empty()).then(|| chain_id.into()),
            contract_address: None,
            deposit_enabled: None,
            withdraw_enabled: None,
            withdrawal_fee: None,
            minimum_withdrawal: None,
            maximum_withdrawal: None,
            confirmations: None,
            processing_time_seconds: None,
        }
    }

    #[test]
    fn parses_committed_normalizer_network_schema() {
        let value = serde_json::json!({
            "exchange": "Bitget",
            "asset_code": "USDT",
            "network_code": "1",
            "network_name": "Ethereum",
            "contract_address": "0xabc",
            "deposit_enabled": "true",
            "withdraw_enabled": "true"
        });
        let parsed = parse_record(&value).unwrap();
        assert_eq!(parsed.network.as_deref(), Some("Ethereum"));
        assert_eq!(parsed.chain_id.as_deref(), Some("1"));
        assert_eq!(parsed.contract_address.as_deref(), Some("0xabc"));
        assert_eq!(parsed.deposit_enabled, Some(true));
        assert_eq!(parsed.withdraw_enabled, Some(true));
    }

    #[test]
    fn chain_id_mismatch_rejects_same_network_label() {
        assert!(!same_network(&record("ERC20", "1"), &record("ERC20", "56")));
    }

    #[test]
    fn conflicting_recognised_label_and_chain_id_reject_transfer() {
        let source = record("ERC20", "56");
        let destination = record("BEP20", "56");
        assert!(!same_network(&source, &destination));
    }

    #[test]
    fn matching_chain_ids_allow_different_network_labels() {
        assert!(same_network(&record("Ethereum", "1"), &record("ERC20", "1")));
    }

    #[test]
    fn missing_chain_id_falls_back_to_exact_network_label() {
        let mut source = record("ERC20", "1");
        let mut destination = record("erc20", "56");
        source.chain_id = None;
        destination.chain_id = None;
        assert!(same_network(&source, &destination));
        destination.network = Some("BEP20".into());
        assert!(!same_network(&source, &destination));
    }

    #[test]
    fn unknown_exact_labels_are_not_verified_transfer_networks() {
        assert!(!same_network(
            &record("Mainnet", ""),
            &record("Mainnet", "")
        ));
        assert!(!same_network(
            &record("Mainnet", "Mainnet"),
            &record("Mainnet", "Mainnet")
        ));
    }

    #[test]
    fn ethereum_mainnet_alias_matches_erc20() {
        assert!(same_network(
            &record("Ethereum Mainnet", ""),
            &record("ERC20", "")
        ));
    }

    #[test]
    fn numeric_and_caip_chain_ids_match() {
        assert_eq!(normalised_chain_id("1"), "eip155:1");
        assert_eq!(normalised_chain_id("eip155:1"), "eip155:1");
        assert!(same_network(&record("Ethereum", "1"), &record("ERC20", "eip155:1")));
    }

    #[test]
    fn unknown_numeric_network_ids_are_not_assumed_to_be_evm() {
        assert_eq!(normalised_chain_id("9999"), "9999");
        assert_ne!(normalised_chain_id("9999"), normalised_chain_id("eip155:9999"));
    }

    #[test]
    fn chain_id_only_records_can_match_without_network_labels() {
        let mut source = record("", "1");
        let mut destination = record("", "eip155:1");
        source.network = None;
        destination.network = None;
        assert!(same_network(&source, &destination));
        assert_eq!(normalised_chain_id(source.chain_id.as_deref().unwrap()), "eip155:1");
    }
}
