# Lyra

Ultra-lightweight, cross-platform desktop YouTube Music client built with **Rust** and **Slint** (`renderer-software`).

Lyra gives everyday listeners a clean desktop interface without the memory footprint of Electron wrappers or GPU-heavy Rust GUIs. It targets **<= 75 MB RSS** during active playback with the window open (and **<= 30 MB RSS** when minimized to tray in Phase 4).

## Features

- **Cross-platform GUI:** Linux, Windows, and macOS via Slint software renderer (zero GPU shader or driver bloat).
- **Cozy Cat Cafe theme:** Dark (Espresso Mocha) and Light (Oat-Milk Latte) frosted-glass palettes with translucent window backdrop support and custom vector icons.
- **Full YouTube Music catalog:** Pure-Rust InnerTube (`WEB_REMIX`) client for Home mixes, Explore, Search, collections, and Up Next radio autoplay without spawning `yt-dlp` for browsing.
- **Fast playback & 403 resilience:** Direct InnerTube `/player` fast-path (`VISIONOS` -> `IOS_PRODUCER` with `visitorData`) plus `VISIONOS` HLS `itag=234` ADTS AAC streaming, pre-warmed segment-0 prefetch, single-flight 4h TTL cache, and automatic `yt-dlp` fallback for cipher/auth-restricted tracks.
- **Low-memory audio engine:** Bounded streaming ring buffer (`512 KB`, strictly `<= 2 MB`), 1-segment HLS lookahead, `symphonia` decoding, `cpal` output, drag-to-seek, and instant PCM flush on seek/stop/track switch.
- **Spicy Lyrics stage:** Full-stage immersive synced lyrics view with `256x256` cover art, static album-art ambient tint, distance-based dimming, smooth auto-scroll, instrumental break markers (`...`), `150 ms` timing lead, and click-to-seek. Sources: LRCLIB (`+/-3 s` duration match) -> InnerTube `ANDROID_MUSIC` timed lyrics -> plain fallback -> `"No lyrics found"`.
- **Queue & autoplay:** Shuffle preserving original order, repeat (`off` / `all` / `one`), remove/clear upcoming, and automatic radio expansion when `<= 2` tracks remain.
- **OS media controls:** Linux MPRIS (Waybar/Hyprland/`playerctl`), Windows SMTC, and macOS Now Playing via `souvlaki`.
- **Tight memory budget:** Single shared `reqwest` (`rustls-tls`) client, 32-entry thumbnail LRU (`<= 96x96` list, `<= 256x256` cover), off-screen `VecModel` clearing, Tokio limited to 2 worker + 2 blocking threads, and Linux glibc `mallopt`/`malloc_trim` hints.

## Keyboard Shortcuts

| Key | Action |
|---|---|
| `Space` | Play / Pause |
| `Left` / `Right` | Seek `-5 s` / `+5 s` |
| `M` | Mute / Unmute |
| `Q` | Toggle Queue drawer |
| `L` | Toggle full-stage Spicy Lyrics |
| `Esc` | Close drawer or exit Lyrics stage |

## Current Status

- **Phase 0 (Init & Docs):** Done
- **Phase 1 (Core Playback MVP):** Done
- **Phase 2 (Queue, Autoplay & Synced Lyrics):** Done
- **Phase 3 (Account Login, Library & Offline Downloads):** In progress / Next
- **Phase 4 (Desktop Integration & Hardening):** `souvlaki` MPRIS/SMTC/Now Playing done; `tray-icon` + hide-to-tray cache eviction next

See [`docs/ROADMAP.md`](docs/ROADMAP.md) for the full checklist.

## Prerequisites

- Rust toolchain (edition 2024; tested locally on `rustc 1.100`)
- `yt-dlp` (fallback stream resolution & upcoming offline downloads)
- `ffmpeg` (upcoming offline download metadata & cover art)
- Linux dev headers: `alsa-lib`, `dbus` (for `cpal` and `souvlaki` MPRIS)

## Build & Run

```bash
cargo build --release
./target/release/lyra
```

Or check/test during development:

```bash
cargo clippy --all-targets -- -D warnings
cargo test
```

## Security & Privacy

Lyra never asks for your Google password. Optional YouTube cookie authentication uses user-provided `cookies.txt` (Netscape format) or local browser cookie import (`yt-dlp --cookies-from-browser`). On Unix, config and cookie settings are saved with restrictive `0600` permissions.

## Documentation

- [`AGENTS.md`](AGENTS.md): Persistent rules, memory invariants, and conventions
- [`docs/PRD.md`](docs/PRD.md): Product requirements, targets, and non-goals
- [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md): Tech stack, thread model, memory budget, and ADRs
- [`docs/SYSTEM_DESIGN.md`](docs/SYSTEM_DESIGN.md): Modules, data models, pipelines, and storage layout
- [`docs/ROADMAP.md`](docs/ROADMAP.md): Phased checklist and current progress
- [`docs/SESSION.md`](docs/SESSION.md): Working context and handoff notes
