use anyhow::{Context, Result};
use arb14_exchange_sweep::engine::{
 assets::AssetRegistry,
 explorer::{Explorer, ExplorerConfig, MarketObservation, PairKey, PairOpportunity, PairScore},
 fees::FeeRegistry,
 cycle_scanner::{evaluate_cycle, generate_seeded_three_leg_cycles, CycleConfig, CycleLegConfig, CycleOutcome, CycleScannerConfig, CycleScoreboard},
 seed_scheduler::{SeedScheduler, SeedStage},
 papertrade::PaperTradeScoreboard,
 papertrade_runner::{run_bounce_sequence, BounceTrigger},
 Book, FeeRate, VenueFee,
};
use axum::{extract::State, http::StatusCode, response::Html, routing::{get, post}, Json, Router};
use rust_decimal::Decimal;
use serde::Deserialize;
use std::{collections::{BTreeMap, BTreeSet}, path::PathBuf, sync::{Arc, atomic::{AtomicU64, Ordering}}, time::Duration};
use tokio::{io::{AsyncReadExt, AsyncSeekExt}, sync::Mutex};

#[derive(Clone)] struct PaperTradeShared {
 scoreboard: Arc<Mutex<PaperTradeScoreboard>>,
 active: Arc<Mutex<BTreeMap<String,String>>>,
 // A route may be bounce-tested once per Explorer scoring interval.
 triggered_this_interval: Arc<Mutex<BTreeSet<String>>>,
 root: PathBuf,
 scoreboard_path: PathBuf,
}
#[derive(Clone)] struct App { inner: Arc<Mutex<Runtime>>, papertrade: PaperTradeShared }
static NEXT_PAPERTRADE_OPPORTUNITY_ID: AtomicU64 = AtomicU64::new(1);
struct Runtime {
    explorer: Explorer, venues: BTreeSet<String>, pairs: BTreeSet<PairKey>, coins: BTreeSet<String>, available_coins: BTreeMap<String,String>,
    interval_ms: i64, poll_interval_ms: u64, cutoff: Decimal, max_book_age_ms: i64, scoreboard_path: PathBuf, opportunities_path: PathBuf, available_venues: BTreeSet<String>,
    available_pairs: BTreeSet<PairKey>, pair_labels: BTreeMap<PairKey,PairKey>, catalogue_markets: BTreeMap<(PairKey,String),DiscoveredMarket>, assets: AssetRegistry, latest_books: BTreeMap<(PairKey,String), MarketObservation>, discovered_markets: BTreeMap<(PairKey,String),DiscoveredMarket>, database_path: PathBuf, discovery_started_ms: Option<i64>,
    last_book_by_venue: BTreeMap<String,i64>, feed_health: BTreeMap<String,serde_json::Value>, latest_gap: Option<GapView>, path: PathBuf, health_path: PathBuf, network_path: PathBuf, partial: Vec<u8>,
    three_way_config: CycleScannerConfig, three_way_fees: FeeRegistry, three_way_books: BTreeMap<(String,String),Book>,
    three_way_scoreboard: CycleScoreboard, three_way_latest: Vec<CycleOutcome>, three_way_scoreboard_path: PathBuf, last_three_way_scan_ms: i64,
    seed_scheduler: SeedScheduler, seed_status: String,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)] struct DiscoveredMarket { pair: PairKey, venue: String, native_market: arb14_exchange_sweep::engine::explorer::NativeMarket, first_seen_ms: i64 }
#[derive(Clone, serde::Serialize)] struct GapView { pair:String, pair_key:PairKey, buy_venue:String, sell_venue:String, bid:Decimal, ask:Decimal, gap_pct:Decimal, received_at_ms:i64, buy_market:arb14_exchange_sweep::engine::explorer::NativeMarket, sell_market:arb14_exchange_sweep::engine::explorer::NativeMarket }
#[derive(Clone, Deserialize, serde::Serialize)] struct Config { interval_ms:i64, minimum_gap_pct:Decimal, max_book_age_ms:i64, venues:Vec<String>, coins:Vec<String> }
#[derive(Deserialize)] struct PollingConfig { interval_ms:u64 }
#[derive(Deserialize)] struct MaxBookAgeConfig { max_book_age_ms:i64 }
#[derive(Deserialize)] struct CycleStepsConfig { step_lengths:Vec<usize> }

fn canonical_venue_id(venue:&str)->String{
 let id=venue.trim().to_ascii_lowercase();
 match id.as_str(){
  "btc markets"|"btc-markets"|"btc_markets"=>"btcmarkets".to_string(),
  "gate.io"|"gate_io"=>"gate".to_string(),
  _=>id,
 }
}
fn canonical_pair(assets:&AssetRegistry,venue:&str,base:&str,quote:&str)->(PairKey,PairKey,bool){
 let identity=|code:&str|assets.canonical_market_asset(venue,code)
  .unwrap_or_else(||format!("unverified:{}:{}",venue.to_ascii_lowercase(),code.to_ascii_uppercase()));
 let label=|code:&str|assets.canonical_label(venue,code).map(str::to_owned)
  .unwrap_or_else(||{
   let upper=code.to_ascii_uppercase();
   match (venue.to_ascii_lowercase().as_str(),upper.as_str()){
    ("kraken","ZUSD")=>"USD".into(),("kraken","ZEUR")=>"EUR".into(),
    ("kraken","ZAUD")=>"AUD".into(),("kraken","ZGBP")=>"GBP".into(),
    ("kraken","ZJPY")=>"JPY".into(),("kraken","ZCAD")=>"CAD".into(),
    ("kraken","ZCHF")=>"CHF".into(),
    _ if assets.is_fiat(venue,code)=>upper,
    _=>format!("{}@{}",upper,venue.to_ascii_lowercase()),
   }
  });
 let base_id=identity(base); let quote_id=identity(quote);
 let reversed=base_id>quote_id;
 let (first_id,second_id,first_label,second_label)=if reversed {
  (quote_id,base_id,label(quote),label(base))
 } else { (base_id,quote_id,label(base),label(quote)) };
 (PairKey::new(first_id,second_id),PairKey::new(first_label,second_label),reversed)
}
/// Select actual exchange-listed markets involving any selected target asset.
/// Quote assets are discovered from the catalogue; they do not need to be selected.
fn market_matches_targets(pair:&PairKey,coins:&BTreeSet<String>)->bool{coins.iter().any(|coin|pair.base.eq_ignore_ascii_case(coin)||pair.quote.eq_ignore_ascii_case(coin))}
fn selected_catalogue_markets(catalogue:&BTreeMap<(PairKey,String),DiscoveredMarket>,venues:&BTreeSet<String>,coins:&BTreeSet<String>)->BTreeMap<(PairKey,String),DiscoveredMarket>{
 catalogue.iter().filter(|((pair,venue),_)|venues.contains(venue)&&market_matches_targets(pair,coins)).map(|(key,row)|(key.clone(),row.clone())).collect()
}
fn persist_discovered_markets(path:&std::path::Path,rows:&BTreeMap<(PairKey,String),DiscoveredMarket>)->std::io::Result<()>{
 let bytes=serde_json::to_vec_pretty(&rows.values().collect::<Vec<_>>()).map_err(|error|std::io::Error::new(std::io::ErrorKind::Other,error))?;
 let tmp=path.with_extension("json.tmp");std::fs::write(&tmp,bytes)?;std::fs::rename(tmp,path)
}
fn display_pair(pair:&PairKey,labels:&BTreeMap<PairKey,PairKey>)->PairKey{
 labels.get(pair).cloned().unwrap_or_else(||PairKey::new(&pair.base,&pair.quote))
}
fn pair_text(pair:&PairKey)->String{format!("{}/{}",pair.base,pair.quote)}
fn display_score(score:PairScore,labels:&BTreeMap<PairKey,PairKey>)->PairScore{
 PairScore{pair:display_pair(&score.pair,labels),..score}
}
fn display_opportunity(row:PairOpportunity,labels:&BTreeMap<PairKey,PairKey>)->PairOpportunity{
 PairOpportunity{pair:display_pair(&row.pair,labels),..row}
}

