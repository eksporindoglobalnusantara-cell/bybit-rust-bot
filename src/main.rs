mod bybit;
mod config;
mod engine;
mod news;
mod strategies;
mod ws;

use axum::{
    extract::{Query, Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tower_http::cors::CorsLayer;
use tower_http::services::ServeDir;

use crate::config::{live_locked, BotConfig, MarketCategory, StrategyKind, TradingMode, UpdateConfigRequest};
use crate::engine::{spawn_bot_loop, AppState};
use crate::strategies::{build_grid_plan, calc_ema, calc_rsi_series, evaluate_live, run_backtest};

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn api_err(code: StatusCode, msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (code, Json(json!({ "ok": false, "error": msg.into() })))
}

fn detect_local_ip() -> String {
    if let Ok(socket) = UdpSocket::bind("0.0.0.0:0") {
        if socket.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = socket.local_addr() {
                return addr.ip().to_string();
            }
        }
    }
    "127.0.0.1".to_string()
}

/// Optional dashboard password check for VPS deployments.
async fn auth_middleware(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let required_pass = {
        let cfg = state.config.read().await;
        cfg.dashboard_password.trim().to_string()
    };

    if required_pass.is_empty() {
        return next.run(req).await;
    }

    let provided = req
        .headers()
        .get("x-bot-pass")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    if provided == required_pass {
        next.run(req).await
    } else {
        (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "auth_required": true, "error": "Password dashboard salah atau belum diisi." })),
        )
            .into_response()
    }
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt().with_env_filter("info").init();

    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8080);

    let local_ip = detect_local_ip();
    let cfg = BotConfig::load();
    let auto_start = std::env::var("AUTO_START")
        .map(|v| v.eq_ignore_ascii_case("true") || v == "1")
        .unwrap_or(false);
    let can_auto_start = auto_start && cfg.has_active_credentials();
    let state = AppState::new(cfg, local_ip.clone(), port);

    if can_auto_start {
        state.running.store(true, Ordering::Relaxed);
        state
            .push_log("SUCCESS", "AUTO_START aktif: Bot langsung berjalan otomatis!")
            .await;
    }

    state
        .push_log(
            "INFO",
            format!(
                "Bybit Rust Bot aktif! Buka di iPhone Safari: http://{}:{}",
                local_ip, port
            ),
        )
        .await;

    spawn_bot_loop(state.clone());
    crate::ws::spawn_ws_loop(state.clone());

    let protected_api = Router::new()
        .route("/status", get(get_status))
        .route("/config", get(get_config).post(update_config))
        .route("/bot/start", post(start_bot))
        .route("/bot/stop", post(stop_bot))
        .route("/account", get(get_account))
        .route("/market", get(get_market))
        .route("/screener", get(get_screener))
        .route("/chart", get(get_chart))
        .route("/history", get(get_history))
        .route("/news", get(get_news))
        .route("/backtest", post(post_backtest))
        .route("/order/manual", post(post_manual_order))
        .route("/position/close", post(post_close_position))
        .route("/telegram/test", post(post_test_telegram))
        .route("/live/token", post(post_live_token))
        .route_layer(middleware::from_fn_with_state(state.clone(), auth_middleware));

    let app = Router::new()
        .route("/api/auth/info", get(get_auth_info))
        .route("/api/live/stream", get(get_live_stream))
        .nest("/api", protected_api)
        .nest_service("/", ServeDir::new("static"))
        .layer(CorsLayer::permissive())
        .with_state(state);

    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    println!("============================================================");
    println!("  BYBIT RUST TRADING BOT + iPHONE PWA DASHBOARD (v2 VPS)");
    println!("============================================================");
    println!("  PC Browser    : http://localhost:{}", port);
    println!("  iPhone Safari : http://{}:{}", local_ip, port);
    println!("  Tips iPhone   : Safari -> Share -> Add to Home Screen");
    println!("============================================================");

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("Failed to bind port");
    axum::serve(listener, app).await.expect("Server error");
}

async fn get_auth_info(State(state): State<Arc<AppState>>) -> ApiResult {
    let cfg = state.config.read().await;
    Ok(Json(json!({
        "ok": true,
        "password_enabled": !cfg.dashboard_password.trim().is_empty(),
    })))
}

