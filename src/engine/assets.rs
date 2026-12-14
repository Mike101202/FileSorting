use anyhow::{Context,Result};
use rust_decimal::Decimal;
use serde::{Deserialize,Serialize};
use std::{collections::BTreeMap,fs::File,io::{BufRead,BufReader},path::Path};
fn one()->Decimal{Decimal::ONE}
#[derive(Clone,Copy,Debug,Eq,PartialEq,Serialize,Deserialize)]
#[serde(rename_all="snake_case")]
pub enum AssetClass{Crypto,Stablecoin,Fiat,Tokenized,Unknown}
#[derive(Clone,Debug,Serialize,Deserialize)]
pub struct AssetMapping{
 pub venue:String,pub exchange_asset_code:String,pub canonical_asset:String,
 pub asset_class:AssetClass,pub identity_verified:bool,
 #[serde(default="one")] pub unit_scale:Decimal,
 pub contract_address:Option<String>,pub chain:Option<String>,
}
#[derive(Clone,Debug,Default)]
pub struct AssetRegistry{mappings:BTreeMap<(String,String),AssetMapping>}
impl AssetRegistry{
 pub fn load_jsonl(path:impl AsRef<Path>)->Result<Self>{
  let f=File::open(path.as_ref()).with_context(||format!("open asset registry {}",path.as_ref().display()))?;
  let mut out=Self::default();
  for (i,line) in BufReader::new(f).lines().enumerate(){let line=line?;if line.trim().is_empty(){continue;}
   let m:AssetMapping=serde_json::from_str(&line).with_context(||format!("asset registry line {}",i+1))?;
   out.mappings.insert((m.venue.clone(),m.exchange_asset_code.clone()),m);
  }Ok(out)
 }
 pub fn insert(&mut self,m:AssetMapping){self.mappings.insert((m.venue.clone(),m.exchange_asset_code.clone()),m);}
 pub fn get(&self,venue:&str,code:&str)->Option<&AssetMapping>{self.mappings.get(&(venue.into(),code.into()))}
 pub fn canonical_crypto(&self,venue:&str,code:&str)->Option<&str>{
  let m=self.get(venue,code)?;
  if !m.identity_verified||!matches!(m.asset_class,AssetClass::Crypto|AssetClass::Stablecoin){return None;}
  Some(&m.canonical_asset)
 }
 pub fn is_fiat(&self,venue:&str,code:&str)->bool{
  if self.get(venue,code).is_some_and(|m|m.asset_class==AssetClass::Fiat){return true;}
  matches!(code.to_ascii_uppercase().as_str(),"USD"|"AUD"|"NZD"|"EUR"|"GBP"|"JPY"|"CAD"|"CHF"|"SGD"|"HKD"|"CNY"|"CNH"|"KRW"|"INR"|"BRL"|"TRY"|"PLN"|"CZK"|"HUF"|"RON"|"BGN"|"ZAR"|"MXN"|"ARS"|"CLP"|"COP"|"PEN"|"AED"|"SAR"|"THB"|"IDR"|"MYR"|"PHP"|"VND"|"NGN"|"ILS"|"SEK"|"NOK"|"DKK"|"TWD"|"RUB"|"UAH"|"GEL"|"KZT"|"UZS"|"BHD"|"QAR"|"OMR"|"JOD"|"EGP"|"MAD"|"KES"|"GHS"|"PKR")
 }
 pub fn market_is_crypto_crypto(&self,venue:&str,base:&str,quote:&str)->bool{
  self.canonical_crypto(venue,base).is_some()&&self.canonical_crypto(venue,quote).is_some()
 }
 pub fn len(&self)->usize{self.mappings.len()}
}