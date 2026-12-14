use rust_decimal::Decimal;
use serde::{Deserialize,Serialize};
use std::collections::BTreeMap;
use crate::engine::{assets::AssetRegistry,execution::{simulate,Conversion,MarketRules,Side},Book,VenueFee,treasury::Treasury};

#[derive(Clone,Debug,Serialize,Deserialize)]
pub struct DirectOpportunity{
 pub base:String,pub quote:String,pub buy_venue:String,pub sell_venue:String,
 pub base_quantity:Decimal,pub quote_cost:Decimal,pub quote_proceeds:Decimal,
 pub profit:Decimal,pub net_return_pct:Decimal,pub buy:Conversion,pub sell:Conversion,
}
/// Cross-venue matching requires explicit verified canonical asset mappings on BOTH
/// venues. Balances remain venue-local; no transfer is assumed.
pub fn scan_direct(books:&[Book],fees:&BTreeMap<String,VenueFee>,rules:&BTreeMap<(String,String),MarketRules>,
 assets:&AssetRegistry,treasury:&Treasury,max_age_ms:i64,now_ms:i64,min_return_pct:Decimal)->Vec<DirectOpportunity>{
 let mut out=Vec::new();
 for buy_book in books{
  if buy_book.validate(max_age_ms,now_ms).is_err(){continue;}
  let (Some(base_id),Some(quote_id))=(assets.canonical_crypto(&buy_book.market.venue,&buy_book.market.base),
    assets.canonical_crypto(&buy_book.market.venue,&buy_book.market.quote))else{continue;};
  let Some(buy_fee)=fees.get(&buy_book.market.venue)else{continue;};
  let quote_budget=treasury.available(&buy_book.market.venue,&buy_book.market.quote);
  if quote_budget<=Decimal::ZERO{continue;}
  let buy_rule=rules.get(&(buy_book.market.venue.clone(),buy_book.market.native_symbol.clone())).cloned().unwrap_or_default();
  let Ok(buy_full)=simulate(buy_book,Side::BuyBase,quote_budget,buy_fee,&buy_rule,max_age_ms,now_ms)else{continue;};
  for sell_book in books.iter().filter(|b|b.market.venue!=buy_book.market.venue){
   if sell_book.validate(max_age_ms,now_ms).is_err(){continue;}
   let (Some(sell_base_id),Some(sell_quote_id))=(assets.canonical_crypto(&sell_book.market.venue,&sell_book.market.base),
     assets.canonical_crypto(&sell_book.market.venue,&sell_book.market.quote))else{continue;};
   if base_id!=sell_base_id||quote_id!=sell_quote_id{continue;}
   let Some(sell_fee)=fees.get(&sell_book.market.venue)else{continue;};
   let buy_base_scale=assets.get(&buy_book.market.venue,&buy_book.market.base).map(|m|m.unit_scale).unwrap_or(Decimal::ONE);
   let sell_base_scale=assets.get(&sell_book.market.venue,&sell_book.market.base).map(|m|m.unit_scale).unwrap_or(Decimal::ONE);
   let buy_quote_scale=assets.get(&buy_book.market.venue,&buy_book.market.quote).map(|m|m.unit_scale).unwrap_or(Decimal::ONE);
   let sell_quote_scale=assets.get(&sell_book.market.venue,&sell_book.market.quote).map(|m|m.unit_scale).unwrap_or(Decimal::ONE);
   let base_available=treasury.available(&sell_book.market.venue,&sell_book.market.base);
   let target_native=(buy_full.output_amount*buy_base_scale/sell_base_scale).min(base_available);
   if target_native<=Decimal::ZERO{continue;}
   let target_buy_native=target_native*sell_base_scale/buy_base_scale;
   // Scale the quote budget to the quantity available on the sell venue, then re-simulate
   // against the full buy-side depth so the actual ask-level VWAP is retained.
   let budget=if target_buy_native<buy_full.output_amount{
    buy_full.input_amount*target_buy_native/buy_full.output_amount
   }else{buy_full.input_amount};
   let Ok(buy)=simulate(buy_book,Side::BuyBase,budget,buy_fee,&buy_rule,max_age_ms,now_ms)else{continue;};
   let bought_canonical=buy.output_amount*buy_base_scale;
   let sell_qty=(bought_canonical/sell_base_scale).min(base_available);
   let sell_rule=rules.get(&(sell_book.market.venue.clone(),sell_book.market.native_symbol.clone())).cloned().unwrap_or_default();
   let Ok(sell)=simulate(sell_book,Side::SellBase,sell_qty,sell_fee,&sell_rule,max_age_ms,now_ms)else{continue;};
   let cost=buy.input_amount*buy_quote_scale;
   let proceeds=sell.output_amount*sell_quote_scale;
   if cost<=Decimal::ZERO{continue;}
   let profit=proceeds-cost;let pct=profit/cost*Decimal::from(100);
   if pct>=min_return_pct{
    out.push(DirectOpportunity{base:base_id.into(),quote:quote_id.into(),buy_venue:buy_book.market.venue.clone(),
     sell_venue:sell_book.market.venue.clone(),base_quantity:sell.filled_base*sell_base_scale,
     quote_cost:cost,quote_proceeds:proceeds,profit,net_return_pct:pct,buy,sell});
   }
  }
 }
 out.sort_by(|a,b|b.net_return_pct.cmp(&a.net_return_pct));out
}
