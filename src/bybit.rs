use anyhow::{anyhow, Result};
use chrono::Utc;
use hmac::{Hmac, Mac};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;

use crate::config::{MarketCategory, TradingMode};
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Cache publik bersama untuk SEMUA klien (engine, dashboard, screener,
/// chart dibuat sebagai klien baru tiap request, jadi cache per-klien
/// tidak berguna). Satu pintu: request publik diserialkan, duplikat
/// digabung lewat cache, ada jeda minimum antar-request, dan error
/// 10006 (rate limit) memicu backoff eksponensial. Data basi
/// dikembalikan selama backoff daripada menghantam API lagi.
/// Request bertanda tangan (posisi/SLTP/order) TIDAK lewat sini dan
/// tidak pernah diblokir backoff publik.
struct PublicGate {
    cache: HashMap<String, (Instant, Value)>,
    blocked_until: Option<Instant>,
    backoff_secs: u64,
    last_request: Option<Instant>,
}
fn public_gate() -> &'static tokio::sync::Mutex<PublicGate> {
    static GATE: OnceLock<tokio::sync::Mutex<PublicGate>> = OnceLock::new();
    GATE.get_or_init(|| tokio::sync::Mutex::new(PublicGate {
        cache: HashMap::new(), blocked_until: None,
        backoff_secs: 120, last_request: None,
    }))
}
/// Backoff berikutnya: 120 -> 240 -> 480 -> maks 900 detik.
pub fn next_backoff(current: u64) -> u64 { (current * 2).min(900) }
pub fn is_rate_limit(msg: &str) -> bool {
    msg.contains("10006") || msg.to_lowercase().contains("too many visits")
        || msg.to_lowercase().contains("rate limit")
}
/// TTL kline per timeframe: sinyal hanya berubah saat candle tertutup,
/// jadi mengambil lebih sering dari ini hanya membakar kuota.
pub fn kline_ttl_secs(interval: &str) -> u64 {
    match interval {
        "1" => 20, "3" => 30, "5" => 60, "15" => 120, "30" => 180,
        "60" => 300, "120" => 600, "240" => 900, "D" => 1800,
        _ => 120,
    }
}

type HmacSha256 = Hmac<Sha256>;

const RECV_WINDOW: &str = "5000";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Candle {
    pub timestamp: i64,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TickerInfo {
    pub symbol: String,
    pub last_price: f64,
    pub price_24h_pcnt: f64,
    pub high_24h: f64,
    pub low_24h: f64,
    pub volume_24h: f64,
    /// Bid/ask terbaik; 0 = tidak diberikan API (spread tidak diketahui).
    pub bid1_price: f64,
    pub ask1_price: f64,
    /// Turnover 24 jam dalam USDT (nilai transaksi, bukan jumlah koin).
    pub turnover_24h: f64,
    pub funding_rate: f64,
    pub mark_price: f64,
}

impl TickerInfo {
    /// Spread dalam % harga tengah, None bila bid/ask tidak tersedia.
    pub fn spread_pct(&self) -> Option<f64> {
        if self.bid1_price > 0.0 && self.ask1_price > self.bid1_price {
            let mid = (self.bid1_price + self.ask1_price) / 2.0;
            Some((self.ask1_price - self.bid1_price) / mid * 100.0)
        } else {
            None
        }
    }
}

/// Satu baris screener: semua USDT perpetual dari ticker publik Bybit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenerRow {
    pub symbol: String,
    pub last_price: f64,
    pub change_24h_pct: f64,
    pub high_24h: f64,
    pub low_24h: f64,
    /// Rentang high-low 24 jam dalam % harga: proksi volatilitas kasar.
    pub range_24h_pct: f64,
    pub volume_24h: f64,
    pub turnover_24h: f64,
    pub bid1_price: f64,
    pub ask1_price: f64,
    pub spread_pct: Option<f64>,
    pub funding_rate_pct: f64,
}

