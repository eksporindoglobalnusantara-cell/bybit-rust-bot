use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::RwLock;

use crate::bybit::{BybitClient, PositionInfo};
use crate::ws::LiveFeed;
use crate::config::{BotConfig, MarketCategory, StrategyKind};
use crate::news::{fetch_news, NewsGate};
use crate::strategies::{desired_stop_loss, estimate_trade_cost, evaluate_live, SignalAction};

const MAX_LOGS: usize = 120;
const KILL_SWITCH_FILE: &str = "STOP";

#[derive(Debug, Clone, Serialize)]
pub struct LogEntry {
    pub timestamp: String,
    pub level: String,
    pub message: String,
}

pub struct AppState {
    pub config: RwLock<BotConfig>,
    pub running: AtomicBool,
    pub daily_loss_tripped: AtomicBool,
    pub logs: RwLock<VecDeque<LogEntry>>,
    pub started_at: DateTime<Utc>,
    /// Cooldown per simbol + anti entry ganda pada candle yang sama.
    pub last_action: RwLock<HashMap<String, DateTime<Utc>>>,
    pub acted_candle: RwLock<HashMap<String, (i64, String)>>,
    pub day_trades: RwLock<(String, usize)>,
    pub news_cache: RwLock<Option<(DateTime<Utc>, NewsGate)>>,
    /// V4 crash-stop: status + perubahan BTC 1 jam terakhir yang terukur.
    pub crash_active: AtomicBool,
    pub btc_1h_change_pct: RwLock<Option<f64>>,
    last_crash_alert: RwLock<Option<DateTime<Utc>>>,
    /// Harga terbaik per simbol sejak posisi terlihat (trailing).
    pub peak_price: RwLock<HashMap<String, f64>>,
    /// V6 websocket: harga live + status koneksi (fallback REST cache).
    pub live: Arc<LiveFeed>,
    /// Snapshot posisi terakhir dari siklus scan; dipakai trailing live
    /// websocket tanpa menembak REST tiap tick.
    pub positions_cache: RwLock<Vec<PositionInfo>>,
    /// Token SSE dashboard berumur pendek (EventSource tidak bisa header).
    pub sse_tokens: RwLock<HashMap<String, std::time::Instant>>,
    /// Anti-spam log: error yang sama maks 1x per 10 menit.
    last_error_log: RwLock<HashMap<String, DateTime<Utc>>>,
    /// Cache realized PnL: tidak perlu ditanya tiap siklus.
    realized_cache: RwLock<Option<(DateTime<Utc>, f64)>>,
    pub local_ip: String,
    pub port: u16,
    http: reqwest::Client,
}

impl AppState {
    pub fn new(config: BotConfig, local_ip: String, port: u16) -> Arc<Self> {
        Arc::new(Self {
            config: RwLock::new(config),
            running: AtomicBool::new(false),
            daily_loss_tripped: AtomicBool::new(false),
            logs: RwLock::new(VecDeque::with_capacity(MAX_LOGS)),
            started_at: Utc::now(),
            last_action: RwLock::new(HashMap::new()),
            acted_candle: RwLock::new(HashMap::new()),
            day_trades: RwLock::new((String::new(), 0)),
            news_cache: RwLock::new(None),
            crash_active: AtomicBool::new(false),
            btc_1h_change_pct: RwLock::new(None),
            last_crash_alert: RwLock::new(None),
            peak_price: RwLock::new(HashMap::new()),
            live: LiveFeed::new(),
            positions_cache: RwLock::new(Vec::new()),
            sse_tokens: RwLock::new(HashMap::new()),
            last_error_log: RwLock::new(HashMap::new()),
            realized_cache: RwLock::new(None),
            local_ip,
            port,
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .unwrap_or_default(),
        })
    }

    pub async fn push_log(&self, level: &str, msg: impl Into<String>) {
        let entry = LogEntry {
            timestamp: Utc::now().format("%H:%M:%S").to_string(),
            level: level.to_string(),
            message: msg.into(),
        };
        tracing::info!("[{}] {}", entry.level, entry.message);
        let mut logs = self.logs.write().await;
        if logs.len() >= MAX_LOGS {
            logs.pop_back();
        }
        logs.push_front(entry);
    }