async fn get_status(State(state): State<Arc<AppState>>) -> ApiResult {
    let cfg = state.config.read().await;
    let logs = state.logs.read().await;
    let running = state.running.load(Ordering::Relaxed);
    let daily_loss_tripped = state.daily_loss_tripped.load(Ordering::Relaxed);

    Ok(Json(json!({
        "ok": true,
        "running": running,
        "daily_loss_tripped": daily_loss_tripped,
        "mode": cfg.mode,
        "category": cfg.category,
        "strategy": cfg.strategy,
        "strategy_name": cfg.active_strategy().display_name(),
        "tempo": cfg.tempo,
        "active_interval": cfg.active_interval(),
        "active_stop_loss_pct": cfg.active_stop_loss_pct(),
        "active_take_profit_pct": cfg.active_take_profit_pct(),
        "taker_fee_pct": cfg.taker_fee_pct,
        "est_roundtrip_fee_pct": cfg.taker_fee_pct * 2.0,
        "has_credentials": cfg.has_active_credentials(),
        "has_telegram": cfg.has_telegram(),
        "local_url": format!("http://{}:{}", state.local_ip, state.port),
        "uptime_secs": (chrono::Utc::now() - state.started_at).num_seconds(),
        "logs": *logs,
        "trades_today": state.trades_today().await,
        "max_trades_per_day": cfg.active_max_trades_per_day(),
        "cooldown_minutes": cfg.active_cooldown_minutes(),
        "live_locked": live_locked(),
        "crash_stop": {
            "active": state.crash_active.load(Ordering::Relaxed),
            "btc_1h_change_pct": *state.btc_1h_change_pct.read().await,
            "threshold_pct": cfg.crash_stop_pct,
        },
        "trailing_enabled": cfg.trailing_enabled,
        "websocket": {
            "connected": state.live.connected.load(Ordering::Relaxed),
            "last_msg_age_secs": state.live.last_msg_age_secs().await,
            "ticks": state.live.snapshot().await,
            "note": "Harga live websocket Bybit; putus = fallback cache REST. Sinyal entry tetap candle tertutup.",
        },
    })))
}

async fn get_config(State(state): State<Arc<AppState>>) -> ApiResult {
    let cfg = state.config.read().await;
    Ok(Json(json!({
        "ok": true,
        "config": cfg.to_public_view(),
    })))
}