/// Saring daftar ticker mentah jadi baris screener USDT perpetual.
/// `trading` = simbol berstatus Trading dari instruments-info; None bila
/// endpoint itu gagal (baris tetap ditampilkan, pemanggil memberi catatan).
pub fn parse_screener(list: &[Value], trading: Option<&std::collections::HashSet<String>>) -> Vec<ScreenerRow> {
    let mut rows: Vec<ScreenerRow> = list.iter().filter_map(|item| {
        let symbol = item["symbol"].as_str()?.to_uppercase();
        if !symbol.ends_with("USDT") { return None; }
        if let Some(t) = trading { if !t.contains(&symbol) { return None; } }
        let last = parse_f64(&item["lastPrice"]);
        if last <= 0.0 { return None; }
        let high = parse_f64(&item["highPrice24h"]);
        let low = parse_f64(&item["lowPrice24h"]);
        let bid = parse_f64(&item["bid1Price"]);
        let ask = parse_f64(&item["ask1Price"]);
        Some(ScreenerRow {
            symbol,
            last_price: last,
            change_24h_pct: parse_f64(&item["price24hPcnt"]) * 100.0,
            high_24h: high,
            low_24h: low,
            range_24h_pct: if high > low { (high - low) / last * 100.0 } else { 0.0 },
            volume_24h: parse_f64(&item["volume24h"]),
            turnover_24h: parse_f64(&item["turnover24h"]),
            bid1_price: bid,
            ask1_price: ask,
            spread_pct: if bid > 0.0 && ask > bid {
                Some((ask - bid) / ((ask + bid) / 2.0) * 100.0)
            } else { None },
            funding_rate_pct: parse_f64(&item["fundingRate"]) * 100.0,
        })
    }).collect();
    rows.sort_by(|a, b| b.turnover_24h.partial_cmp(&a.turnover_24h).unwrap_or(std::cmp::Ordering::Equal));
    rows
}

