# Product Requirements Document (PRD) — Lyra

## 1. Overview

**Lyra** is an ultra-lightweight, cross-platform desktop music player for **YouTube Music** written in **Rust**. It gives everyday users a clean, familiar desktop interface without the memory footprint of Electron wrappers, browser tabs, or GPU-heavy Rust GUIs (e.g., `ytm-rs` using ~200–300 MB RSS during playback).

## 2. Problem Statement

- Web/Electron YouTube Music clients regularly consume **500 MB+ RAM**.
- Even existing native Rust clients like `ytm-rs` can consume **200–300 MB RAM** on desktop systems due to GPU contexts, large decoded cover-art caches, font atlases, and heavy themes.
- Terminal UIs (TUIs) hit ultra-low RAM but are intimidating for non-technical users.

**Lyra** solves this by pairing a simple, approachable desktop GUI (**Slint software renderer**) with strict memory budgeting and a fast hybrid backend (**InnerTube + `yt-dlp`**).

## 3. Target Users

- **Everyday listeners** who want a simple desktop music app (Search, Play, Queue, Lyrics, Library, Offline) with zero terminal knowledge required.
- **Low-RAM / efficiency-minded users** running on laptops, older hardware, or alongside heavy dev/creative workloads.

## 4. Goals & Success Metrics

| Metric | Target | Notes |
|---|---|---|
| Active playback RAM (window open) | **≤ 75 MB RSS** | Stretch: 35–55 MB |
| Background playback RAM (minimized to tray) | **≤ 30 MB RSS** | Stretch: 15–25 MB; image cache cleared |
| Search latency (InnerTube) | **~100–300 ms** | No subprocess spawned per search |
| Idle CPU usage | **~0–1%** | Event-driven retained UI |
| Catalog completeness | **100% parity with YouTube Music** | Same InnerTube `WEB_REMIX` data source |
| Supported OSes | **Linux, Windows, macOS** | Verified via GitHub Actions CI matrix |

## 5. Non-Goals

- Video playback / music video streaming window (audio-only playback).
- 30+ bundled themes, shaders, animated karaoke word-by-word particles, or GPU visualizers.
- Asking users for or storing Google passwords.
- SponsorBlock, Discord Rich Presence, or Last.fm scrobbling in MVP (can be evaluated post-v1 as optional opt-in modules).
- Equalizer DSP in MVP (post-v1 candidate if RSS stays within budget).

## 6. Functional Requirements

### F1. Search & Browse
- Browse `Home` feed (`FEmusic_home` with mood filter chips and song/album shelves) and `Explore` (`FEmusic_explore`) via pure-Rust InnerTube `browse` (`WEB_REMIX`, zero `yt-dlp` subprocesses).
- Search songs, albums, artists, and playlists via InnerTube `search` from the persistent top pill search bar.
- Browse album/playlist tracklists via InnerTube `browse`.
- Pagination via continuation tokens and paged shelves (`3x4` tracks per page).

### F2. Playback & Queue / Autoplay
- Play, pause, resume, seek, previous, next, and volume control.
- Queue management: play now, play next, add to end, remove, shuffle, repeat (off / one / all).
- Autoplay / Radio: automatically fetch similar tracks via InnerTube `next` when ≤ 2 tracks remain in the queue.

### F3. Synced Lyrics
- Automatic lookup when track changes.
- Query normalization (strip `(Official Video)`, `[MV]`, `(Audio)`, `(Lyrics)`, `feat.`, etc.) and duration matching (±3 s).
- Fallback chain:
  1. LRCLIB synced lyrics (`[mm:ss.xx]`)
  2. LRCLIB plain lyrics
  3. InnerTube `browse` Lyrics tab (timed or plain)
  4. Clean empty state: **`No lyrics found`**
- Highlight active line in sync with playback; clicking a synced line seeks to that timestamp.

### F4. Account Login & Personal Library
- Optional login using local cookies (`cookies.txt` import or browser cookie selection via `yt-dlp --cookies-from-browser`).
- Display Liked Music and user-saved playlists in the Library tab.
- Forward cookies to `yt-dlp` so age-restricted tracks and Premium audio bitrates work when available.

### F5. Offline Downloads
- Download tracks in the background via `yt-dlp` + `ffmpeg` as `.m4a` or `.opus` with embedded cover art and metadata tags.
- Dedicated Downloads tab listing local files; playable completely offline without spawning `yt-dlp`.

### F6. Cross-Platform Desktop Integration
- Hardware media keys, Bluetooth headset controls, and OS media widgets via `souvlaki` (Linux MPRIS, Windows SMTC, macOS Now Playing).
- System tray icon via `tray-icon` (Show/Hide, Play/Pause, Next, Previous, Quit).
- Closing the window optionally minimizes to tray while continuing playback and releasing UI image caches.

## 7. UX Requirements (Approachable for Everyday Users)

- Clean Aeri-inspired desktop shell:
  - Collapsible left sidebar (`224px` expanded / `64px` icon rail) with `Home`, `Explore`, `Library`, `Downloads`, a `Playlists` section, and bottom `Settings`.
  - Persistent top header bar with history navigation (`Back`, `Forward`, `Refresh`), global pill `Search` input (`Search songs, albums, artists`), and account status button.
  - `Home` canvas featuring mood filter chips, paged `3x4` (`12` tracks/page) multi-column track shelves (`Play all` + `<` `>` controls keeping visible thumbnails <= 24, safely under the 32-image LRU cap), and a horizontal square cover shelf (`Listen again`).
  - Persistent bottom player bar (`74px`) with a full-width `3px` top-edge scrubbable progress line, left `48x48` cover + track info + Like action, centered transport with circular Play/Pause button, and right timestamp + volume control + `Lyrics` and `Queue` right-drawer toggles.
- Atmospheric Dark studio default palette (layered charcoal + static top ambient wash, zero GPU blur) with a full Light mode toggle in Settings.
- Clear error messages (e.g., missing `yt-dlp` or `ffmpeg` displays an actionable hint instead of a raw panic/stack trace).
- Smooth empty, loading, and error states (`No results`, `Queue is empty`, `No lyrics found`, `Connect account to view Library`).

## 8. Release Risks & Mitigations

| Risk | Mitigation |
|---|---|
| YouTube changes InnerTube JSON schema | Isolate parsers in `src/innertube/` with local JSON fixture tests |
| YouTube rotates audio cipher/signature | Delegate audio URL extraction to `yt-dlp` with TTL cache & 403 refresh |
| Cross-platform bugs on Windows/macOS | CI matrix building & testing on `ubuntu-latest`, `windows-latest`, `macos-latest` |
| Unofficial API ToS constraints | Document clearly; never bundle or automate credential scraping |
