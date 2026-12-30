<p align="center">
  <img src="assets/app-logo.png" width="108" alt="Zara Stock Checker logo" />
</p>

<h1 align="center">Zara Stock Checker v1.0.8</h1>

<p align="center">
  Unofficial desktop stock monitor for <strong>Zara</strong> built with <strong>Rust + WebView2</strong>.<br />
  Plain cutout image gallery · Multi-product &amp; color watchlist · Price drop alerts · System tray · TR / EN
</p>

---

> **Disclaimer / Yasal Uyarı:** This project is an independent, unofficial open-source tool created for personal use. It is **not** affiliated with, endorsed by, or connected to Zara or Inditex. Please use reasonable check intervals to avoid placing unnecessary load on servers.

---

## Features

- **Multi-Product Watchlist:** Track multiple Zara products and colors at once. Requests run sequentially with randomized jitter to avoid rate limits. (Other Inditex brands use a different API and are not supported yet.)
- **Plain White-Background Cutout Stage:** Selects only plain studio product shots (`kind: "plain"`), removes the light studio background with an adaptive studio-surface & alpha-matting cutout algorithm, and lets you browse shots with `‹ / ›` arrows.
- **Multi-Size Critical Red Alerts:** Click any size to toggle it as a full-screen crimson alert target. Other sizes trigger a quiet toast notification.
- **Price History & Drop Alerts:** Tracks price changes per watched item (last 30 points) and notifies when a product gets cheaper.
- **Watchlist Organization:** Sort by date, price, or stock status; search & filter by custom group tags; rename items; pin favorites to the top; or drag & drop Zara links straight from your browser.
- **Image Zoom Lightbox:** Click any studio product image to inspect it full-screen with zoom (`1x–3.5x`), drag-to-pan, and keyboard navigation.
- **Smart Item Actions:** Per-item **Pin**, **Rename / Tag**, **Pause / Resume**, **Snooze 30m**, **Mark Purchased**, **Copy Link**, and **Remove**.
- **Do Not Disturb & Windows Startup:** Schedule quiet hours (e.g. `01:00–08:00`) to automatically mute alerts, and optionally launch with Windows via the current user's startup registry.
- **Nearby Physical Store Lookup:** On-demand search for nearby Zara stores by city, district, or coordinates with distance and map links.
- **System Tray & Start Minimized:** Closing the window hides it quietly to the Windows system tray so monitoring keeps running in the background.
- **Maintenance & Adaptive Scheduling:** Starvation-free weighted scheduler with restock-wave priority, RFC 6298 latency-aware pacing, per-item 404 isolation, bounded 48 MiB LRU image cache, one-click **Clear Cache**, session diagnostics, optional **GitHub Release update check**, Akamai interstitial recovery, and sleep prevention.
- **Automatic TR / EN Localization:** Detects Windows system language automatically (`tr` or `en`) with an instant `TR | EN` switcher in the top bar.

## Build & Run (Windows)

```powershell
cargo run --release
```

### Tests

```powershell
cargo test
```

### Windows SmartScreen Note

Unsigned Windows `.exe` builds published independently may trigger a **Microsoft Defender SmartScreen** warning until they are signed with a paid Code Signing Certificate or build download reputation. You can always verify or compile directly from source above with `cargo build --release`.

## License

[MIT](LICENSE)
