# System Design: Lyra

## 1. Directory Layout

```text
lyra/
├── Cargo.toml
├── build.rs
├── crates/
│   └── lyra-login/            # Isolated OS WebView Google Sign-In helper (exits immediately, 0 MB main-app RAM)
├── ui/
│   ├── assets/                # 5 compact cat PNG illustrations (~140 KB total) decoded once at startup
│   ├── theme.slint            # Cozy Cat Cafe Dark (Espresso Mocha) / Light (Oat-Milk Latte) WCAG AA tokens + glass toggle
│   ├── icons.slint            # Pure vector Slint Path icons (tiny-skia, zero external icon fonts)
│   ├── cat_art.slint          # CatAssets global, companion widget, slider knob, and state illustrations
│   ├── components.slint       # Shared structs, PlaybackState global, accessible buttons, track rows, cards, banners
│   ├── sidebar.slint          # Collapsible left navigation rail and playlists section
│   ├── topbar.slint           # Back/Forward/Refresh history bar, search pill (plus Spotify/Apple links), and user avatar shortcut
│   ├── drawer.slint           # Right Queue and compact auto-scrolling Lyrics drawer (with Full view toggle)
│   ├── lyrics_stage.slint     # Full-stage Spicy Lyrics view (256px cover, distance-dimmed synced lines, auto-scroll, instrumental dots)
│   ├── player_bar.slint       # Scrubbable progress bar, clickable cover, transport controls, offline download, cat companion, volume
│   ├── library_views.slint    # Authenticated Library (Liked Music, Your Playlists, Recent History, Import/Export) and Offline Downloads views
│   ├── account_settings.slint # Aeri-style Settings > Account pane (Sign in with Google, profile card, multi-channel switcher, cookie fallback)
│   ├── transfer_settings.slint # Aeri-style Settings > Connections Import card (Transfer, Sign in to Spotify, Paste sp_dc cookie) + Export
│   ├── transfer_view.slint    # Full-stage 3-screen Aeri Playlist Transfer Studio (2-col Setup, 4-KPI Overview, 2-col Check tracks split pane)
│   ├── discord_settings.slint # Aeri-style Settings > Discord pane with live Profile Card (Lyra badge) + Member List preview
│   ├── settings_view.slint    # Centered Aeri-style SettingsModal popup overlay (Ctrl+, / Esc, live search, 4 grouped sections)
│   ├── views.slint            # Home shelves (3x4 Song mixes + Listen again cards)
│   └── app.slint              # Main AppWindow shell combining all panels
├── src/
│   ├── main.rs                # App bootstrap, Tokio runtime (2 workers), Slint event loop wiring
│   ├── core/
│   │   ├── mod.rs             # Core controller loop & command/event definitions (local offline bypass, task abort on track switch)
│   │   ├── mem.rs             # Linux glibc mallopt(M_ARENA_MAX=2, M_MMAP_THRESHOLD=128KB, M_TOP_PAD=0, M_TRIM_THRESHOLD=64KB) + malloc_trim(0)
│   │   ├── queue.rs           # PlaybackQueue: shuffle (preserves original order), repeat, remove/clear, radio autoplay trigger
│   │   └── config.rs          # Persistent user settings (theme, glass, yt-dlp, cookies, tray, Discord RPC, volume, prefer_hls; 0600 on Unix)
│   ├── innertube/
│   │   ├── mod.rs
│   │   ├── client.rs          # HTTP client for youtubei/v1/ (WEB_REMIX: search, browse, library, like/removelike, next, lyrics)
│   │   ├── models.rs          # Track, ShelfCard, HomeFeed, LibraryFeed, SearchPage, WatchNextPage, InnertubeLyrics
│   │   ├── parse.rs           # Pure JSON parsers for search, browse, library playlists, watch_next, and lyrics
│   │   └── tests.rs           # Local JSON fixture unit tests
│   ├── resolver/
│   │   ├── mod.rs             # Hybrid resolver: direct InnerTube /player fast-path + yt-dlp fallback (cookies, --check-formats on 403)
│   │   ├── innertube_player.rs # Direct /youtubei/v1/player (VISIONOS -> IOS_PRODUCER + visitorData) sharing the audio reqwest client
│   │   └── cache.rs           # TTL cache (4h, cap 8) + single-flight deduplication + warm segment-0 cap (2)
│   ├── audio/
│   │   ├── mod.rs
│   │   ├── player.rs          # Playback loop, abort-on-drop StreamerTaskGuard, symphonia decode, resampler, cpal output, instant PCM flush
│   │   ├── local_file.rs      # Direct local-disk Symphonia decoder for offline .m4a/.mp3/.ogg files (0 KB network ringbuf)
│   │   ├── stream.rs          # Chunked HTTP/query Range fetcher (128 KB chunks) -> bounded ringbuf (256 KB, <= 2 MB) -> RingMediaSource
│   │   └── hls.rs             # HLS itag=234 packed-audio ADTS parser & Symphonia AAC decoder (abort-on-drop lookahead, ~150 KB RAM)
│   ├── lyrics/
│   │   ├── mod.rs             # Pipeline coordinator + 8-entry LRU cache (LRCLIB synced -> InnerTube timed -> plain -> NotFound)
│   │   ├── normalize.rs       # Title/artist cleanup + +/-3 s duration tolerance matching
│   │   └── lrc.rs             # [mm:ss.xx] parser, [offset] support, and active line lookup
│   ├── auth/
│   │   ├── mod.rs             # Isolated lyra-login launcher (mtime auto-rebuild), 0600 profile/avatar cache, Cookie/Netscape parser, browser import
│   │   └── sha1.rs            # Pure safe Rust FIPS 180-4 SHA-1 for SAPISIDHASH Authorization headers
│   ├── transfer/
│   │   ├── mod.rs             # Playlist transfer coordinator, duplicate detection + UTF-8 CSV / M3U exporter
│   │   ├── spotify_account.rs # Zero-429 Spotify Web Player Pathfinder GraphQL client (libraryV3/fetchPlaylist/fetchLibraryTracks) + sp_dc auto-sync
│   │   ├── sources.rs         # Zero-API-key Spotify embed, Apple Music serialized-data/AMP/iTunes, CSV, M3U, and text parsers
│   │   └── matcher.rs         # Unicode dual-script & CJK cross-script 3-stage YTM matcher, Katakana karaoke penalties, by-title fallback
│   ├── downloader/
│   │   └── mod.rs             # Sequential background yt-dlp + ffmpeg M4A downloader (cover art + tags) & local index.json
│   ├── integrations/
│   │   ├── mod.rs
│   │   ├── media_controls.rs  # souvlaki bridge (Linux MPRIS, Windows SMTC, macOS Now Playing + media keys)
│   │   ├── discord_rpc.rs     # Pure Rust local IPC Custom Discord Rich Presence (Unix socket / Windows named pipe)
│   │   └── tray.rs            # Linux zbus StatusNotifierItem + dbusmenu (0 GTK3 bloat) / Windows & macOS tray-icon
│   └── ui/
│   │       ├── mod.rs             # Slint state bindings, single UiImageCache (32-entry LRU), event loop bridge
│   │       ├── state.rs           # ShellState, NavHistory, shelf pagination, placeholder catalog
│   │       ├── callbacks.rs       # Navigation, search, shelves, library, downloads, and playback callback handlers
│   │       ├── settings_callbacks.rs # Settings, Appearance, Playback, Lyrics, Account, and Discord RPC callback handlers
│   │       ├── transfer_callbacks.rs # Spotify account, Playlist Transfer Studio, Doubtful-Song Inspector, and CSV export handlers
│   │       ├── cat_assets.rs      # Startup exact-pixel Lanczos3 decode of embedded cat PNGs
│   │       └── thumbnails.rs      # Async image fetch (4-permit semaphore, 1 retry) + in-flight dedupe + exact-pixel bicubic downscale (<= 96 / <= 256 px)
└── .github/workflows/ci.yml   # (Deferred until GitHub push) Linux, Windows, macOS build & test matrix
```

