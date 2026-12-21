const CACHE_NAME = 'bybit-rust-bot-v1';

self.addEventListener('install', (event) => {
  self.skipWaiting();
});

self.addEventListener('activate', (event) => {
  event.waitUntil(clients.claim());
});

self.addEventListener('fetch', (event) => {
  // Always go network-first for live trading data
  event.respondWith(fetch(event.request).catch(() => caches.match(event.request)));
});