const PAGE:&str=r#"<!doctype html><html><head><meta name="viewport" content="width=device-width,initial-scale=1"><title>Explorer</title><style>
body{font:15px system-ui;background:#101820;color:#edf2f7;margin:0}main{max-width:1100px;margin:auto;padding:20px}.panel{background:#1b2935;padding:16px;border-radius:9px;margin:14px 0}.grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(210px,1fr));gap:14px}input,select{box-sizing:border-box;width:100%;padding:8px;background:#101820;color:white;border:1px solid #536575;border-radius:5px}select[multiple]{height:190px}button{padding:10px 20px;border:0;border-radius:5px;margin:8px 8px 8px 0;font-weight:bold}.go{background:#36b37e}.halt{background:#d65b5b;color:white}.apply{background:#477fbd;color:white}table{width:100%;border-collapse:collapse}td,th{text-align:left;padding:8px;border-bottom:1px solid #344554}.muted{color:#aab7c4}.up{color:#54d69b}.down{color:#ff9b9b}</style></head><body><main><h1>Arbitrage Explorer</h1><p class="muted">Cross-exchange best bid / best ask screening. No orders are placed.</p>
<section class="panel"><b>Status: <span id="status">STOPPED</span></b><br><button class="go" onclick="startExplorer()">Start</button><button class="halt" onclick="act('/api/stop')">Stop</button><button class="apply" onclick="clearScoreboard()">Clear scoreboard</button>
<div class="grid"><div>Scoreboard interval seconds<input id="interval" type="number" min="1" value="60"></div><div>Minimum gap (%)<input id="cutoff" type="number" min="0" step="0.001" value="0.20"></div><div>Maximum book age (seconds)<input id="max-age" type="number" min="0.1" max="300" step="0.1" value="20.0"><button class="apply" onclick="saveMaxAge()">Apply age immediately</button><small class="muted">Live setting: 0.1–300 seconds. Applies to incoming books, comparisons and LIVE/STALE status.</small></div><div>Exchanges<select id="venues" multiple></select></div><div>Target assets (maximum 7)<select id="coins" multiple></select></div><div>REST pair polling interval (seconds)<input id="poll-interval" type="number" min="0.1" max="1.5" step="0.1" value="1.0"><small class="muted">Live adjustment: 0.1–1.5 seconds; each exchange remains sequential.</small></div></div><button class="apply" onclick="save()">Save and apply Explorer settings</button><button class="apply" onclick="savePolling()">Apply polling interval</button><span id="msg" class="muted"></span></section>
<section class="panel"><h2>Interval progress</h2><div id="progress-label" class="muted">Stopped</div><div style="height:10px;background:#101820;border-radius:5px;overflow:hidden"><div id="progress" style="height:10px;width:0%;background:#36b37e"></div></div></section><section class="panel"><h2>Exchange polling diagnostics</h2><div id="network" class="muted">Existing ping monitor: waiting for sample.</div><div id="feeds" class="muted">Waiting for market data.</div><p class="muted">REST request latency, success/failure counts, rate-limit/ban responses, actual poll interval and order-book age. WebSocket venues show feed message counts and book age; REST request metrics apply to REST-polled venues.</p></section><section class="panel"><h2>Explorer pair database</h2><div id="database" class="muted">Waiting for discovery.</div></section><section class="panel"><h2>Latest qualifying opportunity</h2><div id="latest" class="muted">Waiting for market data.</div></section><section class="panel"><h2>Route scanner controls</h2><label for="cycle-steps">Additional route lengths (2-leg always included; maximum 3 legs)</label> <select id="cycle-steps" onchange="saveCycleSteps()"><option value="2">2</option><option value="3">3</option><option value="2,3" selected>2 and 3</option></select><span id="cycle-steps-status" class="muted">Applied cycle lengths</span><h2>Unified multi-leg route scanner</h2><div id="three-way-status" class="muted">Waiting for live books and verified fee schedules.</div><div style="overflow:auto"><table><thead><tr><th>Route</th><th>Net return</th><th>Top size</th><th>Inventory required</th></tr></thead><tbody id="three-way-results"></tbody></table></div></section><section class="panel"><h2>Qualifying opportunities awarded</h2><div id="opportunities" class="muted">No completed intervals yet.</div></section><section class="panel"><h2>Cumulative scoreboard</h2><div style="overflow:auto"><table><thead><tr><th>Pair</th><th>Exchange combination</th><th>Positive score</th><th>Negative score</th><th>Positive intervals</th><th>Negative intervals</th><th>Latest positive spread</th><th>Latest reverse spread</th></tr></thead><tbody id="scores"></tbody></table></div></section><section class="panel"><h2>PaperTrade bounce scoreboard</h2><p class="muted">Each detected opportunity triggers two fresh CCXT order-book requests per exchange leg. Bounce 2 is requested immediately after Bounce 1 completes. Scores are shown separately, with average detection-to-response times.</p><div style="overflow:auto"><table><thead><tr><th>Pair</th><th>Exchange</th><th>Bounce 1</th><th>Bounce 2</th><th>Bounce 1 avg gap</th><th>Bounce 2 avg gap</th><th>Trend</th><th>Bounce 1 response</th><th>Bounce 2 response</th><th>Readings</th></tr></thead><tbody id="papertrade-scores"></tbody></table></div><p id="papertrade-attempts" class="muted">Bounce request attempts: waiting for data.</p></section><p class="muted">Select 2–7 verified target assets and one or more exchanges. Start discovers actual live markets involving the selected assets and builds an Explorer-only pair database. Quote currencies are discovered automatically. Opportunity scanning uses that database. Clear scoreboard also clears the pair database and restarts discovery; the master catalogue and asset registry are untouched.</p></main>
<script>
let init=false, intervalDirty=false, cutoffDirty=false, maxAgeDirty=false, pollIntervalDirty=false;
document.getElementById('poll-interval').addEventListener('input',()=>pollIntervalDirty=true);
document.getElementById('interval').addEventListener('input',()=>intervalDirty=true);
document.getElementById('cutoff').addEventListener('input',()=>cutoffDirty=true);document.getElementById('max-age').addEventListener('input',()=>maxAgeDirty=true);
function fill(id,items,chosen){let e=document.getElementById(id);if(e===document.activeElement&&e.options.length>0)return;let existing=Array.from(e.options).map(x=>x.value);let incoming=Array.from(items);let keys=incoming.map(v=>typeof v==='string'?v:v.id);if(existing.length===keys.length&&existing.every((v,i)=>v===keys[i]))return;let old=Array.from(e.selectedOptions).map(x=>x.value);e.replaceChildren();incoming.forEach((v,i)=>{let o=document.createElement('option');o.value=keys[i];o.textContent=typeof v==='string'?v:v.label;o.selected=chosen.includes(o.value)||(!init&&old.includes(o.value));e.appendChild(o)})}
async function refresh(){try{let s=await(await fetch('/api/state')).json();let st=document.getElementById('status');st.textContent=s.discovering?'DISCOVERING':(s.running?'RUNNING':'STOPPED');st.style.color=s.discovering?'#e6b85c':(s.running?'#54d69b':'#ff9b9b');if(!intervalDirty&&document.activeElement!==document.getElementById('interval'))document.getElementById('interval').value=s.interval_ms/1000;if(!cutoffDirty&&document.activeElement!==document.getElementById('cutoff'))document.getElementById('cutoff').value=s.minimum_gap_pct;if(!maxAgeDirty&&document.activeElement!==document.getElementById('max-age'))document.getElementById('max-age').value=s.max_book_age_ms/1000;if(!pollIntervalDirty&&document.activeElement!==document.getElementById('poll-interval'))document.getElementById('poll-interval').value=(s.poll_interval_ms||1000)/1000;fill('venues',s.available_venues,s.selected_venues);fill('coins',s.available_coins,s.selected_coins);init=true;document.getElementById('progress-label').textContent=s.discovering?('Discovery '+Math.floor(s.interval_elapsed_ms/1000)+'s / '+Math.floor(s.interval_ms/1000)+'s'):s.running?('Interval '+Math.floor(s.interval_elapsed_ms/1000)+'s / '+Math.floor(s.interval_ms/1000)+'s'):'Stopped';document.getElementById('progress').style.width=s.interval_progress_pct+'%';document.getElementById('network').textContent=s.network?(s.network.state+' · '+s.network.target+' · RTT '+(s.network.last_rtt_ms==null?'—':s.network.last_rtt_ms.toFixed(1)+'ms')+' · avg '+(s.network.average_rtt_ms==null?'—':s.network.average_rtt_ms.toFixed(1)+'ms')+' · jitter '+(s.network.jitter_ms==null?'—':s.network.jitter_ms.toFixed(1)+'ms')+' · loss '+(s.network.packet_loss_pct==null?'—':s.network.packet_loss_pct.toFixed(1)+'%')):'Existing ping monitor data unavailable';document.getElementById('feeds').textContent=s.feed_health.length?s.feed_health.map(x=>x.venue+': '+(x.healthy?'LIVE':'STALE')+' | book '+(x.last_book_age_ms===null?'none':(x.last_book_age_ms/1000).toFixed(2)+'s')+' | REST '+x.rest_poll_successes+'/'+x.rest_poll_requests+' ok, '+x.rest_poll_failures+' failed, 429 '+x.rest_rate_limited+', 418 '+x.rest_ban_responses+' | request '+(x.last_request_latency_ms==null?'—':x.last_request_latency_ms+'ms')+' avg '+(x.mean_request_latency_ms==null?'—':Math.round(x.mean_request_latency_ms)+'ms')+' | configured schedule interval '+(x.last_poll_interval_ms==null?'—':x.last_poll_interval_ms+'ms')+' | actual request-start gap '+(x.actual_request_gap_ms==null?'warming up':x.actual_request_gap_ms+'ms')+' | achieved '+(x.rest_requests_per_second==null?'—':x.rest_requests_per_second.toFixed(2)+'/s')+' | '+(x.last_poll_market||'')+' | interval history '+Object.entries(x.polling_by_interval||{}).map(([ms,v])=>ms+'ms '+v.successes+'/'+v.requests+' ok, avg '+(v.requests?Math.round(v.latency_total_ms/v.requests):0)+'ms, 429 '+v.rate_limited+', 418 '+v.ban_responses).join('; ')+' | faults '+x.faults+(x.last_poll_error?' ['+x.last_poll_error+']':'')+(x.last_fault?' · '+x.last_fault:'')).join('\\n'):'No collector health records available';document.getElementById('database').textContent=(s.discovered_market_count||0)+' exchange markets discovered across '+(s.selected_pair_count||0)+' canonical pairs'+(s.discovering?' · building database':' · database ready')+(s.discovered_markets&&s.discovered_markets.length?'\n'+s.discovered_markets.map(m=>m.pair.base+'/'+m.pair.quote+' · '+m.venue+' · '+m.native_market.symbol+(m.native_market.reversed?' [REVERSED]':' [NORMAL]')).join('\n'):'');document.getElementById('latest').textContent=s.latest_gap?(s.latest_gap.pair+': buy '+s.latest_gap.buy_venue+' '+s.latest_gap.buy_market.symbol+(s.latest_gap.buy_market.reversed?' [REVERSED]':' [NORMAL]')+' @ '+s.latest_gap.ask+', sell '+s.latest_gap.sell_venue+' '+s.latest_gap.sell_market.symbol+(s.latest_gap.sell_market.reversed?' [REVERSED]':' [NORMAL]')+' @ '+s.latest_gap.bid+', gap '+s.latest_gap.gap_pct+'%'):('No current qualifying gap | selected live books '+s.selected_pair_book_count+' | selected pairs with at least two fresh venues '+s.selected_pairs_with_multiple_venues+'/'+s.selected_pair_count);const tw=s.three_way_outcomes||[];const stepSelect=document.getElementById('cycle-steps');if(stepSelect&&s.three_way_step_lengths){const profile=s.three_way_step_lengths.join(',');if([...stepSelect.options].some(o=>o.value===profile))stepSelect.value=profile;}document.getElementById('three-way-status').textContent=(s.three_way_status||'')+' · '+(s.three_way_book_count||0)+' fresh full-depth books · '+(s.three_way_fee_venues||[]).length+' venue fee schedules loaded'+(tw.some(o=>o.evaluation_valid)?' · '+tw.filter(o=>o.evaluation_valid).length+' evaluable cycles':(tw.length?' · '+tw.length+' candidate routes; fee data currently prevents evaluation':' · no candidate routes in current live books'))+' · Seed workflow: '+(s.seed_scanner_status||'waiting')+' · queued '+(s.seed_queue_pending||0)+' · retired '+(s.seed_retired_this_cycle||0)+' · qualified '+(s.seed_qualified_this_cycle||0);const twBody=document.getElementById('three-way-results');twBody.replaceChildren();for(const o of tw){const tr=document.createElement('tr');const inv=(o.inventory_requirements||[]).map(x=>x.venue+' '+x.amount+' '+x.asset).join(' | ');for(const v of [o.cycle_id,o.evaluation_valid?((o.excess_pct>=0?'+':'')+Number(o.excess_pct).toFixed(5)+'%'+(o.profitable?' PROFITABLE':' not above threshold')):('UNAVAILABLE — '+(o.unavailable_reason||'required fee data or market unavailable')),o.evaluation_valid?String(o.max_start_amount_at_top):'—',inv||'—']){const td=document.createElement('td');td.textContent=v;tr.appendChild(td)}twBody.appendChild(tr)}if(!tw.length){const tr=document.createElement('tr'),td=document.createElement('td');td.colSpan=4;td.textContent='No candidate cycles for the selected step lengths and current live books.';tr.appendChild(td);twBody.appendChild(tr)}document.getElementById('opportunities').textContent=s.awarded_opportunities.length?s.awarded_opportunities.map(o=>o.pair.base+'/'+o.pair.quote+' | buy '+o.buy_venue+' '+o.buy_market.symbol+(o.buy_market.reversed?' [REVERSED]':' [NORMAL]')+' @ '+o.ask+' | sell '+o.sell_venue+' '+o.sell_market.symbol+(o.sell_market.reversed?' [REVERSED]':' [NORMAL]')+' @ '+o.bid+' | gap '+o.gap_pct+'% | awarded '+new Date(o.awarded_at_ms).toLocaleString()).join('\n'):'No completed intervals yet';const pa=s.papertrade_attempts||{total:0,failed:0,successful:0,last_failures:[]};document.getElementById('papertrade-attempts').textContent='Bounce leg attempts: '+pa.total+' total · '+pa.successful+' successful · '+pa.failed+' failed'+(pa.last_failures&&pa.last_failures.length?'\\nRecent failures: '+pa.last_failures.map(x=>x.venue+' '+x.pair.base+'/'+x.pair.quote+' '+x.stage+': '+x.error).join(' | '):'');document.getElementById('scores').replaceChildren();document.getElementById('papertrade-scores').replaceChildren();if(s.papertrade_scoreboard&&s.papertrade_scoreboard.length){for(const x of s.papertrade_scoreboard){const tr=document.createElement('tr');const avg1=Number(x.bounce1_average_gap_pct||0);const avg2=Number(x.bounce2_average_gap_pct||0);const change=Math.abs(avg2)-Math.abs(avg1);const flipped=avg1!==0&&avg2!==0&&Math.sign(avg1)!==Math.sign(avg2);const trend=flipped||change< -1e-9?'Closing':(change>1e-9?'Improving':'Holding');const fmt=v=>(v>0?'+':'')+v.toFixed(4)+'%';for(const v of [x.pair.base+'/'+x.pair.quote,x.venue,String(x.bounce1_points),String(x.bounce2_points),fmt(avg1),fmt(avg2),trend,x.bounce1_average_ms+'ms',x.bounce2_average_ms+'ms',x.bounce1_readings+'/'+x.bounce2_readings]){const td=document.createElement('td');td.textContent=v;tr.appendChild(td)}document.getElementById('papertrade-scores').appendChild(tr)}}else{const tr=document.createElement('tr'),td=document.createElement('td');td.colSpan=10;td.textContent='No PaperTrade bounce results yet';tr.appendChild(td);document.getElementById('papertrade-scores').appendChild(tr)}if(s.scoreboard.length){for(const x of s.scoreboard){const tr=document.createElement('tr');const combo=x.exchange_a&&x.exchange_b?(x.exchange_a+' ↔ '+x.exchange_b):(x.venue+' (legacy venue-only score)');const fmt=v=>Number(v||0).toFixed(3);for(const v of [x.pair.base+'/'+x.pair.quote,combo,x.exchange_a?'+'+fmt(x.positive_score):String(x.positive_points),x.exchange_a?'-'+fmt(x.negative_score):String(x.negative_points),String(x.positive_awards),String(x.negative_awards),x.latest_positive_gap_pct==null?'—':'+'+fmt(x.latest_positive_gap_pct)+'%',x.latest_negative_gap_pct==null?'—':'+'+fmt(x.latest_negative_gap_pct)+'%']){const td=document.createElement('td');td.textContent=v;tr.appendChild(td)}document.getElementById('scores').appendChild(tr)}}else{const tr=document.createElement('tr'),td=document.createElement('td');td.colSpan=8;td.textContent='No scores yet';tr.appendChild(td);document.getElementById('scores').appendChild(tr)}}catch(e){document.getElementById('msg').textContent='API unavailable: '+e}}
async function act(url){let r=await fetch(url,{method:'POST'});document.getElementById('msg').textContent=r.ok?'Updated':'Request failed';refresh()}
async function clearScoreboard(){if(!confirm('Clear scores, awarded opportunities and the Explorer pair database? Discovery will restart. This cannot be undone.'))return;let r=await fetch('/api/scoreboard/clear',{method:'POST'});document.getElementById('msg').textContent=r.ok?'Scoreboard cleared':'Could not clear scoreboard';refresh()}
async function save(){const venues=Array.from(document.getElementById('venues').selectedOptions).map(x=>x.value);const coins=Array.from(document.getElementById('coins').selectedOptions).map(x=>x.value);if(!venues.length){document.getElementById('msg').textContent='Select at least one exchange';return false}if(coins.length<2||coins.length>7){document.getElementById('msg').textContent='Select between two and seven target assets';return false}const interval=Number(document.getElementById('interval').value),cutoff=Number(document.getElementById('cutoff').value),age=Number(document.getElementById('max-age').value);if(!Number.isFinite(interval)||interval<1||!Number.isFinite(cutoff)||cutoff<0||!Number.isFinite(age)||age<0.1||age>300){document.getElementById('msg').textContent='Check interval, gap and book-age values';return false}let body={interval_ms:Math.round(interval*1000),minimum_gap_pct:String(cutoff),max_book_age_ms:Math.round(age*1000),venues,coins};let r=await fetch('/api/config',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify(body)});if(r.ok){intervalDirty=false;cutoffDirty=false;maxAgeDirty=false;document.getElementById('msg').textContent='Settings saved. Start Explorer to discover listed markets.';return true}else{document.getElementById('msg').textContent=r.status===409?'Stop Explorer before applying changes':'Could not save Explorer settings (HTTP '+r.status+')';return false}}
async function startExplorer(){if(document.getElementById('status').textContent!=='STOPPED'){document.getElementById('msg').textContent='Explorer is already active';return}if(!await save())return;const r=await fetch('/api/start',{method:'POST'});document.getElementById('msg').textContent=r.ok?'Explorer started with saved settings':'Could not start Explorer';refresh()}
async function saveMaxAge(){const ms=Math.round(Number(document.getElementById('max-age').value)*1000);if(!Number.isFinite(ms)||ms<100||ms>300000){document.getElementById('msg').textContent='Maximum book age must be 0.1–300 seconds';return}const r=await fetch('/api/config/max-book-age',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({max_book_age_ms:ms})});if(r.ok){maxAgeDirty=false;document.getElementById('msg').textContent='Maximum book age applied and saved immediately';refresh()}else{document.getElementById('msg').textContent='Could not apply maximum book age (HTTP '+r.status+')'}}
async function saveCycleSteps(){const value=document.getElementById('cycle-steps').value;const step_lengths=value.split(',').map(Number);const r=await fetch('/api/cycle-steps',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({step_lengths})});document.getElementById('cycle-steps-status').textContent=r.ok?'Cycle lengths applied and saved':'Could not save cycle lengths';if(r.ok)refresh()}
async function savePolling(){const ms=Math.round(Number(document.getElementById('poll-interval').value)*1000);if(ms<100||ms>1500||ms%100!==0){document.getElementById('msg').textContent='Polling interval must be 0.1–1.5 seconds in 0.1-second steps';return}const r=await fetch('/api/polling/interval',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({interval_ms:ms})});if(r.ok){pollIntervalDirty=false;document.getElementById('msg').textContent='Polling interval updated; REST workers apply it on the next tick'}else{document.getElementById('msg').textContent='Could not update polling interval'}refresh()}
refresh();setInterval(refresh,1000);
</script></body></html>"#;

