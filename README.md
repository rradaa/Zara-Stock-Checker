<p align="center">
  <img src="assets/app-logo.png" width="108" alt="Zara Stock Checker logo" />
</p>

<h1 align="center">Zara Stock Checker v1.0.0</h1>

<p align="center">
  Unofficial desktop stock monitor for <strong>Zara</strong> built with <strong>Rust + WebView2</strong>.<br />
  Plain cutout image gallery · Multi-product &amp; color watchlist · Price drop alerts · System tray · TR / EN
</p>

---

> **Disclaimer / Yasal Uyarı:** This project is an independent, unofficial open-source tool created for personal use. It is **not** affiliated with, endorsed by, or connected to Zara or Inditex. Please use reasonable check intervals to avoid placing unnecessary load on servers.

---

## Features

- **Multi-Product Watchlist:** Track multiple Zara products and colors at once. Requests run sequentially with randomized jitter to avoid rate limits. (Other Inditex brands use a different API and are not supported yet.)
- **Plain White-Background Cutout Gallery:** Selects only plain studio product shots (`kind: "plain"`), removes the light studio background with a color-bleed defringe algorithm, and lets you browse shots with `‹ / ›` arrows or view the full **Gallery** tab.
- **Multi-Size Critical Red Alerts:** Click any size to toggle it as a full-screen crimson alert target. Other sizes trigger a quiet toast notification.
- **Price History & Drop Alerts:** Tracks price changes per watched item (last 30 points) and notifies when a product gets cheaper.
- **Smart Item Actions:** Per-item **Pause / Resume**, **Snooze 30m**, **Mark Purchased**, **Copy Link**, and **Remove**.
- **System Tray & Start Minimized:** Closing the window hides it quietly to the Windows system tray so monitoring keeps running in the background.
- **Maintenance & Reliability:** One-click **Clear Cache** (clears in-memory images and WebView2 fallback profile), session diagnostics/health stats, optional **GitHub Release update check**, Akamai interstitial recovery, exponential backoff, and sleep prevention.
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