async fn update_config(
    State(state): State<Arc<AppState>>,
    Json(req): Json<UpdateConfigRequest>,
) -> ApiResult {
    let mut cfg = state.config.write().await;

    if req.mode == Some(TradingMode::Live) && live_locked() {
        return Err(api_err(StatusCode::FORBIDDEN,
            "Mode LIVE terkunci di server. Bot ini demo; membuka uang asli butuh ALLOW_LIVE_TRADING=true di server, bukan dari dashboard."));
    }
    if let Some(mode) = req.mode {
        if mode != cfg.mode {
            state.running.store(false, Ordering::Relaxed);
        }
        cfg.mode = mode;
    }
    if let Some(cat) = req.category {
        cfg.category = cat;
    }
    if let Some(strat) = req.strategy {
        cfg.strategy = strat;
    }
    if let Some(syms) = req.symbols {
        let mut cleaned: Vec<String> = Vec::new();
        for sym in syms {
            let sym = sym.trim().to_uppercase();
            if !sym.is_empty() && !cleaned.contains(&sym) { cleaned.push(sym); }
        }
        cleaned.truncate(10); // pagar: maks 10 koin dipantau
        if !cleaned.is_empty() {
            cfg.symbols = cleaned;
        }
    }
    if let Some(interval) = req.interval {
        cfg.interval = interval;
    }
    if let Some(order_usdt) = req.order_usdt {
        cfg.order_usdt = order_usdt.max(5.0);
    }
    if let Some(lev) = req.leverage {
        cfg.leverage = lev.clamp(1, 3);
    }
    if let Some(sl) = req.stop_loss_pct {
        cfg.stop_loss_pct = sl.clamp(0.2, 50.0);
    }
    if let Some(tp) = req.take_profit_pct {
        cfg.take_profit_pct = tp.clamp(0.2, 200.0);
    }
    if let Some(max_pos) = req.max_open_positions {
        cfg.max_open_positions = max_pos.clamp(1, 3);
    }
    if let Some(poll) = req.poll_interval_secs {
        cfg.poll_interval_secs = poll.clamp(10, 3600);
    }
    if let Some(max_cap) = req.max_capital_usdt {
        cfg.max_capital_usdt = max_cap.max(10.0);
    }
    if let Some(max_loss) = req.max_daily_loss_usdt {
        cfg.max_daily_loss_usdt = max_loss.max(1.0);
    }
    if let Some(v) = req.position_size_pct { cfg.position_size_pct = v; }
    if let Some(v) = req.cooldown_minutes { cfg.cooldown_minutes = v; }
    if let Some(v) = req.max_trades_per_day { cfg.max_trades_per_day = v; }
    if let Some(v) = req.grid_levels { cfg.grid_levels = v; }
    if let Some(v) = req.grid_range_pct { cfg.grid_range_pct = v; }
    if let Some(v) = req.tempo { cfg.tempo = v; }
    if let Some(v) = req.scalp_interval { cfg.scalp_interval = v; }
    if let Some(v) = req.scalp_cooldown_minutes { cfg.scalp_cooldown_minutes = v; }
    if let Some(v) = req.scalp_stop_loss_pct { cfg.scalp_stop_loss_pct = v; }
    if let Some(v) = req.scalp_take_profit_pct { cfg.scalp_take_profit_pct = v; }
    if let Some(v) = req.scalp_max_trades_per_day { cfg.scalp_max_trades_per_day = v; }
    if let Some(v) = req.scalp_position_size_pct { cfg.scalp_position_size_pct = v; }
    if let Some(v) = req.taker_fee_pct { cfg.taker_fee_pct = v; }
    if let Some(v) = req.max_spread_pct { cfg.max_spread_pct = v; }
    if let Some(v) = req.crash_stop_pct { cfg.crash_stop_pct = v; }
    if let Some(v) = req.trailing_enabled { cfg.trailing_enabled = v; }
    cfg.sanitize();
    if let Some(k) = req.demo_api_key {
        if !k.trim().is_empty() {
            cfg.demo_api_key = k.trim().to_string();
        }
    }
    if let Some(s) = req.demo_api_secret {
        if !s.trim().is_empty() {
            cfg.demo_api_secret = s.trim().to_string();
        }
    }
    if let Some(k) = req.testnet_api_key {
        if !k.trim().is_empty() {
            cfg.testnet_api_key = k.trim().to_string();
        }
    }
    if let Some(s) = req.testnet_api_secret {
        if !s.trim().is_empty() {
            cfg.testnet_api_secret = s.trim().to_string();
        }
    }
    if let Some(k) = req.live_api_key {
        if !k.trim().is_empty() {
            cfg.live_api_key = k.trim().to_string();
        }
    }
    if let Some(s) = req.live_api_secret {
        if !s.trim().is_empty() {
            cfg.live_api_secret = s.trim().to_string();
        }
    }
    if let Some(t) = req.telegram_bot_token {
        if !t.trim().is_empty() {
            cfg.telegram_bot_token = t.trim().to_string();
        }
    }
    if let Some(c) = req.telegram_chat_id {
        if !c.trim().is_empty() {
            cfg.telegram_chat_id = c.trim().to_string();
        }
    }
    if let Some(p) = req.dashboard_password {
        cfg.dashboard_password = p.trim().to_string();
    }

    if let Err(e) = cfg.save() {
        return Err(api_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal simpan config: {}", e),
        ));
    }

    let view = cfg.to_public_view();
    let mode_label = cfg.mode.label();
    let strat_name = cfg.active_strategy().display_name();
    let tempo_label = cfg.tempo.label();
    let active_tf = cfg.active_interval().to_string();
    drop(cfg);

    state
        .push_log(
            "INFO",
            format!("Config diperbarui: Mode {} | Tempo {} | {} | TF {}",
                    mode_label, tempo_label, strat_name, active_tf),
        )
        .await;

    Ok(Json(json!({ "ok": true, "config": view })))
}

async fn start_bot(State(state): State<Arc<AppState>>) -> ApiResult {
    let cfg = state.config.read().await;
    if !cfg.has_active_credentials() {
        return Err(api_err(
            StatusCode::BAD_REQUEST,
            format!(
                "API Key {} belum diisi! Buka tab Settings dulu.",
                cfg.mode.label()
            ),
        ));
    }
    let mode_label = cfg.mode.label();
    let strat = cfg.active_strategy().display_name();
    let tempo_label = cfg.tempo.label();
    drop(cfg);

    state.running.store(true, Ordering::Relaxed);
    let msg = format!("Bot STARTED [Mode {} | Tempo {} | {}]", mode_label, tempo_label, strat);
    state.push_log("SUCCESS", &msg).await;
    state.notify_telegram(&msg).await;

    Ok(Json(json!({ "ok": true, "running": true })))
}