    /// Optional Telegram notification (never logs token).
    pub async fn notify_telegram(&self, message: &str) {
        let (token, chat_id) = {
            let cfg = self.config.read().await;
            (cfg.telegram_bot_token.clone(), cfg.telegram_chat_id.clone())
        };
        if token.trim().is_empty() || chat_id.trim().is_empty() {
            return;
        }
        let url = format!("https://api.telegram.org/bot{}/sendMessage", token.trim());
        let body = serde_json::json!({
            "chat_id": chat_id.trim(),
            "text": format!("🦀 Bybit Rust Bot\n{}", message),
        });
        let _ = self.http.post(&url).json(&body).send().await;
    }

    /// Log error dengan dedupe: kunci sama tidak diulang 10 menit.
    pub async fn push_log_dedup(&self, level: &str, key: &str, msg: impl Into<String>) {
        {
            let mut seen = self.last_error_log.write().await;
            if let Some(at) = seen.get(key) {
                if (Utc::now() - *at).num_minutes() < 10 { return; }
            }
            seen.insert(key.to_string(), Utc::now());
        }
        self.push_log(level, msg).await;
    }

    pub async fn news_gate(&self) -> NewsGate {
        if let Some((at, gate)) = self.news_cache.read().await.as_ref() {
            if (Utc::now() - *at).num_minutes() < 15 {
                return gate.clone();
            }
        }
        let gate = fetch_news(&self.http).await;
        *self.news_cache.write().await = Some((Utc::now(), gate.clone()));
        gate
    }

    pub async fn trades_today(&self) -> usize {
        let today = Utc::now().format("%Y-%m-%d").to_string();
        let mut d = self.day_trades.write().await;
        if d.0 != today { *d = (today, 0); }
        d.1
    }

    /// Catat aksi (cooldown + anti-ganda) tanpa menghitung trade harian.
    async fn mark_action(&self, symbol: &str, candle: i64, action: &str) {
        self.last_action.write().await.insert(symbol.to_uppercase(), Utc::now());
        self.acted_candle.write().await
            .insert(symbol.to_uppercase(), (candle, action.to_string()));
    }

    /// Sinyal candle ini sudah dinilai/dilewati: jangan log berulang
    /// tiap pindai 10 detik, dan jangan entry telat di candle yang sama.
    async fn mark_seen(&self, symbol: &str, candle: i64, action: &str) {
        self.acted_candle.write().await
            .insert(symbol.to_uppercase(), (candle, action.to_string()));
    }

    /// Entry baru: aksi + dihitung ke batas trade harian. Penutupan tidak
    /// dihitung, kalau tidak batas 12 scalp habis oleh 6 pulang-pergi.
    async fn mark_trade(&self, symbol: &str, candle: i64, action: &str) {
        self.mark_action(symbol, candle, action).await;
        let today = Utc::now().format("%Y-%m-%d").to_string();
        let mut d = self.day_trades.write().await;
        if d.0 != today { *d = (today, 0); }
        d.1 += 1;
    }

    async fn cooldown_ok(&self, symbol: &str, minutes: u64) -> bool {
        match self.last_action.read().await.get(&symbol.to_uppercase()) {
            Some(at) => (Utc::now() - *at).num_seconds() >= minutes as i64 * 60,
            None => true,
        }
    }

    pub async fn build_client(&self) -> (BybitClient, BotConfig) {
        let cfg = self.config.read().await.clone();
        let (key, secret) = cfg.active_credentials();
        let client = BybitClient::new(cfg.mode, key.to_string(), secret.to_string());
        (client, cfg)
    }
}

