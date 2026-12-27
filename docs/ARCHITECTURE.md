# Architecture Design — Lyra

## 1. High-Level Architecture

Lyra separates the UI thread from all async I/O, audio decoding, and subprocess orchestration using typed message channels.

```mermaid
flowchart LR
    UI["Slint UI Thread<br/>(renderer-software)"]
    Core["Core Controller<br/>(Tokio, 2 worker threads)"]
    Innertube["InnerTube Client<br/>(reqwest + rustls)"]
    Lyrics["Lyrics Pipeline<br/>(LRCLIB + InnerTube)"]
    Resolver["Stream Resolver<br/>(yt-dlp + TTL cache)"]
    Audio["Audio Thread<br/>(ringbuf <= 2 MB + symphonia + cpal)"]
    Thumb["Thumbnail Loader<br/>(downscale + LRU max 32)"]
    Auth["Auth Manager<br/>(cookies.txt / browser)"]
    DL["Offline Downloader<br/>(yt-dlp + ffmpeg)"]
    Sys["OS Integration<br/>(souvlaki + tray-icon)"]

    UI -->|"AppCommand (mpsc)"| Core
    Core -->|"UiEvent / invoke_from_event_loop"| UI
    Core --> Innertube
    Core --> Lyrics
    Core --> Resolver
    Core --> Audio
    Core --> Thumb
    Core --> Auth
    Core --> DL
    Core --> Sys
```

## 2. Threading & Concurrency Model

| Thread / Runtime | Responsibility | Blocking Allowed? |
|---|---|---|
| **Main / UI Thread** | Slint event loop, rendering, user input, `tray-icon` / `souvlaki` dispatch | **No** |
| **Tokio Async Runtime (`worker_threads = 2`)** | InnerTube HTTP, LRCLIB requests, thumbnail downloads, audio HTTP chunk streamer, `yt-dlp`/`ffmpeg` subprocesses | Async only |
| **Audio Decode / Output Thread** | Reads from bounded `ringbuf`, decodes via `symphonia`, pushes PCM frames to `cpal` callback | Yes (dedicated thread) |

Keeping Tokio at **2 worker threads** reduces thread-stack memory overhead and allocator fragmentation compared to default all-core thread pools.

## 3. Memory Budget Breakdown (Target RSS)

| Component | Window Open (Playing) | Minimized to Tray (Playing) |
|---|---|---|
| Slint UI + software framebuffer | ~12–25 MB | ~2–5 MB (hidden) |
| Rust runtime, Tokio (2 threads), TLS | ~8–15 MB | ~8–15 MB |
| Thumbnail LRU cache (max 32 images) | ~2–4 MB | **0 MB (cleared)** |
| Audio ring buffer + `symphonia` decoder | ~2–4 MB | ~2–4 MB |
| InnerTube metadata / queue / lyrics | ~1–3 MB | ~1–3 MB |
| OS shared libs / allocator overhead | ~10–20 MB | ~5–10 MB |
| **Estimated Total** | **~35–71 MB** | **~18–37 MB** |

> Note: When `yt-dlp` spawns briefly to resolve a stream URL, it runs in a short-lived child process and exits immediately — its memory does not persist inside `lyra`.

## 4. Dependency & Platform Strategy

- **UI:** `slint` (`backend-winit`, `renderer-software`, `compat-1-2`) + `slint-build`
- **HTTP / TLS:** `reqwest` (`rustls-tls`, `json`, `stream`, `cookies`) — single shared client
- **Async:** `tokio` (`rt-multi-thread`, `sync`, `process`, `fs`, `time`)
- **Audio:** `symphonia` (enable only needed demuxers/codecs: `mp4`/`aac`, `ogg`/`vorbis`, `opus` or ffmpeg fallback if needed, `mp3`), `cpal`, `ringbuf`
- **Images:** `image` (`jpeg`, `png`, `webp`)
- **OS Integration:**
  - `souvlaki`: Linux MPRIS (D-Bus), Windows SMTC, macOS Now Playing
  - `tray-icon`: cross-platform system tray icon & menu
- **Utilities:** `serde`, `serde_json`, `directories`, `lru`

## 5. Architecture Decision Records (ADRs)

### ADR-001: Slint (`renderer-software`) over GTK4 and `egui + glow`
- **Context:** Target is **cross-platform** (Linux, Windows, macOS) with **significantly lower RAM** than `ytm-rs` (200–300 MB) and an approachable UI for everyday users.
- **Rejected:**
  - *GTK4 + libadwaita:* Lowest RAM on Linux, but poor cross-platform story for Windows/macOS.
  - *`egui + glow`:* Good cross-platform DX, but OpenGL context/font atlas and immediate-mode redraw patterns make aggressive idle/RAM minimization harder.
- **Decision:** **Slint with `renderer-software`** — true cross-platform portability, ~0% idle CPU (retained-mode), no GPU driver memory bloat, clean declarative UI.

### ADR-002: Hybrid InnerTube (Rust) + `yt-dlp` Fallback
- **Context:** Spawning `yt-dlp` (Python) for every search or track play adds ~1.5-3 s startup latency and can mismatch IPv4/IPv6 with Rust's HTTP streamer (triggering HTTP 403). Pure-Rust JS cipher decryption adds complexity and maintenance overhead.
- **Decision:** Use **InnerTube API directly in Rust** for all metadata, search, queue/radio, lyrics, library (`WEB_REMIX`), AND fast-path audio stream URL resolution (`VISIONOS` -> `IOS_PRODUCER` `/youtubei/v1/player` with `visitorData`, sharing the exact same `reqwest` client as the audio streamer for ~100-300 ms start and consistent IP/TLS). Fall back automatically to **`yt-dlp`** (cached with TTL) only when a track requires cipher decryption, account cookies, or hits 403, plus for offline downloads.

### ADR-003: Bounded Ring Buffer Audio Streaming
- **Context:** Downloading full tracks into RAM inflates memory usage and delays playback start.
- **Decision:** Stream HTTP audio chunks into a bounded **≤ 2 MB `ringbuf`** fed directly into `symphonia` → `cpal`.

### ADR-004: Cross-Platform Media Keys & Tray
- **Context:** Platform-specific crates (`mpris-server`, `ksni`) only work on Linux.
- **Decision:** Use **`souvlaki`** (media controls) and **`tray-icon`** (system tray) across Linux, Windows, and macOS.

### ADR-005: CI Matrix for Cross-Platform Quality
- **Context:** Local development happens on Linux (Arch Linux).
- **Decision:** Add a GitHub Actions workflow testing `cargo check`, `cargo test`, and `cargo build --release` on `ubuntu-latest`, `windows-latest`, and `macos-latest`.
