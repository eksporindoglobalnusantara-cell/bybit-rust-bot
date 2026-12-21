use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::RwLock;

use crate::bybit::BybitClient;
use crate::config::{BotConfig, MarketCategory, StrategyKind};
use crate::news::{fetch_news, NewsGate};
use crate::strategies::{evaluate_live, SignalAction};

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

    async fn mark_trade(&self, symbol: &str, candle: i64, action: &str) {
        self.last_action.write().await.insert(symbol.to_uppercase(), Utc::now());
        self.acted_candle.write().await
            .insert(symbol.to_uppercase(), (candle, action.to_string()));
        let today = Utc::now().format("%Y-%m-%d").to_string();
        let mut d = self.day_trades.write().await;
        if d.0 != today { *d = (today, 0); }
        d.1 += 1;
    }

    async fn cooldown_ok(&self, symbol: &str, minutes: u64) -> bool {
        match self.last_action.read().await.get(&symbol.to_uppercase()) {
            Some(at) => (Utc::now() - *at).num_minutes() >= minutes as i64,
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

        loop {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;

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
                cfg.poll_interval_secs.max(10)
            };

            if elapsed_secs == 0 || elapsed_secs >= poll_secs {
                elapsed_secs = 1;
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
        Err(e) => { state.push_log("ERROR", format!("Gagal baca posisi Bybit: {}", e)).await; return; }
    };

    // Posisi telanjang (SL/TP kosong) langsung dipasangi.
    for pos in &open_positions {
        if pos.stop_loss.trim().is_empty() || pos.stop_loss == "0"
            || pos.take_profit.trim().is_empty() || pos.take_profit == "0" {
            match client.set_trading_stop(&pos.symbol, &pos.side, pos.avg_price,
                                          cfg.stop_loss_pct, cfg.take_profit_pct).await {
                Ok(_) => state.push_log("WARN", format!(
                    "{} ketahuan tanpa SL/TP lengkap — sudah dipasangi SL {:.2}% / TP {:.2}%.",
                    pos.symbol, cfg.stop_loss_pct, cfg.take_profit_pct)).await,
                Err(e) => state.push_log("ERROR", format!(
                    "Gagal memasang SL/TP {}: {}", pos.symbol, e)).await,
            }
        }
    }

    // Batas rugi harian: realized hari ini (bila API memberi) + berjalan.
    let midnight = Utc::now().date_naive().and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp_millis();
    let realized_today = client.get_closed_pnl(50).await
        .map(|v| v.iter().filter(|t| t.updated_time >= midnight).map(|t| t.closed_pnl).sum::<f64>())
        .unwrap_or(0.0);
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

    let gate = state.news_gate().await;
    let (longs_allowed, size_factor) = gate.entry_policy();
    let size = (cfg.effective_order_usdt() * size_factor).max(5.0);
    let mut positions_now = open_positions.len();

    for symbol in &cfg.symbols {
        let candles = match client.get_klines(cfg.category, symbol, &cfg.interval, 120).await {
            Ok(c) => c,
            Err(e) => { state.push_log("ERROR", format!("Gagal ambil candle {}: {}", symbol, e)).await; continue; }
        };
        // Hanya candle TERTUTUP. HOLD = tidak ada entry, titik.
        let sig = evaluate_live(cfg.strategy, cfg.category, &candles);
        if sig.action == SignalAction::Hold { continue; }
        let action_name = if sig.action == SignalAction::Buy { "BUY" } else { "SELL" };

        // Satu aksi per candle per simbol, walau loop jalan tiap 30 detik.
        if state.acted_candle.read().await.get(&symbol.to_uppercase())
            == Some(&(sig.candle_time, action_name.to_string())) { continue; }
        if !state.cooldown_ok(symbol, cfg.cooldown_minutes).await {
            state.push_log("INFO", format!(
                "{} {} dilewati: cooldown {} menit belum habis.", symbol, action_name, cfg.cooldown_minutes)).await;
            continue;
        }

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
                        state.mark_trade(symbol, sig.candle_time, action_name).await;
                        state.push_log("SUCCESS", format!(
                            "Posisi {} ditutup. Cooldown {} menit sebelum entry lagi.",
                            symbol, cfg.cooldown_minutes)).await;
                        state.notify_telegram(&msg).await;
                    }
                    Err(e) => state.push_log("ERROR", format!("Gagal tutup {}: {}", symbol, e)).await,
                }
            }
            continue; // maks 1 posisi per simbol
        }

        if positions_now >= cfg.max_open_positions { continue; }
        if state.trades_today().await >= cfg.max_trades_per_day {
            state.push_log("INFO", format!(
                "Batas {} trade/hari tercapai, entry baru berhenti sampai besok.", cfg.max_trades_per_day)).await;
            return;
        }
        if cfg.strategy == StrategyKind::SmartValueDca && sig.action == SignalAction::Sell { continue; }
        if sig.action == SignalAction::Buy && !longs_allowed {
            state.push_log("WARN", format!(
                "{} LONG diblokir rem berita ({}): {}", symbol, gate.risk_level, gate.gate_note)).await;
            continue;
        }

        let side = if sig.action == SignalAction::Buy { "Buy" } else { "Sell" };
        let msg = format!(
            "[{}] {} {} @ ${:.2} | margin ${:.2} ({:.1}% modal x{:.1} berita {}) | SL {:.2}% TP {:.2}% | alasan: {}",
            cfg.mode.label(), if side == "Buy" { "LONG" } else { "SHORT" }, symbol, sig.price,
            size, cfg.position_size_pct, size_factor, gate.risk_level,
            cfg.stop_loss_pct, cfg.take_profit_pct, sig.reason);
        state.push_log("TRADE", &msg).await;
        match client.place_market_order(cfg.category, symbol, side, size, sig.price,
                                        cfg.stop_loss_pct, cfg.take_profit_pct, cfg.leverage).await {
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