## 2. Core Data Models

```rust
pub struct Track {
    pub video_id: String,
    pub title: String,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub duration_secs: Option<u32>,
    pub thumbnail_url: Option<String>,
}

pub struct LyricLine {
    pub timestamp_ms: Option<u64>,
    pub text: String,
    pub is_instrumental: bool,
}

pub enum LyricsState {
    Idle,
    Loading,
    Synced {
        lines: Vec<LyricLine>,
        source: &'static str,
    },
    Plain {
        lines: Vec<String>,
        source: &'static str,
    },
    NotFound, // Rendered cleanly as "No lyrics found"
}

pub struct ResolvedStream {
    pub url: String,
    pub ext: Option<String>,
    pub headers: Vec<(String, String)>,
    pub mime_type: Option<String>,
    pub bitrate_kbps: Option<u32>,
    pub expires_at: Instant, // Default TTL: 4 hours
}
```

## 3. Data Flows & Pipelines

### 3.1 Search & Browse (Fast Path: No `yt-dlp`)
1. UI emits `AppCommand::LoadHome { mood_params }` (`FEmusic_home`), `AppCommand::LoadExplore` (`FEmusic_explore`), or `AppCommand::Search { query, filter }`.
2. `innertube::client` sends `POST https://music.youtube.com/youtubei/v1/browse` or `/youtubei/v1/search` with `WEB_REMIX` client context.
3. `innertube::parse` converts JSON to typed shelves, `Vec<Track>`, `Vec<ShelfCard>`, and optional `continuation` tokens.
4. UI paginates multi-column track shelves at `3x4` (`12` tracks/page) and square card shelves at `<= 6` visible cards so simultaneously displayed thumbnails stay `<= 24` (safely inside the `32`-entry LRU thumbnail cache).
5. `ui::thumbnails` decodes images off the UI thread with `resize_to_fill` + Lanczos3 to exact physical widget pixel sizes (`48 * scale <= 96` for list/bar slots, `128 * scale <= 256` for album cards) so Slint's software renderer blits 1:1 with no nearest-neighbor aliasing. The 5 embedded cat PNG illustrations are decoded once at startup in `src/ui/cat_assets.rs` to exact physical pixel sizes.

