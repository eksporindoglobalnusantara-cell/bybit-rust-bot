# 🦀 Bybit Rust Trading Bot + iPhone PWA Dashboard

Bot trading cryptocurrency ditulis 100% dalam **Rust** (`axum` + `tokio` + `reqwest`) dengan dashboard **Web App PWA** yang dirancang khusus agar bisa di-install ke Home Screen iPhone (Safari → Share → *Add to Home Screen*).

## Fitur Utama
- **Mode DEMO & LIVE (Real Trading)**: Mendukung Bybit V5 API **Demo Trading** (`api-demo.bybit.com`) dan **Real/Live** (`api.bybit.com`) dengan 1 tombol switch + pengaman otomatis stop bot saat berpindah mode.
- **Spot & Futures (USDT Perpetual)**: Mendukung kategori `spot` dan `linear` (dengan pengaturan leverage, Stop Loss, dan Take Profit otomatis).
- **3 Strategi Terkenal**:
  1. **Smart Value DCA (Ala Warren Buffett)** — akumulasi saat harga diskon di bawah SMA100 & RSI oversold.
  2. **Trend Following (EMA 9/21/50)** — strategi klasik Wall Street (Golden Cross / Death Cross).
  3. **Mean Reversion (RSI 14 + Bollinger Bands 20,2)** — beli saat jenuh jual, jual saat jenuh beli.
- **Backtest Data Historis Asli Bybit**: Uji profitabilitas strategi langsung memakai data candle asli Bybit sebelum menyalakan bot.

## Cara Menjalankan di Windows
1. Klik dua kali `start-bot.bat`, atau jalankan di PowerShell:
   ```powershell
   .\target\release\bybit-rust-bot.exe
   ```
2. Terminal akan menampilkan URL lokal untuk **PC** (`http://localhost:8080`) dan **iPhone Safari** (`http://<IP-PC-KAMU>:8080`).
3. Untuk memasang di iPhone:
   - Pastikan iPhone dan PC Windows terhubung di **Wi-Fi yang sama**.
   - Buka URL `http://<IP-PC-KAMU>:8080` di **Safari iPhone**.
   - Ketuk tombol **Share** → **Add to Home Screen**.

## Cara Menghubungkan Akun Demo Bybit
1. Login ke [Bybit](https://www.bybit.com) → pindah ke **Demo Trading**.
2. Buka **API Management** → **Create New Key** → pilih **System-generated API Keys**.
3. Centang izin **Read-Write** untuk **Unified Trading** saja (jangan centang Withdraw).
4. Buka tab **Settings** di dashboard PWA, paste **Demo API Key** dan **Demo API Secret**, lalu klik **Simpan Pengaturan**.
   *(API Key hanya disimpan secara lokal di file `bot_config.json` di PC kamu.)*

> **Disclaimer:** Trading aset kripto memiliki risiko tinggi. Selalu uji strategi dengan Backtest dan Akun Demo Bybit sebelum menggunakan dana asli.