/// Gabung halaman-halaman kline (urutan apa pun, boleh tumpang tindih)
/// jadi satu seri kronologis tanpa duplikat timestamp.
pub fn merge_candles(pages: Vec<Vec<Candle>>, start_ms: i64) -> Vec<Candle> {
    let mut by_ts: std::collections::BTreeMap<i64, Candle> = Default::default();
    for page in pages {
        for c in page {
            if c.timestamp >= start_ms { by_ts.entry(c.timestamp).or_insert(c); }
        }
    }
    by_ts.into_values().collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoinBalance {
    pub coin: String,
    pub equity: f64,
    pub wallet_balance: f64,
    pub unrealised_pnl: f64,
    pub usd_value: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WalletSummary {
    pub total_equity: f64,
    pub available_balance: f64,
    pub total_unrealised_pnl: f64,
    pub coins: Vec<CoinBalance>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PositionInfo {
    pub symbol: String,
    pub side: String,
    pub size: f64,
    pub avg_price: f64,
    pub mark_price: f64,
    pub unrealised_pnl: f64,
    pub leverage: String,
    pub take_profit: String,
    pub stop_loss: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClosedTrade {
    pub symbol: String,
    pub side: String,
    pub qty: f64,
    pub entry_price: f64,
    pub exit_price: f64,
    pub closed_pnl: f64,
    pub created_time: i64,
    pub updated_time: i64,
}

#[derive(Debug, Clone)]
pub struct InstrumentPrecision {
    pub qty_step: f64,
    pub min_order_qty: f64,
    pub tick_size: f64,
}

#[derive(Clone)]
pub struct BybitClient {
    http: Client,
    mode: TradingMode,
    api_key: String,
    api_secret: String,
}

impl BybitClient {
    pub fn new(mode: TradingMode, api_key: String, api_secret: String) -> Self {
        let http = Client::builder()
            .user_agent("bybit-rust-bot/0.2")
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .unwrap_or_default();
        Self {
            http,
            mode,
            api_key,
            api_secret,
        }
    }

    fn base_url(&self) -> &'static str {
        self.mode.base_url()
    }

    /// Public market data always comes from mainnet endpoint (same live prices as Demo Trading).
    fn public_base_url(&self) -> &'static str {
        "https://api.bybit.com"
    }

    fn sign(&self, timestamp: &str, payload: &str) -> Result<String> {
        let sign_str = format!("{}{}{}{}", timestamp, self.api_key, RECV_WINDOW, payload);
        let mut mac = HmacSha256::new_from_slice(self.api_secret.as_bytes())
            .map_err(|e| anyhow!("HMAC init error: {}", e))?;
        mac.update(sign_str.as_bytes());
        Ok(hex::encode(mac.finalize().into_bytes()))
    }

    async fn get_public_ttl(&self, path: &str, query: &str, ttl_secs: u64) -> Result<Value> {
        let key = format!("{}?{}", path, query);
        // Serialkan semua request publik: duplikat yang datang bersamaan
        // menunggu, lalu kena cache — bukan ikut menembak API.
        let mut gate = public_gate().lock().await;
        if let Some((at, v)) = gate.cache.get(&key) {
            if at.elapsed() < Duration::from_secs(ttl_secs) {
                return Ok(v.clone());
            }
        }
        if let Some(until) = gate.blocked_until {
            if Instant::now() < until {
                if let Some((_, v)) = gate.cache.get(&key) {
                    return Ok(v.clone()); // data basi lebih baik dari spam
                }
                let wait = (until - Instant::now()).as_secs();
                return Err(anyhow!(
                    "Bybit rate limit (10006): request publik dijeda {} detik lagi (backoff). Posisi/SLTP tetap dipantau.",
                    wait));
            }
            gate.blocked_until = None;
        }
        // Jeda minimum antar-request publik.
        if let Some(last) = gate.last_request {
            let gap = Duration::from_millis(400);
            if last.elapsed() < gap {
                tokio::time::sleep(gap - last.elapsed()).await;
            }
        }
        gate.last_request = Some(Instant::now());
        match self.get_public_raw(path, query).await {
            Ok(v) => {
                gate.backoff_secs = 120;
                if gate.cache.len() > 300 { gate.cache.clear(); }
                gate.cache.insert(key, (Instant::now(), v.clone()));
                Ok(v)
            }
            Err(e) => {
                if is_rate_limit(&e.to_string()) {
                    let wait = gate.backoff_secs;
                    gate.blocked_until = Some(Instant::now() + Duration::from_secs(wait));
                    gate.backoff_secs = next_backoff(wait);
                    if let Some((_, v)) = gate.cache.get(&key) {
                        return Ok(v.clone());
                    }
                    return Err(anyhow!(
                        "Bybit error 10006: Too many visits. Request publik dijeda {} detik (backoff), posisi/SLTP tetap dipantau.",
                        wait));
                }
                Err(e)
            }
        }
    }

    async fn get_public_raw(&self, path: &str, query: &str) -> Result<Value> {
        let url = if query.is_empty() {
            format!("{}{}", self.public_base_url(), path)
        } else {
            format!("{}{}?{}", self.public_base_url(), path, query)
        };

        let resp = self.http.get(&url).send().await?;
        let text = resp.text().await?;
        let body: Value = serde_json::from_str(&text)
            .map_err(|e| anyhow!("Invalid JSON from Bybit ({}): {}", e, text))?;

        let ret_code = body["retCode"].as_i64().unwrap_or(-1);
        if ret_code != 0 {
            let msg = body["retMsg"].as_str().unwrap_or("Unknown Bybit error");
            return Err(anyhow!("Bybit error {}: {}", ret_code, msg));
        }
        Ok(body["result"].clone())
    }

    async fn get_signed(&self, path: &str, query: &str) -> Result<Value> {
        if self.api_key.trim().is_empty() || self.api_secret.trim().is_empty() {
            return Err(anyhow!(
                "API Key untuk mode {} belum diisi. Buka tab Settings untuk memasukkan API Key.",
                self.mode.label()
            ));
        }

        let timestamp = Utc::now().timestamp_millis().to_string();
        let signature = self.sign(&timestamp, query)?;
        let url = if query.is_empty() {
            format!("{}{}", self.base_url(), path)
        } else {
            format!("{}{}?{}", self.base_url(), path, query)
        };

        let resp = self
            .http
            .get(&url)
            .header("X-BAPI-API-KEY", &self.api_key)
            .header("X-BAPI-TIMESTAMP", &timestamp)
            .header("X-BAPI-RECV-WINDOW", RECV_WINDOW)
            .header("X-BAPI-SIGN", &signature)
            .header("X-BAPI-SIGN-TYPE", "2")
            .send()
            .await?;

        let text = resp.text().await?;
        let body: Value = serde_json::from_str(&text)
            .map_err(|e| anyhow!("Invalid JSON from Bybit ({}): {}", e, text))?;

        let ret_code = body["retCode"].as_i64().unwrap_or(-1);
        if ret_code != 0 {
            let msg = body["retMsg"].as_str().unwrap_or("Unknown Bybit error");
            return Err(anyhow!("Bybit error {}: {}", ret_code, msg));
        }
        Ok(body["result"].clone())
    }

    async fn post_signed(&self, path: &str, payload: Value) -> Result<Value> {
        if self.api_key.trim().is_empty() || self.api_secret.trim().is_empty() {
            return Err(anyhow!(
                "API Key untuk mode {} belum diisi. Buka tab Settings untuk memasukkan API Key.",
                self.mode.label()
            ));
        }

        let timestamp = Utc::now().timestamp_millis().to_string();
        let body_str = serde_json::to_string(&payload)?;
        let signature = self.sign(&timestamp, &body_str)?;
        let url = format!("{}{}", self.base_url(), path);

        let resp = self
            .http
            .post(&url)
            .header("Content-Type", "application/json")
            .header("X-BAPI-API-KEY", &self.api_key)
            .header("X-BAPI-TIMESTAMP", &timestamp)
            .header("X-BAPI-RECV-WINDOW", RECV_WINDOW)
            .header("X-BAPI-SIGN", &signature)
            .header("X-BAPI-SIGN-TYPE", "2")
            .body(body_str)
            .send()
            .await?;

        let text = resp.text().await?;
        let body: Value = serde_json::from_str(&text)
            .map_err(|e| anyhow!("Invalid JSON from Bybit ({}): {}", e, text))?;

        let ret_code = body["retCode"].as_i64().unwrap_or(-1);
        if ret_code != 0 {
            let msg = body["retMsg"].as_str().unwrap_or("Unknown Bybit error");
            return Err(anyhow!("Bybit error {}: {}", ret_code, msg));
        }
        Ok(body["result"].clone())
    }

    /// Fetch historical klines (oldest -> newest).
    pub async fn get_klines(
        &self,
        category: MarketCategory,
        symbol: &str,
        interval: &str,
        limit: usize,
    ) -> Result<Vec<Candle>> {
        // Normalisasi limit supaya engine (120), chart (200) dan
        // crash-stop (15) berbagi satu cache yang sama.
        let fetch_limit = if limit <= 200 { 200 } else { limit.min(1000) };
        let query = format!(
            "category={}&symbol={}&interval={}&limit={}",
            category.as_bybit_str(),
            symbol.to_uppercase(),
            interval,
            fetch_limit
        );
        let result = self.get_public_ttl("/v5/market/kline", &query, kline_ttl_secs(interval)).await?;
        let list = result["list"]
            .as_array()
            .ok_or_else(|| anyhow!("No kline list in response"))?;

        let mut candles: Vec<Candle> = list
            .iter()
            .filter_map(|item| {
                let arr = item.as_array()?;
                if arr.len() < 6 {
                    return None;
                }
                Some(Candle {
                    timestamp: arr[0].as_str()?.parse().ok()?,
                    open: arr[1].as_str()?.parse().ok()?,
                    high: arr[2].as_str()?.parse().ok()?,
                    low: arr[3].as_str()?.parse().ok()?,
                    close: arr[4].as_str()?.parse().ok()?,
                    volume: arr[5].as_str()?.parse().ok()?,
                })
            })
            .collect();

        candles.reverse();
        if candles.len() > limit {
            candles = candles.split_off(candles.len() - limit);
        }
        Ok(candles)
    }

    /// Screener semua USDT perpetual: ticker publik + status Trading dari
    /// instruments-info (paginasi cursor). Gagal instruments tidak
    /// menggagalkan screener, tapi ditandai supaya UI bisa jujur.
    pub async fn get_screener(&self) -> Result<(Vec<ScreenerRow>, bool)> {
        let result = self.get_public_ttl("/v5/market/tickers", "category=linear", 60).await?;
        let list = result["list"].as_array()
            .ok_or_else(|| anyhow!("Daftar ticker kosong dari Bybit"))?.clone();

        let mut trading: std::collections::HashSet<String> = Default::default();
        let mut cursor = String::new();
        let mut instruments_ok = true;
        for _ in 0..10 {
            let q = if cursor.is_empty() {
                "category=linear&limit=1000".to_string()
            } else {
                format!("category=linear&limit=1000&cursor={}", cursor)
            };
            match self.get_public_ttl("/v5/market/instruments-info", &q, 3600).await {
                Ok(r) => {
                    if let Some(arr) = r["list"].as_array() {
                        for it in arr {
                            let ok = it["status"].as_str() == Some("Trading")
                                && it["quoteCoin"].as_str() == Some("USDT")
                                && it["contractType"].as_str() == Some("LinearPerpetual");
                            if ok {
                                if let Some(sym) = it["symbol"].as_str() {
                                    trading.insert(sym.to_uppercase());
                                }
                            }
                        }
                    }
                    cursor = r["nextPageCursor"].as_str().unwrap_or("").to_string();
                    if cursor.is_empty() { break; }
                }
                Err(_) => { instruments_ok = false; break; }
            }
        }
        let rows = if instruments_ok && !trading.is_empty() {
            parse_screener(&list, Some(&trading))
        } else {
            parse_screener(&list, None)
        };
        Ok((rows, instruments_ok && !trading.is_empty()))
    }

    /// Kline historis rentang waktu dengan paginasi mundur (maks 1000
    /// candle per panggilan Bybit). Berhenti di start_ms, saat halaman
    /// kosong/tidak maju, atau batas max_candles. Data yang benar-benar
    /// didapat dikembalikan apa adanya; pemanggil melaporkan kekurangannya.
    pub async fn get_klines_range(
        &self,
        category: MarketCategory,
        symbol: &str,
        interval: &str,
        start_ms: i64,
        end_ms: i64,
        max_candles: usize,
    ) -> Result<Vec<Candle>> {
        let mut pages: Vec<Vec<Candle>> = Vec::new();
        // Bulatkan end ke batas menit supaya backtest berulang kena cache.
        let mut cursor_end = end_ms - (end_ms % 60_000);
        let mut total = 0usize;
        for _ in 0..40 {
            if total >= max_candles || cursor_end <= start_ms { break; }
            let query = format!(
                "category={}&symbol={}&interval={}&start={}&end={}&limit=1000",
                category.as_bybit_str(), symbol.to_uppercase(), interval, start_ms, cursor_end
            );
            let result = self.get_public_ttl("/v5/market/kline", &query, 600).await?;
            let list = match result["list"].as_array() { Some(l) if !l.is_empty() => l.clone(), _ => break };
            let page: Vec<Candle> = list.iter().filter_map(|item| {
                let arr = item.as_array()?;
                if arr.len() < 6 { return None; }
                Some(Candle {
                    timestamp: arr[0].as_str()?.parse().ok()?,
                    open: arr[1].as_str()?.parse().ok()?,
                    high: arr[2].as_str()?.parse().ok()?,
                    low: arr[3].as_str()?.parse().ok()?,
                    close: arr[4].as_str()?.parse().ok()?,
                    volume: arr[5].as_str()?.parse().ok()?,
                })
            }).collect();
            if page.is_empty() { break; }
            let oldest = page.iter().map(|c| c.timestamp).min().unwrap_or(cursor_end);
            total += page.len();
            pages.push(page);
            if oldest <= start_ms { break; }
            // Mundur satu ms sebelum candle tertua halaman ini.
            let next = oldest - 1;
            if next >= cursor_end { break; }
            cursor_end = next;
        }
        let mut merged = merge_candles(pages, start_ms);
        if merged.len() > max_candles {
            merged = merged.split_off(merged.len() - max_candles);
        }
        Ok(merged)
    }

    pub async fn get_ticker(
        &self,
        category: MarketCategory,
        symbol: &str,
    ) -> Result<TickerInfo> {
        let query = format!(
            "category={}&symbol={}",
            category.as_bybit_str(),
            symbol.to_uppercase()
        );
        let result = self.get_public_ttl("/v5/market/tickers", &query, 20).await?;
        let item = result["list"]
            .as_array()
            .and_then(|arr| arr.first())
            .ok_or_else(|| anyhow!("Ticker not found for {}", symbol))?;

        Ok(TickerInfo {
            symbol: item["symbol"].as_str().unwrap_or(symbol).to_string(),
            last_price: parse_f64(&item["lastPrice"]),
            price_24h_pcnt: parse_f64(&item["price24hPcnt"]) * 100.0,
            high_24h: parse_f64(&item["highPrice24h"]),
            low_24h: parse_f64(&item["lowPrice24h"]),
            volume_24h: parse_f64(&item["volume24h"]),
            bid1_price: parse_f64(&item["bid1Price"]),
            ask1_price: parse_f64(&item["ask1Price"]),
            turnover_24h: parse_f64(&item["turnover24h"]),
            funding_rate: parse_f64(&item["fundingRate"]),
            mark_price: parse_f64(&item["markPrice"]),
        })
    }

    pub async fn get_instrument_precision(
        &self,
        category: MarketCategory,
        symbol: &str,
    ) -> Result<InstrumentPrecision> {
        let query = format!(
            "category={}&symbol={}",
            category.as_bybit_str(),
            symbol.to_uppercase()
        );
        let result = self.get_public_ttl("/v5/market/instruments-info", &query, 3600).await?;
        let item = result["list"]
            .as_array()
            .and_then(|arr| arr.first())
            .ok_or_else(|| anyhow!("Instrument info not found for {}", symbol))?;

        let lot = &item["lotSizeFilter"];
        let price = &item["priceFilter"];

        let qty_step = match category {
            MarketCategory::Spot => parse_f64(&lot["basePrecision"]).max(0.00001),
            MarketCategory::Linear => parse_f64(&lot["qtyStep"]).max(0.001),
        };
        let min_order_qty = parse_f64(&lot["minOrderQty"]).max(qty_step);
        let tick_size = parse_f64(&price["tickSize"]).max(0.01);

        Ok(InstrumentPrecision {
            qty_step,
            min_order_qty,
            tick_size,
        })
    }

    pub async fn get_wallet_balance(&self) -> Result<WalletSummary> {
        let result = self
            .get_signed("/v5/account/wallet-balance", "accountType=UNIFIED")
            .await?;

        let account = result["list"]
            .as_array()
            .and_then(|arr| arr.first())
            .ok_or_else(|| anyhow!("Wallet list empty"))?;

        let total_equity = parse_f64(&account["totalEquity"]);
        let available_balance = parse_f64(&account["totalAvailableBalance"]);
        let total_unrealised_pnl = parse_f64(&account["totalPerpUPL"]);

        let coins = account["coin"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|c| {
                        let equity = parse_f64(&c["equity"]);
                        let wallet_balance = parse_f64(&c["walletBalance"]);
                        if equity.abs() < 1e-8 && wallet_balance.abs() < 1e-8 {
                            return None;
                        }
                        Some(CoinBalance {
                            coin: c["coin"].as_str().unwrap_or("").to_string(),
                            equity,
                            wallet_balance,
                            unrealised_pnl: parse_f64(&c["unrealisedPnl"]),
                            usd_value: parse_f64(&c["usdValue"]),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok(WalletSummary {
            total_equity,
            available_balance,
            total_unrealised_pnl,
            coins,
        })
    }

    pub async fn get_positions(&self, category: MarketCategory) -> Result<Vec<PositionInfo>> {
        if category == MarketCategory::Spot {
            return Ok(vec![]);
        }

        let query = format!("category={}&settleCoin=USDT", category.as_bybit_str());
        let result = self.get_signed("/v5/position/list", &query).await?;

        let positions = result["list"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|p| {
                        let size = parse_f64(&p["size"]);
                        if size <= 0.0 {
                            return None;
                        }
                        Some(PositionInfo {
                            symbol: p["symbol"].as_str().unwrap_or("").to_string(),
                            side: p["side"].as_str().unwrap_or("").to_string(),
                            size,
                            avg_price: parse_f64(&p["avgPrice"]),
                            mark_price: parse_f64(&p["markPrice"]),
                            unrealised_pnl: parse_f64(&p["unrealisedPnl"]),
                            leverage: p["leverage"].as_str().unwrap_or("1").to_string(),
                            take_profit: p["takeProfit"].as_str().unwrap_or("").to_string(),
                            stop_loss: p["stopLoss"].as_str().unwrap_or("").to_string(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok(positions)
    }

    pub async fn set_leverage(&self, symbol: &str, leverage: u32) -> Result<()> {
        let lev = leverage.clamp(1, 3).to_string();
        let payload = json!({
            "category": "linear",
            "symbol": symbol.to_uppercase(),
            "buyLeverage": lev,
            "sellLeverage": lev,
        });
        match self.post_signed("/v5/position/set-leverage", payload).await {
            Ok(_) => Ok(()),
            Err(e) if e.to_string().contains("110043") => Ok(()), // leverage already set
            Err(e) => Err(e),
        }
    }

    /// Place a Market Order on Spot or Linear Futures with optional SL/TP.
    pub async fn place_market_order(
        &self,
        category: MarketCategory,
        symbol: &str,
        side: &str, // "Buy" or "Sell"
        order_usdt: f64,
        current_price: f64,
        stop_loss_pct: f64,
        take_profit_pct: f64,
        leverage: u32,
    ) -> Result<Value> {
        let symbol_upper = symbol.to_uppercase();
        let prec = self.get_instrument_precision(category, &symbol_upper).await?;

        if category == MarketCategory::Linear {
            let _ = self.set_leverage(&symbol_upper, leverage).await;
        }

        let raw_qty = if category == MarketCategory::Linear {
            (order_usdt * leverage as f64) / current_price
        } else {
            order_usdt / current_price
        };

        let qty = floor_to_step(raw_qty, prec.qty_step).max(prec.min_order_qty);
        let qty_str = format_step(qty, prec.qty_step);

        let mut payload = json!({
            "category": category.as_bybit_str(),
            "symbol": symbol_upper,
            "side": side,
            "orderType": "Market",
            "qty": qty_str,
        });

        // For Spot market Buy, quoteCoin lets us specify exact USDT amount cleanly.
        if category == MarketCategory::Spot && side.eq_ignore_ascii_case("Buy") {
            payload["qty"] = json!(format!("{:.2}", order_usdt));
            payload["marketUnit"] = json!("quoteCoin");
        }

        if category == MarketCategory::Linear && (stop_loss_pct <= 0.0 || take_profit_pct <= 0.0) {
            return Err(anyhow!("Order ditolak: stop loss dan take profit wajib terpasang."));
        }
        if category == MarketCategory::Linear {
            let (tp_price, sl_price) = if side.eq_ignore_ascii_case("Buy") {
                (
                    current_price * (1.0 + take_profit_pct / 100.0),
                    current_price * (1.0 - stop_loss_pct / 100.0),
                )
            } else {
                (
                    current_price * (1.0 - take_profit_pct / 100.0),
                    current_price * (1.0 + stop_loss_pct / 100.0),
                )
            };

            let tp_fmt = format_step(floor_to_step(tp_price, prec.tick_size), prec.tick_size);
            let sl_fmt = format_step(floor_to_step(sl_price, prec.tick_size), prec.tick_size);

            payload["takeProfit"] = json!(tp_fmt);
            payload["stopLoss"] = json!(sl_fmt);
            payload["tpslMode"] = json!("Full");
        }

        self.post_signed("/v5/order/create", payload).await
    }

    /// Riwayat PnL tertutup ASLI dari Bybit. Demo kadang menolak endpoint
    /// ini; pemanggil wajib menampilkan "tidak tersedia", bukan angka karangan.
    pub async fn get_closed_pnl(&self, limit: usize) -> Result<Vec<ClosedTrade>> {
        let query = format!("category=linear&limit={}", limit.min(100));
        let result = self.get_signed("/v5/position/closed-pnl", &query).await?;
        Ok(result["list"].as_array().map(|arr| arr.iter().map(|t| ClosedTrade {
            symbol: t["symbol"].as_str().unwrap_or("").into(),
            side: t["side"].as_str().unwrap_or("").into(),
            qty: parse_f64(&t["qty"]),
            entry_price: parse_f64(&t["avgEntryPrice"]),
            exit_price: parse_f64(&t["avgExitPrice"]),
            closed_pnl: parse_f64(&t["closedPnl"]),
            created_time: t["createdTime"].as_str().and_then(|v| v.parse().ok()).unwrap_or(0),
            updated_time: t["updatedTime"].as_str().and_then(|v| v.parse().ok()).unwrap_or(0),
        }).collect()).unwrap_or_default())
    }

    /// Pasang ulang SL/TP pada posisi yang ketahuan telanjang.
    pub async fn set_trading_stop(&self, symbol: &str, side: &str, entry: f64,
                                  sl_pct: f64, tp_pct: f64) -> Result<Value> {
        let prec = self.get_instrument_precision(MarketCategory::Linear, symbol).await?;
        let (tp, sl) = if side.eq_ignore_ascii_case("Buy") {
            (entry * (1.0 + tp_pct / 100.0), entry * (1.0 - sl_pct / 100.0))
        } else {
            (entry * (1.0 - tp_pct / 100.0), entry * (1.0 + sl_pct / 100.0))
        };
        let payload = json!({
            "category": "linear",
            "symbol": symbol.to_uppercase(),
            "takeProfit": format_step(floor_to_step(tp, prec.tick_size), prec.tick_size),
            "stopLoss": format_step(floor_to_step(sl, prec.tick_size), prec.tick_size),
            "tpslMode": "Full",
            "positionIdx": 0,
        });
        self.post_signed("/v5/position/trading-stop", payload).await
    }

    /// Geser SL ke harga eksplisit (breakeven/trailing), TP dipertahankan.
    pub async fn set_trading_stop_prices(&self, symbol: &str, sl_price: f64, tp_price: f64) -> Result<Value> {
        let prec = self.get_instrument_precision(MarketCategory::Linear, symbol).await?;
        let payload = json!({
            "category": "linear",
            "symbol": symbol.to_uppercase(),
            "takeProfit": format_step(floor_to_step(tp_price, prec.tick_size), prec.tick_size),
            "stopLoss": format_step(floor_to_step(sl_price, prec.tick_size), prec.tick_size),
            "tpslMode": "Full",
            "positionIdx": 0,
        });
        self.post_signed("/v5/position/trading-stop", payload).await
    }

    pub async fn close_linear_position(
        &self,
        symbol: &str,
        current_side: &str,
        size: f64,
    ) -> Result<Value> {
        let close_side = if current_side.eq_ignore_ascii_case("Buy") {
            "Sell"
        } else {
            "Buy"
        };
        let prec = self
            .get_instrument_precision(MarketCategory::Linear, symbol)
            .await?;
        let qty_str = format_step(size, prec.qty_step);

        let payload = json!({
            "category": "linear",
            "symbol": symbol.to_uppercase(),
            "side": close_side,
            "orderType": "Market",
            "qty": qty_str,
            "reduceOnly": true,
        });

        self.post_signed("/v5/order/create", payload).await
    }
}

fn parse_f64(v: &Value) -> f64 {
    if let Some(s) = v.as_str() {
        s.parse::<f64>().unwrap_or(0.0)
    } else if let Some(n) = v.as_f64() {
        n
    } else {
        0.0
    }
}

fn floor_to_step(val: f64, step: f64) -> f64 {
    if step <= 0.0 {
        return val;
    }
    (val / step).floor() * step
}

fn format_step(val: f64, step: f64) -> String {
    let decimals = if step >= 1.0 {
        0
    } else {
        let s = format!("{}", step);
        s.split('.').nth(1).map(|d| d.trim_end_matches('0').len()).unwrap_or(4)
    };
    format!("{:.prec$}", val, prec = decimals)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn screener_filters_usdt_perp_and_sorts_by_turnover() {
        let list = vec![
            json!({"symbol":"BTCUSDT","lastPrice":"100","price24hPcnt":"0.05",
                   "highPrice24h":"110","lowPrice24h":"90","volume24h":"10",
                   "turnover24h":"1000","bid1Price":"99.9","ask1Price":"100.1","fundingRate":"0.0001"}),
            json!({"symbol":"ETHUSDT","lastPrice":"10","price24hPcnt":"-0.02",
                   "highPrice24h":"11","lowPrice24h":"9","volume24h":"100",
                   "turnover24h":"5000","bid1Price":"0","ask1Price":"0","fundingRate":"0"}),
            json!({"symbol":"BTCUSD","lastPrice":"100","turnover24h":"99999"}),
            json!({"symbol":"DEADUSDT","lastPrice":"1","turnover24h":"7777"}),
        ];
        let trading: std::collections::HashSet<String> =
            ["BTCUSDT".to_string(), "ETHUSDT".to_string()].into_iter().collect();
        let rows = parse_screener(&list, Some(&trading));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].symbol, "ETHUSDT"); // turnover terbesar dulu
        assert!(rows[0].spread_pct.is_none()); // bid/ask kosong = tidak diketahui
        assert!((rows[1].change_24h_pct - 5.0).abs() < 1e-9);
        assert!((rows[1].range_24h_pct - 20.0).abs() < 1e-9);
        assert!(rows[1].spread_pct.unwrap() > 0.19);
        // Tanpa instruments: DEADUSDT ikut, BTCUSD tetap tersaring.
        assert_eq!(parse_screener(&list, None).len(), 3);
    }
    #[test]
    fn rate_limit_backoff_doubles_to_cap() {
        assert_eq!(next_backoff(120), 240);
        assert_eq!(next_backoff(480), 900);
        assert_eq!(next_backoff(900), 900);
        assert!(is_rate_limit("Bybit error 10006: Too many visits"));
        assert!(!is_rate_limit("Bybit error 10001: parameter error"));
        assert_eq!(kline_ttl_secs("5"), 60);
        assert_eq!(kline_ttl_secs("15"), 120);
    }
    #[test]
    fn merge_candles_dedupes_and_sorts() {
        let c = |ts: i64| Candle { timestamp: ts, open: 1.0, high: 1.0, low: 1.0, close: 1.0, volume: 1.0 };
        let merged = merge_candles(vec![vec![c(3000), c(2000)], vec![c(2000), c(1000), c(500)]], 1000);
        let ts: Vec<i64> = merged.iter().map(|x| x.timestamp).collect();
        assert_eq!(ts, vec![1000, 2000, 3000]);
    }
}
