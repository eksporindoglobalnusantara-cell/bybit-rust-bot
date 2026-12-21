use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::RwLock;

use crate::bybit::BybitClient;
use crate::config::{BotConfig, MarketCategory, StrategyKind};
use crate::strategies::{evaluate_strategy, SignalAction};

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
        state
            .push_log(
                "WARN",
                format!(
                    "Mode {} aktif, tapi API Key belum diisi. Masuk ke tab Settings untuk mengisi API Key.",
                    cfg.mode.label()
                ),
            )
            .await;
        return;
    }

    let open_positions = match client.get_positions(cfg.category).await {
        Ok(p) => p,
        Err(e) => {
            state
                .push_log("ERROR", format!("Gagal baca posisi Bybit: {}", e))
                .await;
            return;
        }
    };

    // Hard safety guard #1: Daily Loss Limit (unrealized PnL check)
    let total_upl: f64 = open_positions.iter().map(|p| p.unrealised_pnl).sum();
    if cfg.max_daily_loss_usdt > 0.0 && total_upl <= -cfg.max_daily_loss_usdt {
        if !state.daily_loss_tripped.swap(true, Ordering::Relaxed) {
            let msg = format!(
                "AUTO-STOP ENTRY: Rugi berjalan (${:.2}) menyentuh batas Max Daily Loss (${:.2}). Entri baru diblokir!",
                total_upl, cfg.max_daily_loss_usdt
            );
            state.push_log("WARN", &msg).await;
            state.notify_telegram(&msg).await;
        }
    } else if total_upl > -cfg.max_daily_loss_usdt * 0.5 {
        state.daily_loss_tripped.store(false, Ordering::Relaxed);
    }

    // Hard safety guard #2: Max Capital Limit
    let est_used_capital = open_positions.len() as f64 * cfg.order_usdt;
    let capital_available = est_used_capital + cfg.order_usdt <= cfg.max_capital_usdt + 1e-6;
    let entries_blocked = state.daily_loss_tripped.load(Ordering::Relaxed) || !capital_available;

    for symbol in &cfg.symbols {
        let candles = match client.get_klines(cfg.category, symbol, &cfg.interval, 120).await {
            Ok(c) => c,
            Err(e) => {
                state
                    .push_log("ERROR", format!("Gagal ambil candle {}: {}", symbol, e))
                    .await;
                continue;
            }
        };

        let sig = evaluate_strategy(cfg.strategy, cfg.category, &candles);

        match sig.action {
            SignalAction::Hold => {}
            SignalAction::Buy => {
                if entries_blocked {
                    state
                        .push_log(
                            "WARN",
                            format!("{} sinyal BUY diblokir oleh batas keamanan (Max Capital / Daily Loss).", symbol),
                        )
                        .await;
                    continue;
                }

                let already_open = open_positions
                    .iter()
                    .any(|p| p.symbol.eq_ignore_ascii_case(symbol));

                if already_open {
                    continue;
                }

                if cfg.category == MarketCategory::Linear
                    && open_positions.len() >= cfg.max_open_positions
                {
                    state
                        .push_log(
                            "WARN",
                            format!(
                                "{} sinyal BUY dilewati (batas maks {} posisi tercapai)",
                                symbol, cfg.max_open_positions
                            ),
                        )
                        .await;
                    continue;
                }

                let trade_msg = format!(
                    "[{}] BUY {} @ ${:.2} (${:.0}) — {}",
                    cfg.mode.label(),
                    symbol,
                    sig.price,
                    cfg.order_usdt,
                    sig.reason
                );
                state.push_log("TRADE", &trade_msg).await;

                match client
                    .place_market_order(
                        cfg.category,
                        symbol,
                        "Buy",
                        cfg.order_usdt,
                        sig.price,
                        cfg.stop_loss_pct,
                        cfg.take_profit_pct,
                        cfg.leverage,
                    )
                    .await
                {
                    Ok(res) => {
                        let oid = res["orderId"].as_str().unwrap_or("-");
                        let ok_msg = format!("Order BUY {} sukses! ID: {}", symbol, oid);
                        state.push_log("SUCCESS", &ok_msg).await;
                        state.notify_telegram(&format!("{}\n{}", trade_msg, ok_msg)).await;
                    }
                    Err(e) => {
                        state
                            .push_log("ERROR", format!("Order BUY {} gagal: {}", symbol, e))
                            .await;
                    }
                }
            }
            SignalAction::Sell => {
                if cfg.category == MarketCategory::Linear {
                    if let Some(pos) = open_positions
                        .iter()
                        .find(|p| p.symbol.eq_ignore_ascii_case(symbol) && p.side == "Buy")
                    {
                        let close_msg = format!(
                            "[{}] Tutup LONG {} @ ${:.2} ({})",
                            cfg.mode.label(),
                            symbol,
                            sig.price,
                            sig.reason
                        );
                        state.push_log("TRADE", &close_msg).await;
                        match client.close_linear_position(symbol, &pos.side, pos.size).await {
                            Ok(_) => {
                                state
                                    .push_log("SUCCESS", format!("Posisi LONG {} ditutup.", symbol))
                                    .await;
                                state.notify_telegram(&close_msg).await;
                            }
                            Err(e) => {
                                state
                                    .push_log("ERROR", format!("Gagal tutup LONG {}: {}", symbol, e))
                                    .await;
                            }
                        }
                        continue;
                    }

                    if cfg.strategy == StrategyKind::SmartValueDca || entries_blocked {
                        continue;
                    }

                    let already_open = open_positions
                        .iter()
                        .any(|p| p.symbol.eq_ignore_ascii_case(symbol));
                    if already_open || open_positions.len() >= cfg.max_open_positions {
                        continue;
                    }

                    let trade_msg = format!(
                        "[{}] SHORT {} @ ${:.2} (${:.0}) — {}",
                        cfg.mode.label(),
                        symbol,
                        sig.price,
                        cfg.order_usdt,
                        sig.reason
                    );
                    state.push_log("TRADE", &trade_msg).await;

                    match client
                        .place_market_order(
                            cfg.category,
                            symbol,
                            "Sell",
                            cfg.order_usdt,
                            sig.price,
                            cfg.stop_loss_pct,
                            cfg.take_profit_pct,
                            cfg.leverage,
                        )
                        .await
                    {
                        Ok(res) => {
                            let oid = res["orderId"].as_str().unwrap_or("-");
                            let ok_msg = format!("Order SHORT {} sukses! ID: {}", symbol, oid);
                            state.push_log("SUCCESS", &ok_msg).await;
                            state.notify_telegram(&format!("{}\n{}", trade_msg, ok_msg)).await;
                        }
                        Err(e) => {
                            state
                                .push_log("ERROR", format!("Order SHORT {} gagal: {}", symbol, e))
                                .await;
                        }
                    }
                } else {
                    state
                        .push_log(
                            "INFO",
                            format!(
                                "[SPOT] Sinyal SELL {} @ ${:.2} ({})",
                                symbol, sig.price, sig.reason
                            ),
                        )
                        .await;
                }
            }
        }
    }
}