async fn index()->Html<&'static str>{Html(PAGE)}
async fn state(State(a):State<App>)->Json<serde_json::Value>{
 let r=a.inner.lock().await;
 let network=std::fs::read_to_string(&r.network_path).ok().and_then(|value|serde_json::from_str::<serde_json::Value>(&value).ok()).unwrap_or(serde_json::Value::Null);
 let now=chrono::Utc::now().timestamp_millis();
 let discovery_elapsed=r.discovery_started_ms.map(|started|now.saturating_sub(started).max(0));
 let elapsed=discovery_elapsed.or_else(||r.explorer.interval_started_ms().map(|started|now.saturating_sub(started).max(0))).unwrap_or(0);
 let progress=if r.discovery_started_ms.is_some()||r.explorer.is_running(){((elapsed as f64/r.interval_ms as f64)*100.0).clamp(0.0,100.0)}else{0.0};
 let feed_health:Vec<serde_json::Value>=r.feed_health.iter().map(|(venue,row)|{
   let last=row.get("last_book_ms").and_then(|v|v.as_i64());
   let age=last.map(|t|now.saturating_sub(t).max(0));
   serde_json::json!({"venue":venue,"last_book_age_ms":age,"healthy":age.is_some_and(|v|v<=r.max_book_age_ms),"faults":row.get("faults").and_then(|v|v.as_u64()).unwrap_or(0),"last_fault":row.get("last_fault").cloned().unwrap_or(serde_json::Value::Null),"snapshots":row.get("snapshots").and_then(|v|v.as_u64()).unwrap_or(0),"deltas":row.get("deltas").and_then(|v|v.as_u64()).unwrap_or(0),"rest_poll_requests":row.get("rest_poll_requests").and_then(|v|v.as_u64()).unwrap_or(0),"rest_poll_successes":row.get("rest_poll_successes").and_then(|v|v.as_u64()).unwrap_or(0),"rest_poll_failures":row.get("rest_poll_failures").and_then(|v|v.as_u64()).unwrap_or(0),"rest_rate_limited":row.get("rest_rate_limited").and_then(|v|v.as_u64()).unwrap_or(0),"rest_ban_responses":row.get("rest_ban_responses").and_then(|v|v.as_u64()).unwrap_or(0),"last_request_latency_ms":row.get("last_request_latency_ms").and_then(|v|v.as_u64()),"mean_request_latency_ms":row.get("mean_request_latency_ms").and_then(|v|v.as_f64()),"last_poll_interval_ms":row.get("last_poll_interval_ms").and_then(|v|v.as_u64()),"actual_request_gap_ms":row.get("actual_request_gap_ms").and_then(|v|v.as_u64()),"last_poll_market":row.get("last_poll_market").cloned().unwrap_or(serde_json::Value::Null),"last_poll_error":row.get("last_poll_error").cloned().unwrap_or(serde_json::Value::Null),"rest_requests_per_second":row.get("rest_requests_per_second").and_then(|v|v.as_f64()),"polling_by_interval":row.get("polling_by_interval").cloned().unwrap_or(serde_json::Value::Null),"seconds_since_heartbeat":row.get("seconds_since_heartbeat").cloned().unwrap_or(serde_json::Value::Null)})
 }).collect();
 let selected_pair_book_count = r.latest_books.values().filter(|o|
     r.pairs.contains(&o.pair) && r.venues.contains(&o.venue)
     && now.saturating_sub(o.received_at_ms) <= r.max_book_age_ms).count();
 let mut pair_venues = BTreeMap::<PairKey, BTreeSet<String>>::new();
 for o in r.latest_books.values() {
     if r.pairs.contains(&o.pair) && r.venues.contains(&o.venue)
         && now.saturating_sub(o.received_at_ms) <= r.max_book_age_ms {
         pair_venues.entry(o.pair.clone()).or_default().insert(o.venue.clone());
     }
 }
 let selected_pairs_with_multiple_venues = pair_venues.values().filter(|v| v.len() >= 2).count();
 let papertrade_attempts = { let board=a.papertrade.scoreboard.lock().await; let attempts=board.attempts(); serde_json::json!({"total":attempts.len(),"failed":attempts.iter().filter(|attempt|!attempt.success).count(),"successful":attempts.iter().filter(|attempt|attempt.success).count(),"last_failures":attempts.iter().rev().filter(|attempt|!attempt.success).take(5).map(|attempt|serde_json::json!({"venue":attempt.venue,"pair":attempt.pair,"stage":attempt.stage,"error":attempt.error,"completed_at_ms":attempt.completed_at_ms})).collect::<Vec<_>>()})};
 Json(serde_json::json!({"running":r.discovery_started_ms.is_some()||r.explorer.is_running(),"discovering":r.discovery_started_ms.is_some(),"interval_ms":r.interval_ms,"poll_interval_ms":r.poll_interval_ms,"minimum_gap_pct":r.cutoff,"max_book_age_ms":r.max_book_age_ms,
 "interval_elapsed_ms":elapsed,"interval_progress_pct":progress,"network":network,"feed_health":feed_health,"selected_pair_count":r.pairs.len(),"discovered_market_count":r.discovered_markets.len(),"discovered_markets":r.discovered_markets.values().collect::<Vec<_>>(),"selected_pair_book_count":selected_pair_book_count,"selected_pairs_with_multiple_venues":selected_pairs_with_multiple_venues,
 "selected_venues":r.venues,"selected_coins":r.coins,"available_coins":r.available_coins.iter().map(|(id,label)|serde_json::json!({"id":id,"label":label})).collect::<Vec<_>>(),
 "available_venues":r.available_venues,"available_pairs":r.available_pairs.iter().map(|p|pair_text(&display_pair(p,&r.pair_labels))).collect::<BTreeSet<_>>(),"latest_gap":r.latest_gap,
 "awarded_opportunities":r.explorer.awarded_opportunities().iter().cloned().map(|row|display_opportunity(row,&r.pair_labels)).collect::<Vec<_>>(),
 "scoreboard":r.explorer.scoreboard().into_iter().map(|row|display_score(row,&r.pair_labels)).collect::<Vec<_>>(),
 "papertrade_scoreboard":a.papertrade.scoreboard.lock().await.rows().into_iter().map(|mut row|{row.pair=display_pair(&row.pair,&r.pair_labels);row}).collect::<Vec<_>>(),
 "three_way_status":if r.three_way_fees.configured_venue_names().is_empty(){"no_fee_schedules_loaded — config/fees.json has no venue or account schedules"}else{"scanning_verified_market_fees"},
 "seed_scanner_status":r.seed_status,"seed_queue_pending":r.seed_scheduler.pending_count(),"seed_retired_this_cycle":r.seed_scheduler.retired_count(),"seed_qualified_this_cycle":r.seed_scheduler.qualified_count(),
  "three_way_book_count":r.three_way_books.len(),"three_way_outcomes":r.three_way_latest,"three_way_step_lengths":r.three_way_config.step_lengths,
 "three_way_scoreboard":r.three_way_scoreboard.rows.values().cloned().collect::<Vec<_>>(),
 "three_way_fee_venues":r.three_way_fees.configured_venue_names(),
 "papertrade_attempts":papertrade_attempts}))
}
async fn set_max_book_age(State(a):State<App>,Json(c):Json<MaxBookAgeConfig>)->StatusCode{
 if !(100..=300_000).contains(&c.max_book_age_ms){return StatusCode::BAD_REQUEST}
 let mut r=a.inner.lock().await;
 let setup_dir=r.path.parent().unwrap_or(std::path::Path::new("data")).join("setup");
 let config_path=setup_dir.join("explorer_config.json");
 let persisted=Config{interval_ms:r.interval_ms,minimum_gap_pct:r.cutoff,max_book_age_ms:c.max_book_age_ms,venues:r.venues.iter().cloned().collect(),coins:r.coins.iter().cloned().collect()};
 let tmp=config_path.with_extension("json.tmp");
 let saved=std::fs::create_dir_all(&setup_dir)
  .and_then(|_|serde_json::to_vec_pretty(&persisted).map_err(|error|std::io::Error::new(std::io::ErrorKind::Other,error)))
  .and_then(|bytes|std::fs::write(&tmp,bytes))
  .and_then(|_|std::fs::rename(&tmp,&config_path));
 if let Err(error)=saved{eprintln!("Could not save live Explorer maximum book age: {error}");let _=std::fs::remove_file(&tmp);return StatusCode::INTERNAL_SERVER_ERROR}
 r.max_book_age_ms=c.max_book_age_ms;
 r.three_way_config.max_book_age_ms=c.max_book_age_ms;
 r.explorer.set_max_book_age_ms(c.max_book_age_ms);
 let now=chrono::Utc::now().timestamp_millis();
 r.latest_books.retain(|_,o|now.saturating_sub(o.received_at_ms)<=c.max_book_age_ms);
 r.latest_gap=None;
 let pairs:Vec<PairKey>=r.pairs.iter().cloned().collect();
 for pair in pairs{refresh_gap(&mut r,&pair,now);}
 StatusCode::NO_CONTENT
}
async fn set_cycle_steps(State(a):State<App>,Json(c):Json<CycleStepsConfig>)->StatusCode{
 let allowed:BTreeSet<usize>=[2usize,3].into_iter().collect();
 let selected:BTreeSet<usize>=c.step_lengths.iter().copied().collect();
 if selected.is_empty() || selected.len()!=c.step_lengths.len() || !selected.is_subset(&allowed){return StatusCode::BAD_REQUEST;}
 let mut r=a.inner.lock().await;
 let mut updated=r.three_way_config.clone();
 updated.step_lengths=c.step_lengths;
 if let Err(error)=updated.validate(){eprintln!("Invalid cycle step selection: {error}");return StatusCode::BAD_REQUEST;}
 let path=PathBuf::from("config/three_way_cycles.json");
 let tmp=path.with_extension("json.tmp");
 let saved=std::fs::create_dir_all(path.parent().unwrap_or(std::path::Path::new(".")))
  .and_then(|_|serde_json::to_vec_pretty(&updated).map_err(|e|std::io::Error::new(std::io::ErrorKind::Other,e)))
  .and_then(|bytes|std::fs::write(&tmp,bytes))
  .and_then(|_|std::fs::rename(&tmp,&path));
 if let Err(error)=saved{eprintln!("Could not save cycle step selection: {error}");let _=std::fs::remove_file(&tmp);return StatusCode::INTERNAL_SERVER_ERROR;}
 r.three_way_config=updated;
 r.three_way_latest.clear();
 StatusCode::NO_CONTENT
}
async fn set_polling_interval(State(a):State<App>,Json(c):Json<PollingConfig>)->StatusCode{
 if !(100..=1_500).contains(&c.interval_ms) || c.interval_ms % 100 != 0 {return StatusCode::BAD_REQUEST}
 let mut r=a.inner.lock().await;
 let setup_dir=r.path.parent().unwrap_or(std::path::Path::new("data")).join("setup");
 if let Err(error)=std::fs::create_dir_all(&setup_dir).and_then(|_|std::fs::write(setup_dir.join("explorer_poll_interval_ms.json"),c.interval_ms.to_string())){
  eprintln!("Could not save Explorer polling interval: {error}");
  return StatusCode::INTERNAL_SERVER_ERROR;
 }
 r.poll_interval_ms=c.interval_ms;
 StatusCode::NO_CONTENT
}
async fn start(State(a):State<App>)->StatusCode{let mut r=a.inner.lock().await;r.explorer.stop();r.latest_books.clear();r.three_way_books.clear();r.three_way_latest.clear();r.latest_gap=None;r.discovered_markets=selected_catalogue_markets(&r.catalogue_markets,&r.venues,&r.coins);r.pairs=r.discovered_markets.values().map(|row|row.pair.clone()).collect();if let Err(error)=persist_discovered_markets(&r.database_path,&r.discovered_markets){eprintln!("Could not initialise Explorer pair database: {error}");return StatusCode::INTERNAL_SERVER_ERROR;}r.discovery_started_ms=Some(chrono::Utc::now().timestamp_millis());drop(r);a.papertrade.active.lock().await.clear();a.papertrade.triggered_this_interval.lock().await.clear();StatusCode::NO_CONTENT}
async fn stop(State(a):State<App>)->StatusCode{let mut r=a.inner.lock().await;r.discovery_started_ms=None;r.explorer.stop();r.latest_books.clear();r.three_way_books.clear();r.three_way_latest.clear();r.latest_gap=None;drop(r);a.papertrade.active.lock().await.clear();a.papertrade.triggered_this_interval.lock().await.clear();StatusCode::NO_CONTENT}
async fn clear_scoreboard(State(a):State<App>)->StatusCode{
 let mut r=a.inner.lock().await;
 let tmp=r.scoreboard_path.with_extension("json.tmp");
 let opportunities_tmp=r.opportunities_path.with_extension("json.tmp");
 let cleared=std::fs::write(&tmp,b"[]\n").and_then(|_|std::fs::write(&opportunities_tmp,b"[]\n"))
  .and_then(|_|std::fs::rename(&tmp,&r.scoreboard_path)).and_then(|_|std::fs::rename(&opportunities_tmp,&r.opportunities_path));
 if let Err(error)=cleared{eprintln!("Could not clear Explorer scoreboard: {error}");let _=std::fs::remove_file(&tmp);let _=std::fs::remove_file(&opportunities_tmp);return StatusCode::INTERNAL_SERVER_ERROR;}
 let mut papertrade=a.papertrade.scoreboard.lock().await;
 papertrade.clear();
 let papertrade_tmp=a.papertrade.scoreboard_path.with_extension("json.tmp");
 let papertrade_saved=serde_json::to_vec_pretty(&*papertrade).ok().map(|bytes|std::fs::write(&papertrade_tmp,bytes).and_then(|_|std::fs::rename(&papertrade_tmp,&a.papertrade.scoreboard_path)).is_ok()).unwrap_or(false);
 drop(papertrade);
 a.papertrade.active.lock().await.clear();
 a.papertrade.triggered_this_interval.lock().await.clear();
 if !papertrade_saved{eprintln!("Could not clear PaperTrade scoreboard");return StatusCode::INTERNAL_SERVER_ERROR;}
 let was_active=r.discovery_started_ms.is_some()||r.explorer.is_running();r.explorer.stop();r.explorer.clear_scoreboard();r.latest_books.clear();r.three_way_books.clear();r.three_way_latest.clear();r.three_way_scoreboard=CycleScoreboard::default();let _=r.three_way_scoreboard.save_atomic(&r.three_way_scoreboard_path);r.latest_gap=None;r.discovered_markets=if was_active{selected_catalogue_markets(&r.catalogue_markets,&r.venues,&r.coins)}else{BTreeMap::new()};r.pairs=r.discovered_markets.values().map(|row|row.pair.clone()).collect();r.discovery_started_ms=if was_active{Some(chrono::Utc::now().timestamp_millis())}else{None};
 if let Err(error)=persist_discovered_markets(&r.database_path,&r.discovered_markets){eprintln!("Could not reset Explorer pair database: {error}");return StatusCode::INTERNAL_SERVER_ERROR;}
 StatusCode::NO_CONTENT
}
async fn config(State(a):State<App>,Json(c):Json<Config>)->StatusCode{
 if c.interval_ms<1000||c.minimum_gap_pct<Decimal::ZERO||!(100..=300_000).contains(&c.max_book_age_ms){return StatusCode::BAD_REQUEST}
 let mut r=a.inner.lock().await;if r.explorer.is_running()||r.discovery_started_ms.is_some(){return StatusCode::CONFLICT}
 let venues:BTreeSet<String>=c.venues.iter().map(|v|canonical_venue_id(v)).collect();
 let coins:BTreeSet<String>=c.coins.into_iter().collect();
 if venues.is_empty() || coins.len()<2 || coins.len()>7 || coins.iter().any(|coin|!r.available_coins.contains_key(coin)) || venues.iter().any(|venue|!r.available_venues.contains(venue)){eprintln!("Explorer config rejected: venues={}, assets={}, invalid_assets={:?}, invalid_venues={:?}",venues.len(),coins.len(),coins.iter().filter(|coin|!r.available_coins.contains_key(*coin)).collect::<Vec<_>>(),venues.iter().filter(|venue|!r.available_venues.contains(*venue)).collect::<Vec<_>>());return StatusCode::BAD_REQUEST}
 let coin_list:Vec<String>=coins.iter().cloned().collect();
 // Discover pair membership from live books; the static catalogue is only the selector source.
 let pairs=BTreeSet::new(); // Live discovery populates this after Explorer starts.
 let setup_dir=r.path.parent().unwrap_or(std::path::Path::new("data")).join("setup");
 let config_path=setup_dir.join("explorer_config.json");
 let selected_path=setup_dir.join("explorer_selected_coins.json");
 let persisted=Config{interval_ms:c.interval_ms,minimum_gap_pct:c.minimum_gap_pct,max_book_age_ms:c.max_book_age_ms,venues:venues.iter().cloned().collect(),coins:coin_list.clone()};
 let config_tmp=config_path.with_extension("json.tmp");
 let coins_tmp=selected_path.with_extension("json.tmp");
 let saved=std::fs::create_dir_all(&setup_dir)
  .and_then(|_|std::fs::write(&config_tmp,serde_json::to_vec_pretty(&persisted).unwrap_or_default()))
  .and_then(|_|std::fs::write(&coins_tmp,serde_json::to_vec_pretty(&coin_list).unwrap_or_default()))
  .and_then(|_|std::fs::rename(&config_tmp,&config_path))
  .and_then(|_|std::fs::rename(&coins_tmp,&selected_path));
 if let Err(error)=saved {
  eprintln!("Could not persist Explorer configuration: {error}");
  let _=std::fs::remove_file(&config_tmp);let _=std::fs::remove_file(&coins_tmp);
  return StatusCode::INTERNAL_SERVER_ERROR;
 }
 let previous_scores=r.explorer.scoreboard();
 let previous_opportunities=r.explorer.awarded_opportunities().to_vec();
 r.interval_ms=c.interval_ms;r.cutoff=c.minimum_gap_pct;r.max_book_age_ms=c.max_book_age_ms;r.venues=venues.clone();r.coins=coins.clone();r.pairs=pairs.clone();r.latest_books.clear();r.latest_gap=None;r.discovered_markets.clear();r.discovery_started_ms=None;
 if let Err(error)=persist_discovered_markets(&r.database_path,&r.discovered_markets){eprintln!("Could not reset Explorer pair database for new settings: {error}");return StatusCode::INTERNAL_SERVER_ERROR;}
 let mut next=Explorer::new(ExplorerConfig{interval_ms:r.interval_ms,minimum_gap_pct:r.cutoff,venues,pairs});
 next.set_max_book_age_ms(r.max_book_age_ms);next.restore_scoreboard(previous_scores);next.restore_awarded_opportunities(previous_opportunities);r.explorer=next;StatusCode::NO_CONTENT
}
fn refresh_gap(r:&mut Runtime,pair:&PairKey,now:i64)->Option<GapView>{
 let max_book_age_ms=r.max_book_age_ms;
 r.latest_books.retain(|(p,_),o|p!=pair||now.saturating_sub(o.received_at_ms)<=max_book_age_ms);
 let rows:Vec<&MarketObservation>=r.latest_books.iter().filter_map(|((p,v),o)|if p==pair&&(r.venues.is_empty()||r.venues.contains(v))&&(r.pairs.is_empty()||r.pairs.contains(p)){Some(o)}else{None}).collect();
 let mut best:Option<(&MarketObservation,&MarketObservation,Decimal)>=None;
 for bid in &rows{for ask in &rows{if bid.venue==ask.venue||bid.bid<=ask.ask{continue}
 let Some(gap)=r.explorer.net_gap_pct(&ask.venue,&ask.native_market.symbol,&bid.venue,&bid.native_market.symbol,bid.bid,ask.ask)else{continue};
 if gap<=Decimal::ZERO{continue}
 if best.as_ref().map(|(_,_,g)|gap>*g).unwrap_or(true){best=Some((bid,ask,gap));}}}
 let candidate=best.filter(|(_,_,g)|*g>=r.cutoff).map(|(b,a,g)|{
  let shown=display_pair(pair,&r.pair_labels);
  GapView{pair:pair_text(&shown),pair_key:pair.clone(),buy_venue:a.venue.clone(),sell_venue:b.venue.clone(),bid:b.bid,ask:a.ask,gap_pct:g,received_at_ms:b.received_at_ms.max(a.received_at_ms),buy_market:a.native_market.clone(),sell_market:b.native_market.clone()}
 });
 if let Some(candidate)=candidate.as_ref(){
  if r.latest_gap.as_ref().map(|old|candidate.received_at_ms>=old.received_at_ms).unwrap_or(true){r.latest_gap=Some(candidate.clone());}
 }
 candidate
}
async fn queue_papertrade_bounce(
 app: App,
 gap: GapView,
 initial_received_at_ms: i64,
 minimum_gap_pct: Decimal,
) {
 let pair_key=format!("{}:{}",gap.pair_key.base,gap.pair_key.quote);
 let route_key=format!("{}>{}",gap.buy_venue,gap.sell_venue);
 let trigger_key=format!("{pair_key}:{route_key}");
 {
  let mut triggered=app.papertrade.triggered_this_interval.lock().await;
  if !triggered.insert(trigger_key){return;}
 }
 let mut active=app.papertrade.active.lock().await;
 if active.get(&pair_key)==Some(&route_key){return;}
 active.insert(pair_key.clone(),route_key.clone());
 drop(active);
 let opportunity_id=format!("pt-{}-{}",initial_received_at_ms,NEXT_PAPERTRADE_OPPORTUNITY_ID.fetch_add(1,Ordering::Relaxed));
 let trigger=BounceTrigger{
  opportunity_id,
  initial_received_at_ms,
  minimum_gap_pct,
  pair:gap.pair_key.clone(),
  buy_venue:gap.buy_venue,
  sell_venue:gap.sell_venue,
  buy_market:gap.buy_market,
  sell_market:gap.sell_market,
 };
 // Register both participating venues immediately. The pair must remain visible
 // even if either fresh bounce request fails or returns an invalid order book.
 let root=app.papertrade.root.clone();
 let scoreboard_path=app.papertrade.scoreboard_path.clone();
 let scoreboard=app.papertrade.scoreboard.clone();
 {
  let mut board=scoreboard.lock().await;
  board.register_pair(trigger.pair.clone(),trigger.buy_venue.clone());
  board.register_pair(trigger.pair.clone(),trigger.sell_venue.clone());
  match serde_json::to_vec_pretty(&*board) {
   Ok(bytes)=>{
    let tmp=scoreboard_path.with_extension("json.tmp");
    if let Err(error)=tokio::fs::write(&tmp,bytes).await {
     eprintln!("PaperTrade opportunity registration write failed: {error}");
    } else if let Err(error)=tokio::fs::rename(&tmp,&scoreboard_path).await {
     eprintln!("PaperTrade opportunity registration rename failed: {error}");
    }
   }
   Err(error)=>eprintln!("PaperTrade opportunity registration serialization failed: {error}"),
  }
 }
 let active=app.papertrade.active.clone();
 let active_pair_key=pair_key;
 let active_route_key=route_key;
 tokio::spawn(async move{
  run_bounce_sequence(root,scoreboard_path,scoreboard,trigger).await;
  // Release the route so a later qualifying observation can be tested again.
  // Do not erase a newer route that may have replaced this one meanwhile.
  let mut in_flight=active.lock().await;
  if in_flight.get(&active_pair_key)==Some(&active_route_key){
   in_flight.remove(&active_pair_key);
  }
 });
}