async fn stop_bot(State(state): State<Arc<AppState>>) -> ApiResult {
    state.running.store(false, Ordering::Relaxed);
    let msg = "Bot STOPPED oleh user.";
    state.push_log("WARN", msg).await;
    state.notify_telegram(msg).await;
    Ok(Json(json!({ "ok": true, "running": false })))
}

async fn post_test_telegram(State(state): State<Arc<AppState>>) -> ApiResult {
    let has_tg = {
        let cfg = state.config.read().await;
        cfg.has_telegram()
    };
    if !has_tg {
        return Err(api_err(
            StatusCode::BAD_REQUEST,
            "Telegram Bot Token / Chat ID belum diisi di Settings.",
        ));
    }
    state
        .notify_telegram("Tes notifikasi berhasil! Bot siap melapor ke iPhone kamu.")
        .await;
    Ok(Json(json!({ "ok": true, "message": "Notifikasi tes terkirim ke Telegram!" })))
}

async fn get_account(State(state): State<Arc<AppState>>) -> ApiResult {
    let (client, cfg) = state.build_client().await;
    if !cfg.has_active_credentials() {
        return Ok(Json(json!({
            "ok": true,
            "connected": false,
            "mode": cfg.mode,
            "message": format!("Belum ada API Key {}. Buka Settings untuk menghubungkan akun Bybit.", cfg.mode.label()),
        })));
    }

    let wallet = client
        .get_wallet_balance()
        .await
        .map_err(|e| api_err(StatusCode::BAD_GATEWAY, format!("{:#}", e)))?;

    let positions = client
        .get_positions(cfg.category)
        .await
        .unwrap_or_default();
    let unrealized: f64 = positions.iter().map(|p| p.unrealised_pnl).sum();
    let midnight = chrono::Utc::now().date_naive().and_hms_opt(0, 0, 0)
        .unwrap().and_utc().timestamp_millis();
    // Realized hanya bila API benar-benar memberi; kalau tidak, null —
    // bukan 0 yang kelihatan seperti "hari ini impas".
    let realized = client.get_closed_pnl(100).await.ok().map(|v|
        v.iter().filter(|t| t.updated_time >= midnight).map(|t| t.closed_pnl).sum::<f64>());

    Ok(Json(json!({
        "ok": true,
        "connected": true,
        "mode": cfg.mode,
        "category": cfg.category,
        "wallet": wallet,
        "positions": positions,
        "today": {
            "realized_pnl": realized,
            "unrealized_pnl": unrealized,
            "total_pnl": realized.map(|r| r + unrealized),
            "note": if realized.is_some() {
                "Realized hari ini (UTC) dari Bybit + PnL berjalan."
            } else {
                "Riwayat PnL tertutup tidak tersedia dari API demo; yang tampil hanya PnL berjalan."
            },
        },
    })))
}

/// Screener semua USDT perpetual dari ticker publik Bybit.
async fn get_screener(State(state): State<Arc<AppState>>) -> ApiResult {
    let (client, cfg) = state.build_client().await;
    let (rows, instruments_checked) = client.get_screener().await
        .map_err(|e| api_err(StatusCode::BAD_GATEWAY,
            format!("Gagal ambil screener Bybit: {}", e)))?;
    Ok(Json(json!({
        "ok": true,
        "count": rows.len(),
        "instruments_checked": instruments_checked,
        "selected": cfg.symbols,
        "fetched_at": chrono::Utc::now().to_rfc3339(),
        "note": if instruments_checked {
            "Semua USDT perpetual berstatus Trading di Bybit, urut turnover 24 jam."
        } else {
            "Status Trading tidak terverifikasi (instruments-info gagal); daftar dari ticker saja, bisa memuat koin yang sudah tidak diperdagangkan."
        },
        "items": rows,
    })))
}

#[derive(Serialize)]
struct MarketRow {
    symbol: String,
    price: f64,
    change_24h_pct: f64,
    signal: strategies::StrategySignal,
    bid: Option<f64>,
    ask: Option<f64>,
    spread_pct: Option<f64>,
    /// Fee pulang-pergi + spread: gerak minimum hanya untuk balik modal.
    est_breakeven_pct: Option<f64>,
    /// Harga dari websocket (<15 detik) vs REST cache.
    live: bool,
    tick_ts_ms: Option<i64>,
}

