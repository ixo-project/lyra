# AGENTS.md — Persistent Context & Rules for Lyra

This file is the source of truth for any AI coding agent starting a fresh session in this repository. **Read this file and the referenced docs before proposing or making code changes.**

## 1. Project Identity

- **Name:** `lyra` (never rename to or brand with `ytm`)
- **Repository:** `ixo-project/lyra`
- **Path:** `/mnt/sata/Projects/Web/rust/ixo-lyra`
- **Goal:** Ultra-lightweight, cross-platform desktop YouTube Music client (Linux, Windows, macOS) that is approachable for non-technical users (clean GUI, **not** a TUI) while using significantly less RAM than `ytm-rs` (200–300 MB).
- **Primary Docs:**
  - `docs/PRD.md` — Product scope, non-goals, RAM targets, UX requirements
  - `docs/ARCHITECTURE.md` — Tech stack, threading, memory budget, ADRs
  - `docs/SYSTEM_DESIGN.md` — Detailed modules, data models, pipelines, storage
  - `docs/ROADMAP.md` — Current phase and next unchecked tasks

## 2. Locked Technical Decisions (Do Not Change Without Explicit Approval)

| Decision | Choice | Why |
|---|---|---|
| Target Platforms | Linux, Windows, macOS | Must stay cross-platform; avoid OS-only UI/tray crates |
| UI Framework | **Slint** (`backend-winit`, `renderer-software`) | Lowest RAM/idle CPU cross-platform GUI without GPU driver bloat |
| Data / Catalog | **Hybrid: Pure Rust InnerTube (`WEB_REMIX` + `/player` fast-path) + `yt-dlp` fallback** | Same catalog completeness as `ytm-rs`; instant playback via direct Rust `/player` (`VISIONOS` / `IOS_PRODUCER` + `visitorData`) sharing the streamer HTTP client + resilient `yt-dlp` fallback for cipher/auth/403 and offline downloads |
| Audio Engine | Streaming HTTP → bounded `ringbuf` (≤ 2 MB) → `symphonia` → `cpal` | Avoids buffering full tracks into RAM |
| Lyrics | Normalized query + duration match (±3 s) → LRCLIB synced → LRCLIB plain → InnerTube Lyrics → `"No lyrics found"` | Accurate sync with clean fallback and empty state |
| TLS / HTTP | Single shared `reqwest` client using `rustls-tls` | Consistent cross-platform builds, no duplicate TLS stacks |
| Media Keys | `souvlaki` | Covers Linux MPRIS, Windows SMTC, macOS Now Playing |
| System Tray | `tray-icon` | Cross-platform tray icon & menu |

## 3. Hard Performance & Memory Invariants

Every feature PR/change MUST respect these budgets:

1. **RAM targets (measured via `VmRSS` / `ps`):**
   - Active playback with window open: **≤ 75 MB** (stretch: ~35–55 MB)
   - Hidden to system tray (audio playing): **≤ 30 MB** (stretch: ~15–25 MB)
2. **Thumbnail budget:**
   - List thumbnails decoded to **max `96×96` px**; Now Playing cover **max `256×256` px**.
   - LRU cache capped at **32 decoded images** (~2–4 MB total).
   - **Must clear UI image cache** when the window is minimized/hidden to tray.
3. **Audio buffer budget:**
   - Never download an entire song into a `Vec<u8>` in memory. Use a bounded streaming ring buffer (**≤ 2 MB**).
4. **Runtime budget:**
   - Keep Tokio runtime small (`worker_threads = 2`).
   - Do not spawn `yt-dlp` for search, browse, lyrics, hover prefetch, or queue listing: use direct Rust InnerTube `/player` first (with TTL cache + single-flight guard), and only fall back to `yt-dlp` for restricted/cipher/403 stream resolution and offline downloads.
5. **No bloat:**
   - Do not enable unnecessary Cargo default features.
   - Keep dependencies minimal; justify any new crate against binary size and RSS impact.
   - No heavy GPU shaders, particle effects, or dozens of theme bundles.

## 4. Security & Privacy Rules

- **Never** ask users for their Google password directly.
- Account auth uses either the isolated `lyra-login` native OS WebView helper (`crates/lyra-login`, which runs as a separate short-lived process on Google's real sign-in page and exits immediately after saving `0600` cookies so the main `lyra` binary links zero WebKit/GTK), user-provided `cookies.txt` / pasted `Cookie:` header, or local browser cookie import (`yt-dlp --cookies-from-browser`).
- On Unix, store cookie/session files with restrictive permissions (`0600`).
- Never commit cookies, auth tokens, or personal downloads to git.

## 5. Code & Workflow Conventions

- Prefer small, cohesive modules aligned with `docs/SYSTEM_DESIGN.md`:
  - `crates/lyra-login/`, `src/innertube/`, `src/resolver/`, `src/audio/`, `src/core/`, `src/lyrics/`, `src/auth/`, `src/transfer/`, `src/downloader/`, `src/integrations/`, `src/ui/`, `ui/app.slint`
- Keep UI thread non-blocking: all network, disk, decoding, and subprocess work runs off the UI thread and sends updates via channels / `slint::invoke_from_event_loop`.
- Write unit tests for pure logic (InnerTube JSON parsers with local fixtures, LRC/lyrics normalization & parsing, queue/shuffle/repeat, resolver TTL cache).
- Run `cargo check && cargo test` before finishing any coding task.
- Update `docs/ROADMAP.md` whenever a milestone/task is completed so future sessions know the exact project state.
- Avoid `unsafe` unless strictly required by an FFI boundary (and document why).

## 6. How to Resume Work in a New Session

1. Read `docs/ROADMAP.md` to find the current phase and next pending items.
2. Check `git status` and recent `git log -n 5` to confirm repo state.
3. Follow the exact architecture and invariants in this file and `docs/SYSTEM_DESIGN.md`.
4. After completing changes, verify with `cargo test` and update `docs/ROADMAP.md`.
