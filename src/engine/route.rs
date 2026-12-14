use rust_decimal::Decimal;
use serde::{Deserialize,Serialize};
use std::collections::{BTreeMap,BTreeSet};
use crate::engine::{execution::{simulate,Conversion,MarketRules,Side},fees::FeePolicy,Book,treasury::Treasury};

#[derive(Clone,Debug,Serialize,Deserialize)]
pub struct RouteResult{
 pub venue:String,pub start_asset:String,pub input_amount:Decimal,pub output_amount:Decimal,
 pub net_return_pct:Decimal,pub conversions:Vec<Conversion>,
}
#[derive(Clone)]
struct Edge<'a>{book:&'a Book,from:String,to:String,side:Side}

/// Same-venue executable cycles. Each conversion consumes the actual net output
/// of the previous leg; all paths are bounded to five trades.
pub fn find_cycles(books:&[Book],fees:&BTreeMap<(String,String),FeePolicy>,
 rules:&BTreeMap<(String,String),MarketRules>,treasury:&Treasury,max_age_ms:i64,now_ms:i64,
 max_legs:usize,seed:Decimal,min_return_pct:Decimal)->Vec<RouteResult>{
 let mut venues:BTreeMap<String,Vec<Edge>>=BTreeMap::new();
 for b in books{
  if b.validate(max_age_ms,now_ms).is_err(){continue;}
  if !fees.contains_key(&(b.market.venue.clone(),b.market.native_symbol.clone())){continue;}
  venues.entry(b.market.venue.clone()).or_default().extend([
   Edge{book:b,from:b.market.base.clone(),to:b.market.quote.clone(),side:Side::SellBase},
   Edge{book:b,from:b.market.quote.clone(),to:b.market.base.clone(),side:Side::BuyBase},
  ]);
 }
 let mut out=Vec::new();
 for (venue,edges) in venues{
  let assets:BTreeSet<String>=edges.iter().map(|e|e.from.clone()).collect();
  for start in assets{
   let available=treasury.available(&venue,&start);
   if available<=Decimal::ZERO{continue;}
   let route_seed=seed.min(available);
   let mut path=Vec::new();let mut used=BTreeSet::new();used.insert(start.clone());
   walk(&venue,&start,&start,route_seed,&edges,fees,rules,max_age_ms,now_ms,max_legs.clamp(2,5),
    min_return_pct,&mut path,&mut used,&mut out);
  }
 }
 out.sort_by(|a,b|b.net_return_pct.cmp(&a.net_return_pct));out
}
#[allow(clippy::too_many_arguments)]
fn walk(venue:&str,start:&str,current:&str,amount:Decimal,edges:&[Edge<'_>],
 fees:&BTreeMap<(String,String),FeePolicy>,rules:&BTreeMap<(String,String),MarketRules>,
 age:i64,now:i64,max:usize,min:Decimal,path:&mut Vec<Conversion>,
 used:&mut BTreeSet<String>,out:&mut Vec<RouteResult>){
 if path.len()>=max{return;}
 for e in edges.iter().filter(|e|e.from==current){
  let closes=e.to==start&&!path.is_empty();
  if !closes&&used.contains(&e.to){continue;}
  let key=(venue.to_string(),e.book.market.native_symbol.clone());
  let Some(fee)=fees.get(&key)else{continue;};
  let rule=rules.get(&key).cloned().unwrap_or_default();
  let Ok(c)=simulate(e.book,e.side,amount,fee,&rule,age,now)else{continue;};
  let next=c.output_amount;path.push(c);
  if closes{
   let initial=path.first().map(|p|p.input_amount).unwrap_or(Decimal::ONE);
   let pct=(next/initial-Decimal::ONE)*Decimal::from(100);
   if pct>=min{out.push(RouteResult{venue:venue.into(),start_asset:start.into(),input_amount:initial,
    output_amount:next,net_return_pct:pct,conversions:path.clone()});}
  }else{
   used.insert(e.to.clone());walk(venue,start,&e.to,next,edges,fees,rules,age,now,max,min,path,used,out);
   used.remove(&e.to);
  }
  path.pop();
 }
}
