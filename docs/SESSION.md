# SESSION.md: Handoff Context for Lyra

Read `AGENTS.md`, `docs/ROADMAP.md`, `docs/ARCHITECTURE.md`, `docs/SYSTEM_DESIGN.md` first, then this file.

## Working preferences
- Reply in casual, concise Indonesian. Link files with clickable `file://` links.
- Modular files (keep each under about 650 lines), no overengineering.
- antislop active in `during` mode (session choice): no em-dash character anywhere (code, comments, UI copy, docs, replies), no decorative emoji, WCAG AA contrast, no dead controls, informative empty/loading/error states.
- Before finishing: `cargo clippy --all-targets -- -D warnings && cargo test`. Network is blocked in the sandbox (only `cargo fetch` needs bypass).
- Update `docs/ROADMAP.md` when milestones complete. GitHub Actions CI is deferred until the repo is pushed.
- Environment: Arch Linux, Hyprland (Wayland), Rust 1.100 (edition 2024), `yt-dlp` 2026.12.12 and `ffmpeg` installed.

## State of the project
- Phase 0 and Phase 1 (playback MVP) done: InnerTube `WEB_REMIX` client, `yt-dlp` stream resolver (4h TTL cache, single-flight), 2 MB ring-buffer streamer, symphonia + cpal audio, Slint UI with 32-entry thumbnail LRU.
- Phase 2 (Queue, Autoplay & Lyrics) done:
  - `src/core/queue.rs`: `PlaybackQueue` with play single/list, play next, add to end, remove, clear up next, real Fisher-Yates shuffle (preserving original order on toggle off), repeat (`off`/`all`/`one`), recent-play deduplication, and automatic YouTube Music Radio (`POST /next` `RDAMVM{video_id}` with `AUTOMIX_SETTING_NORMAL`) whenever a single track starts or <= 2 tracks remain in Up Next.
  - `src/lyrics/` (`normalize.rs`, `lrc.rs`, `mod.rs`): query normalization, +/-3 s duration matching, LRCLIB synced -> InnerTube `ANDROID_MUSIC` timed lyrics -> LRCLIB/InnerTube plain -> `"No lyrics found"`, 16-entry LRU cache, instrumental break dots (`...`), 150 ms timing lead, and full-stage Spicy Lyrics view (`ui/lyrics_stage.slint`) with 256px cover, distance-based dimming, smooth `content-y` auto-scroll, and click-to-seek (plus upgraded compact Lyrics drawer).