### 3.2 Audio Stream Resolution (Offline Local First + InnerTube `/player` Fast-Path + `yt-dlp` Fallback)
1. Check `DownloadManager::local_file_for(video_id)` first. If a local offline `.m4a`/`.mp3`/`.ogg` exists on disk, play directly via `src/audio/local_file.rs` with zero network I/O and 0 KB streaming ring buffer.
2. Check in-memory TTL cache by `video_id`. If valid and not expired, return immediately.
3. On cache miss, acquire a **single-flight lock** per `video_id` so rapid clicks or overlapping hover-prefetch never duplicate work.
4. **Fast-path (Rust, no subprocess):** `innertube_player::resolve_direct` posts to `https://www.youtube.com/youtubei/v1/player` using `VISIONOS` (fallback `IOS_PRODUCER`) with `visitorData` (`X-Goog-Visitor-Id`) over the exact same `reqwest` client (`shared_http`) used by the audio streamer. Picks the original/default highest-bitrate direct AAC-LC (`m4a`) / MP3 / Vorbis stream with `contentLength` and `approxDurationMs`, attaching the matching `User-Agent`.
5. **Hover & Next-Track Pre-Warming:** pausing the cursor ~35 ms over a track row (or queueing an upcoming track) runs `prefetch_fast` (fast-path only, never spawns `yt-dlp`) into the same single-flight cache and pre-downloads HLS segment 0 (~80 KB, capped to at most 2 resident buffers / ~160 KB total in `StreamCache`) so clicking play starts decoding from RAM with zero network wait.
6. **Fallback (`yt-dlp`):** if direct `/player` fails (age-restricted, login required, cipher-only), fall back automatically to:
   - `yt-dlp --ignore-config --no-playlist --no-warnings [--cookies <file> | --cookies-from-browser <browser>] -f <direct-audio-selector> --print "%(url)s\n%(ext)s\n%(http_headers)j" <watch_url>`
   - Cookies settings (`cookies_from_browser` and `cookies_file`) are configurable in Settings and stored in `config.toml` with `0600` permissions on Unix.