async fn consume_health(app:App)->Result<()>{
 // The collector rewrites status.jsonl as a rolling window. Re-read the small,
 // bounded health file rather than tailing one file descriptor: this also handles
 // Explorer starting before the collector creates the file and atomic file swaps.
 let path=app.inner.lock().await.health_path.clone();
 let mut tick=tokio::time::interval(Duration::from_millis(500));
 tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
 loop{
  tick.tick().await;
  match tokio::fs::read_to_string(&path).await{
   Ok(contents)=>{
    let mut latest=BTreeMap::<String,serde_json::Value>::new();
    for line in contents.lines(){
     if let Ok(row)=serde_json::from_str::<serde_json::Value>(line){
      if let Some(venue)=row.get("venue").and_then(|v|v.as_str()){
       latest.insert(venue.to_ascii_lowercase(),row);
      }
     }
    }
    if !latest.is_empty(){
     app.inner.lock().await.feed_health.extend(latest);
    }
   }
   Err(error) if error.kind()==std::io::ErrorKind::NotFound=>{
    // Collector may start after Explorer. Keep waiting for its health file.
   }
   Err(error)=>{
    eprintln!("Could not read Explorer feed-health file {}: {error}",path.display());
   }
  }
 }
}
async fn consume(app:App)->Result<()>{
 let path=app.inner.lock().await.path.clone();let mut f=tokio::fs::File::open(&path).await.with_context(||format!("open {}",path.display()))?;
 f.seek(std::io::SeekFrom::End(0)).await?;
 let generation_path=path.with_file_name("live_books.generation");
 let mut generation=tokio::fs::read_to_string(&generation_path).await.ok().and_then(|v|v.trim().parse::<u64>().ok()).unwrap_or(0);
 let mut tick=tokio::time::interval(Duration::from_millis(100));let mut buf=vec![0;262144];
 loop{tick.tick().await;let mut bounce_triggers:Vec<(GapView,i64,Decimal)>=Vec::new();let mut inactive_pairs:Vec<PairKey>=Vec::new();
 let current_generation=tokio::fs::read_to_string(&generation_path).await.ok().and_then(|v|v.trim().parse::<u64>().ok()).unwrap_or(generation);
 if current_generation!=generation{
  f.seek(std::io::SeekFrom::Start(0)).await?;
  let mut r=app.inner.lock().await;r.partial.clear();r.latest_books.clear();r.last_book_by_venue.clear();r.latest_gap=None;
  generation=current_generation;
 }
 let forced_reset=path.with_file_name("explorer_forced_reset");
 if forced_reset.exists(){
  f.seek(std::io::SeekFrom::Start(0)).await?;
  let mut r=app.inner.lock().await;r.partial.clear();r.latest_books.clear();r.last_book_by_venue.clear();r.latest_gap=None;
  if let Err(error)=std::fs::remove_file(&forced_reset){eprintln!("Could not clear Explorer forced-reset marker: {error}");}
 }
 let file_len=f.metadata().await?.len();let file_pos=f.seek(std::io::SeekFrom::Current(0)).await?;if file_len<file_pos{f.seek(std::io::SeekFrom::Start(0)).await?;let mut r=app.inner.lock().await;r.partial.clear();r.latest_books.clear();r.last_book_by_venue.clear();r.latest_gap=None;}let n=f.read(&mut buf).await?;if n>0{let mut r=app.inner.lock().await;r.partial.extend_from_slice(&buf[..n]);if r.partial.len()>2*1024*1024&&!r.partial.contains(&b'\n'){r.partial.clear();}while let Some(i)=r.partial.iter().position(|b|*b==b'\n'){let line:Vec<u8>=r.partial.drain(..=i).collect();if let Ok(b)=serde_json::from_slice::<Book>(&line){let now=chrono::Utc::now().timestamp_millis();if b.received_at_ms>now||now-b.received_at_ms>r.max_book_age_ms||b.bids.is_empty()||b.asks.is_empty(){continue}let native_venue=b.market.venue.to_ascii_lowercase();let venue=canonical_venue_id(&native_venue);let (pair,label,reversed)=canonical_pair(&r.assets,&native_venue,&b.market.base,&b.market.quote);r.pair_labels.insert(pair.clone(),label);r.available_venues.insert(venue.clone());r.available_pairs.insert(pair.clone());r.last_book_by_venue.insert(venue.clone(),b.received_at_ms);let selected=(r.discovery_started_ms.is_some()||r.explorer.is_running())&&r.venues.contains(&venue)&&market_matches_targets(&pair,&r.coins);if selected{let (bid,ask)=if reversed {(Decimal::ONE/b.asks[0].price,Decimal::ONE/b.bids[0].price)}else{(b.bids[0].price,b.asks[0].price)};let native_market=arb14_exchange_sweep::engine::explorer::NativeMarket{symbol:b.market.native_symbol.clone(),base:b.market.base.clone(),quote:b.market.quote.clone(),reversed};
let taker_rate=r.three_way_fees.resolve_taker_default_account(&venue,&b.market.native_symbol,now,None)
 .filter(|policy|policy.fee_currency.eq_ignore_ascii_case("output")&&policy.third_token.is_none()&&policy.minimum_fee.is_none()&&policy.rounding_increment.is_none())
 .map(|policy|policy.rate);
r.explorer.set_taker_fee_rate(&venue,&b.market.native_symbol,taker_rate);
let observation=MarketObservation{venue:venue.clone(),pair:pair.clone(),bid,ask,received_at_ms:b.received_at_ms,native_market:native_market.clone()};r.pairs.insert(pair.clone());let key=(pair.clone(),venue.clone());if !r.discovered_markets.contains_key(&key){r.discovered_markets.insert(key.clone(),DiscoveredMarket{pair:pair.clone(),venue:venue.clone(),native_market,first_seen_ms:b.received_at_ms});if let Err(error)=persist_discovered_markets(&r.database_path,&r.discovered_markets){eprintln!("Could not persist discovered Explorer market: {error}");}}// Keep the newest selected books throughout catalogue discovery as well as
// the scoring interval. Otherwise the warm-up window discovers market names
// but throws away every price, so the two-leg scanner starts with an empty book set.
r.latest_books.insert(key,observation.clone());
if r.explorer.is_running(){
 r.explorer.observe(observation);
 let mut cycle_book=b.clone();
 cycle_book.market.venue=venue.clone();
 cycle_book.market.base=r.assets.canonical_market_asset(&native_venue,&b.market.base)
  .unwrap_or_else(||format!("unverified:{}:{}",native_venue,b.market.base.to_ascii_uppercase()));
 cycle_book.market.quote=r.assets.canonical_market_asset(&native_venue,&b.market.quote)
  .unwrap_or_else(||format!("unverified:{}:{}",native_venue,b.market.quote.to_ascii_uppercase()));
 r.three_way_books.insert((venue.clone(),b.market.native_symbol.clone()),cycle_book);
 if now.saturating_sub(r.last_three_way_scan_ms)>=250 {
  r.last_three_way_scan_ms=now;
  let three_way_max_age_ms=r.three_way_config.max_book_age_ms;
  r.three_way_books.retain(|_,book|now.saturating_sub(book.received_at_ms)<=three_way_max_age_ms);
  let mut market_fees=BTreeMap::<String,VenueFee>::new();
  for book in r.three_way_books.values(){
   if let Some(policy)=r.three_way_fees.resolve_taker_default_account(&book.market.venue,&book.market.native_symbol,now,None){
    if policy.fee_currency.eq_ignore_ascii_case("output") && policy.third_token.is_none()
      && policy.minimum_fee.is_none() && policy.rounding_increment.is_none(){
     market_fees.insert(format!("{}|{}",book.market.venue.to_ascii_lowercase(),book.market.native_symbol),VenueFee{
      maker:None,taker:Some(FeeRate{rate:policy.rate,verified:policy.verified})
     });
    }
   }
  }
  let books:Vec<Book>=r.three_way_books.values().cloned().collect();
  let three_way_config=r.three_way_config.clone();
  // Do not run an unbounded all-market cycle sweep here. Route evaluation is
  // deliberately driven by one directional scoreboard seed at a time below.
  r.three_way_latest.clear();

  // Seed the route search from the directional opportunities awarded by the
  // pair scoreboard. Discovery continues independently above this scheduler.
  let scoreboard_awards=r.explorer.awarded_opportunities().to_vec();
  r.seed_scheduler.refresh_from_scoreboard(&scoreboard_awards,now);
  if r.seed_scheduler.active().is_none(){r.seed_scheduler.next_seed();}
  if let Some(seed)=r.seed_scheduler.active().cloned(){
   // Cycle books retain each venue's native base/quote orientation, but both
   // directed edges are available. Express the seed in canonical pair direction.
   let buy_sell_asset=seed.pair.quote.clone();
   let buy_buy_asset=seed.pair.base.clone();
   let sell_sell_asset=seed.pair.base.clone();
   let sell_buy_asset=seed.pair.quote.clone();
   let seed_books:Vec<Book>=books.iter().filter(|book|{
    let same_pair=(book.market.base==seed.pair.base&&book.market.quote==seed.pair.quote)||(book.market.base==seed.pair.quote&&book.market.quote==seed.pair.base);
    let buy_seed_market=book.market.venue.eq_ignore_ascii_case(&seed.buy_venue)&&book.market.native_symbol.eq_ignore_ascii_case(&seed.buy_market.symbol);
    let sell_seed_market=book.market.venue.eq_ignore_ascii_case(&seed.sell_venue)&&book.market.native_symbol.eq_ignore_ascii_case(&seed.sell_market.symbol);
    let is_seed_venue_pair=same_pair&&(book.market.venue.eq_ignore_ascii_case(&seed.buy_venue)||book.market.venue.eq_ignore_ascii_case(&seed.sell_venue));
    !is_seed_venue_pair||buy_seed_market||sell_seed_market
   }).cloned().collect();
   let mut seed_config=three_way_config.clone();
   seed_config.min_net_product=Decimal::ONE+(r.cutoff/Decimal::from(100));
   let two_leg=CycleConfig{name:format!("seed:{}:{}>{}:{}>{}",seed.pair.base,seed.buy_venue,buy_sell_asset,buy_buy_asset,seed.sell_venue),legs:vec![
    CycleLegConfig{venue:seed.buy_venue.clone(),sell_asset:buy_sell_asset.clone(),buy_asset:buy_buy_asset.clone(),min_order_usd:Decimal::ZERO},
    CycleLegConfig{venue:seed.sell_venue.clone(),sell_asset:sell_sell_asset.clone(),buy_asset:sell_buy_asset.clone(),min_order_usd:Decimal::ZERO}]};
   match seed.stage{
    SeedStage::TwoLeg|SeedStage::RetryTwoLeg=>{
     let outcome=evaluate_cycle(&two_leg,&seed_books,&market_fees,&BTreeMap::new(),&seed_config,now);
     let qualifies=outcome.evaluation_valid&&outcome.profitable&&outcome.tradeable_at_top;
     r.three_way_latest=vec![outcome.clone()];
     r.seed_status=format!("{} {}/{} {} → {}: {}",if seed.stage==SeedStage::TwoLeg{"2-leg"}else{"2-leg retry"},seed.pair.base,seed.pair.quote,seed.buy_venue,seed.sell_venue,if qualifies{"QUALIFIED"}else if outcome.evaluation_valid{"not profitable/tradeable"}else{"unavailable"});
     if seed.stage==SeedStage::TwoLeg{r.seed_scheduler.two_leg_result(qualifies);}else{r.seed_scheduler.retry_result(qualifies);}
    }
    SeedStage::ThreeLeg=>{
     let anchors=vec![
      (seed.buy_venue.clone(),seed.buy_market.symbol.clone()),
      (seed.sell_venue.clone(),seed.sell_market.symbol.clone()),
     ];
     let matching=generate_seeded_three_leg_cycles(&seed_books,&market_fees,&seed_config,now,500,&anchors);
     let outcomes:Vec<CycleOutcome>=matching.iter()
      .map(|candidate|evaluate_cycle(candidate,&seed_books,&market_fees,&BTreeMap::new(),&seed_config,now))
      .collect();
     let qualifies=outcomes.iter().any(|outcome|outcome.evaluation_valid&&outcome.profitable&&outcome.tradeable_at_top);
     r.three_way_latest=outcomes.clone();
     for outcome in &outcomes { r.three_way_scoreboard.record(outcome,&seed_config); }
     r.seed_status=format!("3-leg expansion {}/{}: {} seed-connected, fee-verified candidates; {}",seed.pair.base,seed.pair.quote,outcomes.len(),if qualifies{"QUALIFIED"}else{"no qualifying route; bounce next"});
     r.seed_scheduler.three_leg_result(qualifies);
    }
    SeedStage::Bounce=>{
     if r.seed_scheduler.mark_bounce_running(){
      r.seed_status=format!("Bounce test running {}/{} {} → {}",seed.pair.base,seed.pair.quote,seed.buy_venue,seed.sell_venue);
      let root=app.papertrade.root.clone();let scoreboard_path=app.papertrade.scoreboard_path.clone();let scoreboard=app.papertrade.scoreboard.clone();let scheduler_app=app.clone();
      let trigger=BounceTrigger{opportunity_id:format!("seed-{}-{}",now,NEXT_PAPERTRADE_OPPORTUNITY_ID.fetch_add(1,Ordering::Relaxed)),initial_received_at_ms:now,minimum_gap_pct:r.cutoff,pair:seed.pair.clone(),buy_venue:seed.buy_venue.clone(),sell_venue:seed.sell_venue.clone(),buy_market:seed.buy_market.clone(),sell_market:seed.sell_market.clone()};
      tokio::spawn(async move{let passed=run_bounce_sequence(root,scoreboard_path,scoreboard,trigger).await;let mut runtime=scheduler_app.inner.lock().await;runtime.seed_scheduler.bounce_result(passed);runtime.seed_status=if passed{"Bounce passed; retrying same seed's 2-leg test".into()}else{"Bounce failed; seed retired for this cycle".into()};});
     }
    }
    SeedStage::BounceRunning=>{}
    SeedStage::Retired|SeedStage::Qualified=>{}
   }
  }else{r.seed_status="No eligible directional scoreboard seeds in the rolling 24-hour window".into();}
  if let Err(error)=r.three_way_scoreboard.save_atomic(&r.three_way_scoreboard_path){eprintln!("Could not persist three-way scoreboard: {error}");}
 }
 if let Some(gap)=refresh_gap(&mut r,&pair,now){bounce_triggers.push((gap,now,r.cutoff));}else{inactive_pairs.push(pair.clone());}
}}}}}if !inactive_pairs.is_empty(){let mut active=app.papertrade.active.lock().await;for pair in inactive_pairs{active.remove(&format!("{}:{}",pair.base,pair.quote));}}for(gap,initial,cutoff) in bounce_triggers{queue_papertrade_bounce(app.clone(),gap,initial,cutoff).await;}let now=chrono::Utc::now().timestamp_millis();
 let mut r=app.inner.lock().await;
 if let Some(started)=r.discovery_started_ms{if now.saturating_sub(started)>=r.interval_ms{
  r.discovery_started_ms=None;
  r.explorer.start(now);
  // Seed the shared route graph with fresh books for its mandatory two-leg paths
  // accumulated during discovery; do not wait for each venue to publish again.
  let seed:Vec<MarketObservation>=r.latest_books.values()
   .filter(|o|now.saturating_sub(o.received_at_ms)>=0 && now.saturating_sub(o.received_at_ms)<=r.max_book_age_ms)
   .cloned().collect();
  for observation in seed { r.explorer.observe(observation); }
  let pairs:Vec<PairKey>=r.pairs.iter().cloned().collect();
  r.latest_gap=None;
  for pair in pairs { refresh_gap(&mut r,&pair,now); }
  eprintln!("Explorer discovery complete: {} canonical pairs across {} exchange markets; seeded {} fresh route-graph books",
   r.pairs.len(),r.discovered_markets.len(),r.latest_books.len());
}}
 let pairs:Vec<PairKey>=r.pairs.iter().cloned().collect();r.latest_gap=None;let mut inactive=Vec::new();for pair in pairs{if refresh_gap(&mut r,&pair,now).is_none(){inactive.push(pair);}}if !inactive.is_empty(){let mut active=app.papertrade.active.lock().await;for pair in inactive{active.remove(&format!("{}:{}",pair.base,pair.quote));}}
 if r.explorer.is_running() && r.explorer.close_interval(now) {
    // Permit one fresh bounce per route in each new Explorer scoring interval.
    a.papertrade.triggered_this_interval.lock().await.clear();
   // Persist cumulative scores before asking the collector to purge this interval.
   let rows=r.explorer.scoreboard();
   let scoreboard_saved=serde_json::to_vec_pretty(&rows).ok().map(|bytes| {
     let tmp=r.scoreboard_path.with_extension("json.tmp");
     std::fs::write(&tmp,bytes).and_then(|_|std::fs::rename(tmp,&r.scoreboard_path)).is_ok()
   }).unwrap_or(false);
   let opportunities_saved=serde_json::to_vec_pretty(r.explorer.awarded_opportunities()).ok().map(|bytes| {
     let tmp=r.opportunities_path.with_extension("json.tmp");
     std::fs::write(&tmp,bytes).and_then(|_|std::fs::rename(tmp,&r.opportunities_path)).is_ok()
   }).unwrap_or(false);
   if scoreboard_saved && opportunities_saved {
     // The collector owns the append-only feed files and performs the reset safely
     // between event writes. Its truncation is detected above so this tailer seeks
     // back to byte zero and starts the next interval with a clean buffer.
     let reset_marker=r.path.with_file_name("explorer_interval_reset");
     if let Err(error)=std::fs::write(&reset_marker,b"reset\n") {
       eprintln!("Could not request Explorer interval cleanup: {error}");
     } else {
       r.latest_books.clear();
       r.last_book_by_venue.clear();
       r.latest_gap=None;
     }
   } else {
     eprintln!("Explorer scoreboard or opportunity history could not be saved; raw interval data was retained.");
   }
 }
}
}
#[tokio::main] async fn main()->Result<()>{
 let root=std::env::var_os("ARB_FEED_DATA_DIR").map(PathBuf::from).unwrap_or_else(||PathBuf::from("data"));let path=root.join("live_books.jsonl");if !path.exists(){anyhow::bail!("{} not found. Start market_collector first.",path.display())}
 let assets_path=PathBuf::from("normalized_market_data/exchange_asset_registry.jsonl");
 let assets=AssetRegistry::load_jsonl(&assets_path).with_context(||format!("load verified asset registry: {}",assets_path.display()))?;
 let papertrade_scoreboard_path=root.join("papertrade_scoreboard.json");
 let papertrade_scoreboard=if papertrade_scoreboard_path.exists(){serde_json::from_slice::<PaperTradeScoreboard>(&std::fs::read(&papertrade_scoreboard_path)?).context("parse PaperTrade scoreboard")?}else{PaperTradeScoreboard::default()};
 let papertrade=PaperTradeShared{scoreboard:Arc::new(Mutex::new(papertrade_scoreboard)),active:Arc::new(Mutex::new(BTreeMap::new())),triggered_this_interval:Arc::new(Mutex::new(BTreeSet::new())),root:root.clone(),scoreboard_path:papertrade_scoreboard_path};
 let scoreboard_path=root.join("explorer_scoreboard.json");
 let opportunities_path=root.join("explorer_opportunities.json");
 let health_path=root.join("feed_health/status.jsonl");
 let network_path=root.join("network_status.json");
 let default_cutoff=Decimal::new(20,2);
 let mut available_venues=BTreeSet::new();
 let mut available_pairs=BTreeSet::new();
 let mut available_coins=BTreeMap::new();
 let mut pair_labels=BTreeMap::new();
 let mut catalogue_markets=BTreeMap::new();
 let catalogue_path=root.join("setup/selected_markets.jsonl");
 if catalogue_path.exists(){
  let contents=std::fs::read_to_string(&catalogue_path).with_context(||format!("read {}",catalogue_path.display()))?;
  for (line_no,line) in contents.lines().enumerate(){
   if line.trim().is_empty(){continue;}
   let row:serde_json::Value=serde_json::from_str(line).with_context(||format!("decode {} line {}",catalogue_path.display(),line_no+1))?;
   let venue=row.get("exchange").or_else(||row.get("venue")).and_then(|v|v.as_str()).unwrap_or("").to_ascii_lowercase();
   let base=row.get("base").or_else(||row.get("base_asset_code")).or_else(||row.get("base_asset")).and_then(|v|v.as_str()).unwrap_or("");
   let quote=row.get("quote").or_else(||row.get("quote_asset_code")).or_else(||row.get("quote_asset")).and_then(|v|v.as_str()).unwrap_or("");
   if !venue.is_empty()&&!base.is_empty()&&!quote.is_empty(){
    let (pair,label,_reversed)=canonical_pair(&assets,&venue,base,quote);
    // Only admit catalogue rows whose BOTH sides have verified crypto identities.
    // Otherwise a partially verified row can make catalogue_markets non-empty,
    // suppress the master-catalogue fallback, and leave the coin selector empty.
    let (Some(base_id),Some(quote_id)) =
     (assets.canonical_crypto(&venue,base),assets.canonical_crypto(&venue,quote))
     else { continue; };
    available_coins.insert(base_id.to_string(),assets.canonical_label(&venue,base).unwrap_or(base).to_string());
    available_coins.insert(quote_id.to_string(),assets.canonical_label(&venue,quote).unwrap_or(quote).to_string());
    let venue_id=canonical_venue_id(&venue);
    available_venues.insert(venue_id.clone());
    available_pairs.insert(pair.clone());
    pair_labels.insert(pair.clone(),label);
    let symbol=row.get("native_symbol").or_else(||row.get("exchange_symbol")).or_else(||row.get("symbol")).or_else(||row.get("market_id")).and_then(|v|v.as_str()).unwrap_or("").to_string();
    let native_market=arb14_exchange_sweep::engine::explorer::NativeMarket{symbol,base:base.to_string(),quote:quote.to_string(),reversed:_reversed};
    catalogue_markets.insert((pair.clone(),venue_id.clone()),DiscoveredMarket{pair,venue:venue_id,native_market,first_seen_ms:chrono::Utc::now().timestamp_millis()});
   }
  }
 }

 // The setup-selected catalogue is preferred. If it is absent or contains no
 // usable rows, seed the selectors from the verified master spot catalogue so
 // the Explorer can still be configured and started. Never admit unverified
 // asset identities through this fallback.
 if catalogue_markets.is_empty() {
  let master_path=PathBuf::from("normalized_market_data/markets.jsonl");
  if master_path.is_file() {
   let contents=std::fs::read_to_string(&master_path)
    .with_context(||format!("read fallback market catalogue: {}",master_path.display()))?;
   for (line_no,line) in contents.lines().enumerate() {
    if line.trim().is_empty(){continue;}
    let row:serde_json::Value=serde_json::from_str(line)
     .with_context(||format!("decode fallback catalogue line {}",line_no+1))?;
    let kind=row.get("market_type").or_else(||row.get("type"))
     .and_then(|v|v.as_str()).unwrap_or("spot").to_ascii_lowercase();
    if kind!="spot" || row.get("tradable").and_then(|v|v.as_bool())!=Some(true){continue;}
    let native_venue=row.get("exchange").or_else(||row.get("venue"))
     .and_then(|v|v.as_str()).unwrap_or("").trim().to_ascii_lowercase();
    let base=row.get("base").or_else(||row.get("base_asset_code")).or_else(||row.get("base_asset"))
     .and_then(|v|v.as_str()).unwrap_or("");
    let quote=row.get("quote").or_else(||row.get("quote_asset_code")).or_else(||row.get("quote_asset"))
     .and_then(|v|v.as_str()).unwrap_or("");
    if native_venue.is_empty() || base.is_empty() || quote.is_empty(){continue;}
    let (Some(base_id),Some(quote_id))=
     (assets.canonical_crypto(&native_venue,base),assets.canonical_crypto(&native_venue,quote))
     else {continue;};
    let venue=canonical_venue_id(&native_venue);
    let (pair,label,reversed)=canonical_pair(&assets,&native_venue,base,quote);
    available_coins.insert(base_id.to_string(),assets.canonical_label(&native_venue,base).unwrap_or(base).to_string());
    available_coins.insert(quote_id.to_string(),assets.canonical_label(&native_venue,quote).unwrap_or(quote).to_string());
    available_venues.insert(venue.clone());
    available_pairs.insert(pair.clone());
    pair_labels.insert(pair.clone(),label);
    let symbol=row.get("native_symbol").or_else(||row.get("exchange_symbol"))
     .or_else(||row.get("symbol")).or_else(||row.get("market_id"))
     .and_then(|v|v.as_str()).unwrap_or("").to_string();
    let native_market=arb14_exchange_sweep::engine::explorer::NativeMarket{
     symbol,base:base.to_string(),quote:quote.to_string(),reversed
    };
    catalogue_markets.insert((pair.clone(),venue.clone()),DiscoveredMarket{
     pair,venue,native_market,first_seen_ms:chrono::Utc::now().timestamp_millis()
    });
   }
   eprintln!("Explorer selector catalogue fallback: {} verified spot markets, {} venues, {} assets from {}",
    catalogue_markets.len(),available_venues.len(),available_coins.len(),master_path.display());
  } else {
   eprintln!("Explorer selector catalogue unavailable: neither {} nor {} contains usable market rows",
    catalogue_path.display(),master_path.display());
  }
 }

 let setup_dir=root.join("setup");
 let config_path=setup_dir.join("explorer_config.json");
 let legacy_coins_path=setup_dir.join("explorer_selected_coins.json");
 let saved_config=if config_path.is_file(){Some(serde_json::from_slice::<Config>(&std::fs::read(&config_path)?).context("parse saved Explorer configuration")?)}else{None};
 let legacy_coins:BTreeSet<String>=if legacy_coins_path.is_file(){serde_json::from_slice(&std::fs::read(&legacy_coins_path)?).context("parse saved Explorer coin selection")?}else{BTreeSet::new()};
 let interval_ms=saved_config.as_ref().map(|c|c.interval_ms).filter(|v|*v>=1000).unwrap_or(60_000);
 let cutoff=saved_config.as_ref().map(|c|c.minimum_gap_pct).filter(|v|*v>=Decimal::ZERO).unwrap_or(default_cutoff);
 let max_book_age_ms=saved_config.as_ref().map(|c|c.max_book_age_ms).filter(|v|(100..=300_000).contains(v)).unwrap_or(20_000);
 let venues:BTreeSet<String>=saved_config.as_ref().map(|c|c.venues.iter().map(|v|canonical_venue_id(v)).filter(|v|available_venues.contains(v)).collect()).unwrap_or_default();
 let mut coins:BTreeSet<String>=saved_config.as_ref().map(|c|c.coins.iter().cloned().collect()).unwrap_or(legacy_coins);
 coins.retain(|id|available_coins.contains_key(id));
 if coins.len()>7 {coins.clear();}
 // Pair database starts empty and is populated during the live discovery window.
 let selected_pairs=BTreeSet::new();
 let database_path=root.join("explorer_pairs.json");
 let poll_interval_path=setup_dir.join("explorer_poll_interval_ms.json");
 let poll_interval_ms=std::fs::read_to_string(&poll_interval_path).ok().and_then(|v|v.trim().parse::<u64>().ok()).filter(|v|(100..=1_500).contains(v)).unwrap_or(1_000);
 let three_way_config_path=PathBuf::from("config/three_way_cycles.json");
 let mut three_way_config=if three_way_config_path.is_file(){serde_json::from_slice::<CycleScannerConfig>(&std::fs::read(&three_way_config_path)?).context("parse three-way scanner configuration")?}else{anyhow::bail!("{} is required",three_way_config_path.display())};
 // Migrate saved scanner settings to the supported route-length ceiling.
 let previous_step_lengths=three_way_config.step_lengths.clone();
 let previous_cycle_count=three_way_config.cycles.len();
 three_way_config.step_lengths.retain(|length|(2..=3).contains(length));
 if three_way_config.step_lengths.is_empty(){three_way_config.step_lengths=vec![2,3];}
 three_way_config.cycles.retain(|cycle|(2..=3).contains(&cycle.legs.len()));
 if three_way_config.step_lengths!=previous_step_lengths||three_way_config.cycles.len()!=previous_cycle_count{
  let tmp=three_way_config_path.with_extension("json.tmp");
  let bytes=serde_json::to_vec_pretty(&three_way_config)?;
  std::fs::write(&tmp,bytes)?;
  std::fs::rename(tmp,&three_way_config_path)?;
 }
 three_way_config.max_book_age_ms=max_book_age_ms;
 three_way_config.validate().map_err(anyhow::Error::msg)?;
 let fee_registry_path=PathBuf::from("config/fees.json");
 let three_way_fees=if fee_registry_path.is_file(){FeeRegistry::load(&fee_registry_path)?}else{FeeRegistry::default()};
 let three_way_scoreboard_path=root.join("three_way_scoreboard.json");
 let three_way_scoreboard=if three_way_scoreboard_path.is_file(){CycleScoreboard::load(&three_way_scoreboard_path)?}else{CycleScoreboard::default()};
 let mut explorer=Explorer::new(ExplorerConfig{interval_ms,minimum_gap_pct:cutoff,venues:venues.clone(),pairs:selected_pairs.clone()});
 explorer.set_max_book_age_ms(max_book_age_ms);
 if scoreboard_path.exists(){let rows:Vec<PairScore>=serde_json::from_slice(&std::fs::read(&scoreboard_path)?)?;explorer.restore_scoreboard(rows);}
 if opportunities_path.exists(){let rows:Vec<PairOpportunity>=serde_json::from_slice(&std::fs::read(&opportunities_path)?)?;explorer.restore_awarded_opportunities(rows);}
 // Keep Explorer stopped on service startup so the operator can change
 // screening targets and thresholds before explicitly starting comparisons.
 let rt=Runtime{explorer,venues,pairs:selected_pairs,coins,available_coins,interval_ms,poll_interval_ms,cutoff,max_book_age_ms,scoreboard_path,opportunities_path,available_venues,available_pairs,pair_labels,catalogue_markets,assets,latest_books:BTreeMap::new(),discovered_markets:BTreeMap::new(),database_path,discovery_started_ms:None,last_book_by_venue:BTreeMap::new(),feed_health:BTreeMap::new(),latest_gap:None,path,health_path,network_path,partial:Vec::new(),
 three_way_config,three_way_fees,three_way_books:BTreeMap::new(),three_way_scoreboard,
 three_way_latest:Vec::new(),three_way_scoreboard_path,last_three_way_scan_ms:0,seed_scheduler:SeedScheduler::default(),seed_status:"Waiting for scoreboard seeds".into()};
 let app=App{inner:Arc::new(Mutex::new(rt)),papertrade};let bg=app.clone();tokio::spawn(async move{if let Err(e)=consume(bg).await{eprintln!("Explorer input stopped: {e}")}});
 let health_bg=app.clone();tokio::spawn(async move{if let Err(e)=consume_health(health_bg).await{eprintln!("Explorer feed-health input stopped: {e}")}});
 let router=Router::new().route("/",get(index)).route("/api/state",get(state)).route("/api/start",post(start)).route("/api/stop",post(stop)).route("/api/scoreboard/clear",post(clear_scoreboard)).route("/api/config",post(config)).route("/api/config/max-book-age",post(set_max_book_age)).route("/api/polling/interval",post(set_polling_interval)).route("/api/cycle-steps",post(set_cycle_steps)).with_state(app);
 let addr=std::env::var("EXPLORER_BIND").unwrap_or_else(|_|"127.0.0.1:8787".into());let listener=tokio::net::TcpListener::bind(&addr).await?;println!("Explorer: http://{addr}");axum::serve(listener,router).await?;Ok(())
}


