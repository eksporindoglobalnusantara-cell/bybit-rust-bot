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
}

impl StrategyKind {
    pub fn display_name(&self) -> &'static str {
        match self {
            StrategyKind::SmartValueDca => "Smart Value DCA (Ala Buffett)",
            StrategyKind::TrendEma => "Trend Following (EMA 9/21/50)",
            StrategyKind::MeanReversionRsiBb => "Mean Reversion (RSI + Bollinger)",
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
            max_open_positions: 3,
            poll_interval_secs: 30,
            max_capital_usdt: default_max_capital(),
            max_daily_loss_usdt: default_max_daily_loss(),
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
        cfg
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(CONFIG_FILE, json)?;
        Ok(())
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
