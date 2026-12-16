use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TransferRoute {
    pub source_venue: String,
    pub destination_venue: String,
    pub asset: String,
    pub network: String,
    pub withdrawal_fee: Decimal,
    pub minimum: Decimal,
    pub maximum: Option<Decimal>,
    pub estimated_seconds: u64,
    pub enabled: bool,
    pub verified: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TransferSimulation {
    pub asset: String,
    pub requested: Decimal,
    pub fee: Decimal,
    pub received: Decimal,
    pub estimated_seconds: u64,
    pub source_venue: String,
    pub destination_venue: String,
    pub network: String,
}
impl TransferRoute {
    pub fn simulate(&self, amount: Decimal) -> Result<TransferSimulation, String> {
        if !self.enabled || !self.verified {
            return Err("transfer route disabled or unverified".into());
        }
        if amount < self.minimum {
            return Err("transfer is below network minimum".into());
        }
        if self.maximum.is_some_and(|m| amount > m) {
            return Err("transfer exceeds network maximum".into());
        }
        if self.withdrawal_fee < Decimal::ZERO || self.withdrawal_fee >= amount {
            return Err("invalid withdrawal fee".into());
        }
        Ok(TransferSimulation {
            asset: self.asset.clone(),
            requested: amount,
            fee: self.withdrawal_fee,
            received: amount - self.withdrawal_fee,
            estimated_seconds: self.estimated_seconds,
            source_venue: self.source_venue.clone(),
            destination_venue: self.destination_venue.clone(),
            network: self.network.clone(),
        })
    }
}
