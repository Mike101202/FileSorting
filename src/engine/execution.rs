use rust_decimal::Decimal;
use serde::{Deserialize,Serialize};
use crate::engine::{Book,VenueFee};

#[derive(Clone,Copy,Debug,Eq,PartialEq,Serialize,Deserialize)]
#[serde(rename_all="snake_case")]
pub enum Side{BuyBase,SellBase}
#[derive(Clone,Debug,Serialize,Deserialize)]
pub struct Fill{pub price:Decimal,pub quantity:Decimal,pub gross_quote:Decimal,pub fee:Decimal}
#[derive(Clone,Debug,Serialize,Deserialize)]
pub struct Conversion{
 pub venue:String,pub symbol:String,pub side:Side,pub input_asset:String,pub output_asset:String,
 pub requested_input:Decimal,pub input_amount:Decimal,pub output_amount:Decimal,pub gross_output:Decimal,
 pub fee_amount:Decimal,pub fee_asset:String,pub vwap:Decimal,pub best_price:Decimal,
 pub slippage_pct:Decimal,pub filled_base:Decimal,pub unfilled_input:Decimal,pub fills:Vec<Fill>,
}
#[derive(Clone,Debug,Default)]
pub struct MarketRules{
 pub amount_step:Option<Decimal>,pub price_tick:Option<Decimal>,pub min_amount:Option<Decimal>,
 pub min_cost:Option<Decimal>,pub max_amount:Option<Decimal>,pub max_cost:Option<Decimal>,
}
fn floor_step(v:Decimal,step:Option<Decimal>)->Decimal{
 match step{Some(s)if s>Decimal::ZERO=>(v/s).floor()*s,_=>v}
}
/// Taker conversion over the complete available depth. This initial common model
/// applies verified fees to received output; non-output fee currencies are rejected
/// by FeeRegistry until their asset-balance conversion is configured.
pub fn simulate(book:&Book,side:Side,input:Decimal,fee:&VenueFee,rules:&MarketRules,max_age_ms:i64,now_ms:i64)->Result<Conversion,String>{
 book.validate(max_age_ms,now_ms)?;
 let rate=fee.verified_taker().ok_or("missing or unverified taker fee")?;
 if rate<Decimal::ZERO||rate>=Decimal::ONE{return Err("invalid taker fee".into());}
 if input<=Decimal::ZERO{return Err("input must be positive".into());}
 let(levels,input_asset,output_asset)=match side{
  Side::BuyBase=>(&book.asks,book.market.quote.clone(),book.market.base.clone()),
  Side::SellBase=>(&book.bids,book.market.base.clone(),book.market.quote.clone()),
 };
 let best=levels.first().ok_or("empty book side")?.price;
 let mut remaining=input;let mut gross=Decimal::ZERO;let mut filled=Decimal::ZERO;
 let mut fills=Vec::new();let mut quote_total=Decimal::ZERO;
 for level in levels{
  if remaining<=Decimal::ZERO{break;}
  let already=filled;
  let cap=rules.max_amount.map(|m|(m-already).max(Decimal::ZERO)).unwrap_or(Decimal::MAX);
  let available=floor_step(level.amount.min(cap),rules.amount_step);
  if available<=Decimal::ZERO{break;}
  let mut qty=match side{Side::BuyBase=>(remaining/level.price).min(available),Side::SellBase=>remaining.min(available)};
  qty=floor_step(qty,rules.amount_step);
  if qty<=Decimal::ZERO{continue;}
  let mut quote=qty*level.price;
  if let Some(max_cost)=rules.max_cost{
   let room=(max_cost-quote_total).max(Decimal::ZERO);
   if quote>room{qty=floor_step((room/level.price).min(qty),rules.amount_step);quote=qty*level.price;}
  }
  if qty<=Decimal::ZERO{break;}
  let consumed=match side{Side::BuyBase=>quote,Side::SellBase=>qty};
  let output=match side{Side::BuyBase=>qty,Side::SellBase=>quote};
  let fee_amount=output*rate;
  gross+=output;filled+=qty;quote_total+=quote;remaining-=consumed;
  fills.push(Fill{price:level.price,quantity:qty,gross_quote:quote,fee:fee_amount});
 }
 if fills.is_empty(){return Err("no executable depth after market constraints".into());}
 let fee_total:Decimal=fills.iter().map(|f|f.fee).sum();
 let net=gross-fee_total;
 if net<=Decimal::ZERO{return Err("fees consume output".into());}
 if rules.min_amount.is_some_and(|m|filled<m){return Err("below market minimum amount".into());}
 if rules.min_cost.is_some_and(|m|quote_total<m){return Err("below market minimum cost".into());}
 let used=match side{Side::BuyBase=>quote_total,Side::SellBase=>filled};
 let vwap=quote_total/filled;
 let slippage=match side{
  Side::BuyBase=>(vwap/best-Decimal::ONE)*Decimal::from(100),
  Side::SellBase=>(Decimal::ONE-vwap/best)*Decimal::from(100),
 };
 Ok(Conversion{venue:book.market.venue.clone(),symbol:book.market.native_symbol.clone(),side,
  input_asset,output_asset,requested_input:input,input_amount:used,output_amount:net,gross_output:gross,
  fee_amount:fee_total,fee_asset:output_asset.clone(),vwap,best_price:best,slippage_pct:slippage,
  filled_base:filled,unfilled_input:(input-used).max(Decimal::ZERO),fills})
}