pub fn spawn_bot_loop(state: Arc<AppState>) {
    tokio::spawn(async move {
        let mut elapsed_secs: u64 = 0;
        let mut last_scan: Option<std::time::Instant> = None;

        loop {
            // V6: candle TF bot tertutup (websocket confirm) membangunkan
            // scan seketika, maks 1x/10 detik. Entry tetap hanya dari
            // candle tertutup; polling REST tetap jadi fallback bila
            // websocket putus.
            let woke_by_close = tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => false,
                _ = state.live.scan_notify.notified() => true,
            };
            if woke_by_close {
                let gap_ok = last_scan
                    .map(|t| t.elapsed() >= std::time::Duration::from_secs(10))
                    .unwrap_or(true);
                if gap_ok && state.running.load(Ordering::Relaxed)
                    && !Path::new(KILL_SWITCH_FILE).exists() {
                    last_scan = Some(std::time::Instant::now());
                    elapsed_secs = 1;
                    run_scan_cycle(&state).await;
                }
                continue;
            }

            // Kill switch file check (from battle-tested Spot DCA safety)
            if Path::new(KILL_SWITCH_FILE).exists() {
                if state.running.swap(false, Ordering::Relaxed) {
                    let msg = "KILL SWITCH: file STOP terdeteksi, bot berhenti otomatis!";
                    state.push_log("ERROR", msg).await;
                    state.notify_telegram(msg).await;
                }
                elapsed_secs = 0;
                continue;
            }

            if !state.running.load(Ordering::Relaxed) {
                elapsed_secs = 0;
                continue;
            }

            let poll_secs = {
                let cfg = state.config.read().await;
                // Scalp memindai tiap 10 detik supaya candle 1m yang baru
                // tertutup tidak telat; sinyalnya tetap hanya candle tertutup.
                // Sinyal hanya berubah saat candle tertutup; memindai
                // lebih sering hanya membakar kuota API (error 10006).
                // Posisi/SLTP di Bybit tetap menjaga di antaranya.
                if cfg.is_scalp() {
                    if cfg.active_interval() == "1" { 15 } else { 30 }
                } else {
                    cfg.poll_interval_secs.max(60)
                }
            };

            if elapsed_secs == 0 || elapsed_secs >= poll_secs {
                elapsed_secs = 1;
                last_scan = Some(std::time::Instant::now());
                run_scan_cycle(&state).await;
            } else {
                elapsed_secs += 1;
            }
        }
    });
}