async fn get_market(State(state): State<Arc<AppState>>) -> ApiResult {
    let (client, cfg) = state.build_client().await;
    let mut rows = Vec::new();

    for sym in &cfg.symbols {
        let candles = client.get_klines(cfg.category, sym, cfg.active_interval(), 120).await;
        let candles = match candles { Ok(c) => c, Err(_) => continue };
        let sig = evaluate_live(cfg.active_strategy(), cfg.category, &candles);
        // Harga live websocket didahulukan; REST ticker hanya fallback
        // (dan tidak ditembak sama sekali selama websocket segar).
        let tick = state.live.get(sym).await.filter(|t| t.is_fresh(15_000) && t.last > 0.0);
        if let Some(t) = tick {
            let spread = t.spread_pct();
            rows.push(MarketRow {
                symbol: t.symbol.clone(),
                price: t.last,
                change_24h_pct: t.change_24h_pct.unwrap_or(0.0),
                signal: sig,
                bid: (t.bid > 0.0).then_some(t.bid),
                ask: (t.ask > 0.0).then_some(t.ask),
                spread_pct: spread,
                est_breakeven_pct: spread.map(|s| cfg.taker_fee_pct * 2.0 + s),
                live: true,
                tick_ts_ms: Some(t.ts_ms),
            });
        } else if let Ok(t) = client.get_ticker(cfg.category, sym).await {
            let spread = t.spread_pct();
            rows.push(MarketRow {
                symbol: t.symbol.clone(),
                price: t.last_price,
                change_24h_pct: (t.price_24h_pcnt * 100.0).round() / 100.0,
                signal: sig,
                bid: (t.bid1_price > 0.0).then_some(t.bid1_price),
                ask: (t.ask1_price > 0.0).then_some(t.ask1_price),
                spread_pct: spread,
                est_breakeven_pct: spread.map(|s| cfg.taker_fee_pct * 2.0 + s),
                live: false,
                tick_ts_ms: None,
            });
        }
    }

    Ok(Json(json!({
        "ok": true,
        "category": cfg.category,
        "interval": cfg.active_interval(),
        "tempo": cfg.tempo,
        "strategy": cfg.active_strategy().display_name(),
        "items": rows,
    })))
}

#[derive(Deserialize)]
struct BacktestRequest {
    symbol: String,
    strategy: StrategyKind,
    category: MarketCategory,
    interval: String,
    candles: Option<usize>,
    /// Rentang historis dalam hari (7-90). Bila diisi, kline diambil
    /// dengan paginasi; `candles` lama tetap didukung.
    days: Option<u32>,
    spread_pct: Option<f64>,
    initial_capital: Option<f64>,
    order_usdt: Option<f64>,
    leverage: Option<u32>,
    stop_loss_pct: Option<f64>,
    take_profit_pct: Option<f64>,
}

fn interval_minutes(interval: &str) -> Option<i64> {
    match interval {
        "1" => Some(1), "3" => Some(3), "5" => Some(5), "15" => Some(15),
        "30" => Some(30), "60" => Some(60), "120" => Some(120),
        "240" => Some(240), "360" => Some(360), "720" => Some(720),
        "D" => Some(1440), "W" => Some(10080),
        _ => None,
    }
}

