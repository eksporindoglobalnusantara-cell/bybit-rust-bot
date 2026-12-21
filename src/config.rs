use serde::{Deserialize, Serialize};
use std::path::Path;

pub const CONFIG_FILE: &str = "bot_config.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TradingMode {
    Demo,
    Testnet,
    Live,
}

impl TradingMode {
    pub fn base_url(&self) -> &'static str {
        match self {
            TradingMode::Demo => "https://api-demo.bybit.com",
            TradingMode::Testnet => "https://api-testnet.bybit.com",
            TradingMode::Live => "https://api.bybit.com",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            TradingMode::Demo => "DEMO",
            TradingMode::Testnet => "TESTNET",
            TradingMode::Live => "LIVE",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MarketCategory {
    Spot,
    Linear,
}

impl MarketCategory {
    pub fn as_bybit_str(&self) -> &'static str {
        match self {
            MarketCategory::Spot => "spot",
            MarketCategory::Linear => "linear",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StrategyKind {
    /// Ala Warren Buffett: Smart Value DCA (akumulasi saat harga diskon / oversold)
    SmartValueDca,
    /// Wall Street Classic: Trend Following EMA 9 / 21 / 50
    TrendEma,
    /// Mean Reversion: RSI(14) + Bollinger Bands(20, 2)
    MeanReversionRsiBb,
    /// Scalp demo: crossover EMA 5/13 searah EMA50 + saringan RSI,
    /// hanya candle TERTUTUP 1m/5m. Cepat, tapi fee+spread tetap dipotong.
    ScalpEmaRsi,
}

/// Tempo bot. Normal = V2 (pelan, cooldown panjang). Scalp = 1m/5m,
/// TP/SL kecil, cooldown pendek — BUKAN default, pengaman yang sama tetap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TempoMode {
    Normal,
    Scalp,
}

impl TempoMode {
    pub fn label(&self) -> &'static str {
        match self { TempoMode::Normal => "NORMAL", TempoMode::Scalp => "SCALP" }
    }
}

impl StrategyKind {
    pub fn display_name(&self) -> &'static str {
        match self {
            StrategyKind::SmartValueDca => "Smart Value DCA (Ala Buffett)",
            StrategyKind::TrendEma => "Trend Following (EMA 9/21/50)",
            StrategyKind::MeanReversionRsiBb => "Mean Reversion (RSI + Bollinger)",
            StrategyKind::ScalpEmaRsi => "Scalp EMA 5/13 + RSI (candle tertutup)",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotConfig {
    pub mode: TradingMode,
    pub category: MarketCategory,
    pub strategy: StrategyKind,
    pub symbols: Vec<String>,
    pub interval: String,
    pub order_usdt: f64,
    pub leverage: u32,
    pub stop_loss_pct: f64,
    pub take_profit_pct: f64,
    pub max_open_positions: usize,
    pub poll_interval_secs: u64,
    /// Hard safety limits (from battle-tested Spot DCA guardrails)
    #[serde(default = "default_max_capital")]
    pub max_capital_usdt: f64,
    #[serde(default = "default_max_daily_loss")]
    pub max_daily_loss_usdt: f64,
    /// V2 risk rules: ukuran posisi = % dari modal yang dialokasikan
    /// (max_capital_usdt), bukan % ekuitas demo yang besarnya tidak realistis.
    #[serde(default = "default_position_size_pct")]
    pub position_size_pct: f64,
    /// Jeda minimum per simbol sesudah order/penutupan apa pun.
    #[serde(default = "default_cooldown_minutes")]
    pub cooldown_minutes: u64,
    #[serde(default = "default_max_trades_per_day")]
    pub max_trades_per_day: usize,
    #[serde(default = "default_grid_levels")]
    pub grid_levels: usize,
    /// Lebar total rentang grid dalam % (± setengahnya dari harga tengah).
    #[serde(default = "default_grid_range_pct")]
    pub grid_range_pct: f64,
    /// V3 mode scalp (demo, bukan default).
    #[serde(default)]
    pub tempo: TempoMode,
    #[serde(default = "default_scalp_interval")]
    pub scalp_interval: String,
    #[serde(default = "default_scalp_cooldown")]
    pub scalp_cooldown_minutes: u64,
    #[serde(default = "default_scalp_sl")]
    pub scalp_stop_loss_pct: f64,
    #[serde(default = "default_scalp_tp")]
    pub scalp_take_profit_pct: f64,
    #[serde(default = "default_scalp_max_trades")]
    pub scalp_max_trades_per_day: usize,
    #[serde(default = "default_scalp_size_pct")]
    pub scalp_position_size_pct: f64,
    /// Fee taker Bybit per sisi dalam % (linear umum 0,055%). Estimasi:
    /// tier akun bisa beda, jadi bisa diatur dan selalu ditampilkan di log.
    #[serde(default = "default_taker_fee_pct")]
    pub taker_fee_pct: f64,
    /// Entry dilewati bila spread bid-ask lebih lebar dari ini (% harga).
    #[serde(default = "default_max_spread_pct")]
    pub max_spread_pct: f64,
    /// V4 crash-stop: BTC turun >= sekian % dalam 1 jam -> berhenti
    /// entry baru (posisi lama tetap dijaga SL/TP). 0 = mati.
    #[serde(default = "default_crash_stop_pct")]
    pub crash_stop_pct: f64,
    /// V4 breakeven+trailing: sesudah gerak untung >= SL% (1R), SL
    /// digeser ke breakeven+biaya lalu mengikuti harga terbaik sejauh
    /// SL%. SL hanya mengetat, tidak pernah melonggar.
    #[serde(default = "default_true")]
    pub trailing_enabled: bool,
    /// API Keys per mode
    #[serde(default)]
    pub demo_api_key: String,
    #[serde(default)]
    pub demo_api_secret: String,
    #[serde(default)]
    pub testnet_api_key: String,
    #[serde(default)]
    pub testnet_api_secret: String,
    #[serde(default)]
    pub live_api_key: String,
    #[serde(default)]
    pub live_api_secret: String,
    /// Optional Telegram Notifications
    #[serde(default)]
    pub telegram_bot_token: String,
    #[serde(default)]
    pub telegram_chat_id: String,
    /// Optional Dashboard Password (recommended when hosted on VPS)
    #[serde(default)]
    pub dashboard_password: String,
}

fn default_max_capital() -> f64 {
    500.0
}

fn default_max_daily_loss() -> f64 {
    25.0
}
fn default_position_size_pct() -> f64 { 10.0 }
fn default_cooldown_minutes() -> u64 { 60 }
fn default_max_trades_per_day() -> usize { 4 }
fn default_grid_levels() -> usize { 20 }
fn default_grid_range_pct() -> f64 { 10.0 }
fn default_scalp_interval() -> String { "5".to_string() }
fn default_scalp_cooldown() -> u64 { 5 }
fn default_scalp_sl() -> f64 { 0.5 }
fn default_scalp_tp() -> f64 { 0.8 }
fn default_scalp_max_trades() -> usize { 12 }
fn default_scalp_size_pct() -> f64 { 5.0 }
fn default_taker_fee_pct() -> f64 { 0.055 }
fn default_max_spread_pct() -> f64 { 0.08 }
fn default_crash_stop_pct() -> f64 { 3.0 }
fn default_true() -> bool { true }

impl Default for TempoMode {
    fn default() -> Self { TempoMode::Normal }
}

/// Live terkunci kecuali operator server sengaja memasang ALLOW_LIVE_TRADING=true.
/// Dashboard saja tidak cukup untuk membuka uang asli.
pub fn live_locked() -> bool {
    !std::env::var("ALLOW_LIVE_TRADING")
        .map(|v| v.eq_ignore_ascii_case("true") || v == "1")
        .unwrap_or(false)
}

impl Default for BotConfig {
    fn default() -> Self {
        Self {
            mode: TradingMode::Demo,
            category: MarketCategory::Linear,
            strategy: StrategyKind::TrendEma,
            symbols: vec![
                "BTCUSDT".to_string(),
                "ETHUSDT".to_string(),
                "SOLUSDT".to_string(),
            ],
            interval: "15".to_string(),
            order_usdt: 50.0,
            leverage: 3,
            stop_loss_pct: 2.0,
            take_profit_pct: 4.0,
            max_open_positions: 2,
            poll_interval_secs: 30,
            max_capital_usdt: default_max_capital(),
            max_daily_loss_usdt: default_max_daily_loss(),
            position_size_pct: default_position_size_pct(),
            cooldown_minutes: default_cooldown_minutes(),
            max_trades_per_day: default_max_trades_per_day(),
            grid_levels: default_grid_levels(),
            grid_range_pct: default_grid_range_pct(),
            tempo: TempoMode::Normal,
            scalp_interval: default_scalp_interval(),
            scalp_cooldown_minutes: default_scalp_cooldown(),
            scalp_stop_loss_pct: default_scalp_sl(),
            scalp_take_profit_pct: default_scalp_tp(),
            scalp_max_trades_per_day: default_scalp_max_trades(),
            scalp_position_size_pct: default_scalp_size_pct(),
            taker_fee_pct: default_taker_fee_pct(),
            max_spread_pct: default_max_spread_pct(),
            crash_stop_pct: default_crash_stop_pct(),
            trailing_enabled: true,
            demo_api_key: String::new(),
            demo_api_secret: String::new(),
            testnet_api_key: String::new(),
            testnet_api_secret: String::new(),
            live_api_key: String::new(),
            live_api_secret: String::new(),
            telegram_bot_token: String::new(),
            telegram_chat_id: String::new(),
            dashboard_password: String::new(),
        }
    }
}

impl BotConfig {
    pub fn load() -> Self {
        let mut cfg = if Path::new(CONFIG_FILE).exists() {
            std::fs::read_to_string(CONFIG_FILE)
                .ok()
                .and_then(|raw| serde_json::from_str::<BotConfig>(&raw).ok())
                .unwrap_or_default()
        } else {
            Self::default()
        };

        // Allow cloud/VPS environment variables to populate credentials & settings
        if let Ok(pass) = std::env::var("DASHBOARD_PASSWORD") {
            if !pass.trim().is_empty() {
                cfg.dashboard_password = pass.trim().to_string();
            }
        }
        if let Ok(k) = std::env::var("BYBIT_DEMO_API_KEY") {
            if !k.trim().is_empty() && cfg.demo_api_key.is_empty() {
                cfg.demo_api_key = k.trim().to_string();
            }
        }
        if let Ok(s) = std::env::var("BYBIT_DEMO_API_SECRET") {
            if !s.trim().is_empty() && cfg.demo_api_secret.is_empty() {
                cfg.demo_api_secret = s.trim().to_string();
            }
        }
        if let Ok(k) = std::env::var("BYBIT_LIVE_API_KEY") {
            if !k.trim().is_empty() && cfg.live_api_key.is_empty() {
                cfg.live_api_key = k.trim().to_string();
            }
        }
        if let Ok(s) = std::env::var("BYBIT_LIVE_API_SECRET") {
            if !s.trim().is_empty() && cfg.live_api_secret.is_empty() {
                cfg.live_api_secret = s.trim().to_string();
            }
        }
        if let Ok(tok) = std::env::var("TELEGRAM_BOT_TOKEN") {
            if !tok.trim().is_empty() && cfg.telegram_bot_token.is_empty() {
                cfg.telegram_bot_token = tok.trim().to_string();
            }
        }
        if let Ok(chat) = std::env::var("TELEGRAM_CHAT_ID") {
            if !chat.trim().is_empty() && cfg.telegram_chat_id.is_empty() {
                cfg.telegram_chat_id = chat.trim().to_string();
            }
        }
        cfg.sanitize();
        cfg
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(CONFIG_FILE, json)?;
        Ok(())
    }

    pub fn sanitize(&mut self) {
        self.leverage = self.leverage.clamp(1, 3);
        self.max_open_positions = self.max_open_positions.clamp(1, 3);
        self.position_size_pct = self.position_size_pct.clamp(1.0, 25.0);
        self.cooldown_minutes = self.cooldown_minutes.clamp(15, 1440);
        self.max_trades_per_day = self.max_trades_per_day.clamp(1, 10);
        self.grid_levels = self.grid_levels.clamp(4, 60);
        self.grid_range_pct = self.grid_range_pct.clamp(2.0, 40.0);
        self.stop_loss_pct = self.stop_loss_pct.clamp(0.2, 10.0);
        self.take_profit_pct = self.take_profit_pct.clamp(0.2, 30.0);
        // Scalp tetap berpagar: TF hanya 1m/5m, TP minimum di atas fee
        // pulang-pergi umum, trade harian dan ukuran posisi diplafon.
        if self.scalp_interval != "1" && self.scalp_interval != "5" {
            self.scalp_interval = "5".to_string();
        }
        self.scalp_cooldown_minutes = self.scalp_cooldown_minutes.clamp(1, 60);
        self.scalp_stop_loss_pct = self.scalp_stop_loss_pct.clamp(0.2, 2.0);
        self.scalp_take_profit_pct = self.scalp_take_profit_pct.clamp(0.3, 3.0);
        self.scalp_max_trades_per_day = self.scalp_max_trades_per_day.clamp(1, 30);
        self.scalp_position_size_pct = self.scalp_position_size_pct.clamp(1.0, 15.0);
        self.taker_fee_pct = self.taker_fee_pct.clamp(0.0, 0.5);
        self.max_spread_pct = self.max_spread_pct.clamp(0.01, 0.5);
        self.crash_stop_pct = if self.crash_stop_pct <= 0.0 { 0.0 }
            else { self.crash_stop_pct.clamp(0.5, 20.0) };
        if live_locked() && self.mode == TradingMode::Live {
            self.mode = TradingMode::Demo;
        }
    }

    pub fn is_scalp(&self) -> bool { self.tempo == TempoMode::Scalp }
    /// Scalp selalu memakai strategi scalp, apa pun pilihan strategi normal.
    pub fn active_strategy(&self) -> StrategyKind {
        if self.is_scalp() { StrategyKind::ScalpEmaRsi } else { self.strategy }
    }
    pub fn active_interval(&self) -> &str {
        if self.is_scalp() { &self.scalp_interval } else { &self.interval }
    }
    pub fn active_cooldown_minutes(&self) -> u64 {
        if self.is_scalp() { self.scalp_cooldown_minutes } else { self.cooldown_minutes }
    }
    pub fn active_stop_loss_pct(&self) -> f64 {
        if self.is_scalp() { self.scalp_stop_loss_pct } else { self.stop_loss_pct }
    }
    pub fn active_take_profit_pct(&self) -> f64 {
        if self.is_scalp() { self.scalp_take_profit_pct } else { self.take_profit_pct }
    }
    pub fn active_max_trades_per_day(&self) -> usize {
        if self.is_scalp() { self.scalp_max_trades_per_day } else { self.max_trades_per_day }
    }
    pub fn active_position_size_pct(&self) -> f64 {
        if self.is_scalp() { self.scalp_position_size_pct } else { self.position_size_pct }
    }

    /// Margin per posisi dari % modal alokasi, tidak pernah melebihi modal itu.
    pub fn effective_order_usdt(&self) -> f64 {
        (self.max_capital_usdt * self.active_position_size_pct() / 100.0)
            .clamp(5.0, self.max_capital_usdt.max(5.0))
    }

    pub fn active_credentials(&self) -> (&str, &str) {
        match self.mode {
            TradingMode::Demo => (&self.demo_api_key, &self.demo_api_secret),
            TradingMode::Testnet => (&self.testnet_api_key, &self.testnet_api_secret),
            TradingMode::Live => (&self.live_api_key, &self.live_api_secret),
        }
    }

    pub fn has_active_credentials(&self) -> bool {
        let (k, s) = self.active_credentials();
        !k.trim().is_empty() && !s.trim().is_empty()
    }

    pub fn has_telegram(&self) -> bool {
        !self.telegram_bot_token.trim().is_empty() && !self.telegram_chat_id.trim().is_empty()
    }

    pub fn to_public_view(&self) -> PublicBotConfig {
        PublicBotConfig {
            mode: self.mode,
            category: self.category,
            strategy: self.strategy,
            symbols: self.symbols.clone(),
            interval: self.interval.clone(),
            order_usdt: self.order_usdt,
            leverage: self.leverage,
            stop_loss_pct: self.stop_loss_pct,
            take_profit_pct: self.take_profit_pct,
            max_open_positions: self.max_open_positions,
            poll_interval_secs: self.poll_interval_secs,
            max_capital_usdt: self.max_capital_usdt,
            max_daily_loss_usdt: self.max_daily_loss_usdt,
            position_size_pct: self.position_size_pct,
            cooldown_minutes: self.cooldown_minutes,
            max_trades_per_day: self.max_trades_per_day,
            grid_levels: self.grid_levels,
            grid_range_pct: self.grid_range_pct,
            tempo: self.tempo,
            scalp_interval: self.scalp_interval.clone(),
            scalp_cooldown_minutes: self.scalp_cooldown_minutes,
            scalp_stop_loss_pct: self.scalp_stop_loss_pct,
            scalp_take_profit_pct: self.scalp_take_profit_pct,
            scalp_max_trades_per_day: self.scalp_max_trades_per_day,
            scalp_position_size_pct: self.scalp_position_size_pct,
            taker_fee_pct: self.taker_fee_pct,
            max_spread_pct: self.max_spread_pct,
            crash_stop_pct: self.crash_stop_pct,
            trailing_enabled: self.trailing_enabled,
            active_interval: self.active_interval().to_string(),
            active_cooldown_minutes: self.active_cooldown_minutes(),
            active_stop_loss_pct: self.active_stop_loss_pct(),
            active_take_profit_pct: self.active_take_profit_pct(),
            active_max_trades_per_day: self.active_max_trades_per_day(),
            active_strategy_name: self.active_strategy().display_name().to_string(),
            est_roundtrip_fee_pct: self.taker_fee_pct * 2.0,
            effective_order_usdt: self.effective_order_usdt(),
            live_locked: live_locked(),
            has_demo_keys: !self.demo_api_key.trim().is_empty()
                && !self.demo_api_secret.trim().is_empty(),
            has_testnet_keys: !self.testnet_api_key.trim().is_empty()
                && !self.testnet_api_secret.trim().is_empty(),
            has_live_keys: !self.live_api_key.trim().is_empty()
                && !self.live_api_secret.trim().is_empty(),
            demo_api_key_preview: mask_key(&self.demo_api_key),
            testnet_api_key_preview: mask_key(&self.testnet_api_key),
            live_api_key_preview: mask_key(&self.live_api_key),
            has_telegram: self.has_telegram(),
            telegram_chat_id: self.telegram_chat_id.clone(),
            has_dashboard_password: !self.dashboard_password.trim().is_empty(),
        }
    }
}

fn mask_key(key: &str) -> String {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.len() <= 8 {
        return "****".to_string();
    }
    format!("{}...{}", &trimmed[..4], &trimmed[trimmed.len() - 4..])
}

#[derive(Debug, Clone, Serialize)]
pub struct PublicBotConfig {
    pub mode: TradingMode,
    pub category: MarketCategory,
    pub strategy: StrategyKind,
    pub symbols: Vec<String>,
    pub interval: String,
    pub order_usdt: f64,
    pub leverage: u32,
    pub stop_loss_pct: f64,
    pub take_profit_pct: f64,
    pub max_open_positions: usize,
    pub poll_interval_secs: u64,
    pub max_capital_usdt: f64,
    pub max_daily_loss_usdt: f64,
    pub position_size_pct: f64,
    pub cooldown_minutes: u64,
    pub max_trades_per_day: usize,
    pub grid_levels: usize,
    pub grid_range_pct: f64,
    pub tempo: TempoMode,
    pub scalp_interval: String,
    pub scalp_cooldown_minutes: u64,
    pub scalp_stop_loss_pct: f64,
    pub scalp_take_profit_pct: f64,
    pub scalp_max_trades_per_day: usize,
    pub scalp_position_size_pct: f64,
    pub taker_fee_pct: f64,
    pub max_spread_pct: f64,
    pub crash_stop_pct: f64,
    pub trailing_enabled: bool,
    pub active_interval: String,
    pub active_cooldown_minutes: u64,
    pub active_stop_loss_pct: f64,
    pub active_take_profit_pct: f64,
    pub active_max_trades_per_day: usize,
    pub active_strategy_name: String,
    pub est_roundtrip_fee_pct: f64,
    pub effective_order_usdt: f64,
    pub live_locked: bool,
    pub has_demo_keys: bool,
    pub has_testnet_keys: bool,
    pub has_live_keys: bool,
    pub demo_api_key_preview: String,
    pub testnet_api_key_preview: String,
    pub live_api_key_preview: String,
    pub has_telegram: bool,
    pub telegram_chat_id: String,
    pub has_dashboard_password: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdateConfigRequest {
    pub mode: Option<TradingMode>,
    pub category: Option<MarketCategory>,
    pub strategy: Option<StrategyKind>,
    pub symbols: Option<Vec<String>>,
    pub interval: Option<String>,
    pub order_usdt: Option<f64>,
    pub leverage: Option<u32>,
    pub stop_loss_pct: Option<f64>,
    pub take_profit_pct: Option<f64>,
    pub max_open_positions: Option<usize>,
    pub poll_interval_secs: Option<u64>,
    pub max_capital_usdt: Option<f64>,
    pub max_daily_loss_usdt: Option<f64>,
    pub position_size_pct: Option<f64>,
    pub cooldown_minutes: Option<u64>,
    pub max_trades_per_day: Option<usize>,
    pub grid_levels: Option<usize>,
    pub grid_range_pct: Option<f64>,
    pub tempo: Option<TempoMode>,
    pub scalp_interval: Option<String>,
    pub scalp_cooldown_minutes: Option<u64>,
    pub scalp_stop_loss_pct: Option<f64>,
    pub scalp_take_profit_pct: Option<f64>,
    pub scalp_max_trades_per_day: Option<usize>,
    pub scalp_position_size_pct: Option<f64>,
    pub taker_fee_pct: Option<f64>,
    pub max_spread_pct: Option<f64>,
    pub crash_stop_pct: Option<f64>,
    pub trailing_enabled: Option<bool>,
    pub demo_api_key: Option<String>,
    pub demo_api_secret: Option<String>,
    pub testnet_api_key: Option<String>,
    pub testnet_api_secret: Option<String>,
    pub live_api_key: Option<String>,
    pub live_api_secret: Option<String>,
    pub telegram_bot_token: Option<String>,
    pub telegram_chat_id: Option<String>,
    pub dashboard_password: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scalp_is_not_default_and_is_fenced() {
        let mut c = BotConfig::default();
        assert_eq!(c.tempo, TempoMode::Normal);
        assert_eq!(c.active_strategy(), StrategyKind::TrendEma);
        c.tempo = TempoMode::Scalp;
        c.scalp_interval = "60".into();          // bukan 1/5
        c.scalp_cooldown_minutes = 0;
        c.scalp_max_trades_per_day = 500;
        c.scalp_position_size_pct = 90.0;
        c.scalp_take_profit_pct = 0.01;
        c.leverage = 25;
        c.sanitize();
        assert_eq!(c.active_interval(), "5");
        assert_eq!(c.active_cooldown_minutes(), 1);
        assert_eq!(c.active_max_trades_per_day(), 30);
        assert_eq!(c.active_position_size_pct(), 15.0);
        assert!(c.active_take_profit_pct() >= 0.3);
        assert_eq!(c.leverage, 3);
        assert_eq!(c.active_strategy(), StrategyKind::ScalpEmaRsi);
    }
}
