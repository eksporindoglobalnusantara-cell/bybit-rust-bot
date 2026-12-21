use serde::{Deserialize, Serialize};

use crate::bybit::Candle;
use crate::config::{MarketCategory, StrategyKind};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum SignalAction {
    Buy,
    Sell,
    Hold,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StrategySignal {
    pub action: SignalAction,
    pub reason: String,
    pub rsi: f64,
    pub ema_fast: f64,
    pub ema_slow: f64,
    pub price: f64,
    /// Timestamp candle TERTUTUP yang menghasilkan sinyal ini.
    pub candle_time: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BacktestTrade {
    pub entry_time: i64,
    pub exit_time: i64,
    pub side: String,
    pub entry_price: f64,
    pub exit_price: f64,
    pub pnl_usdt: f64,
    pub pnl_pct: f64,
    pub exit_reason: String,
    pub fees_usdt: f64,
    pub spread_cost_usdt: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BacktestResult {
    pub symbol: String,
    pub strategy: String,
    pub category: MarketCategory,
    pub interval: String,
    pub candles_tested: usize,
    pub initial_capital: f64,
    pub final_capital: f64,
    pub net_pnl_usdt: f64,
    pub total_return_pct: f64,
    pub total_trades: usize,
    pub winning_trades: usize,
    pub losing_trades: usize,
    pub win_rate_pct: f64,
    pub max_drawdown_pct: f64,
    /// None bila tidak ada trade kalah (profit factor tak terhingga) —
    /// jangan ditampilkan sebagai angka karangan.
    pub profit_factor: Option<f64>,
    pub gross_profit_usdt: f64,
    pub gross_loss_usdt: f64,
    pub avg_win_usdt: f64,
    pub avg_loss_usdt: f64,
    pub expectancy_usdt: f64,
    pub best_trade_usdt: f64,
    pub worst_trade_usdt: f64,
    pub total_fees_usdt: f64,
    pub total_spread_cost_usdt: f64,
    pub spread_pct_used: f64,
    pub period_start: i64,
    pub period_end: i64,
    pub buy_hold_return_pct: f64,
    pub equity_curve: Vec<f64>,
    pub recent_trades: Vec<BacktestTrade>,
    pub warnings: Vec<String>,
}

/// Compute Exponential Moving Average series.
pub fn calc_ema(values: &[f64], period: usize) -> Vec<f64> {
    if values.is_empty() || period == 0 {
        return vec![];
    }
    let k = 2.0 / (period as f64 + 1.0);
    let mut ema = Vec::with_capacity(values.len());
    let mut prev = values[0];
    ema.push(prev);
    for &v in &values[1..] {
        let next = v * k + prev * (1.0 - k);
        ema.push(next);
        prev = next;
    }
    ema
}

/// Compute Simple Moving Average at the end of the slice.
pub fn calc_sma(values: &[f64], period: usize) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let n = period.min(values.len());
    let slice = &values[values.len() - n..];
    slice.iter().sum::<f64>() / n as f64
}

/// Compute Wilder's RSI(period) at the latest candle.
pub fn calc_rsi(values: &[f64], period: usize) -> f64 {
    if values.len() <= period {
        return 50.0;
    }
    let mut gains = 0.0;
    let mut losses = 0.0;
    for i in 1..=period {
        let diff = values[i] - values[i - 1];
        if diff >= 0.0 {
            gains += diff;
        } else {
            losses -= diff;
        }
    }
    let mut avg_gain = gains / period as f64;
    let mut avg_loss = losses / period as f64;

    for i in (period + 1)..values.len() {
        let diff = values[i] - values[i - 1];
        let gain = if diff > 0.0 { diff } else { 0.0 };
        let loss = if diff < 0.0 { -diff } else { 0.0 };
        avg_gain = (avg_gain * (period as f64 - 1.0) + gain) / period as f64;
        avg_loss = (avg_loss * (period as f64 - 1.0) + loss) / period as f64;
    }

    if avg_loss == 0.0 {
        return 100.0;
    }
    let rs = avg_gain / avg_loss;
    100.0 - (100.0 / (1.0 + rs))
}

/// RSI Wilder untuk SETIAP candle (panel chart). None selama pemanasan.
/// Nilai terakhir sama persis dengan calc_rsi pada seri yang sama.
pub fn calc_rsi_series(values: &[f64], period: usize) -> Vec<Option<f64>> {
    let mut out: Vec<Option<f64>> = vec![None; values.len()];
    if values.len() <= period || period == 0 { return out; }
    let mut gains = 0.0;
    let mut losses = 0.0;
    for i in 1..=period {
        let diff = values[i] - values[i - 1];
        if diff >= 0.0 { gains += diff; } else { losses -= diff; }
    }
    let mut avg_gain = gains / period as f64;
    let mut avg_loss = losses / period as f64;
    let rsi = |g: f64, l: f64| if l == 0.0 { 100.0 } else { 100.0 - 100.0 / (1.0 + g / l) };
    out[period] = Some(rsi(avg_gain, avg_loss));
    for i in (period + 1)..values.len() {
        let diff = values[i] - values[i - 1];
        let gain = if diff > 0.0 { diff } else { 0.0 };
        let loss = if diff < 0.0 { -diff } else { 0.0 };
        avg_gain = (avg_gain * (period as f64 - 1.0) + gain) / period as f64;
        avg_loss = (avg_loss * (period as f64 - 1.0) + loss) / period as f64;
        out[i] = Some(rsi(avg_gain, avg_loss));
    }
    out
}

/// Stop loss yang diinginkan untuk breakeven + trailing, atau None bila
/// SL sekarang sudah sama/lebih baik. Aturan aman: SL HANYA boleh
/// mengetat (tidak pernah melonggar), hanya sesudah gerak untung
/// mencapai trigger, dan tidak menempel harga sekarang.
/// `peak` = harga terbaik yang pernah terlihat sejak posisi dibuka.
pub fn desired_stop_loss(is_long: bool, entry: f64, mark: f64, peak: f64,
                         current_sl: f64, trigger_pct: f64, trail_dist_pct: f64,
                         fee_buffer_pct: f64) -> Option<f64> {
    if entry <= 0.0 || mark <= 0.0 || current_sl <= 0.0 { return None; }
    let move_pct = if is_long { (peak - entry) / entry * 100.0 }
                   else { (entry - peak) / entry * 100.0 };
    if move_pct < trigger_pct { return None; }
    let desired = if is_long {
        let breakeven = entry * (1.0 + fee_buffer_pct / 100.0);
        let trailing = peak * (1.0 - trail_dist_pct / 100.0);
        let d = breakeven.max(trailing);
        // Jaga jarak aman dari harga sekarang supaya tidak langsung kena
        // oleh noise/spread sesaat sesudah digeser.
        let cap = mark * (1.0 - 0.05 / 100.0);
        d.min(cap)
    } else {
        let breakeven = entry * (1.0 - fee_buffer_pct / 100.0);
        let trailing = peak * (1.0 + trail_dist_pct / 100.0);
        let d = breakeven.min(trailing);
        let floor = mark * (1.0 + 0.05 / 100.0);
        d.max(floor)
    };
    // Hanya geser bila perbaikan berarti (>0,05% dari entry): hemat API
    // dan tidak mengejar noise.
    let improvement = if is_long { desired - current_sl } else { current_sl - desired };
    if improvement > entry * 0.05 / 100.0 { Some(desired) } else { None }
}

/// Compute Bollinger Bands (middle, upper, lower) at the latest candle.
pub fn calc_bollinger(values: &[f64], period: usize, mult: f64) -> (f64, f64, f64) {
    if values.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    let n = period.min(values.len());
    let slice = &values[values.len() - n..];
    let mean = slice.iter().sum::<f64>() / n as f64;
    let variance = slice.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / n as f64;
    let std_dev = variance.sqrt();
    (mean, mean + mult * std_dev, mean - mult * std_dev)
}

/// Sinyal LIVE: candle terakhir Bybit masih berjalan, jadi dibuang.
/// Inilah bug V1: crossover di tengah candle bisa muncul lalu hilang,
/// bot sempat LONG lalu layar menampilkan HOLD bearish.
pub fn evaluate_live(
    strategy: StrategyKind,
    category: MarketCategory,
    candles: &[Candle],
) -> StrategySignal {
    let closed = if candles.len() > 1 { &candles[..candles.len() - 1] } else { candles };
    evaluate_strategy(strategy, category, closed)
}

/// Evaluate strategy on chronological CLOSED candle slice.
pub fn evaluate_strategy(
    strategy: StrategyKind,
    category: MarketCategory,
    candles: &[Candle],
) -> StrategySignal {
    let candle_time = candles.last().map(|c| c.timestamp).unwrap_or(0);
    if candles.len() < 55 {
        let price = candles.last().map(|c| c.close).unwrap_or(0.0);
        return StrategySignal {
            action: SignalAction::Hold,
            reason: "Menunggu data candle yang cukup".to_string(),
            rsi: 50.0,
            ema_fast: price,
            ema_slow: price,
            price,
            candle_time,
        };
    }

    let closes: Vec<f64> = candles.iter().map(|c| c.close).collect();
    let price = *closes.last().unwrap_or(&0.0);
    let rsi = calc_rsi(&closes, 14);
    let ema9 = calc_ema(&closes, 9);
    let ema21 = calc_ema(&closes, 21);
    let ema50 = calc_ema(&closes, 50);

    let last = closes.len() - 1;
    let prev = last - 1;

    match strategy {
        StrategyKind::SmartValueDca => {
            // Ala Warren Buffett: beli saat harga diskon (di bawah SMA jangka panjang + RSI oversold)
            let sma_long = calc_sma(&closes, 100.min(closes.len()));
            let discount_pct = ((sma_long - price) / sma_long) * 100.0;

            if price < sma_long && rsi < 38.0 {
                StrategySignal {
                    action: SignalAction::Buy,
                    reason: format!(
                        "Value Diskon {:.2}% di bawah SMA100 & RSI {:.2} (oversold)",
                        discount_pct, rsi
                    ),
                    rsi,
                    ema_fast: ema9[last],
                    ema_slow: sma_long,
                    price,
                    candle_time,
                }
            } else if rsi > 72.0 && price > sma_long * 1.03 {
                StrategySignal {
                    action: SignalAction::Sell,
                    reason: format!(
                        "Overvalued: harga +{:.2}% di atas SMA100 & RSI {:.2} (take profit)",
                        -discount_pct, rsi
                    ),
                    rsi,
                    ema_fast: ema9[last],
                    ema_slow: sma_long,
                    price,
                    candle_time,
                }
            } else {
                StrategySignal {
                    action: SignalAction::Hold,
                    reason: format!(
                        "Menunggu harga diskon (RSI {:.2}, selisih SMA100: {:.2}%)",
                        rsi, -discount_pct
                    ),
                    rsi,
                    ema_fast: ema9[last],
                    ema_slow: sma_long,
                    price,
                    candle_time,
                }
            }
        }
        StrategyKind::TrendEma => {
            // Wall Street Classic: Golden/Death Cross EMA 9/21 dikonfirmasi tren EMA 50
            let bullish_cross = ema9[prev] <= ema21[prev] && ema9[last] > ema21[last];
            let bearish_cross = ema9[prev] >= ema21[prev] && ema9[last] < ema21[last];

            if bullish_cross && price > ema50[last] && rsi < 70.0 {
                StrategySignal {
                    action: SignalAction::Buy,
                    reason: format!(
                        "Golden Cross EMA9 > EMA21 di atas tren EMA50 (RSI {:.2})",
                        rsi
                    ),
                    rsi,
                    ema_fast: ema9[last],
                    ema_slow: ema21[last],
                    price,
                    candle_time,
                }
            } else if bearish_cross && price < ema50[last] && rsi > 30.0 {
                let reason = if category == MarketCategory::Spot {
                    format!("Death Cross EMA9 < EMA21 — sinyal jual Spot (RSI {:.2})", rsi)
                } else {
                    format!("Death Cross EMA9 < EMA21 — sinyal Short Futures (RSI {:.2})", rsi)
                };
                StrategySignal {
                    action: SignalAction::Sell,
                    reason,
                    rsi,
                    ema_fast: ema9[last],
                    ema_slow: ema21[last],
                    price,
                    candle_time,
                }
            } else {
                let trend = if ema9[last] > ema21[last] {
                    "Bullish"
                } else {
                    "Bearish"
                };
                StrategySignal {
                    action: SignalAction::Hold,
                    reason: format!("Tren {} stabil (RSI {:.2}), tunggu crossover", trend, rsi),
                    rsi,
                    ema_fast: ema9[last],
                    ema_slow: ema21[last],
                    price,
                    candle_time,
                }
            }
        }
        StrategyKind::MeanReversionRsiBb => {
            // Mean Reversion: RSI + Bollinger Bands (20, 2)
            let (bb_mid, bb_upper, bb_lower) = calc_bollinger(&closes, 20, 2.0);
            if price <= bb_lower && rsi < 34.0 {
                StrategySignal {
                    action: SignalAction::Buy,
                    reason: format!(
                        "Harga menyentuh Lower BB ({:.2}) & RSI {:.2} oversold",
                        bb_lower, rsi
                    ),
                    rsi,
                    ema_fast: bb_lower,
                    ema_slow: bb_mid,
                    price,
                    candle_time,
                }
            } else if price >= bb_upper && rsi > 66.0 {
                StrategySignal {
                    action: SignalAction::Sell,
                    reason: format!(
                        "Harga menyentuh Upper BB ({:.2}) & RSI {:.2} overbought",
                        bb_upper, rsi
                    ),
                    rsi,
                    ema_fast: bb_upper,
                    ema_slow: bb_mid,
                    price,
                    candle_time,
                }
            } else {
                StrategySignal {
                    action: SignalAction::Hold,
                    reason: format!(
                        "Harga di dalam kanal BB ({:.2} - {:.2}), RSI {:.2}",
                        bb_lower, bb_upper, rsi
                    ),
                    rsi,
                    ema_fast: ema9[last],
                    ema_slow: bb_mid,
                    price,
                    candle_time,
                }
            }
        }
        StrategyKind::ScalpEmaRsi => {
            // Scalp: crossover EMA5/13 PADA candle tertutup, searah tren
            // EMA50, RSI tidak jenuh. Bukan tick/detik: candle berjalan
            // tetap dibuang evaluate_live, jadi sinyal tidak muncul-hilang.
            let ema5 = calc_ema(&closes, 5);
            let ema13 = calc_ema(&closes, 13);
            let bull = ema5[prev] <= ema13[prev] && ema5[last] > ema13[last];
            let bear = ema5[prev] >= ema13[prev] && ema5[last] < ema13[last];
            if bull && price > ema50[last] && (50.0..=72.0).contains(&rsi) {
                StrategySignal {
                    action: SignalAction::Buy,
                    reason: format!("Scalp LONG: EMA5 memotong EMA13 ke atas, di atas EMA50, RSI {:.2}", rsi),
                    rsi, ema_fast: ema5[last], ema_slow: ema13[last], price, candle_time,
                }
            } else if bear && price < ema50[last] && (28.0..=50.0).contains(&rsi) {
                StrategySignal {
                    action: SignalAction::Sell,
                    reason: format!("Scalp SHORT: EMA5 memotong EMA13 ke bawah, di bawah EMA50, RSI {:.2}", rsi),
                    rsi, ema_fast: ema5[last], ema_slow: ema13[last], price, candle_time,
                }
            } else {
                let arah = if ema5[last] > ema13[last] { "naik" } else { "turun" };
                StrategySignal {
                    action: SignalAction::Hold,
                    reason: format!("Scalp tunggu crossover EMA5/13 searah EMA50 (EMA5 {}, RSI {:.2})", arah, rsi),
                    rsi, ema_fast: ema5[last], ema_slow: ema13[last], price, candle_time,
                }
            }
        }
    }
}

/// Estimasi biaya SATU trade pulang-pergi, supaya scalping tidak terasa
/// gratis. Fee taker dikenakan di notional (margin x leverage) dua kali;
/// menyeberangi spread saat masuk+keluar kira-kira satu spread penuh.
/// Slippage dan funding TIDAK termasuk, jadi ini batas bawah biaya.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TradeCost {
    pub notional_usdt: f64,
    pub fee_roundtrip_usdt: f64,
    pub spread_pct: Option<f64>,
    pub spread_cost_usdt: f64,
    pub total_cost_usdt: f64,
    /// Gerak harga minimum (%) hanya untuk balik modal.
    pub breakeven_pct: f64,
    /// Estimasi bersih bila TP kena / bila SL kena (negatif).
    pub tp_net_est_usdt: f64,
    pub sl_loss_est_usdt: f64,
}

pub fn estimate_trade_cost(margin: f64, leverage: u32, taker_fee_pct: f64,
                           spread_pct: Option<f64>, stop_loss_pct: f64,
                           take_profit_pct: f64) -> TradeCost {
    let notional = margin * leverage.max(1) as f64;
    let fee = notional * taker_fee_pct * 2.0 / 100.0;
    let spread_cost = spread_pct.map(|s| notional * s / 100.0).unwrap_or(0.0);
    let total = fee + spread_cost;
    TradeCost {
        notional_usdt: notional,
        fee_roundtrip_usdt: fee,
        spread_pct,
        spread_cost_usdt: spread_cost,
        total_cost_usdt: total,
        breakeven_pct: taker_fee_pct * 2.0 + spread_pct.unwrap_or(0.0),
        tp_net_est_usdt: notional * take_profit_pct / 100.0 - total,
        sl_loss_est_usdt: -(notional * stop_loss_pct / 100.0 + total),
    }
}

/// Backtest historis serius. Strategi dinilai dengan fungsi yang SAMA
/// dengan live (evaluate_strategy) pada jendela 119 candle tertutup —
/// persis masukan live (120 candle, yang berjalan dibuang). Sinyal di
/// close candle i, entry di OPEN candle i+1 (bukan harga close yang
/// sudah lewat). Biaya: fee taker 2 sisi + estimasi spread satu kali
/// pulang-pergi, diitemkan per trade. Slippage & funding TIDAK termasuk.
pub fn run_backtest(
    symbol: &str,
    strategy: StrategyKind,
    category: MarketCategory,
    interval: &str,
    candles: &[Candle],
    initial_capital: f64,
    order_usdt: f64,
    leverage: u32,
    stop_loss_pct: f64,
    take_profit_pct: f64,
    taker_fee_pct: f64,
    spread_pct: f64,
) -> BacktestResult {
    let fee_rate = taker_fee_pct / 100.0;
    let spread_rate = spread_pct.max(0.0) / 100.0;
    let eff_leverage = if category == MarketCategory::Linear {
        leverage.clamp(1, 3) as f64
    } else { 1.0 };

    let mut capital = initial_capital;
    let mut peak_capital = initial_capital;
    let mut max_drawdown_pct = 0.0_f64;
    let mut equity_curve = Vec::new();
    let mut trades: Vec<BacktestTrade> = Vec::new();
    let mut open_pos: Option<(bool, f64, i64, f64)> = None;
    // Sinyal close candle ini dieksekusi di open candle berikutnya.
    let mut pending: Option<bool> = None; // Some(true)=long, Some(false)=short

    let close_trade = |trades: &mut Vec<BacktestTrade>, capital: &mut f64,
                       is_long: bool, entry_price: f64, entry_time: i64,
                       margin: f64, exit_price: f64, exit_time: i64, reason: &str| {
        let raw_pct = if is_long { (exit_price - entry_price) / entry_price }
                      else { (entry_price - exit_price) / entry_price };
        let notional = margin * eff_leverage;
        let fees = notional * fee_rate * 2.0;
        let spread_cost = notional * spread_rate;
        let net_pnl = notional * raw_pct - fees - spread_cost;
        *capital += net_pnl;
        trades.push(BacktestTrade {
            entry_time, exit_time,
            side: if is_long { "LONG" } else { "SHORT" }.to_string(),
            entry_price, exit_price,
            pnl_usdt: net_pnl,
            pnl_pct: if margin > 0.0 { net_pnl / margin * 100.0 } else { 0.0 },
            exit_reason: reason.to_string(),
            fees_usdt: fees,
            spread_cost_usdt: spread_cost,
        });
    };

    let start_idx = 60.min(candles.len());
    for i in start_idx..candles.len() {
        let c = &candles[i];

        // 1. Entry tertunda dari sinyal close candle sebelumnya: open ini.
        if open_pos.is_none() {
            if let Some(is_long) = pending.take() {
                if capital > 10.0 {
                    let margin = order_usdt.min(capital * 0.95);
                    open_pos = Some((is_long, c.open, c.timestamp, margin));
                }
            }
        } else {
            pending = None;
        }

        // 2. SL/TP intra-candle. Bila keduanya tersentuh di candle yang
        // sama, urutannya tidak diketahui — diasumsikan SL dulu
        // (pesimistis, bukan menguntungkan hasil).
        if let Some((is_long, entry_price, entry_time, margin)) = open_pos {
            let sl_price = if is_long { entry_price * (1.0 - stop_loss_pct / 100.0) }
                           else { entry_price * (1.0 + stop_loss_pct / 100.0) };
            let tp_price = if is_long { entry_price * (1.0 + take_profit_pct / 100.0) }
                           else { entry_price * (1.0 - take_profit_pct / 100.0) };
            let exit_hit = if is_long {
                if c.low <= sl_price { Some((sl_price, "Stop Loss")) }
                else if c.high >= tp_price { Some((tp_price, "Take Profit")) }
                else { None }
            } else if c.high >= sl_price { Some((sl_price, "Stop Loss")) }
            else if c.low <= tp_price { Some((tp_price, "Take Profit")) }
            else { None };
            if let Some((exit_price, reason)) = exit_hit {
                close_trade(&mut trades, &mut capital, is_long, entry_price,
                            entry_time, margin, exit_price, c.timestamp, reason);
                open_pos = None;
            }
        }

        // 3. Sinyal candle tertutup ini (jendela 119 = masukan live).
        let win_start = i.saturating_sub(118);
        let sig = evaluate_strategy(strategy, category, &candles[win_start..=i]);

        if let Some((is_long, entry_price, entry_time, margin)) = open_pos {
            let opposite = (is_long && sig.action == SignalAction::Sell)
                || (!is_long && sig.action == SignalAction::Buy);
            if opposite {
                close_trade(&mut trades, &mut capital, is_long, entry_price,
                            entry_time, margin, c.close, c.timestamp, "Opposite Signal");
                open_pos = None;
            }
        } else if pending.is_none() {
            match sig.action {
                SignalAction::Buy => pending = Some(true),
                SignalAction::Sell => {
                    if category == MarketCategory::Linear
                        && strategy != StrategyKind::SmartValueDca {
                        pending = Some(false);
                    }
                }
                SignalAction::Hold => {}
            }
        }

        if capital > peak_capital { peak_capital = capital; }
        if peak_capital > 0.0 {
            let dd = (peak_capital - capital) / peak_capital * 100.0;
            if dd > max_drawdown_pct { max_drawdown_pct = dd; }
        }
        equity_curve.push((capital * 100.0).round() / 100.0);
    }

    // Posisi yang masih terbuka di akhir data: ditutup paksa di close
    // terakhir dan DILABELI, supaya tidak hilang dari statistik.
    if let (Some((is_long, entry_price, entry_time, margin)), Some(last)) = (open_pos, candles.last()) {
        close_trade(&mut trades, &mut capital, is_long, entry_price,
                    entry_time, margin, last.close, last.timestamp, "Akhir data (paksa)");
        if let Some(e) = equity_curve.last_mut() { *e = (capital * 100.0).round() / 100.0; }
    }

    let total_trades = trades.len();
    let wins: Vec<&BacktestTrade> = trades.iter().filter(|t| t.pnl_usdt > 0.0).collect();
    let losses: Vec<&BacktestTrade> = trades.iter().filter(|t| t.pnl_usdt <= 0.0).collect();
    let gross_profit: f64 = wins.iter().map(|t| t.pnl_usdt).sum();
    let gross_loss: f64 = losses.iter().map(|t| t.pnl_usdt).sum(); // negatif/nol
    let win_rate_pct = if total_trades > 0 {
        wins.len() as f64 / total_trades as f64 * 100.0
    } else { 0.0 };
    let net_pnl_usdt = capital - initial_capital;
    let buy_hold = match (candles.first(), candles.last()) {
        (Some(f), Some(l)) if f.close > 0.0 => (l.close - f.close) / f.close * 100.0,
        _ => 0.0,
    };

    // Kurva ekuitas diringkas maks ~500 titik supaya JSON tidak gemuk
    // pada 90 hari TF 5m (25 ribu candle).
    let equity_out: Vec<f64> = if equity_curve.len() > 500 {
        let step = equity_curve.len() as f64 / 500.0;
        (0..500).map(|k| equity_curve[(k as f64 * step) as usize])
            .chain(equity_curve.last().copied()).collect()
    } else { equity_curve };

    let r2 = |v: f64| (v * 100.0).round() / 100.0;
    BacktestResult {
        symbol: symbol.to_uppercase(),
        strategy: strategy.display_name().to_string(),
        category,
        interval: interval.to_string(),
        candles_tested: candles.len(),
        initial_capital,
        final_capital: r2(capital),
        net_pnl_usdt: r2(net_pnl_usdt),
        total_return_pct: if initial_capital > 0.0 { r2(net_pnl_usdt / initial_capital * 100.0) } else { 0.0 },
        total_trades,
        winning_trades: wins.len(),
        losing_trades: losses.len(),
        win_rate_pct: r2(win_rate_pct),
        max_drawdown_pct: r2(max_drawdown_pct),
        profit_factor: if gross_loss < 0.0 { Some(r2(gross_profit / gross_loss.abs())) } else { None },
        gross_profit_usdt: r2(gross_profit),
        gross_loss_usdt: r2(gross_loss),
        avg_win_usdt: if wins.is_empty() { 0.0 } else { r2(gross_profit / wins.len() as f64) },
        avg_loss_usdt: if losses.is_empty() { 0.0 } else { r2(gross_loss / losses.len() as f64) },
        expectancy_usdt: if total_trades > 0 { r2(net_pnl_usdt / total_trades as f64) } else { 0.0 },
        best_trade_usdt: r2(trades.iter().map(|t| t.pnl_usdt).fold(f64::MIN, f64::max).max(0.0)),
        worst_trade_usdt: r2(trades.iter().map(|t| t.pnl_usdt).fold(f64::MAX, f64::min).min(0.0)),
        total_fees_usdt: r2(trades.iter().map(|t| t.fees_usdt).sum()),
        total_spread_cost_usdt: r2(trades.iter().map(|t| t.spread_cost_usdt).sum()),
        spread_pct_used: spread_pct,
        period_start: candles.first().map(|c| c.timestamp).unwrap_or(0),
        period_end: candles.last().map(|c| c.timestamp).unwrap_or(0),
        buy_hold_return_pct: r2(buy_hold),
        equity_curve: equity_out,
        recent_trades: trades.into_iter().rev().take(100).collect(),
        warnings: vec![
            "Hasil masa lalu bukan jaminan masa depan. Parameter yang dipilih karena bagus di data ini (overfit) sering gagal di data baru.".into(),
            "Slippage dan funding rate TIDAK termasuk; hasil nyata hampir selalu lebih buruk dari simulasi ini.".into(),
            "Bila SL dan TP tersentuh di candle yang sama, diasumsikan SL kena dulu (pesimistis).".into(),
            "Rem berita, cooldown, batas trade harian, dan batas rugi harian live TIDAK disimulasikan di sini.".into(),
        ],
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GridPlan {
    pub symbol: String,
    pub center_price: f64,
    pub low_price: f64,
    pub high_price: f64,
    pub levels: Vec<f64>,
    pub level_count: usize,
    pub step_pct: f64,
    pub capital_usdt: f64,
    pub per_level_usdt: f64,
    pub trailing: String,
    pub pump_protection: String,
    pub note: String,
}

/// Rencana grid spot berbatas modal: modal dibagi rata, TANPA martingale,
/// tanpa leverage. Ini preview/rencana demo; eksekusi otomatis V2 tetap
/// strategi sinyal 1 posisi per simbol supaya tidak buka-tutup terus.
pub fn build_grid_plan(symbol: &str, price: f64, capital: f64, levels: usize, range_pct: f64) -> GridPlan {
    let n = levels.clamp(4, 60);
    let half = range_pct.clamp(2.0, 40.0) / 200.0;
    let low = price * (1.0 - half);
    let high = price * (1.0 + half);
    let step = (high - low) / (n - 1) as f64;
    let levels_v: Vec<f64> = (0..n).map(|i| low + step * i as f64).collect();
    GridPlan {
        symbol: symbol.to_uppercase(),
        center_price: price,
        low_price: low,
        high_price: high,
        levels: levels_v,
        level_count: n,
        step_pct: if price > 0.0 { step / price * 100.0 } else { 0.0 },
        capital_usdt: capital,
        per_level_usdt: capital / n as f64,
        trailing: "Mati (rentang tetap, tidak mengejar harga)".into(),
        pump_protection: "Aktif: tidak entry baru bila berita severe / harga di luar rentang".into(),
        note: "Preview grid demo berbatas modal, tanpa martingale dan tanpa leverage. Belum menempatkan order grid otomatis.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn candles(closes: &[f64]) -> Vec<Candle> {
        closes.iter().enumerate().map(|(i, &c)| Candle {
            timestamp: i as i64 * 900_000, open: c, high: c * 1.001,
            low: c * 0.999, close: c, volume: 1.0,
        }).collect()
    }
    #[test]
    fn rsi_is_per_series_not_shared() {
        let up: Vec<f64> = (0..80).map(|i| 100.0 + i as f64).collect();
        let down: Vec<f64> = (0..80).map(|i| 200.0 - i as f64).collect();
        assert!(calc_rsi(&up, 14) > 90.0);
        assert!(calc_rsi(&down, 14) < 10.0);
        let a = evaluate_strategy(StrategyKind::TrendEma, MarketCategory::Linear, &candles(&up));
        let b = evaluate_strategy(StrategyKind::TrendEma, MarketCategory::Linear, &candles(&down));
        assert!((a.rsi - b.rsi).abs() > 50.0);
    }
    #[test]
    fn live_signal_ignores_in_progress_candle() {
        // Harga turun stabil, candle terakhir (belum tutup) melonjak liar.
        let mut closes: Vec<f64> = (0..80).map(|i| 200.0 - i as f64 * 0.5).collect();
        let last_closed = (closes.len() as i64 - 1) * 900_000;
        closes.push(400.0); // candle berjalan yang melonjak
        let with_spike = evaluate_live(StrategyKind::TrendEma, MarketCategory::Linear, &candles(&closes));
        assert_eq!(with_spike.candle_time, last_closed);
        assert_ne!(with_spike.action, SignalAction::Buy);
    }
    #[test]
    fn scalp_ignores_in_progress_candle() {
        // Turun stabil lalu candle BERJALAN melonjak: tidak boleh LONG.
        let mut closes: Vec<f64> = (0..80).map(|i| 200.0 - i as f64 * 0.5).collect();
        let last_closed = (closes.len() as i64 - 1) * 900_000;
        closes.push(400.0);
        let sig = evaluate_live(StrategyKind::ScalpEmaRsi, MarketCategory::Linear, &candles(&closes));
        assert_eq!(sig.candle_time, last_closed);
        assert_ne!(sig.action, SignalAction::Buy);
    }
    #[test]
    fn scalp_costs_are_honest() {
        // Margin $25, 3x = notional $75. Fee 0,055% x2 = $0,0825.
        // Spread 0,02% = $0,015. Balik modal butuh gerak 0,13%.
        let c = estimate_trade_cost(25.0, 3, 0.055, Some(0.02), 0.5, 0.8);
        assert!((c.notional_usdt - 75.0).abs() < 1e-9);
        assert!((c.fee_roundtrip_usdt - 0.0825).abs() < 1e-9);
        assert!((c.breakeven_pct - 0.13).abs() < 1e-9);
        assert!(c.tp_net_est_usdt < 75.0 * 0.008); // TP tidak pernah utuh
        assert!(c.sl_loss_est_usdt < -(75.0 * 0.005)); // SL lebih dalam dari labelnya
        // TP 0,1% dengan biaya 0,13% = rugi walau "menang".
        let bad = estimate_trade_cost(25.0, 3, 0.055, Some(0.02), 0.5, 0.1);
        assert!(bad.tp_net_est_usdt < 0.0);
    }
    #[test]
    fn rsi_series_matches_calc_rsi() {
        let closes: Vec<f64> = (0..80).map(|i| 100.0 + (i as f64 * 0.7).sin() * 5.0 + i as f64 * 0.1).collect();
        let series = calc_rsi_series(&closes, 14);
        assert!(series[13].is_none());
        let last = series.last().unwrap().unwrap();
        assert!((last - calc_rsi(&closes, 14)).abs() < 1e-9);
    }
    #[test]
    fn trailing_only_tightens_after_trigger() {
        // Long entry 100, SL awal 98. Harga baru naik 0,5% < trigger 2%: diam.
        assert!(desired_stop_loss(true, 100.0, 100.5, 100.5, 98.0, 2.0, 2.0, 0.13).is_none());
        // Naik ke 106: breakeven 100,13 vs trailing 106*0,98=103,88 -> trailing.
        let d = desired_stop_loss(true, 100.0, 106.0, 106.0, 98.0, 2.0, 2.0, 0.13).unwrap();
        assert!((d - 103.88).abs() < 1e-9);
        // SL sekarang sudah 104 (lebih ketat): tidak boleh melonggar.
        assert!(desired_stop_loss(true, 100.0, 106.0, 106.0, 104.0, 2.0, 2.0, 0.13).is_none());
        // Short cermin: entry 100, turun ke 94, SL awal 102 -> 94*1,02=95,88.
        let d = desired_stop_loss(false, 100.0, 94.0, 94.0, 102.0, 2.0, 2.0, 0.13).unwrap();
        assert!((d - 95.88).abs() < 1e-9);
    }
    #[test]
    fn backtest_charges_fees_and_spread() {
        // Gelombang naik-turun supaya crossover terjadi; biaya harus > 0
        // dan net = gross profit + gross loss (konsisten).
        let closes: Vec<f64> = (0..600).map(|i| 100.0 + (i as f64 / 25.0).sin() * 8.0 + i as f64 * 0.01).collect();
        let r = run_backtest("BTCUSDT", StrategyKind::MeanReversionRsiBb, MarketCategory::Linear,
                             "15", &candles(&closes), 1000.0, 100.0, 3, 2.0, 4.0, 0.055, 0.02);
        assert!(r.total_trades > 0, "harus ada trade di data gelombang");
        assert!(r.total_fees_usdt > 0.0 && r.total_spread_cost_usdt > 0.0);
        assert!((r.gross_profit_usdt + r.gross_loss_usdt - r.net_pnl_usdt).abs() < 0.05);
        if r.losing_trades > 0 { assert!(r.profit_factor.is_some()); }
        assert!(r.equity_curve.len() <= 501);
        assert_eq!(r.warnings.len(), 4);
    }
    #[test]
    fn grid_is_bounded_and_even() {
        let g = build_grid_plan("BTCUSDT", 100.0, 500.0, 20, 10.0);
        assert_eq!(g.levels.len(), 20);
        assert!((g.low_price - 95.0).abs() < 1e-9);
        assert!((g.per_level_usdt * 20.0 - 500.0).abs() < 1e-9);
    }
}