#[cfg(test)]
mod identity_tests {
 use super::*;
 use arb14_exchange_sweep::engine::assets::{AssetClass,AssetMapping};

 fn mapping(venue:&str,code:&str,label:&str,id:&str,class:AssetClass)->AssetMapping{
  AssetMapping{
   venue:venue.into(),exchange_asset_code:code.into(),canonical_asset:label.into(),
   canonical_asset_id:id.into(),asset_class:class,identity_verified:true,market_count:1,
   unit_scale:Decimal::ONE,contract_address:None,chain:None,
  }
 }

 #[test]
 fn catalogue_seed_includes_all_listed_quote_markets_for_selected_assets() {
  let btc_usdt = PairKey::new("native:btc", "stablecoin:usdt");
  let btc_usdc = PairKey::new("native:btc", "stablecoin:usdc");
  let eth_btc = PairKey::new("native:btc", "native:eth");
  let mut catalogue = BTreeMap::new();
  for (pair, venue, symbol) in [(btc_usdt.clone(), "venue_a", "BTCUSDT"), (btc_usdc.clone(), "venue_b", "BTCUSDC"), (eth_btc.clone(), "venue_a", "ETHBTC")] {
   catalogue.insert((pair.clone(), venue.to_string()), DiscoveredMarket { pair, venue: venue.into(), native_market: arb14_exchange_sweep::engine::explorer::NativeMarket { symbol: symbol.into(), base: "BTC".into(), quote: "USDT".into(), reversed: false }, first_seen_ms: 1 });
  }
  let venues = BTreeSet::from(["venue_a".to_string(), "venue_b".to_string()]);
  let coins = BTreeSet::from(["native:btc".to_string()]);
  let selected = selected_catalogue_markets(&catalogue, &venues, &coins);
  assert_eq!(selected.len(), 3);
  assert!(selected.contains_key(&(btc_usdt, "venue_a".into())));
  assert!(selected.contains_key(&(btc_usdc, "venue_b".into())));
  assert!(selected.contains_key(&(eth_btc, "venue_a".into())));
 }

