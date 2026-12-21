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
    pub equity_curve: Vec<f64>,
    pub recent_trades: Vec<BacktestTrade>,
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

/// Evaluate strategy on chronological candle slice.
pub fn evaluate_strategy(
    strategy: StrategyKind,
    category: MarketCategory,
    candles: &[Candle],
) -> StrategySignal {
    if candles.len() < 55 {
        let price = candles.last().map(|c| c.close).unwrap_or(0.0);
        return StrategySignal {
            action: SignalAction::Hold,
            reason: "Menunggu data candle yang cukup".to_string(),
            rsi: 50.0,
            ema_fast: price,
            ema_slow: price,
            price,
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
                        "Value Diskon {:.2}% di bawah SMA100 & RSI {:.1} (oversold)",
                        discount_pct, rsi
                    ),
                    rsi,
                    ema_fast: ema9[last],
                    ema_slow: sma_long,
                    price,
                }
            } else if rsi > 72.0 && price > sma_long * 1.03 {
                StrategySignal {
                    action: SignalAction::Sell,
                    reason: format!(
                        "Overvalued: harga +{:.2}% di atas SMA100 & RSI {:.1} (take profit)",
                        -discount_pct, rsi
                    ),
                    rsi,
                    ema_fast: ema9[last],
                    ema_slow: sma_long,
                    price,
                }
            } else {
                StrategySignal {
                    action: SignalAction::Hold,
                    reason: format!(
                        "Menunggu harga diskon (RSI {:.1}, selisih SMA100: {:.2}%)",
                        rsi, -discount_pct
                    ),
                    rsi,
                    ema_fast: ema9[last],
                    ema_slow: sma_long,
                    price,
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
                        "Golden Cross EMA9 > EMA21 di atas tren EMA50 (RSI {:.1})",
                        rsi
                    ),
                    rsi,
                    ema_fast: ema9[last],
                    ema_slow: ema21[last],
                    price,
                }
            } else if bearish_cross && price < ema50[last] && rsi > 30.0 {
                let reason = if category == MarketCategory::Spot {
                    format!("Death Cross EMA9 < EMA21 — sinyal jual Spot (RSI {:.1})", rsi)
                } else {
                    format!("Death Cross EMA9 < EMA21 — sinyal Short Futures (RSI {:.1})", rsi)
                };
                StrategySignal {
                    action: SignalAction::Sell,
                    reason,
                    rsi,
                    ema_fast: ema9[last],
                    ema_slow: ema21[last],
                    price,
                }
            } else {
                let trend = if ema9[last] > ema21[last] {
                    "Bullish"
                } else {
                    "Bearish"
                };
                StrategySignal {
                    action: SignalAction::Hold,
                    reason: format!("Tren {} stabil (RSI {:.1}), tunggu crossover", trend, rsi),
                    rsi,
                    ema_fast: ema9[last],
                    ema_slow: ema21[last],
                    price,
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
                        "Harga menyentuh Lower BB ({:.2}) & RSI {:.1} oversold",
                        bb_lower, rsi
                    ),
                    rsi,
                    ema_fast: bb_lower,
                    ema_slow: bb_mid,
                    price,
                }
            } else if price >= bb_upper && rsi > 66.0 {
                StrategySignal {
                    action: SignalAction::Sell,
                    reason: format!(
                        "Harga menyentuh Upper BB ({:.2}) & RSI {:.1} overbought",
                        bb_upper, rsi
                    ),
                    rsi,
                    ema_fast: bb_upper,
                    ema_slow: bb_mid,
                    price,
                }
            } else {
                StrategySignal {
                    action: SignalAction::Hold,
                    reason: format!(
                        "Harga di dalam kanal BB ({:.2} - {:.2}), RSI {:.1}",
                        bb_lower, bb_upper, rsi
                    ),
                    rsi,
                    ema_fast: ema9[last],
                    ema_slow: bb_mid,
                    price,
                }
            }
        }
    }
}