async fn post_backtest(
    State(state): State<Arc<AppState>>,
    Json(req): Json<BacktestRequest>,
) -> ApiResult {
    let (client, cfg) = state.build_client().await;
    let mins = interval_minutes(&req.interval)
        .ok_or_else(|| api_err(StatusCode::BAD_REQUEST,
            format!("Timeframe '{}' tidak dikenal. Pakai 1, 5, 15, 60, 240, atau D.", req.interval)))?;

    // Batas jelas: maks 90 hari dan maks 30.000 candle per backtest.
    const MAX_CANDLES: usize = 30_000;
    let (candles, meta) = if let Some(days_req) = req.days {
        let days = days_req.clamp(1, 90);
        let wanted = (days as i64 * 1440 / mins) as usize;
        let capped = wanted > MAX_CANDLES;
        let fetch_days = if capped {
            ((MAX_CANDLES as i64 * mins) / 1440).max(1)
        } else { days as i64 };
        let end_ms = chrono::Utc::now().timestamp_millis();
        let start_ms = end_ms - fetch_days * 86_400_000;
        let candles = client
            .get_klines_range(req.category, &req.symbol, &req.interval,
                              start_ms, end_ms, MAX_CANDLES)
            .await
            .map_err(|e| api_err(StatusCode::BAD_GATEWAY,
                format!("Gagal ambil data historis: {}", e)))?;
        if candles.len() < 70 {
            return Err(api_err(StatusCode::BAD_GATEWAY, format!(
                "Data historis {} hanya {} candle — tidak cukup untuk backtest. Coba timeframe lebih besar atau koin lain.",
                req.symbol.to_uppercase(), candles.len())));
        }
        let meta = json!({
            "requested_days": days,
            "fetched_days": fetch_days,
            "candles_wanted": wanted,
            "candles_fetched": candles.len(),
            "truncated": capped,
            "note": if capped {
                format!("Batas {} candle: {} hari TF {} dipotong jadi {} hari terakhir.",
                        MAX_CANDLES, days, req.interval, fetch_days)
            } else if (candles.len() as i64) < wanted as i64 - 2 {
                "Candle yang didapat lebih sedikit dari rentang diminta (koin mungkin baru listing atau data Bybit tidak lengkap).".to_string()
            } else {
                "Rentang penuh terambil dari Bybit.".to_string()
            },
        });
        (candles, meta)
    } else {
        let limit = req.candles.unwrap_or(500).clamp(100, 1000);
        let candles = client
            .get_klines(req.category, &req.symbol, &req.interval, limit)
            .await
            .map_err(|e| api_err(StatusCode::BAD_GATEWAY,
                format!("Gagal ambil data historis: {}", e)))?;
        let meta = json!({ "requested_days": null, "candles_fetched": candles.len(),
                           "truncated": false, "note": "Mode candle terakhir." });
        (candles, meta)
    };

    // Spread estimasi: dari request, atau spread ticker hidup koin itu,
    // atau batas config. Sumbernya dilaporkan, tidak disembunyikan.
    let (spread_pct, spread_source) = if let Some(v) = req.spread_pct {
        (v.clamp(0.0, 2.0), "diatur manual")
    } else {
        match client.get_ticker(req.category, &req.symbol).await
            .ok().and_then(|t| t.spread_pct()) {
            Some(sp) => (sp, "spread ticker hidup saat backtest dijalankan"),
            None => (cfg.max_spread_pct, "spread hidup tidak tersedia; memakai batas maks config"),
        }
    };

    let result = run_backtest(
        &req.symbol,
        req.strategy,
        req.category,
        &req.interval,
        &candles,
        req.initial_capital.unwrap_or(1000.0).max(10.0),
        req.order_usdt.unwrap_or(cfg.order_usdt).max(5.0),
        req.leverage.unwrap_or(cfg.leverage).clamp(1, 3),
        req.stop_loss_pct.unwrap_or(cfg.stop_loss_pct).clamp(0.2, 50.0),
        req.take_profit_pct.unwrap_or(cfg.take_profit_pct).clamp(0.2, 200.0),
        cfg.taker_fee_pct,
        spread_pct,
    );

    Ok(Json(json!({
        "ok": true,
        "result": result,
        "meta": meta,
        "spread_source": spread_source,
    })))
}

#[derive(Deserialize)]
struct ManualOrderRequest {
    symbol: String,
    side: String,
    order_usdt: Option<f64>,
}

async fn post_manual_order(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ManualOrderRequest>,
) -> ApiResult {
    let (client, cfg) = state.build_client().await;
    let ticker = client
        .get_ticker(cfg.category, &req.symbol)
        .await
        .map_err(|e| api_err(StatusCode::BAD_GATEWAY, e.to_string()))?;

    if cfg.mode == TradingMode::Live && live_locked() {
        return Err(api_err(StatusCode::FORBIDDEN, "Mode LIVE terkunci di server."));
    }
    let amount = req.order_usdt.unwrap_or(cfg.effective_order_usdt())
        .clamp(5.0, cfg.max_capital_usdt.max(5.0));

    let res = client
        .place_market_order(
            cfg.category,
            &req.symbol,
            &req.side,
            amount,
            ticker.last_price,
            cfg.active_stop_loss_pct(),
            cfg.active_take_profit_pct(),
            cfg.leverage,
        )
        .await
        .map_err(|e| api_err(StatusCode::BAD_GATEWAY, e.to_string()))?;

    let msg = format!(
        "[MANUAL {}] {} {} ${:.2} @ ${:.2}",
        cfg.mode.label(),
        req.side.to_uppercase(),
        req.symbol.to_uppercase(),
        amount,
        ticker.last_price
    );
    state.push_log("TRADE", &msg).await;
    state.notify_telegram(&msg).await;

    Ok(Json(json!({ "ok": true, "order": res })))
}

#[derive(Deserialize)]
struct ClosePositionRequest {
    symbol: String,
    side: String,
    size: f64,
}

