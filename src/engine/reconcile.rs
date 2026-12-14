use rust_decimal::Decimal;
use serde::{Deserialize,Serialize};
use std::collections::BTreeSet;

#[derive(Clone,Debug,Serialize,Deserialize)]
pub struct ObservedFill{
 pub venue:String,pub account:String,pub trade_id:String,pub order_id:String,pub market:String,
 pub side:String,pub liquidity:String,pub quantity:Decimal,pub price:Decimal,
 pub actual_fee:Decimal,pub actual_fee_currency:String,pub expected_fee:Option<Decimal>,
 pub expected_fee_currency:Option<String>,#[serde(default)]pub expected_fee_confidence:Option<String>,pub received_at_ms:i64,
}
#[derive(Clone,Debug,Serialize,Deserialize)]
pub struct FeeVariance{
 pub trade_id:String,pub venue:String,pub expected:Option<Decimal>,pub actual:Decimal,
 pub difference:Option<Decimal>,pub currency_match:bool,pub confidence:Option<String>,pub status:String,
}
#[derive(Default)]
pub struct FillLedger{seen:BTreeSet<(String,String,String)>}
impl FillLedger{
 pub fn ingest(&mut self,fill:&ObservedFill)->Option<FeeVariance>{
  if !self.seen.insert((fill.venue.clone(),fill.account.clone(),fill.trade_id.clone())){return None;}
  let currency_match=fill.expected_fee_currency.as_deref().map(|x|x.eq_ignore_ascii_case(&fill.actual_fee_currency)).unwrap_or(false);
  let difference=fill.expected_fee.map(|e|fill.actual_fee-e);
  let status=if fill.expected_fee.is_none(){"no_expected_fee"}
   else if !currency_match{"fee_currency_mismatch"}
   else if difference==Some(Decimal::ZERO){"matched"}else{"fee_variance"};
  Some(FeeVariance{trade_id:fill.trade_id.clone(),venue:fill.venue.clone(),expected:fill.expected_fee,
   actual:fill.actual_fee,difference,currency_match,confidence:fill.expected_fee_confidence.clone(),status:status.into()})
 }
 pub fn unique_fills(&self)->usize{self.seen.len()}
}
