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
- [x] Add `.github/workflows/ci.yml` (Linux, Windows, macOS matrix) and `.github/workflows/release.yml` (multi-OS installers + auto-updater `latest.json` manifest)

## Phase 1: Core Playback MVP (Completed)
- [x] `src/innertube/`: data models + `WEB_REMIX` client (`search`, `next`, `browse` for `FEmusic_home`, `FEmusic_explore`, album/playlist, lyrics) + fixture unit tests
- [x] `src/resolver/`: direct Rust InnerTube `/player` fast-path (`VISIONOS` -> `IOS_PRODUCER` + `visitorData`, shared `reqwest` client, hover-prefetch) + `yt-dlp` fallback + TTL cache (4 h, 403 retry with `--check-formats`) + single-flight guard + unit tests
- [x] `src/audio/`: bounded ring buffer (<= 2 MB) + HTTP range streamer + `symphonia` decoder + `cpal` output (played-frames progress, drag-to-seek, instant PCM flush on seek/stop/switch)
- [x] `src/ui/thumbnails.rs` & `src/ui/cat_assets.rs`: exact-pixel Lanczos3 downscaler (`<= 96x96` / `<= 256x256`) + LRU cache (max 32 entries) + 5 embedded cat PNG assets decoded once at startup
- [x] `ui/*.slint` + `src/ui/`: wire `Home`, `Explore`, top `Search` bar, bottom player bar, `Queue`/`Lyrics` right drawer, and Settings (Espresso Mocha / Oat-Milk Latte theme, glass toggle, `yt-dlp` path, browser / `cookies.txt` settings saved with `0600` on Unix)

## Phase 2: Queue, Autoplay & Synced Lyrics (Completed)
- [x] `src/core/queue.rs`: full queue operations (play single/list, play next, add to end, remove, clear up next) + real shuffle (restores original order) + repeat (off/all/one) + InnerTube `next` autoplay radio (`RDAMVM{video_id}`, auto-triggers when <= 2 tracks remain) + unit tests
- [x] `src/lyrics/`: query normalizer (`normalize.rs`) + LRC parser (`lrc.rs`) + LRCLIB synced (+/-3 s duration match) + LRCLIB plain + InnerTube Lyrics fallback + `"No lyrics found"` empty state + click-to-seek + unit tests

## Phase 3: Account Login, Library & Offline Downloads (Completed)
- [x] `crates/lyra-login/` + `src/auth/`: isolated cross-platform OS WebView helper (`--provider google`, `--provider spotify`, `--sp-dc`, auto-rebuilt on source mtime change, exits immediately after saving `0600` cookies; 0 MB permanent RAM in main `lyra`) + local `0600` `account_profile.json` & `account_avatar.img` cache (survives minimize-to-tray restore) + raw `Cookie:` header / `cookies.txt` / `yt-dlp --cookies-from-browser` fallback + `SAPISIDHASH` & `X-Goog-PageId` injection
- [x] Account profile & Library view: disk-cached Google/YouTube avatar in TopBar & Settings, `@handle`, multi-channel switcher (`account/account_menu` + `account/accounts_list`), personalized Home feed, lazy-loaded Liked Music (capped 120), personal playlists, Recent History (`FEmusic_history`), sidebar playlists, and Like/Unlike sync
- [x] `src/transfer/` (`Settings > Connections` + 3-screen `ui/transfer_view.slint`): Aeri-style `Import` card (`Sign in to Spotify`, expandable `Paste sp_dc cookie`) + 2-column Setup checklist + 4-KPI Overview table (`Matched`, `Needs a look`, `Not found`, `Duplicates, added once`) + 2-column Master-Detail `Check tracks` split pane (`CURRENT PICK`, `SONG`/`VIDEO` pills, inline `Search YouTube Music`), CJK cross-script & Katakana karaoke matcher, live Sidebar progress card, Private YTM playlist creation (`playlist/create` + `browse/edit_playlist`), and CSV/M3U export
- [x] `src/downloader/`: sequential background `yt-dlp` + `ffmpeg` download queue (`.m4a` + embedded cover art & metadata tags) + `index.json` + local-disk offline playback (`src/audio/local_file.rs`)

## Phase 4: Cross-Platform Desktop Integration, Packaging & Hardening (Completed)
- [x] `src/integrations/media_controls.rs`: `souvlaki` (MPRIS / SMTC / macOS Now Playing)
- [x] `src/integrations/discord_rpc.rs`: zero-dependency Custom Discord Rich Presence over local IPC (custom Client ID, `{title}`/`{artist}`/`{album}` templates, live timestamps, cover art, optional YouTube Music button)
- [x] `src/integrations/tray.rs`: Linux `zbus` `StatusNotifierItem` + `com.canonical.dbusmenu` (0 GTK3 RAM bloat) and Windows/macOS `tray-icon`, with hide-to-tray full thumbnail cache eviction + immediate `malloc_trim(0)`
- [x] `src/core/session.rs`: playback session persistence (`session.json`, up to 30 queue tracks, elapsed timestamp, shuffle/repeat, resumes paused at saved second)
- [x] Memory & CPU benchmark on Linux (`btop`, Arch Linux Hyprland 1920x1080 fullscreen): `49 MB / 0.0% CPU` idle open, `34 MB` idle tray, `66 MB / 0.2% CPU` playing fullscreen, `43 MB / 0.3% CPU` playing in tray (vs `ytm-rs` 200-300 MB)
- [x] Cross-platform installers & multi-distro packaging (`packaging/windows/lyra.iss` with silent update support, `packaging/linux/install.sh`, `lyra.desktop`, Arch `PKGBUILD`, Debian `.deb`, Fedora `.rpm`, AppImage, macOS `.dmg`, and `.github/workflows/release.yml`)

## Phase 5: Next Milestones (Redesign, Auto-Updater, Package Managers & Exclusive Features)
- [ ] UI Redesign & Visual Polish (Home, Search, Library, Spicy Lyrics stage, typography & spacing refinement while keeping low RAM/CPU budget)
- [ ] In-app Auto-Updater consuming GitHub Releases `latest.json`:
  - Windows: silent in-place Inno Setup update (`/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS /RESTARTAPPLICATIONS /SP-`, zero wizard)
  - Linux: in-place AppImage / `~/.local/bin` binary swap with SHA256 verification
  - macOS: `Lyra.app` bundle update flow
- [ ] "What's New" modal / changelog view shown automatically after updating to a new version (and accessible from Settings)
- [ ] Publish to package managers: AUR (`lyra` / `lyra-bin`), Winget, Scoop, Homebrew cask, and optional Flathub
- [ ] Brainstorm & implement exclusive features that Aeri does not have
- [ ] Verify green GitHub Actions CI & first tagged release (`v0.1.0`) across Linux, Windows, and macOS
- [ ] Optional: evaluate adding `codegen-units = 1` to `[profile.release]` in `Cargo.toml` for slightly smaller release binary size