async fn post_close_position(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ClosePositionRequest>,
) -> ApiResult {
    let (client, cfg) = state.build_client().await;
    let res = client
        .close_linear_position(&req.symbol, &req.side, req.size)
        .await
        .map_err(|e| api_err(StatusCode::BAD_GATEWAY, e.to_string()))?;

    state.positions_cache.write().await
        .retain(|p| !p.symbol.eq_ignore_ascii_case(&req.symbol));
    let msg = format!("[{}] Posisi {} ditutup manual.", cfg.mode.label(), req.symbol);
    state.push_log("SUCCESS", &msg).await;
    state.notify_telegram(&msg).await;

    Ok(Json(json!({ "ok": true, "order": res })))
}

#[derive(Deserialize)]
struct SymbolQuery { symbol: Option<String>, interval: Option<String> }

async fn get_chart(State(state): State<Arc<AppState>>, Query(q): Query<SymbolQuery>) -> ApiResult {
    let (client, cfg) = state.build_client().await;
    let symbol = q.symbol.unwrap_or_else(|| cfg.symbols.first().cloned().unwrap_or_else(|| "BTCUSDT".into()))
        .trim().to_uppercase();
    // Timeframe chart bebas dipilih (ala TradingView); sinyal bot tetap
    // dari timeframe aktif bot, dan itu dinyatakan di respons.
    let interval = q.interval
        .filter(|iv| interval_minutes(iv).is_some())
        .unwrap_or_else(|| cfg.active_interval().to_string());
    let candles = client.get_klines(cfg.category, &symbol, &interval, 200).await
        .map_err(|e| api_err(StatusCode::BAD_GATEWAY, format!("Gagal ambil candle {}: {}", symbol, e)))?;
    let closes: Vec<f64> = candles.iter().map(|c| c.close).collect();
    let price = closes.last().copied().unwrap_or(0.0);
    // Sinyal hanya bermakna pada TF aktif bot; TF lain = lihat saja.
    let signal = if interval == cfg.active_interval() {
        Some(evaluate_live(cfg.active_strategy(), cfg.category, &candles))
    } else { None };
    Ok(Json(json!({
        "ok": true, "symbol": symbol, "interval": interval,
        "bot_interval": cfg.active_interval(), "tempo": cfg.tempo,
        "candles": candles,
        "ema9": calc_ema(&closes, 9), "ema21": calc_ema(&closes, 21), "ema50": calc_ema(&closes, 50),
        "rsi14": calc_rsi_series(&closes, 14),
        "grid": build_grid_plan(&symbol, price, cfg.max_capital_usdt, cfg.grid_levels, cfg.grid_range_pct),
        "signal": signal,
    })))
}

async fn get_news(State(state): State<Arc<AppState>>) -> ApiResult {
    let gate = state.news_gate().await;
    let mut v = serde_json::to_value(&gate).unwrap_or_else(|_| json!({}));
    v["ok"] = json!(true);
    Ok(Json(v))
}

