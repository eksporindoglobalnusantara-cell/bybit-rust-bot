//! Websocket publik Bybit (V6): harga real-time tanpa membakar kuota REST.
//!
//! - Subscribe `tickers.{symbol}` + `kline.{interval}.{symbol}` untuk
//!   simbol terpilih (maks 10) di kategori aktif.
//! - Harga live dipakai untuk: tampilan dashboard (SSE), spread/entry
//!   price saat order, dan breakeven/trailing yang bereaksi seketika.
//! - Sinyal ENTRY tetap hanya dari candle TERTUTUP lewat REST
//!   (`evaluate_live` membuang candle berjalan). Candle yang baru
//!   tertutup (confirm=true) hanya membangunkan engine lebih cepat;
//!   keputusannya tetap dari data tertutup yang sama.
//! - TP/SL posisi sudah terpasang di server Bybit, jadi keduanya memang
//!   bereaksi real-time tanpa bot; yang ditambah di sini trailing-nya.
//! - Putus = reconnect backoff 2 -> 60 detik, heartbeat ping 20 detik,
//!   tidak ada pesan 45 detik = sambung ulang. Selama putus, dashboard
//!   dan engine jatuh kembali ke cache REST V5 (tidak ada spam REST).
//! - Memori kecil: satu tick terakhir per simbol, broadcast terbatas.

use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, Notify, RwLock};
use tokio_tungstenite::tungstenite::Message;

use crate::config::MarketCategory;
use crate::engine::AppState;
use crate::strategies::desired_stop_loss;

#[derive(Debug, Clone, Serialize)]
pub struct LiveTick {
    pub symbol: String,
    pub last: f64,
    pub bid: f64,
    pub ask: f64,
    pub mark: f64,
    pub change_24h_pct: Option<f64>,
    pub ts_ms: i64,
}

impl LiveTick {
    pub fn spread_pct(&self) -> Option<f64> {
        if self.bid > 0.0 && self.ask > self.bid {
            Some((self.ask - self.bid) / ((self.ask + self.bid) / 2.0) * 100.0)
        } else {
            None
        }
    }
    pub fn is_fresh(&self, max_age_ms: i64) -> bool {
        Utc::now().timestamp_millis() - self.ts_ms <= max_age_ms
    }
}

pub struct LiveFeed {
    ticks: RwLock<HashMap<String, LiveTick>>,
    pub connected: AtomicBool,
    last_msg_ms: RwLock<Option<i64>>,
    /// Event JSON untuk SSE dashboard (tick/kline/status).
    pub tx: broadcast::Sender<String>,
    /// Candle tertutup -> bangunkan engine (entry tetap candle tertutup).
    pub scan_notify: Notify,
    last_broadcast: RwLock<HashMap<String, Instant>>,
    last_trailing_move: RwLock<HashMap<String, Instant>>,
}

impl LiveFeed {
    pub fn new() -> Arc<Self> {
        let (tx, _) = broadcast::channel(256);
        Arc::new(Self {
            ticks: RwLock::new(HashMap::new()),
            connected: AtomicBool::new(false),
            last_msg_ms: RwLock::new(None),
            tx,
            scan_notify: Notify::new(),
            last_broadcast: RwLock::new(HashMap::new()),
            last_trailing_move: RwLock::new(HashMap::new()),
        })
    }

    pub async fn get(&self, symbol: &str) -> Option<LiveTick> {
        self.ticks.read().await.get(&symbol.to_uppercase()).cloned()
    }

    pub async fn snapshot(&self) -> Vec<LiveTick> {
        let mut v: Vec<LiveTick> = self.ticks.read().await.values().cloned().collect();
        v.sort_by(|a, b| a.symbol.cmp(&b.symbol));
        v
    }

    pub async fn last_msg_age_secs(&self) -> Option<i64> {
        self.last_msg_ms.read().await
            .map(|ms| (Utc::now().timestamp_millis() - ms) / 1000)
    }

    fn emit(&self, v: Value) {
        let _ = self.tx.send(v.to_string());
    }

    /// Broadcast dibatasi per kunci supaya dashboard HP tidak kebanjiran
    /// (tickers Bybit bisa datang ~10x/detik per simbol).
    async fn emit_throttled(&self, key: &str, min_gap: Duration, v: Value) {
        {
            let mut last = self.last_broadcast.write().await;
            if let Some(at) = last.get(key) {
                if at.elapsed() < min_gap { return; }
            }
            last.insert(key.to_string(), Instant::now());
        }
        self.emit(v);
    }
}