- UI responsiveness, RAM diet, thumbnail stability & shortcuts: 120 ms `PlaybackPosition` updates use `sync_playback_tick` (scalar-only + active lyric diff). `sync_ui` only updates the active view and clears off-screen `VecModel`s + `now_cover_large` when hidden so evicted `slint::Image` buffers release immediately. Tokio limits `worker_threads(2)` + `max_blocking_threads(2)` + 5 s keep-alive, `reqwest` caps idle sockets (`pool_max_idle_per_host(2)`, 30 s), `StreamCache` caps at 24 entries, and `src/core/mem.rs` applies Linux glibc `mallopt(M_ARENA_MAX, 2)` + throttled `malloc_trim(0)`. `UiImageCache::lookup_cached_only` uses `LruCache::peek` (fixing Search -> Home thumbnail blinking), and `UiEvent::ThumbFailed` clears `requested` with a 30 s retry cooldown. Buffering subtitle `"Loading audio stream..."` waits 400 ms before showing so fast starts never flash. Spicy Lyrics stage includes static album-art ambient tint (`0 KB` extra RAM). Root `FocusScope` supports `Space` (play/pause), `Left`/`Right` (+/-5 s seek), `M` (mute), `Q` (Queue drawer), `L` (full-stage Lyrics), `Esc` (close drawer or exit Lyrics). `prefer_hls` is persisted in `config.toml` after the first 1 MiB progressive 403 so future runs start straight on `VISIONOS HLS itag=234`.
- Desktop media controls: `src/integrations/media_controls.rs` (`souvlaki`) publishes track metadata, cover art URL, playback state, and progress to Linux MPRIS (Waybar/Hyprland/playerctl), Windows SMTC, and macOS Now Playing, and handles play/pause/next/prev/stop/seek events.
- Cozy Cat Cafe frosted-glass theme (dark Espresso Mocha, light Oat-Milk Latte, glass toggle via translucent window).
- 5 cat PNGs in `ui/assets/` (mascot, sleeping, vibing, empty box, error yarn), about 140 KB total, decoded once at startup to exact physical pixels in `src/ui/cat_assets.rs`.
- Thumbnails decoded with `resize_to_fill` + Lanczos3 to exact physical widget size (list `48*scale` <= 96, cards `128*scale` <= 256), because Slint's software renderer ignores `image-rendering` and uses nearest-neighbor when sizes differ.
- Cookies for `yt-dlp` bot checks: Settings has browser chips and a `cookies.txt` path; config saved with `0600` on Unix. The forced `--extractor-args` flag was removed (it caused the bot check).
- Stream resolution & 403 handling: single shared `reqwest::Client` (`rustls-tls`) across InnerTube, `/player` resolve, audio streaming, thumbnails, and LRCLIB. Direct Rust InnerTube `/player` fast-path (`VISIONOS` -> `IOS_PRODUCER` + `visitorData` in `src/resolver/innertube_player.rs`) + debounced 35 ms hover-prefetch and next-in-queue prefetch (never spawns `yt-dlp`, `InFlightGuard` prevents abort deadlocks, pre-warms HLS segment 0 in RAM capped to 2 entries / ~160 KB so clicks start in < 15 ms with zero network wait) + automatic `yt-dlp` fallback for cipher/auth tracks. Progressive streamer uses `&range=` query param on `googlevideo.com` (64 KB first chunk, 256 KB steady-state, 512 KB ring buffer, 16 KB prebuffer, `contentLength` seeded from `/player`). If progressive hits YouTube's 1 MiB HTTP 403 cutoff, `StreamResolver` latches `prefer_hls = true` and seamlessly resumes at the exact played timestamp using `VISIONOS` HLS `itag=234` ADTS segments (`src/audio/hls.rs`, 1-segment lookahead ~150 KB RAM), falling back to `yt-dlp --check-formats` only if HLS is unavailable. Thumbnail cache deduplicated to `UiImageCache` only (no second RGBA copy in `ThumbnailLoader`).
- Progress & seek: played-frames clock (`played_frames`) emitted every 120 ms (`elapsed_ms` + `elapsed_secs`), drag-to-seek fixed (inner PCM push loop no longer swallows `SeekRatio`), seek errors logged to stderr, and instant consumer-side PCM ring flush (`ActiveOutput::flush_pcm`) on seek, stop, and track switch.
- Active track row shows Pause icon while playing (`PlaybackState` global in `ui/components.slint`) and a vibing/sleeping cat.
- `docs/ROADMAP.md` and `docs/SYSTEM_DESIGN.md` are synced with the current codebase.

## Known open items to verify by running the app
1. HTTP 403 on first play: cannot be reproduced inside the offline sandbox. Verify with live `cargo run`; if 403 still appears, check stderr for `[lyra-stream] HTTP 403 ... itag=... ip_family=...` to see whether IPv4/IPv6 mismatch or a specific format triggers it.
2. Live seek + lyrics sync check: verify drag-to-seek, click-to-seek on synced lyrics, and zero leftover PCM tail during real playback.
3. rust-analyzer may show stale `include_bytes!` errors; restart it (cargo builds fine).

## Next roadmap work (Phase 3 onward)
- Phase 3: authenticated InnerTube cookies (`src/auth/`) + Library view (Liked Music & playlists) + offline downloads (`src/downloader/`, `yt-dlp` + `ffmpeg`).
- Phase 4: media keys (`souvlaki`), system tray (`tray-icon`) with thumbnail cache eviction on hide, RAM benchmark (`cargo run --release`) vs `ytm-rs`.