async fn get_history(State(state): State<Arc<AppState>>) -> ApiResult {
    let (client, cfg) = state.build_client().await;
    if !cfg.has_active_credentials() {
        return Ok(Json(json!({"ok": true, "available": false,
            "message": "API key demo belum terhubung, riwayat tidak tersedia.", "items": [], "summary": [], "stats": null})));
    }
    match client.get_closed_pnl(100).await {
        Ok(items) => {
            let mut by: std::collections::BTreeMap<String, (f64, usize, i64, i64)> = Default::default();
            for t in &items {
                let e = by.entry(t.symbol.clone()).or_insert((0.0, 0, t.updated_time, t.updated_time));
                e.0 += t.closed_pnl; e.1 += 1;
                e.2 = e.2.min(t.updated_time); e.3 = e.3.max(t.updated_time);
            }
            let summary: Vec<Value> = by.into_iter().map(|(symbol, (pnl, n, first, last))| {
                let days = (((last - first) as f64) / 86_400_000.0).max(1.0);
                json!({"symbol": symbol, "realized_pnl": pnl, "transactions": n,
                       "avg_daily_pnl": pnl / days, "days": days})
            }).collect();
            let wins: Vec<f64> = items.iter().map(|t| t.closed_pnl).filter(|v| *v > 0.0).collect();
            let losses: Vec<f64> = items.iter().map(|t| t.closed_pnl).filter(|v| *v <= 0.0).collect();
            let gross_profit: f64 = wins.iter().sum();
            let gross_loss: f64 = losses.iter().sum();
            let net: f64 = items.iter().map(|t| t.closed_pnl).sum();
            // Saldo asli bila wallet bisa dibaca; null bila tidak.
            let balance = client.get_wallet_balance().await.ok().map(|w| w.total_equity);
            let stats = json!({
                "total_trades": items.len(),
                "winning_trades": wins.len(),
                "losing_trades": losses.len(),
                "win_rate_pct": if items.is_empty() { None } else {
                    Some(wins.len() as f64 / items.len() as f64 * 100.0) },
                "gross_profit": gross_profit,
                "gross_loss": gross_loss,
                "net_pnl": net,
                "profit_factor": if gross_loss < 0.0 {
                    Some(gross_profit / gross_loss.abs()) } else { None },
                "avg_win": if wins.is_empty() { None } else { Some(gross_profit / wins.len() as f64) },
                "avg_loss": if losses.is_empty() { None } else { Some(gross_loss / losses.len() as f64) },
                "best_trade": items.iter().map(|t| t.closed_pnl).fold(f64::MIN, f64::max),
                "worst_trade": items.iter().map(|t| t.closed_pnl).fold(f64::MAX, f64::min),
                "balance": balance,
                "note": "Statistik dari maks 100 trade tertutup terakhir yang diberikan API Bybit, bukan seluruh umur akun.",
            });
            Ok(Json(json!({"ok": true, "available": true,
                "message": "Riwayat PnL tertutup asli dari Bybit.", "items": items,
                "summary": summary, "stats": stats})))
        }
        Err(e) => Ok(Json(json!({"ok": true, "available": false,
            "message": format!("Riwayat PnL tidak tersedia dari API demo: {}", e),
            "items": [], "summary": [], "stats": null}))),
    }
}

/// Token SSE berumur 10 menit. EventSource tidak bisa mengirim header
/// password, jadi dashboard menukar password (header, sekali) dengan
/// token pendek ini; password sendiri tidak pernah masuk URL.
async fn post_live_token(State(state): State<Arc<AppState>>) -> ApiResult {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default().as_nanos().hash(&mut h);
    std::process::id().hash(&mut h);
    state.started_at.timestamp_nanos_opt().unwrap_or(0).hash(&mut h);
    let token = format!("{:016x}{:016x}", h.finish(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default().as_nanos() as u64);
    let mut tokens = state.sse_tokens.write().await;
    tokens.retain(|_, at| at.elapsed() < std::time::Duration::from_secs(600));
    tokens.insert(token.clone(), std::time::Instant::now());
    Ok(Json(json!({ "ok": true, "token": token, "expires_in_secs": 600 })))
}

#[derive(Deserialize)]
struct LiveStreamQuery { token: Option<String> }

/// SSE harga live ke dashboard: snapshot awal, lalu tick/kline/status
/// dari websocket Bybit. Keep-alive 15 detik.
async fn get_live_stream(
    State(state): State<Arc<AppState>>,
    Query(q): Query<LiveStreamQuery>,
) -> Response {
    let pass_set = {
        let cfg = state.config.read().await;
        !cfg.dashboard_password.trim().is_empty()
    };
    if pass_set {
        let ok = match &q.token {
            Some(t) => state.sse_tokens.read().await.get(t)
                .map(|at| at.elapsed() < std::time::Duration::from_secs(600))
                .unwrap_or(false),
            None => false,
        };
        if !ok {
            return (StatusCode::UNAUTHORIZED,
                Json(json!({ "ok": false, "auth_required": true,
                             "error": "Token live tidak valid/kedaluwarsa." })))
                .into_response();
        }
    }
    use axum::response::sse::{Event, KeepAlive, Sse};
    let snapshot = json!({
        "type": "snapshot",
        "connected": state.live.connected.load(Ordering::Relaxed),
        "ticks": state.live.snapshot().await,
    }).to_string();
    let rx = state.live.tx.subscribe();
    let stream = futures_util::stream::unfold(
        (rx, Some(snapshot)),
        |(mut rx, first)| async move {
            if let Some(s) = first {
                return Some((Ok::<_, std::convert::Infallible>(
                    Event::default().data(s)), (rx, None)));
            }
            loop {
                match rx.recv().await {
                    Ok(msg) => return Some((Ok(Event::default().data(msg)), (rx, None))),
                    // Tertinggal jauh: lewati, tick berikutnya menyusul.
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                }
            }
        },
    );
    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(std::time::Duration::from_secs(15)))
        .into_response()
}