/// Backoff reconnect websocket: 2 -> 4 -> ... -> maks 60 detik.
pub fn next_ws_backoff(current: u64) -> u64 {
    if current == 0 { 2 } else { (current * 2).min(60) }
}

pub fn ws_url(category: MarketCategory) -> &'static str {
    match category {
        MarketCategory::Linear => "wss://stream.bybit.com/v5/public/linear",
        MarketCategory::Spot => "wss://stream.bybit.com/v5/public/spot",
    }
}

pub fn subscribe_args(symbols: &[String], interval: &str) -> Vec<String> {
    let mut args = Vec::new();
    for s in symbols.iter().take(10) {
        args.push(format!("tickers.{}", s.to_uppercase()));
        args.push(format!("kline.{}.{}", interval, s.to_uppercase()));
    }
    args
}

fn parse_num(v: &Value) -> Option<f64> {
    match v {
        Value::String(s) if !s.is_empty() => s.parse().ok(),
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

/// Gabung pesan tickers (snapshot lengkap / delta sebagian) ke tick lama.
/// Field kosong di delta TIDAK menimpa nilai lama dengan nol.
pub fn merge_ticker(prev: Option<&LiveTick>, symbol: &str, data: &Value, ts_ms: i64) -> LiveTick {
    let mut t = prev.cloned().unwrap_or(LiveTick {
        symbol: symbol.to_uppercase(), last: 0.0, bid: 0.0, ask: 0.0,
        mark: 0.0, change_24h_pct: None, ts_ms,
    });
    if let Some(v) = parse_num(&data["lastPrice"]) { t.last = v; }
    if let Some(v) = parse_num(&data["bid1Price"]) { t.bid = v; }
    if let Some(v) = parse_num(&data["ask1Price"]) { t.ask = v; }
    if let Some(v) = parse_num(&data["markPrice"]) { t.mark = v; }
    if let Some(v) = parse_num(&data["price24hPcnt"]) { t.change_24h_pct = Some(v * 100.0); }
    t.ts_ms = ts_ms;
    t
}

pub fn spawn_ws_loop(state: Arc<AppState>) {
    tokio::spawn(async move {
        let mut backoff: u64 = 0;
        loop {
            let started = Instant::now();
            match run_connection(&state).await {
                Ok(()) => {} // config berubah / belum ada simbol: sambung ulang bersih
                Err(e) => {
                    let raw = e.to_string();
                    let friendly = if raw.contains("InvalidContentType")
                        || raw.contains("403") || raw.contains("Forbidden") {
                        format!("Bybit menolak koneksi websocket dari IP server ini (kemungkinan blokir wilayah). [{}]", raw)
                    } else { raw };
                    state.push_log_dedup("WARN", "ws-bybit", format!(
                        "Websocket Bybit putus: {}. Dashboard/engine memakai cache REST selama putus; sambung ulang otomatis.", friendly)).await;
                }
            }
            state.live.connected.store(false, Ordering::Relaxed);
            state.live.emit(json!({"type": "status", "connected": false}));
            // Sambungan yang sempat hidup lama = backoff direset.
            if started.elapsed() > Duration::from_secs(60) { backoff = 0; }
            backoff = next_ws_backoff(backoff);
            tokio::time::sleep(Duration::from_secs(backoff)).await;
        }
    });
}

async fn run_connection(state: &Arc<AppState>) -> anyhow::Result<()> {
    let (symbols, category, interval) = {
        let cfg = state.config.read().await;
        (cfg.symbols.clone(), cfg.category, cfg.active_interval().to_string())
    };
    if symbols.is_empty() {
        tokio::time::sleep(Duration::from_secs(10)).await;
        return Ok(());
    }
    let url = ws_url(category);
    let (mut ws, _) = tokio::time::timeout(
        Duration::from_secs(15),
        tokio_tungstenite::connect_async(url),
    ).await.map_err(|_| anyhow::anyhow!("timeout menyambung ke {}", url))??;

    let sub = json!({"op": "subscribe", "args": subscribe_args(&symbols, &interval)});
    ws.send(Message::Text(sub.to_string().into())).await?;

    state.live.connected.store(true, Ordering::Relaxed);
    state.live.emit(json!({"type": "status", "connected": true}));
    state.push_log("INFO", format!(
        "Websocket Bybit tersambung: harga live {} (tickers + kline TF {}). Sinyal entry tetap candle tertutup.",
        symbols.join(", "), interval)).await;

    let mut ping = tokio::time::interval(Duration::from_secs(20));
    ping.tick().await; // lewati tick pertama yang langsung
    let mut cfg_check = tokio::time::interval(Duration::from_secs(10));
    cfg_check.tick().await;
    let mut last_msg = Instant::now();

    loop {
        tokio::select! {
            _ = ping.tick() => {
                // Heartbeat aplikasi Bybit: {"op":"ping"} -> {"op":"pong"}.
                ws.send(Message::Text(json!({"op": "ping"}).to_string().into())).await?;
                if last_msg.elapsed() > Duration::from_secs(45) {
                    return Err(anyhow::anyhow!("tidak ada pesan 45 detik (koneksi mati diam-diam)"));
                }
            }
            _ = cfg_check.tick() => {
                let cfg = state.config.read().await;
                if cfg.symbols != symbols || cfg.category != category
                    || cfg.active_interval() != interval {
                    return Ok(()); // resubscribe dengan config baru
                }
            }
            msg = ws.next() => {
                let msg = match msg {
                    Some(Ok(m)) => m,
                    Some(Err(e)) => return Err(e.into()),
                    None => return Err(anyhow::anyhow!("server menutup koneksi")),
                };
                last_msg = Instant::now();
                *state.live.last_msg_ms.write().await = Some(Utc::now().timestamp_millis());
                match msg {
                    Message::Text(text) => handle_text(state, &text, &interval).await,
                    Message::Ping(payload) => { let _ = ws.send(Message::Pong(payload)).await; }
                    Message::Close(_) => return Err(anyhow::anyhow!("server mengirim close")),
                    _ => {}
                }
            }
        }
    }
}

async fn handle_text(state: &Arc<AppState>, text: &str, interval: &str) {
    let v: Value = match serde_json::from_str(text) { Ok(v) => v, Err(_) => return };
    let topic = match v["topic"].as_str() { Some(t) => t.to_string(), None => return };
    let ts_ms = v["ts"].as_i64().unwrap_or_else(|| Utc::now().timestamp_millis());

    if let Some(symbol) = topic.strip_prefix("tickers.") {
        let symbol = symbol.to_uppercase();
        let tick = {
            let prev = state.live.ticks.read().await.get(&symbol).cloned();
            merge_ticker(prev.as_ref(), &symbol, &v["data"], ts_ms)
        };
        if tick.last <= 0.0 { return; }
        state.live.ticks.write().await.insert(symbol.clone(), tick.clone());
        state.live.emit_throttled(
            &format!("tick-{}", symbol), Duration::from_millis(250),
            json!({"type": "tick", "tick": tick})).await;
        maybe_trailing(state, &tick).await;
    } else if topic.starts_with("kline.") {
        // topic: kline.{interval}.{symbol}
        let parts: Vec<&str> = topic.splitn(3, '.').collect();
        if parts.len() != 3 { return; }
        let symbol = parts[2].to_uppercase();
        if let Some(k) = v["data"].as_array().and_then(|a| a.last()) {
            let confirm = k["confirm"].as_bool().unwrap_or(false);
            let close = parse_num(&k["close"]).unwrap_or(0.0);
            if close > 0.0 {
                // Harga live dari candle berjalan hanya untuk tampilan +
                // trailing; entry TIDAK pernah dari sini.
                let mut ticks = state.live.ticks.write().await;
                if let Some(t) = ticks.get_mut(&symbol) {
                    t.last = close;
                    t.ts_ms = ts_ms;
                }
            }
            let ev = json!({
                "type": "kline", "symbol": symbol, "interval": parts[1],
                "start": k["start"], "open": parse_num(&k["open"]),
                "high": parse_num(&k["high"]), "low": parse_num(&k["low"]),
                "close": close, "confirm": confirm,
            });
            if confirm {
                state.live.emit(ev);
                if parts[1] == interval {
                    // Candle TF bot baru tertutup: bangunkan engine sekarang,
                    // bukan menunggu polling. Keputusan tetap dari REST
                    // candle tertutup (evaluate_live).
                    state.live.scan_notify.notify_one();
                }
            } else {
                state.live.emit_throttled(
                    &format!("kline-{}", symbol), Duration::from_millis(500), ev).await;
            }
        }
    }
}

/// Breakeven/trailing bereaksi harga live. Hanya saat bot RUNNING dan
/// trailing aktif (sama seperti siklus scan), SL hanya mengetat
/// (`desired_stop_loss`), geser maks 1x/10 detik per simbol.
async fn maybe_trailing(state: &Arc<AppState>, tick: &LiveTick) {
    if !state.running.load(Ordering::Relaxed) { return; }
    let cfg = state.config.read().await.clone();
    if !cfg.trailing_enabled { return; }
    let pos = {
        let cache = state.positions_cache.read().await;
        cache.iter().find(|p| p.symbol.eq_ignore_ascii_case(&tick.symbol)).cloned()
    };
    let pos = match pos { Some(p) => p, None => return };
    let is_long = pos.side == "Buy";
    let mark = if tick.mark > 0.0 { tick.mark } else { tick.last };
    if mark <= 0.0 { return; }
    let peak = {
        let mut peaks = state.peak_price.write().await;
        let e = peaks.entry(tick.symbol.clone()).or_insert(mark);
        *e = if is_long { e.max(mark) } else { e.min(mark) };
        *e
    };
    let cur_sl: f64 = pos.stop_loss.parse().unwrap_or(0.0);
    let cur_tp: f64 = pos.take_profit.parse().unwrap_or(0.0);
    if cur_sl <= 0.0 || cur_tp <= 0.0 { return; }
    let dist = cfg.active_stop_loss_pct();
    let new_sl = match desired_stop_loss(
        is_long, pos.avg_price, mark, peak, cur_sl,
        dist, dist, cfg.taker_fee_pct * 2.0 + 0.02) {
        Some(v) => v,
        None => return,
    };
    {
        let mut last = state.live.last_trailing_move.write().await;
        if let Some(at) = last.get(&tick.symbol) {
            if at.elapsed() < Duration::from_secs(10) { return; }
        }
        last.insert(tick.symbol.clone(), Instant::now());
    }
    let state = state.clone();
    let symbol = tick.symbol.clone();
    tokio::spawn(async move {
        let (client, _) = state.build_client().await;
        match client.set_trading_stop_prices(&symbol, new_sl, cur_tp).await {
            Ok(_) => {
                {
                    let mut cache = state.positions_cache.write().await;
                    if let Some(p) = cache.iter_mut().find(|p| p.symbol.eq_ignore_ascii_case(&symbol)) {
                        p.stop_loss = format!("{}", new_sl);
                    }
                }
                let msg = format!(
                    "{} SL digeser {:.4} -> {:.4} (trailing live websocket, entry {:.4}, harga terbaik {:.4}). TP tetap {:.4}.",
                    symbol, cur_sl, new_sl, pos.avg_price, peak, cur_tp);
                state.push_log("SUCCESS", &msg).await;
                state.notify_telegram(&msg).await;
            }
            Err(e) => state.push_log_dedup("WARN", &format!("trailing-{}", symbol),
                format!("Gagal geser SL {} (trailing live): {}", symbol, e)).await,
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ws_backoff_doubles_to_cap() {
        assert_eq!(next_ws_backoff(0), 2);
        assert_eq!(next_ws_backoff(2), 4);
        assert_eq!(next_ws_backoff(32), 60);
        assert_eq!(next_ws_backoff(60), 60);
    }

    #[test]
    fn subscribe_args_tickers_and_kline_per_symbol() {
        let args = subscribe_args(&["btcusdt".into(), "ETHUSDT".into()], "5");
        assert_eq!(args, vec!["tickers.BTCUSDT", "kline.5.BTCUSDT",
                              "tickers.ETHUSDT", "kline.5.ETHUSDT"]);
        let many: Vec<String> = (0..15).map(|i| format!("S{}USDT", i)).collect();
        assert_eq!(subscribe_args(&many, "1").len(), 20); // maks 10 simbol
    }

    #[test]
    fn ticker_delta_merges_without_zeroing() {
        let snap = json!({"symbol":"BTCUSDT","lastPrice":"100","bid1Price":"99.9",
                          "ask1Price":"100.1","markPrice":"100.05","price24hPcnt":"0.02"});
        let t = merge_ticker(None, "BTCUSDT", &snap, 1000);
        assert_eq!(t.last, 100.0);
        assert!((t.change_24h_pct.unwrap() - 2.0).abs() < 1e-9);
        assert!(t.spread_pct().unwrap() > 0.19);
        // Delta sebagian + field kosong tidak boleh menolkan bid/ask.
        let delta = json!({"symbol":"BTCUSDT","lastPrice":"101","bid1Price":""});
        let t2 = merge_ticker(Some(&t), "BTCUSDT", &delta, 2000);
        assert_eq!(t2.last, 101.0);
        assert_eq!(t2.bid, 99.9);
        assert_eq!(t2.ask, 100.1);
        assert_eq!(t2.ts_ms, 2000);
    }
}