 #[test]
 fn selected_target_assets_match_real_markets_without_prebuilding_pair_combinations(){
  let btc_usdt=PairKey::new("native:btc","stablecoin:usdt");
  let btc_usdc=PairKey::new("native:btc","stablecoin:usdc");
  let eth_btc=PairKey::new("native:btc","native:eth");
  let catalogue=BTreeSet::from([btc_usdt.clone(),btc_usdc.clone(),eth_btc.clone()]);
  let selected=BTreeSet::from(["native:btc".to_string(),"native:eth".to_string()]);
  let actual: BTreeSet<PairKey>=catalogue.iter().filter(|pair|market_matches_targets(pair,&selected)).cloned().collect();
  assert_eq!(actual,catalogue);
  assert!(actual.contains(&btc_usdt));
  assert!(actual.contains(&btc_usdc));
 }

 #[test]
 fn canonical_pair_ids_match_lowercase_verified_asset_selections(){
  let pair=PairKey::new("native:btc","stablecoin:usdt");
  let selected=BTreeSet::from(["native:btc".to_string()]);
  assert!(market_matches_targets(&pair,&selected));
 }

 #[test]
 fn selected_target_assets_do_not_create_unlisted_synthetic_markets(){
  let btc_usdc=PairKey::new("native:btc","stablecoin:usdc");
  let eth_usdt=PairKey::new("native:eth","stablecoin:usdt");
  let catalogue=BTreeSet::from([btc_usdc.clone()]);
  let selected=BTreeSet::from(["native:btc".to_string(),"native:eth".to_string()]);
  let actual: BTreeSet<PairKey>=catalogue.iter().filter(|pair|market_matches_targets(pair,&selected)).cloned().collect();
  assert_eq!(actual,BTreeSet::from([btc_usdc]));
  assert!(!actual.contains(&eth_usdt));
 }

