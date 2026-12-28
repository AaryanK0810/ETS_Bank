# ETS2 Bank

A native, high-performance **Rust** companion app and relay server for **Euro Truck Simulator 2** that lets players send real in-game money (`money_account`) to each other across **macOS** and **Windows**—working in **SCS Convoy**, **offline / single-player**, or even asynchronously when a friend is offline.

## Workspace Layout

- `crates/shared` — Shared WebSocket protocol messages and Euro formatting helpers.
- `crates/ets2-core` — Cross-platform ETS2 folder discovery (macOS/Windows/Linux), hex profile name decoding, `config.cfg` patcher, and atomic `game.sii` reader/writer with automatic `.ets2bank.bak` backups.
- `crates/server` — Lightweight WebSocket + SQLite (`axum` + `rusqlite`) room relay and single-claim transfer ledger.
- `crates/app` — Native GPU-accelerated desktop app (`eframe`/`egui`) with live `quicksave/game.sii` file watching and native OS notifications.

## Quick Start (Local Testing)

### 1. Start the Relay Server
```bash
cargo run --release -p ets2-bank-server
```
Default address: `ws://127.0.0.1:8787/ws` (health check at `http://127.0.0.1:8787/health`).  
Configure with env vars or CLI flags: `HOST`, `PORT`, `DB_PATH`.

### 2. Run the Native Desktop App
```bash
cargo run --release -p ets2-bank
```

## One-Time ETS2 Setup (Each Player)

1. In ETS2 **Edit Profile**, uncheck **Use Steam Cloud** for the profile you want to use (otherwise Steam may overwrite local save edits).
2. In **ETS2 Bank**, click **Configure ETS2 Automatically** — this backs up `config.cfg` and enables:
   - `uset g_save_format "2"` (plain-text `game.sii` saves)
   - `uset g_convoy_allow_load "1"` (allows Quick Load inside Convoy sessions)
3. Restart ETS2 and press your **Quick Save** key (bind one in *Options → Keys & Buttons → Quick Save / Quick Load* if not already set).

## Sending & Receiving Money

### Sender
1. Press **Quick Save** in ETS2 (ETS2 Bank updates your live balance automatically).
2. Select a friend (or type their name even if they are offline), enter an amount, and click **Send Money Now**.
3. Press **Quick Load** in ETS2 — your balance updates immediately and persists into offline mode.

### Receiver
1. Receive a native OS notification when a friend sends you money.
2. Press **Quick Save** in ETS2 and click **Claim** (or enable **Auto-claim whenever I press Quick Save**).
3. Press **Quick Load** in ETS2 — the Euros are now permanently in your ETS2 bank account.

## Hosting the Server for Friends

Deploy the included `Dockerfile` to **Fly.io**, **Render**, **Railway**, or any VPS, then share your `wss://<your-domain>/ws` URL and a Room Code (e.g. `CONVOY1`) with friends.

## Building macOS & Windows Binaries

Push a version tag (e.g. `v0.1.0`) or trigger `.github/workflows/release.yml` on GitHub Actions to build:
- `ets2-bank-macos-arm64` (Apple Silicon)
- `ets2-bank-macos-x64` (Intel Mac)
- `ets2-bank-windows-x64.exe` (Windows 10/11)
- `ets2-bank-server-linux-x64`
