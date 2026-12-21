#!/usr/bin/env bash
set -e

echo "=================================================="
echo "  Deploy Bybit Rust Bot 24/7 ke VPS Linux (Docker)"
echo "=================================================="

if ! command -v docker &> /dev/null; then
  echo "[1/3] Menginstall Docker..."
  curl -fsSL https://get.docker.com | sh
fi

if [ ! -f bot_config.json ]; then
  echo "{}" > bot_config.json
fi

echo "[2/3] Build & jalankan container..."
docker compose up -d --build

IP=$(curl -s ifconfig.me || echo "IP-VPS-KAMU")
echo "=================================================="
echo "  SELESAI! Bot berjalan 24/7."
echo "  Buka di iPhone Safari: http://${IP}:8080"
echo "  Lalu Share -> Add to Home Screen"
echo "=================================================="