 #[test]
 fn kraken_legacy_codes_join_the_same_verified_cross_venue_pair(){
  let mut assets=AssetRegistry::default();
  assets.insert(mapping("kraken","XXBT","BTC","native:btc",AssetClass::Crypto));
  assets.insert(mapping("kraken","USDT","USDT","stablecoin:usdt",AssetClass::Stablecoin));
  assets.insert(mapping("coinbase","BTC","BTC","native:btc",AssetClass::Crypto));
  assets.insert(mapping("coinbase","USDT","USDT","stablecoin:usdt",AssetClass::Stablecoin));
  let (kraken,kraken_label,kraken_reversed)=canonical_pair(&assets,"kraken","XXBT","USDT");
  let (coinbase,coinbase_label,coinbase_reversed)=canonical_pair(&assets,"coinbase","BTC","USDT");
  assert_eq!(kraken,coinbase);
  assert!(!kraken_reversed && !coinbase_reversed);
  assert_eq!(kraken_label,PairKey::new("BTC","USDT"));
  assert_eq!(coinbase_label,PairKey::new("BTC","USDT"));
 }

 #[test]
 fn inverse_native_markets_join_one_canonical_pair_and_mark_the_reversed_venue(){
  let mut assets=AssetRegistry::default();
  assets.insert(mapping("venue_a","BTC","BTC","native:btc",AssetClass::Crypto));
  assets.insert(mapping("venue_a","ETH","ETH","native:eth",AssetClass::Crypto));
  assets.insert(mapping("venue_b","XBT","BTC","native:btc",AssetClass::Crypto));
  assets.insert(mapping("venue_b","ETH","ETH","native:eth",AssetClass::Crypto));
  let (normal,normal_label,normal_reversed)=canonical_pair(&assets,"venue_a","BTC","ETH");
  let (inverse,inverse_label,inverse_reversed)=canonical_pair(&assets,"venue_b","ETH","XBT");
  assert_eq!(normal,inverse);
  assert_eq!(normal_label,inverse_label);
  assert_eq!(normal_label,PairKey::new("BTC","ETH"));
  assert!(!normal_reversed);
  assert!(inverse_reversed);
 }

 #[test]
 fn inverse_book_uses_reciprocal_opposite_sides(){
  let native_bid=Decimal::from(2);
  let native_ask=Decimal::from(4);
  let canonical_bid=Decimal::ONE/native_ask;
  let canonical_ask=Decimal::ONE/native_bid;
  assert_eq!(canonical_bid,Decimal::new(25,2));
  assert_eq!(canonical_ask,Decimal::new(5,1));
 }

 #[test]
 fn unverified_same_ticker_on_different_venues_never_joins(){
  let assets=AssetRegistry::default();
  let (venue_a,_,_)=canonical_pair(&assets,"venue_a","ABC","USDT");
  let (venue_b,_,_)=canonical_pair(&assets,"venue_b","ABC","USDT");
  assert_ne!(venue_a,venue_b);
 }
}