7. Cache result with **4-hour TTL** (or `expiresInSeconds - 5 min` when shorter, max 12 entries).
8. If the audio HTTP stream returns `403 Forbidden` (such as YouTube's 1 MiB progressive-file cutoff on some IPv6 networks), log non-sensitive diagnostics (`itag`, IP family, byte offset), latch and persist `prefer_hls = true` in `config.toml`, and seamlessly resume at the current timestamp via **VISIONOS HLS `itag=234`** (raw ADTS AAC-LC segments via `src/audio/hls.rs`). All subsequent tracks and future launches start directly on HLS `itag=234` with zero 403s; `yt-dlp --check-formats` is used only if HLS is unavailable.

### 3.3 Bounded Streaming Audio Pipeline
1. HTTP stream opens with shared `reqwest` (`rustls-tls`) using a 64 KB initial window followed by 256 KB steady-state windows (`&range=<start>-<end>` query param on `googlevideo.com`, HTTP `Range:` header elsewhere) with `contentLength` seeded from `/player` and sanitized headers.
2. Async producer writes chunks into a bounded **`ringbuf` (512 KB, well inside <= 2 MB)** for progressive streams, or a 1-segment lookahead (~150 KB) for HLS `itag=234` ADTS segments. Backpressure naturally pauses network reads when full.
3. Dedicated audio thread (`lyra-audio`) reads from `RingMediaSource`, decodes frames via `symphonia`, adapts/resamples to device rate/channels, and pushes PCM into a ~0.33 s lock-free PCM ring buffer read by the `cpal` callback.
4. Playback position is tracked from frames actually consumed by the `cpal` callback (`played_frames`) plus the seek base timestamp, emitted every ~120 ms (`elapsed_ms`, `elapsed_secs`, `ratio`) while the UI animates the bar linearly.
5. Drag-to-seek previews locally and commits on release (with a 900 ms `seek_hold_until` guard against stale ticks). On seek, stop, or track change, `ActiveOutput::flush_pcm()` triggers an immediate consumer-side clear of the PCM ring buffer in the `cpal` callback before new frames are pushed.

### 3.4 Synced Lyrics Pipeline
1. **Normalize query (`src/lyrics/normalize.rs`):** strip video/audio/MV/lyrics/feat suffixes from titles (while preserving qualifiers like `(Acoustic)`) and clean `- Topic` / `VEVO` / `feat.` from artist names.
2. **LRCLIB Synced:** query `lrclib.net/api/get` then `/api/search` using the shared `reqwest` client. Accept best match within **+/-3 seconds** duration tolerance and non-empty parsed `syncedLyrics`.
3. **InnerTube Timed Lyrics:** if LRCLIB has no synced match, query `watch_next` -> `lyrics_browse_id` -> `browse_lyrics` using `ANDROID_MUSIC` (`v9.50.51`, `fields`-projected `timedLyricsData`) for official YouTube Music synced lyrics before falling back to plain lyrics.
4. **Plain Fallbacks:** LRCLIB `plainLyrics` -> InnerTube `WEB_REMIX` plain lyrics -> `LyricsState::NotFound` (`No lyrics found`).
5. **Spicy Lyrics Presentation & Caching:** cached in a 16-entry LRU per `video_id`. Long intros (> 5.5 s) and interludes (> 8 s) insert subtle instrumental dot markers, active line highlighting applies a 150 ms lead for on-beat feel, and full-stage `SpicyLyricsStage` (`ui/lyrics_stage.slint`, toggled via Lyrics icon / album cover / `L`) renders a 256px cover alongside distance-dimmed, smoothly auto-scrolling, click-to-seek synced lyrics.

### 3.5 Minimize-to-Tray Memory Eviction & Custom Discord RPC
1. User clicks close with "Close to System Tray" enabled (and an active tray host).
2. Slint event loop stays alive via `run_event_loop_until_quit()`, while `hide_window_to_tray` clears all `VecModel`s, `UiImageCache`, cover art, and embedded cat `Image` properties, hides the window, and invokes `trim_heap_now()` (`malloc_trim(0)`) immediately and again 60 ms later after the OS surface unmaps.
3. Audio thread, queue controller, `souvlaki`, `discord_rpc` (pure-Rust local IPC), and system tray (`zbus` `StatusNotifierItem` + `com.canonical.dbusmenu` on Linux, `tray-icon` on Windows/macOS) continue running at **~15-30 MB RSS** and near-0% UI CPU.
4. Re-opening from tray reloads cat assets and only the currently visible cover art thumbnails on demand.

## 4. Storage Layout (Cross-Platform via `directories::ProjectDirs`)

| Purpose | Linux | Windows | macOS |
|---|---|---|---|
| Config (`config.toml`) | `~/.config/lyra/` (`0600`) | `%APPDATA%\lyra\config\` | `~/Library/Application Support/lyra/` |
| Cookies (`cookies.txt`) | `~/.config/lyra/cookies.txt` (`0600`) | `%APPDATA%\lyra\config\cookies.txt` | `~/Library/Application Support/lyra/cookies.txt` |
| Offline Downloads & index | `~/.local/share/lyra/downloads/` | `%LOCALAPPDATA%\lyra\data\downloads\` | `~/Library/Application Support/lyra/downloads/` |

## 5. Error Handling Guidelines

- Never panic on network errors, malformed YouTube JSON, or missing external tools.
- Return typed domain errors mapped to clear, friendly UI messages:
  - Missing `yt-dlp`: `"yt-dlp not found. Install it or set its path in Settings."`
  - Missing `ffmpeg` (only needed for offline downloads): `"ffmpeg not found. Needed for saving offline metadata & cover art."`
  - Bot verification / cookies: actionable hint pointing to Settings -> YouTube Cookies (no raw wiki URLs).
  - No lyrics: clean empty state `"No lyrics found"`.