/// Run historical backtest over fetched Bybit candles.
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
) -> BacktestResult {
    let fee_rate = 0.00055; // Bybit 0.055% taker fee
    let eff_leverage = if category == MarketCategory::Linear {
        leverage.max(1) as f64
    } else {
        1.0
    };

    let mut capital = initial_capital;
    let mut peak_capital = initial_capital;
    let mut max_drawdown_pct = 0.0_f64;
    let mut equity_curve = Vec::new();
    let mut trades = Vec::new();

    // Open position state: (is_long, entry_price, entry_time, margin_used)
    let mut open_pos: Option<(bool, f64, i64, f64)> = None;

    let start_idx = 60.min(candles.len());
    for i in start_idx..candles.len() {
        let c = &candles[i];

        // 1. Check SL / TP on active position first
        if let Some((is_long, entry_price, entry_time, margin)) = open_pos {
            let sl_price = if is_long {
                entry_price * (1.0 - stop_loss_pct / 100.0)
            } else {
                entry_price * (1.0 + stop_loss_pct / 100.0)
            };
            let tp_price = if is_long {
                entry_price * (1.0 + take_profit_pct / 100.0)
            } else {
                entry_price * (1.0 - take_profit_pct / 100.0)
            };

            let exit_hit = if is_long {
                if c.low <= sl_price {
                    Some((sl_price, "Stop Loss"))
                } else if c.high >= tp_price {
                    Some((tp_price, "Take Profit"))
                } else {
                    None
                }
            } else if c.high >= sl_price {
                Some((sl_price, "Stop Loss"))
            } else if c.low <= tp_price {
                Some((tp_price, "Take Profit"))
            } else {
                None
            };

            if let Some((exit_price, reason)) = exit_hit {
                let raw_pct = if is_long {
                    (exit_price - entry_price) / entry_price
                } else {
                    (entry_price - exit_price) / entry_price
                };
                let notional = margin * eff_leverage;
                let gross_pnl = notional * raw_pct;
                let fees = notional * fee_rate * 2.0;
                let net_pnl = gross_pnl - fees;
                capital += net_pnl;

                trades.push(BacktestTrade {
                    entry_time,
                    exit_time: c.timestamp,
                    side: if is_long { "LONG" } else { "SHORT" }.to_string(),
                    entry_price,
                    exit_price,
                    pnl_usdt: net_pnl,
                    pnl_pct: (net_pnl / margin) * 100.0,
                    exit_reason: reason.to_string(),
                });
                open_pos = None;
            }
        }

        // 2. Evaluate signal if no position open (or close on opposite signal)
        let sig = evaluate_strategy(strategy, category, &candles[..=i]);

        if let Some((is_long, entry_price, entry_time, margin)) = open_pos {
            let should_flip_close = (is_long && sig.action == SignalAction::Sell)
                || (!is_long && sig.action == SignalAction::Buy);
            if should_flip_close {
                let exit_price = c.close;
                let raw_pct = if is_long {
                    (exit_price - entry_price) / entry_price
                } else {
                    (entry_price - exit_price) / entry_price
                };
                let notional = margin * eff_leverage;
                let net_pnl = (notional * raw_pct) - (notional * fee_rate * 2.0);
                capital += net_pnl;

                trades.push(BacktestTrade {
                    entry_time,
                    exit_time: c.timestamp,
                    side: if is_long { "LONG" } else { "SHORT" }.to_string(),
                    entry_price,
                    exit_price,
                    pnl_usdt: net_pnl,
                    pnl_pct: (net_pnl / margin) * 100.0,
                    exit_reason: "Opposite Signal".to_string(),
                });
                open_pos = None;
            }
        }

        if open_pos.is_none() && capital > 10.0 {
            let margin = order_usdt.min(capital * 0.95);
            match sig.action {
                SignalAction::Buy => {
                    open_pos = Some((true, c.close, c.timestamp, margin));
                }
                SignalAction::Sell => {
                    // Only open Short on Linear Futures (and not in Buffett Spot DCA mode)
                    if category == MarketCategory::Linear
                        && strategy != StrategyKind::SmartValueDca
                    {
                        open_pos = Some((false, c.close, c.timestamp, margin));
                    }
                }
                SignalAction::Hold => {}
            }
        }

        if capital > peak_capital {
            peak_capital = capital;
        }
        let dd = ((peak_capital - capital) / peak_capital) * 100.0;
        if dd > max_drawdown_pct {
            max_drawdown_pct = dd;
        }
        equity_curve.push((capital * 100.0).round() / 100.0);
    }

    let total_trades = trades.len();
    let winning_trades = trades.iter().filter(|t| t.pnl_usdt > 0.0).count();
    let losing_trades = total_trades.saturating_sub(winning_trades);
    let win_rate_pct = if total_trades > 0 {
        (winning_trades as f64 / total_trades as f64) * 100.0
    } else {
        0.0
    };
    let net_pnl_usdt = capital - initial_capital;
    let total_return_pct = (net_pnl_usdt / initial_capital) * 100.0;

    let recent_trades = trades.into_iter().rev().take(20).collect();

    BacktestResult {
        symbol: symbol.to_uppercase(),
        strategy: strategy.display_name().to_string(),
        category,
        interval: interval.to_string(),
        candles_tested: candles.len(),
        initial_capital,
        final_capital: (capital * 100.0).round() / 100.0,
        net_pnl_usdt: (net_pnl_usdt * 100.0).round() / 100.0,
        total_return_pct: (total_return_pct * 100.0).round() / 100.0,
        total_trades,
        winning_trades,
        losing_trades,
        win_rate_pct: (win_rate_pct * 100.0).round() / 100.0,
        max_drawdown_pct: (max_drawdown_pct * 100.0).round() / 100.0,
        equity_curve,
        recent_trades,
    }
}