async fn run_scan_cycle(state: &Arc<AppState>) {
    let (client, cfg) = state.build_client().await;
    if !cfg.has_active_credentials() {
        state.push_log("WARN", format!(
            "Mode {} aktif, tapi API Key belum diisi. Buka tab Settings.", cfg.mode.label())).await;
        return;
    }
    if cfg.category == MarketCategory::Spot {
        state.push_log("WARN",
            "Auto-trading Spot belum dinyalakan: TP/SL spot Bybit belum terverifikasi. Grid/DCA tampil sebagai rencana demo di dashboard.").await;
        state.running.store(false, Ordering::Relaxed);
        return;
    }

    let open_positions = match client.get_positions(cfg.category).await {
        Ok(p) => p,
        Err(e) => { state.push_log_dedup("ERROR", "positions",
            format!("Gagal baca posisi Bybit: {}", e)).await; return; }
    };

    *state.positions_cache.write().await = open_positions.clone();

    // Posisi telanjang (SL/TP kosong) langsung dipasangi.
    for pos in &open_positions {
        if pos.stop_loss.trim().is_empty() || pos.stop_loss == "0"
            || pos.take_profit.trim().is_empty() || pos.take_profit == "0" {
            match client.set_trading_stop(&pos.symbol, &pos.side, pos.avg_price,
                                          cfg.active_stop_loss_pct(), cfg.active_take_profit_pct()).await {
                Ok(_) => state.push_log("WARN", format!(
                    "{} ketahuan tanpa SL/TP lengkap — sudah dipasangi SL {:.2}% / TP {:.2}%.",
                    pos.symbol, cfg.active_stop_loss_pct(), cfg.active_take_profit_pct())).await,
                Err(e) => state.push_log("ERROR", format!(
                    "Gagal memasang SL/TP {}: {}", pos.symbol, e)).await,
            }
        }
    }

    // V4 breakeven + trailing: SL hanya mengetat sesudah untung >= 1R.
    if cfg.trailing_enabled {
        let mut peaks = state.peak_price.write().await;
        let live_syms: std::collections::HashSet<String> =
            open_positions.iter().map(|p| p.symbol.to_uppercase()).collect();
        peaks.retain(|k, _| live_syms.contains(k));
        for pos in &open_positions {
            let is_long = pos.side == "Buy";
            let mark = if pos.mark_price > 0.0 { pos.mark_price } else { pos.avg_price };
            let peak = peaks.entry(pos.symbol.to_uppercase()).or_insert(mark);
            *peak = if is_long { peak.max(mark) } else { peak.min(mark) };
            let peak = *peak;
            let cur_sl: f64 = pos.stop_loss.parse().unwrap_or(0.0);
            let cur_tp: f64 = pos.take_profit.parse().unwrap_or(0.0);
            if cur_sl <= 0.0 || cur_tp <= 0.0 { continue; }
            let dist = cfg.active_stop_loss_pct();
            if let Some(new_sl) = desired_stop_loss(
                is_long, pos.avg_price, mark, peak, cur_sl,
                dist, dist, cfg.taker_fee_pct * 2.0 + 0.02) {
                match client.set_trading_stop_prices(&pos.symbol, new_sl, cur_tp).await {
                    Ok(_) => {
                        let msg = format!(
                            "{} SL digeser {:.4} -> {:.4} (breakeven/trailing, entry {:.4}, harga terbaik {:.4}). TP tetap {:.4}.",
                            pos.symbol, cur_sl, new_sl, pos.avg_price, peak, cur_tp);
                        state.push_log("SUCCESS", &msg).await;
                        state.notify_telegram(&msg).await;
                    }
                    Err(e) => state.push_log("WARN", format!(
                        "Gagal geser SL {}: {}", pos.symbol, e)).await,
                }
            }
        }
    }

    // Batas rugi harian: realized hari ini (bila API memberi) + berjalan.
    let midnight = Utc::now().date_naive().and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp_millis();
    let realized_today = {
        let cached = state.realized_cache.read().await.clone();
        match cached {
            Some((at, v)) if (Utc::now() - at).num_minutes() < 5 => v,
            _ => {
                let v = client.get_closed_pnl(50).await
                    .map(|v| v.iter().filter(|t| t.updated_time >= midnight).map(|t| t.closed_pnl).sum::<f64>())
                    .unwrap_or(0.0);
                *state.realized_cache.write().await = Some((Utc::now(), v));
                v
            }
        }
    };
    let total_upl: f64 = open_positions.iter().map(|p| p.unrealised_pnl).sum();
    let day_pnl = realized_today + total_upl;
    if cfg.max_daily_loss_usdt > 0.0 && day_pnl <= -cfg.max_daily_loss_usdt {
        state.daily_loss_tripped.store(true, Ordering::Relaxed);
        state.running.store(false, Ordering::Relaxed);
        let msg = format!(
            "AUTO-STOP: PnL hari ini ${:.2} menyentuh batas rugi ${:.2}. Bot berhenti; posisi terbuka tetap dijaga SL/TP-nya.",
            day_pnl, cfg.max_daily_loss_usdt);
        state.push_log("ERROR", &msg).await;
        state.notify_telegram(&msg).await;
        return;
    }
    state.daily_loss_tripped.store(false, Ordering::Relaxed);

    // V4 crash-stop: BTC turun tajam 1 jam -> entry baru berhenti.
    // Penutupan posisi TIDAK diblokir. Gagal ukur = tidak mengarang:
    // status lama dipertahankan dan dicatat.
    let mut crash_block = false;
    if cfg.crash_stop_pct > 0.0 {
        match client.get_klines(cfg.category, "BTCUSDT", "5", 15).await {
            Ok(candles) if candles.len() >= 14 => {
                let latest_closed = candles[candles.len() - 2].close;
                let hour_ago = candles[candles.len() - 14].close;
                if hour_ago > 0.0 {
                    let change = (latest_closed - hour_ago) / hour_ago * 100.0;
                    *state.btc_1h_change_pct.write().await = Some(change);
                    crash_block = change <= -cfg.crash_stop_pct;
                    let was = state.crash_active.swap(crash_block, Ordering::Relaxed);
                    if crash_block && !was {
                        let msg = format!(
                            "CRASH-STOP aktif: BTC {:+.2}% dalam 1 jam (batas -{:.1}%). Entry baru berhenti; posisi terbuka tetap dijaga SL/TP dan sinyal penutupan tetap jalan.",
                            change, cfg.crash_stop_pct);
                        state.push_log("WARN", &msg).await;
                        let mut last = state.last_crash_alert.write().await;
                        if last.map(|t| (Utc::now() - t).num_minutes() >= 60).unwrap_or(true) {
                            *last = Some(Utc::now());
                            drop(last);
                            state.notify_telegram(&msg).await;
                        }
                    } else if !crash_block && was {
                        state.push_log("INFO", format!(
                            "Crash-stop lepas: BTC {:+.2}% dalam 1 jam.", change)).await;
                    }
                }
            }
            Ok(_) => state.push_log("WARN",
                "Crash-stop: candle BTC belum cukup untuk mengukur 1 jam.").await,
            Err(e) => state.push_log_dedup("WARN", "crash-btc", format!(
                "Crash-stop gagal mengukur BTC 1 jam: {}", e)).await,
        }
    } else {
        state.crash_active.store(false, Ordering::Relaxed);
    }

    let gate = state.news_gate().await;
    let (longs_allowed, size_factor) = gate.entry_policy();
    let size = (cfg.effective_order_usdt() * size_factor).max(5.0);
    let mut positions_now = open_positions.len();

    for symbol in &cfg.symbols {
        let candles = match client.get_klines(cfg.category, symbol, cfg.active_interval(), 120).await {
            Ok(c) => c,
            Err(e) => { state.push_log_dedup("ERROR", &format!("kline-{}", symbol),
                format!("Gagal ambil candle {}: {}", symbol, e)).await; continue; }
        };
        // Hanya candle TERTUTUP. HOLD = tidak ada entry, titik.
        let sig = evaluate_live(cfg.active_strategy(), cfg.category, &candles);
        if sig.action == SignalAction::Hold { continue; }
        let action_name = if sig.action == SignalAction::Buy { "BUY" } else { "SELL" };

        // Satu aksi per candle per simbol, walau loop jalan tiap 30 detik.
        if state.acted_candle.read().await.get(&symbol.to_uppercase())
            == Some(&(sig.candle_time, action_name.to_string())) { continue; }
        // Cooldown hanya menahan ENTRY. Menutup posisi tidak boleh
        // ditahan cooldown — itu justru mengunci orang di posisi jelek.
        let existing = open_positions.iter().find(|p| p.symbol.eq_ignore_ascii_case(symbol));

        // Sinyal berlawanan hanya MENUTUP, tidak pernah langsung membalik posisi.
        if let Some(pos) = existing {
            let opposite = (pos.side == "Buy" && sig.action == SignalAction::Sell)
                || (pos.side != "Buy" && sig.action == SignalAction::Buy);
            if opposite {
                let msg = format!("[{}] Tutup {} {} @ ${:.2} — alasan: {}",
                    cfg.mode.label(), if pos.side == "Buy" { "LONG" } else { "SHORT" },
                    symbol, sig.price, sig.reason);
                state.push_log("TRADE", &msg).await;
                match client.close_linear_position(symbol, &pos.side, pos.size).await {
                    Ok(_) => {
                        state.positions_cache.write().await
                            .retain(|p| !p.symbol.eq_ignore_ascii_case(symbol));
                        state.mark_action(symbol, sig.candle_time, action_name).await;
                        state.push_log("SUCCESS", format!(
                            "Posisi {} ditutup. Cooldown {} menit sebelum entry lagi.",
                            symbol, cfg.active_cooldown_minutes())).await;
                        state.notify_telegram(&msg).await;
                    }
                    Err(e) => state.push_log("ERROR", format!("Gagal tutup {}: {}", symbol, e)).await,
                }
            }
            continue; // maks 1 posisi per simbol
        }

        if crash_block {
            state.push_log("WARN", format!(
                "{} {} dilewati: crash-stop BTC aktif.", symbol, action_name)).await;
            state.mark_seen(symbol, sig.candle_time, action_name).await;
            continue;
        }
        if positions_now >= cfg.max_open_positions { continue; }
        if !state.cooldown_ok(symbol, cfg.active_cooldown_minutes()).await {
            state.push_log("INFO", format!(
                "{} {} dilewati: cooldown {} menit belum habis.",
                symbol, action_name, cfg.active_cooldown_minutes())).await;
            state.mark_seen(symbol, sig.candle_time, action_name).await;
            continue;
        }
        if state.trades_today().await >= cfg.active_max_trades_per_day() {
            state.push_log("INFO", format!(
                "Batas {} trade/hari ({}) tercapai, entry baru berhenti sampai besok.",
                cfg.active_max_trades_per_day(), cfg.tempo.label())).await;
            return;
        }
        if cfg.active_strategy() == StrategyKind::SmartValueDca && sig.action == SignalAction::Sell { continue; }
        if sig.action == SignalAction::Buy && !longs_allowed {
            state.push_log("WARN", format!(
                "{} LONG diblokir rem berita ({}): {}", symbol, gate.risk_level, gate.gate_note)).await;
            state.mark_seen(symbol, sig.candle_time, action_name).await;
            continue;
        }

        // Biaya dulu, order kemudian. Scalping mati di fee+spread, jadi
        // keduanya dihitung dari harga hidup dan ditulis apa adanya.
        // Harga/spread dari websocket bila segar (<10 detik); bila putus,
        // fallback ticker REST cache V5. Sinyalnya sendiri tetap dari
        // candle tertutup di atas.
        let live_tick = state.live.get(symbol).await
            .filter(|t| t.is_fresh(10_000) && t.last > 0.0);
        let spread_pct = match &live_tick {
            Some(t) => t.spread_pct(),
            None => client.get_ticker(cfg.category, symbol).await
                .ok().and_then(|t| t.spread_pct()),
        };
        let entry_price = live_tick.as_ref().map(|t| t.last).unwrap_or(sig.price);
        if cfg.is_scalp() && spread_pct.is_none() {
            state.push_log("WARN", format!(
                "{} scalp dilewati: spread bid-ask tidak tersedia, biaya tidak bisa diverifikasi.", symbol)).await;
            state.mark_seen(symbol, sig.candle_time, action_name).await;
            continue;
        }
        if let Some(sp) = spread_pct {
            if sp > cfg.max_spread_pct {
                state.push_log("WARN", format!(
                    "{} dilewati: spread {:.3}% lebih lebar dari batas {:.3}%.",
                    symbol, sp, cfg.max_spread_pct)).await;
                state.mark_seen(symbol, sig.candle_time, action_name).await;
                continue;
            }
        }
        let cost = estimate_trade_cost(size, cfg.leverage, cfg.taker_fee_pct, spread_pct,
                                       cfg.active_stop_loss_pct(), cfg.active_take_profit_pct());
        if cfg.active_take_profit_pct() <= cost.breakeven_pct * 1.5 {
            state.push_log("WARN", format!(
                "{} dilewati: TP {:.2}% terlalu dekat biaya (balik modal saja butuh {:.3}%: fee {:.3}% pulang-pergi + spread {}). Naikkan TP atau jangan scalp di koin ini.",
                symbol, cfg.active_take_profit_pct(), cost.breakeven_pct, cfg.taker_fee_pct * 2.0,
                spread_pct.map(|s| format!("{:.3}%", s)).unwrap_or_else(|| "tidak diketahui".into()))).await;
            continue;
        }

        let side = if sig.action == SignalAction::Buy { "Buy" } else { "Sell" };
        let msg = format!(
            "[{} {}] {} {} @ ${:.2} | margin ${:.2} ({:.1}% modal x{:.1} berita {}), notional ${:.2} {}x | SL {:.2}% TP {:.2}% | biaya est. ${:.3} (fee ${:.3} + spread {}), balik modal {:.3}%, TP bersih est. ${:.2}, SL est. ${:.2} | alasan: {}",
            cfg.mode.label(), cfg.tempo.label(),
            if side == "Buy" { "LONG" } else { "SHORT" }, symbol, entry_price,
            size, cfg.active_position_size_pct(), size_factor, gate.risk_level,
            cost.notional_usdt, cfg.leverage,
            cfg.active_stop_loss_pct(), cfg.active_take_profit_pct(),
            cost.total_cost_usdt, cost.fee_roundtrip_usdt,
            spread_pct.map(|s| format!("{:.3}%", s)).unwrap_or_else(|| "tidak diketahui".into()),
            cost.breakeven_pct, cost.tp_net_est_usdt, cost.sl_loss_est_usdt, sig.reason);
        state.push_log("TRADE", &msg).await;
        match client.place_market_order(cfg.category, symbol, side, size, entry_price,
                                        cfg.active_stop_loss_pct(), cfg.active_take_profit_pct(), cfg.leverage).await {
            Ok(res) => {
                state.mark_trade(symbol, sig.candle_time, action_name).await;
                positions_now += 1;
                let oid = res["orderId"].as_str().unwrap_or("-");
                state.push_log("SUCCESS", format!("Order {} {} sukses, SL/TP terpasang. ID: {}", side, symbol, oid)).await;
                state.notify_telegram(&msg).await;
            }
            Err(e) => state.push_log("ERROR", format!("Order {} {} gagal: {}", side, symbol, e)).await,
        }
    }
}
