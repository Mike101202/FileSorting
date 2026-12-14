use rust_decimal::Decimal;
use serde::{Deserialize,Serialize};
use std::collections::BTreeMap;
use crate::engine::{execution::{simulate,Conversion,MarketRules,Side},Book,VenueFee,treasury::Treasury};

#[derive(Clone,Debug,Serialize,Deserialize)]
pub struct DirectOpportunity {
    pub base:String,pub quote:String,pub buy_venue:String,pub sell_venue:String,
    pub base_quantity:Decimal,pub quote_cost:Decimal,pub quote_proceeds:Decimal,
    pub profit:Decimal,pub net_return_pct:Decimal,
    pub buy:Conversion,pub sell:Conversion,
}
/// Direct arbitrage is only considered when quote capital is pre-positioned at
/// the buy venue and base inventory is pre-positioned at the sell venue.
pub fn scan_direct(books:&[Book],fees:&BTreeMap<String,VenueFee>,rules:&BTreeMap<(String,String),MarketRules>,
 treasury:&Treasury,max_age_ms:i64,now_ms:i64,min_return_pct:Decimal)->Vec<DirectOpportunity>{
 let mut out=Vec::new();
 for buy_book in books {
  if buy_book.validate(max_age_ms,now_ms).is_err(){continue;}
  let Some(buy_fee)=fees.get(&buy_book.market.venue) else{continue;};
  let quote_budget=treasury.available(&buy_book.market.venue,&buy_book.market.quote);
  if quote_budget<=Decimal::ZERO{continue;}
  let buy_rule=rules.get(&(buy_book.market.venue.clone(),buy_book.market.native_symbol.clone())).cloned().unwrap_or_default();
  let Ok(buy)=simulate(buy_book,Side::BuyBase,quote_budget,buy_fee,&buy_rule,max_age_ms,now_ms) else{continue;};
  if buy.output_amount<=Decimal::ZERO{continue;}
  for sell_book in books.iter().filter(|b|b.market.base==buy_book.market.base&&b.market.quote==buy_book.market.quote&&b.market.venue!=buy_book.market.venue){
   if sell_book.validate(max_age_ms,now_ms).is_err(){continue;}
   let Some(sell_fee)=fees.get(&sell_book.market.venue) else{continue;};
   let base_available=treasury.available(&sell_book.market.venue,&sell_book.market.base);
   let qty=buy.output_amount.min(base_available);
   if qty<=Decimal::ZERO{continue;}
   let sell_rule=rules.get(&(sell_book.market.venue.clone(),sell_book.market.native_symbol.clone())).cloned().unwrap_or_default();
   let Ok(sell)=simulate(sell_book,Side::SellBase,qty,sell_fee,&sell_rule,max_age_ms,now_ms) else{continue;};
   let cost=buy.input_amount;
   let proceeds=sell.output_amount;
   if cost<=Decimal::ZERO{continue;}
   let profit=proceeds-cost;
   let pct=profit/cost*Decimal::from(100);
   if pct>=min_return_pct{
    out.push(DirectOpportunity{base:buy_book.market.base.clone(),quote:buy_book.market.quote.clone(),
      buy_venue:buy_book.market.venue.clone(),sell_venue:sell_book.market.venue.clone(),
      base_quantity:sell.filled_base,quote_cost:cost,quote_proceeds:proceeds,profit,net_return_pct:pct,buy:buy.clone(),sell});
   }
  }
 }
 out.sort_by(|a,b|b.net_return_pct.cmp(&a.net_return_pct));out
}
