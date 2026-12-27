# Implementation Roadmap: Lyra

Update this file as tasks are completed so any new chat/session can immediately resume from the right step.

## Phase 0: Project Init & Documentation
- [x] `cargo init --name lyra` (local folder: `/mnt/sata/Projects/Web/rust/ixo-lyra`, repo: `ixo-project/lyra`)
- [x] Persistent agent rules (`AGENTS.md`) and overview (`README.md`)
- [x] Product Requirements (`docs/PRD.md`)
- [x] Architecture Design (`docs/ARCHITECTURE.md`)
- [x] System Design (`docs/SYSTEM_DESIGN.md`)
- [x] Roadmap (`docs/ROADMAP.md`)
- [x] Add initial `Cargo.toml` dependencies + release profile (`opt-level = "z"`, `lto = "thin"`, `strip = true`)
- [x] Add `build.rs` and modular Slint UI shell (`ui/theme.slint`, `ui/icons.slint`, `ui/cat_art.slint`, `ui/components.slint`, `ui/sidebar.slint`, `ui/topbar.slint`, `ui/drawer.slint`, `ui/player_bar.slint`, `ui/views.slint`, `ui/app.slint`: Cozy Cat Cafe dark/light frosted-glass theme, collapsible sidebar, top search pill, paged `3x4` shelves, right `Queue`/`Lyrics` drawer, scrubbable progress player bar)
- [ ] Add `.github/workflows/ci.yml` (Linux, Windows, macOS matrix) *(ditunda sampai repo di-push ke GitHub)*

## Phase 1: Core Playback MVP (Completed)
- [x] `src/innertube/`: data models + `WEB_REMIX` client (`search`, `next`, `browse` for `FEmusic_home`, `FEmusic_explore`, album/playlist, lyrics) + fixture unit tests
- [x] `src/resolver/`: direct Rust InnerTube `/player` fast-path (`VISIONOS` -> `IOS_PRODUCER` + `visitorData`, shared `reqwest` client, hover-prefetch) + `yt-dlp` fallback + TTL cache (4 h, 403 retry with `--check-formats`) + single-flight guard + unit tests
- [x] `src/audio/`: bounded ring buffer (<= 2 MB) + HTTP range streamer + `symphonia` decoder + `cpal` output (played-frames progress, drag-to-seek, instant PCM flush on seek/stop/switch)
- [x] `src/ui/thumbnails.rs` & `src/ui/cat_assets.rs`: exact-pixel Lanczos3 downscaler (`<= 96x96` / `<= 256x256`) + LRU cache (max 32 entries) + 5 embedded cat PNG assets decoded once at startup
- [x] `ui/*.slint` + `src/ui/`: wire `Home`, `Explore`, top `Search` bar, bottom player bar, `Queue`/`Lyrics` right drawer, and Settings (Espresso Mocha / Oat-Milk Latte theme, glass toggle, `yt-dlp` path, browser / `cookies.txt` settings saved with `0600` on Unix)

## Phase 2: Queue, Autoplay & Synced Lyrics (Completed)
- [x] `src/core/queue.rs`: full queue operations (play single/list, play next, add to end, remove, clear up next) + real shuffle (restores original order) + repeat (off/all/one) + InnerTube `next` autoplay radio (`RDAMVM{video_id}`, auto-triggers when <= 2 tracks remain) + unit tests
- [x] `src/lyrics/`: query normalizer (`normalize.rs`) + LRC parser (`lrc.rs`) + LRCLIB synced (+/-3 s duration match) + LRCLIB plain + InnerTube Lyrics fallback + `"No lyrics found"` empty state + click-to-seek + unit tests

## Phase 3: Account Login, Library & Offline Downloads (Current)
- [ ] `src/auth/`: authenticated InnerTube cookie header injection from `cookies.txt` / browser cookie option (building on Settings cookies storage with `0600` on Unix)
- [ ] Library view: Liked Music & user playlists via authenticated InnerTube `browse`
- [ ] `src/downloader/`: background `yt-dlp` + `ffmpeg` download queue (`.m4a` / `.opus` + cover art & tags) + local index + offline playback

## Phase 4: Cross-Platform Desktop Integration & Hardening
- [x] `src/integrations/media_controls.rs`: `souvlaki` (MPRIS / SMTC / macOS Now Playing)
- [ ] `src/integrations/tray.rs`: `tray-icon` menu + minimize-to-tray releasing UI thumbnail cache
- [ ] Memory & CPU benchmark on Linux (`VmRSS` idle, playing open, playing in tray) compared against `ytm-rs`
- [ ] Verify green GitHub Actions CI across Linux, Windows, and macOS
- [ ] Optional: evaluate adding `codegen-units = 1` to `[profile.release]` in `Cargo.toml` for slightly smaller release binary size (longer release compile time)
