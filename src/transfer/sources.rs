use std::path::Path;
use std::time::Duration;

use reqwest::header::{AUTHORIZATION, ORIGIN, REFERER, USER_AGENT};
use serde_json::Value;

const BROWSER_UA: &str =
    "Mozilla/5.0 (X11; Linux x86_64; rv:134.0) Gecko/20100101 Firefox/134.0";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceTrack {
    pub title: String,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub duration_secs: Option<u32>,
    pub cover_url: Option<String>,
}

impl SourceTrack {
    pub fn primary_artist(&self) -> &str {
        self.artists.first().map(String::as_str).unwrap_or("")
    }

    pub fn artists_label(&self) -> String {
        self.artists.join(", ")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourcePlaylist {
    pub source_name: &'static str,
    pub title: String,
    pub tracks: Vec<SourceTrack>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalLink {
    SpotifyPlaylist(String),
    SpotifyAlbum(String),
    SpotifyTrack(String),
    ApplePlaylist { country: String, id: String, url: String },
    AppleAlbum { country: String, id: String, track_id: Option<String> },
}

impl ExternalLink {
    pub fn is_single_track(&self) -> bool {
        matches!(
            self,
            Self::SpotifyTrack(_) | Self::AppleAlbum { track_id: Some(_), .. }
        )
    }
}

/// Detects Spotify or Apple Music playlist, album, or song links.
pub fn detect_external_music_url(raw: &str) -> Option<ExternalLink> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(rest) = trimmed.strip_prefix("spotify:playlist:") {
        let id = clean_id_segment(rest);
        if !id.is_empty() {
            return Some(ExternalLink::SpotifyPlaylist(id));
        }
    }
    if let Some(rest) = trimmed.strip_prefix("spotify:album:") {
        let id = clean_id_segment(rest);
        if !id.is_empty() {
            return Some(ExternalLink::SpotifyAlbum(id));
        }
    }
    if let Some(rest) = trimmed.strip_prefix("spotify:track:") {
        let id = clean_id_segment(rest);
        if !id.is_empty() {
            return Some(ExternalLink::SpotifyTrack(id));
        }
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("open.spotify.com/") {
        if let Some(id) = extract_segment_after(trimmed, "/playlist/") {
            return Some(ExternalLink::SpotifyPlaylist(id));
        }
        if let Some(id) = extract_segment_after(trimmed, "/album/") {
            return Some(ExternalLink::SpotifyAlbum(id));
        }
        if let Some(id) = extract_segment_after(trimmed, "/track/") {
            return Some(ExternalLink::SpotifyTrack(id));
        }
    }

    if lower.contains("music.apple.com/") {
        let country = extract_apple_country(trimmed).unwrap_or_else(|| "us".to_string());
        if let Some(idx) = lower.find("/playlist/") {
            let after = &trimmed[idx + "/playlist/".len()..];
            let without_q = after.split('?').next().unwrap_or(after);
            let id = without_q
                .split('/')
                .rev()
                .find(|seg| !seg.trim().is_empty())
                .map(clean_id_segment)
                .unwrap_or_default();
            if !id.is_empty() {
                return Some(ExternalLink::ApplePlaylist {
                    country,
                    id,
                    url: trimmed.to_string(),
                });
            }
        }
        if let Some(idx) = lower.find("/album/").or_else(|| lower.find("/song/")) {
            let seg_len = if lower[idx..].starts_with("/album/") {
                "/album/".len()
            } else {
                "/song/".len()
            };
            let after = &trimmed[idx + seg_len..];
            let (path_part, query_part) = match after.split_once('?') {
                Some((p, q)) => (p, Some(q)),
                None => (after, None),
            };
            let id = path_part
                .split('/')
                .rev()
                .find(|seg| seg.chars().all(|c| c.is_ascii_digit()) && !seg.is_empty())
                .unwrap_or_default()
                .to_string();
            let track_id = query_part.and_then(|q| {
                q.split('&').find_map(|pair| {
                    let (k, v) = pair.split_once('=')?;
                    if k == "i" && v.chars().all(|c| c.is_ascii_digit()) && !v.is_empty() {
                        Some(v.to_string())
                    } else {
                        None
                    }
                })
            });
            if !id.is_empty() {
                let is_song_url = lower[idx..].starts_with("/song/");
                return Some(ExternalLink::AppleAlbum {
                    country,
                    id: id.clone(),
                    track_id: if is_song_url { Some(id) } else { track_id },
                });
            }
        }
    }

    None
}

fn clean_id_segment(raw: &str) -> String {
    raw.split(['?', '#', '/', '&', ' '])
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

fn extract_segment_after(url: &str, marker: &str) -> Option<String> {
    let lower = url.to_ascii_lowercase();
    let idx = lower.find(marker)?;
    let rest = &url[idx + marker.len()..];
    let id = clean_id_segment(rest);
    if id.is_empty() { None } else { Some(id) }
}

fn extract_apple_country(url: &str) -> Option<String> {
    let lower = url.to_ascii_lowercase();
    let idx = lower.find("music.apple.com/")?;
    let rest = &url[idx + "music.apple.com/".len()..];
    let first = rest.split('/').next()?.trim();
    if first.len() == 2 && first.chars().all(|c| c.is_ascii_alphabetic()) {
        Some(first.to_ascii_lowercase())
    } else {
        None
    }
}

/// Fetches a playlist or tracklist from a Spotify URL, Apple Music URL, local CSV/M3U/TXT file,
/// or pasted `Artist - Title` text.
pub async fn load_source_playlist(
    http: &reqwest::Client,
    raw_input: &str,
) -> Result<SourcePlaylist, String> {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() {
        return Err(
            "Paste a Spotify or Apple Music playlist URL, a .csv/.m3u file path, or Artist - Title lines."
                .to_string(),
        );
    }

    if trimmed.eq_ignore_ascii_case("spotify:liked") {
        let session = crate::transfer::spotify_account::load_spotify_session().ok_or_else(|| {
            "Sign in to Spotify first to copy your Liked Songs.".to_string()
        })?;
        return crate::transfer::spotify_account::fetch_spotify_authenticated_tracks(
            http,
            &session,
            "spotify:liked",
        )
        .await;
    }

    if let Some(link) = detect_external_music_url(trimmed) {
        return match link {
            ExternalLink::SpotifyPlaylist(id) => {
                if let Some(sess) = crate::transfer::spotify_account::load_spotify_session()
                    && sess.has_valid_token()
                    && let Ok(pl) =
                        crate::transfer::spotify_account::fetch_spotify_authenticated_tracks(
                            http, &sess, &id,
                        )
                        .await
                {
                    return Ok(pl);
                }
                fetch_spotify_embed(http, "playlist", &id).await
            }
            ExternalLink::SpotifyAlbum(id) => fetch_spotify_embed(http, "album", &id).await,
            ExternalLink::SpotifyTrack(id) => fetch_spotify_embed(http, "track", &id).await,
            ExternalLink::ApplePlaylist { country, id, url } => {
                fetch_apple_playlist(http, &country, &id, &url).await
            }
            ExternalLink::AppleAlbum {
                country,
                id,
                track_id,
            } => fetch_apple_lookup(http, &country, &id, track_id.as_deref()).await,
        };
    }

    if !trimmed.contains('\n') {
        let candidate_path = Path::new(trimmed);
        if candidate_path.is_file() {
            let content = tokio::fs::read_to_string(candidate_path)
                .await
                .map_err(|e| format!("Could not read playlist file: {e}"))?;
            let fallback_name = candidate_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Imported Playlist")
                .to_string();
            return parse_text_or_csv_playlist(&content, &fallback_name);
        }
    }

    parse_text_or_csv_playlist(trimmed, "Imported Playlist")
}

async fn fetch_spotify_embed(
    http: &reqwest::Client,
    kind: &str,
    id: &str,
) -> Result<SourcePlaylist, String> {
    let embed_url = format!("https://open.spotify.com/embed/{kind}/{id}");
    let resp = http
        .get(&embed_url)
        .header(USER_AGENT, BROWSER_UA)
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .map_err(|e| format!("Could not reach Spotify: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!(
            "Spotify returned HTTP {}. Make sure the playlist is public, or import an Exportify CSV.",
            resp.status()
        ));
    }

    let html = resp
        .text()
        .await
        .map_err(|e| format!("Failed reading Spotify response: {e}"))?;

    if let Some(json_str) = extract_script_json(&html, "id=\"__NEXT_DATA__\"")
        && let Ok(root) = serde_json::from_str::<Value>(json_str)
        && let Some(playlist) = parse_spotify_next_data(&root)
        && !playlist.tracks.is_empty()
    {
        return Ok(playlist);
    }

    Err(
        "Could not read tracks from that Spotify link. Make sure the playlist is set to Public, or export it to CSV and paste the file path."
            .to_string(),
    )
}

pub fn parse_spotify_next_data(root: &Value) -> Option<SourcePlaylist> {
    let entity = root
        .pointer("/props/pageProps/state/data/entity")
        .or_else(|| root.pointer("/props/pageProps/state/data/cardRepresentation"))?;

    let title = entity
        .get("name")
        .or_else(|| entity.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Spotify Playlist")
        .to_string();

    let mut tracks = Vec::new();
    if let Some(list) = entity.get("trackList").and_then(Value::as_array) {
        for item in list {
            let track_title = item
                .get("title")
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if track_title.is_empty() {
                continue;
            }
            let subtitle = item
                .get("subtitle")
                .and_then(Value::as_str)
                .unwrap_or("");
            let artists = split_artist_string(subtitle);
            let duration_secs = item
                .get("duration")
                .and_then(Value::as_u64)
                .map(|ms| (ms / 1000) as u32)
                .filter(|&s| s > 0);
            tracks.push(SourceTrack {
                title: track_title.to_string(),
                artists,
                album: None,
                duration_secs,
                cover_url: None,
            });
        }
    } else if entity.get("type").and_then(Value::as_str) == Some("track") {
        let artists = entity
            .get("artists")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|a| a.get("name").and_then(Value::as_str))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| {
                entity
                    .get("subtitle")
                    .and_then(Value::as_str)
                    .map(split_artist_string)
                    .unwrap_or_default()
            });
        let duration_secs = entity
            .get("duration")
            .and_then(Value::as_u64)
            .map(|ms| (ms / 1000) as u32)
            .filter(|&s| s > 0);
        tracks.push(SourceTrack {
            title: title.clone(),
            artists,
            album: None,
            duration_secs,
            cover_url: None,
        });
    }

    Some(SourcePlaylist {
        source_name: "Spotify",
        title,
        tracks,
    })
}

async fn fetch_apple_lookup(
    http: &reqwest::Client,
    country: &str,
    album_or_song_id: &str,
    single_track_id: Option<&str>,
) -> Result<SourcePlaylist, String> {
    let target_id = single_track_id.unwrap_or(album_or_song_id);
    let url = format!(
        "https://itunes.apple.com/lookup?id={target_id}&entity=song&country={country}"
    );
    let resp = http
        .get(&url)
        .header(USER_AGENT, BROWSER_UA)
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .map_err(|e| format!("Could not reach Apple Music lookup: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Apple Music returned HTTP {}.", resp.status()));
    }
    let root: Value = resp
        .json()
        .await
        .map_err(|e| format!("Could not parse Apple Music response: {e}"))?;
    let results = root
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| "Apple Music returned no results for that link.".to_string())?;

    let mut title = String::new();
    let mut tracks = Vec::new();
    for item in results {
        let wrapper = item.get("wrapperType").and_then(Value::as_str).unwrap_or("");
        if wrapper == "collection" && title.is_empty() {
            title = item
                .get("collectionName")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
        }
        if wrapper == "track" {
            let track_name = item
                .get("trackName")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if track_name.is_empty() {
                continue;
            }
            let artist_name = item
                .get("artistName")
                .and_then(Value::as_str)
                .unwrap_or("");
            let album = item
                .get("collectionName")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let duration_secs = item
                .get("trackTimeMillis")
                .and_then(Value::as_u64)
                .map(|ms| (ms / 1000) as u32)
                .filter(|&s| s > 0);
            tracks.push(SourceTrack {
                title: track_name.to_string(),
                artists: split_artist_string(artist_name),
                album,
                duration_secs,
                cover_url: item
                    .get("artworkUrl100")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
            });
        }
    }

    if tracks.is_empty() {
        return Err("No songs found in that Apple Music link.".to_string());
    }
    if title.is_empty() {
        title = tracks[0].title.clone();
    }
    Ok(SourcePlaylist {
        source_name: "Apple Music",
        title,
        tracks,
    })
}

async fn fetch_apple_playlist(
    http: &reqwest::Client,
    country: &str,
    playlist_id: &str,
    original_url: &str,
) -> Result<SourcePlaylist, String> {
    let resp = http
        .get(original_url)
        .header(USER_AGENT, BROWSER_UA)
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .map_err(|e| format!("Could not reach Apple Music: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "Apple Music returned HTTP {}. Make sure the playlist is public.",
            resp.status()
        ));
    }
    let html = resp
        .text()
        .await
        .map_err(|e| format!("Could not read Apple Music page: {e}"))?;

    let mut html_playlist = extract_script_json(&html, "id=\"serialized-server-data\"")
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|root| parse_apple_serialized_data(&root));

    // Try Apple Music AMP API with the anonymous web player JWT for full paginated playlists.
    if let Some(jwt) = fetch_apple_web_jwt(http, &html).await
        && let Ok(amp_playlist) = fetch_apple_amp_playlist(http, country, playlist_id, &jwt).await
        && amp_playlist.tracks.len()
            >= html_playlist.as_ref().map_or(0, |p| p.tracks.len())
    {
        return Ok(amp_playlist);
    }

    if let Some(pl) = html_playlist.take()
        && !pl.tracks.is_empty()
    {
        return Ok(pl);
    }

    Err(
        "Could not extract tracks from that Apple Music playlist. Make sure it is public, or export a CSV/text tracklist."
            .to_string(),
    )
}

pub fn parse_apple_serialized_data(root: &Value) -> Option<SourcePlaylist> {
    let mut title = String::new();
    let mut tracks = Vec::new();
    collect_apple_server_items(root, &mut title, &mut tracks);
    if tracks.is_empty() {
        return None;
    }
    if title.is_empty() {
        title = "Apple Music Playlist".to_string();
    }
    Some(SourcePlaylist {
        source_name: "Apple Music",
        title,
        tracks,
    })
}

fn collect_apple_server_items(node: &Value, playlist_title: &mut String, out: &mut Vec<SourceTrack>) {
    match node {
        Value::Object(map) => {
            if playlist_title.is_empty()
                && map.get("itemKind").and_then(Value::as_str) == Some("playlistDetailHeader")
                && let Some(t) = map.get("title").and_then(Value::as_str)
            {
                let trimmed = t.trim();
                if !trimmed.is_empty() {
                    *playlist_title = trimmed.to_string();
                }
            }
            if let Some(item_title) = map.get("title").and_then(Value::as_str) {
                let has_duration = map
                    .get("duration")
                    .and_then(Value::as_u64)
                    .is_some_and(|d| d >= 10_000);
                let artist_direct = map
                    .get("artistName")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let subtitle_artists: Vec<String> = map
                    .get("subtitleLinks")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|e| e.get("title").and_then(Value::as_str))
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect()
                    })
                    .unwrap_or_default();

                if has_duration && (artist_direct.is_some() || !subtitle_artists.is_empty()) {
                    let artists = if !subtitle_artists.is_empty() {
                        subtitle_artists
                    } else {
                        split_artist_string(artist_direct.unwrap_or(""))
                    };
                    let duration_secs = map
                        .get("duration")
                        .and_then(Value::as_u64)
                        .map(|ms| (ms / 1000) as u32)
                        .filter(|&s| s > 0);
                    let album = map
                        .get("tertiaryLinks")
                        .and_then(Value::as_array)
                        .and_then(|arr| arr.first())
                        .and_then(|e| e.get("title"))
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    let clean_title = item_title.trim();
                    if !clean_title.is_empty() {
                        out.push(SourceTrack {
                            title: clean_title.to_string(),
                            artists,
                            album,
                            duration_secs,
                            cover_url: None,
                        });
                    }
                    return;
                }
            }
            for child in map.values() {
                collect_apple_server_items(child, playlist_title, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_apple_server_items(item, playlist_title, out);
            }
        }
        _ => {}
    }
}

async fn fetch_apple_web_jwt(http: &reqwest::Client, html: &str) -> Option<String> {
    let mut search_from = 0;
    let mut script_path = None;
    while let Some(rel) = html[search_from..].find("/assets/index") {
        let start = search_from + rel;
        let tail = &html[start..];
        if let Some(end) = tail.find(".js") {
            let candidate = &tail[..end + 3];
            if candidate.len() < 120 && !candidate.contains('"') && !candidate.contains('\'') {
                script_path = Some(candidate.to_string());
                break;
            }
        }
        search_from = start + 13;
    }

    let js_url = format!("https://music.apple.com{}", script_path?);
    let js = http
        .get(&js_url)
        .header(USER_AGENT, BROWSER_UA)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .ok()?
        .text()
        .await
        .ok()?;

    extract_jwt_token(&js)
}

fn extract_jwt_token(text: &str) -> Option<String> {
    let mut pos = 0;
    while let Some(rel) = text[pos..].find("eyJhbGciOiJFUzI1NiI") {
        let start = pos + rel;
        let rest = &text[start..];
        let end = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_' && c != '.')
            .unwrap_or(rest.len());
        let token = &rest[..end];
        if token.len() > 80 && token.matches('.').count() == 2 {
            return Some(token.to_string());
        }
        pos = start + 19;
    }
    None
}

async fn fetch_apple_amp_playlist(
    http: &reqwest::Client,
    country: &str,
    playlist_id: &str,
    jwt: &str,
) -> Result<SourcePlaylist, String> {
    let mut next_url = Some(format!(
        "https://amp-api.music.apple.com/v1/catalog/{country}/playlists/{playlist_id}?include=tracks"
    ));
    let mut title = String::new();
    let mut tracks = Vec::new();
    let mut pages = 0;

    while let Some(url) = next_url.take() {
        pages += 1;
        if pages > 4 || tracks.len() >= 300 {
            break;
        }
        let resp = http
            .get(&url)
            .header(USER_AGENT, BROWSER_UA)
            .header(AUTHORIZATION, format!("Bearer {jwt}"))
            .header(ORIGIN, "https://music.apple.com")
            .header(REFERER, "https://music.apple.com/")
            .timeout(Duration::from_secs(12))
            .send()
            .await
            .map_err(|e| format!("Apple Music API error: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Apple Music API returned HTTP {}.", resp.status()));
        }
        let root: Value = resp
            .json()
            .await
            .map_err(|e| format!("Invalid Apple Music API JSON: {e}"))?;

        let track_container = if pages == 1 {
            if let Some(name) = root
                .pointer("/data/0/attributes/name")
                .and_then(Value::as_str)
            {
                title = name.trim().to_string();
            }
            root.pointer("/data/0/relationships/tracks")
        } else {
            Some(&root)
        };

        if let Some(tc) = track_container {
            if let Some(arr) = tc.get("data").and_then(Value::as_array) {
                for item in arr {
                    let Some(attrs) = item.get("attributes") else {
                        continue;
                    };
                    let name = attrs
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("");
                    if name.is_empty() {
                        continue;
                    }
                    let artist = attrs
                        .get("artistName")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let album = attrs
                        .get("albumName")
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    let duration_secs = attrs
                        .get("durationInMillis")
                        .and_then(Value::as_u64)
                        .map(|ms| (ms / 1000) as u32)
                        .filter(|&s| s > 0);
                    let cover_url = attrs
                        .pointer("/artwork/url")
                        .and_then(Value::as_str)
                        .map(|u| u.replace("{w}", "96").replace("{h}", "96"));
                    tracks.push(SourceTrack {
                        title: name.to_string(),
                        artists: split_artist_string(artist),
                        album,
                        duration_secs,
                        cover_url,
                    });
                }
            }
            if let Some(next_path) = tc.get("next").and_then(Value::as_str)
                && !next_path.is_empty()
            {
                next_url = Some(if next_path.starts_with("http") {
                    next_path.to_string()
                } else {
                    format!("https://amp-api.music.apple.com{next_path}")
                });
            }
        }
    }

    if tracks.is_empty() {
        return Err("Apple Music playlist returned no songs.".to_string());
    }
    if title.is_empty() {
        title = "Apple Music Playlist".to_string();
    }
    Ok(SourcePlaylist {
        source_name: "Apple Music",
        title,
        tracks,
    })
}

fn extract_script_json<'a>(html: &'a str, id_attr: &str) -> Option<&'a str> {
    let idx = html.find(id_attr)?;
    let after_attr = &html[idx + id_attr.len()..];
    let gt = after_attr.find('>')?;
    let body = &after_attr[gt + 1..];
    let end = body.find("</script>")?;
    let slice = body[..end].trim();
    if slice.is_empty() { None } else { Some(slice) }
}

pub fn split_artist_string(raw: &str) -> Vec<String> {
    let normalized = raw.replace('\u{00a0}', " ");
    normalized
        .split([',', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

/// Parses Exportify / Spotify CSV, Apple Music TSV/CSV, M3U `#EXTINF`, or `Artist - Title` text.
pub fn parse_text_or_csv_playlist(raw: &str, fallback_title: &str) -> Result<SourcePlaylist, String> {
    let lines: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return Err("Input tracklist is empty.".to_string());
    }

    // M3U / M3U8 support
    if lines[0].starts_with("#EXTM3U") || lines.iter().any(|l| l.starts_with("#EXTINF:")) {
        let mut tracks = Vec::new();
        for line in &lines {
            if let Some(rest) = line.strip_prefix("#EXTINF:") {
                let (dur_str, label) = rest.split_once(',').unwrap_or(("", rest));
                let duration_secs = dur_str.trim().parse::<i64>().ok().and_then(|d| {
                    if d > 0 { Some(d as u32) } else { None }
                });
                if let Some(track) = parse_artist_title_line(label, duration_secs) {
                    tracks.push(track);
                }
            }
        }
        if !tracks.is_empty() {
            return Ok(SourcePlaylist {
                source_name: "M3U",
                title: fallback_title.to_string(),
                tracks,
            });
        }
    }

    // Header-aware CSV / TSV (Exportify Spotify CSV, TuneMyMusic, Soundiiz, Apple Music CSV)
    let first_lower = lines[0].to_ascii_lowercase();
    let delimiter = if lines[0].contains('\t') { '\t' } else { ',' };
    if (first_lower.contains("track") || first_lower.contains("title") || first_lower.contains("name"))
        && (first_lower.contains("artist") || first_lower.contains("album"))
        && lines.len() >= 2
    {
        let headers: Vec<String> = split_delimited_row(lines[0], delimiter)
            .into_iter()
            .map(|h| h.trim().trim_start_matches('\u{feff}').to_ascii_lowercase())
            .collect();

        let title_idx = headers.iter().position(|h| {
            matches!(
                h.as_str(),
                "track name" | "track" | "title" | "song" | "song name" | "name"
            )
        });
        let artist_idx = headers.iter().position(|h| {
            h.contains("artist")
        });
        let album_idx = headers.iter().position(|h| h.contains("album"));
        let dur_idx = headers.iter().position(|h| h.contains("duration"));

        if let Some(t_idx) = title_idx {
            let mut tracks = Vec::new();
            for row_line in lines.iter().skip(1) {
                let cols = split_delimited_row(row_line, delimiter);
                let title = cols.get(t_idx).map(|s| s.trim()).unwrap_or("");
                if title.is_empty() {
                    continue;
                }
                let artists = artist_idx
                    .and_then(|idx| cols.get(idx))
                    .map(|s| split_artist_string(s))
                    .unwrap_or_default();
                let album = album_idx
                    .and_then(|idx| cols.get(idx))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let duration_secs = dur_idx.and_then(|idx| {
                    cols.get(idx)
                        .and_then(|raw_dur| parse_duration_column(raw_dur, &headers[idx]))
                });

                tracks.push(SourceTrack {
                    title: title.to_string(),
                    artists,
                    album,
                    duration_secs,
                    cover_url: None,
                });
            }
            if !tracks.is_empty() {
                return Ok(SourcePlaylist {
                    source_name: "CSV",
                    title: fallback_title.to_string(),
                    tracks,
                });
            }
        }
    }

    // Plain `Artist - Title` or single-title lines
    let mut tracks = Vec::new();
    for line in &lines {
        if line.starts_with('#') {
            continue;
        }
        if let Some(track) = parse_artist_title_line(line, None) {
            tracks.push(track);
        }
    }

    if tracks.is_empty() {
        return Err(
            "No tracks found. Paste a Spotify or Apple Music URL, a CSV/M3U path, or `Artist - Title` lines."
                .to_string(),
        );
    }

    Ok(SourcePlaylist {
        source_name: "Tracklist",
        title: fallback_title.to_string(),
        tracks,
    })
}

fn parse_duration_column(raw: &str, header_lower: &str) -> Option<u32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains(':') {
        return crate::innertube::parse::parse_duration_secs(trimmed);
    }
    let val = trimmed.parse::<u64>().ok()?;
    if val == 0 {
        return None;
    }
    if header_lower.contains("ms") || val > 36_000 {
        Some((val / 1000) as u32)
    } else {
        Some(val as u32)
    }
}

fn parse_artist_title_line(line: &str, duration_secs: Option<u32>) -> Option<SourceTrack> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((artist, title)) = trimmed.split_once(" - ") {
        let a = artist.trim();
        let t = title.trim();
        if !t.is_empty() {
            return Some(SourceTrack {
                title: t.to_string(),
                artists: split_artist_string(a),
                album: None,
                duration_secs,
                cover_url: None,
            });
        }
    }
    Some(SourceTrack {
        title: trimmed.to_string(),
        artists: Vec::new(),
        album: None,
        duration_secs,
        cover_url: None,
    })
}

/// RFC-4180 aware CSV/TSV row splitter supporting quoted fields with embedded delimiters.
pub fn split_delimited_row(row: &str, delimiter: char) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = row.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    current.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                current.push(ch);
            }
        } else if ch == '"' && current.is_empty() {
            in_quotes = true;
        } else if ch == delimiter {
            fields.push(std::mem::take(&mut current));
        } else {
            current.push(ch);
        }
    }
    fields.push(current);
    fields
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        ExternalLink, detect_external_music_url, parse_apple_serialized_data,
        parse_spotify_next_data, parse_text_or_csv_playlist,
    };

    #[test]
    fn detects_spotify_and_apple_music_urls() {
        assert_eq!(
            detect_external_music_url("https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M?si=abc"),
            Some(ExternalLink::SpotifyPlaylist("37i9dQZF1DXcBWIGoYBM5M".to_string()))
        );
        assert_eq!(
            detect_external_music_url("https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT"),
            Some(ExternalLink::SpotifyTrack("4cOdK2wGLETKBW3PvgPWqT".to_string()))
        );
        assert_eq!(
            detect_external_music_url(
                "https://music.apple.com/id/playlist/lofi-beats/pl.u-12345abc"
            ),
            Some(ExternalLink::ApplePlaylist {
                country: "id".to_string(),
                id: "pl.u-12345abc".to_string(),
                url: "https://music.apple.com/id/playlist/lofi-beats/pl.u-12345abc".to_string(),
            })
        );
        assert_eq!(
            detect_external_music_url("https://music.apple.com/us/album/clarity/1440811157?i=1440811400"),
            Some(ExternalLink::AppleAlbum {
                country: "us".to_string(),
                id: "1440811157".to_string(),
                track_id: Some("1440811400".to_string()),
            })
        );
    }

    #[test]
    fn parses_spotify_embed_next_data_fixture() {
        let fixture = json!({
            "props": {
                "pageProps": {
                    "state": {
                        "data": {
                            "entity": {
                                "name": "Late Night Coding",
                                "trackList": [
                                    {
                                        "title": "Die For You",
                                        "subtitle": "The Weeknd",
                                        "duration": 260253
                                    },
                                    {
                                        "title": "Happier",
                                        "subtitle": "Marshmello,\u{00a0}Bastille",
                                        "duration": 214289
                                    }
                                ]
                            }
                        }
                    }
                }
            }
        });
        let pl = parse_spotify_next_data(&fixture).expect("playlist parsed");
        assert_eq!(pl.source_name, "Spotify");
        assert_eq!(pl.title, "Late Night Coding");
        assert_eq!(pl.tracks.len(), 2);
        assert_eq!(pl.tracks[0].title, "Die For You");
        assert_eq!(pl.tracks[0].duration_secs, Some(260));
        assert_eq!(pl.tracks[1].artists, vec!["Marshmello", "Bastille"]);
    }

    #[test]
    fn parses_apple_serialized_server_data_and_exportify_csv() {
        let apple_fixture = json!([
            {
                "data": {
                    "sections": [
                        {
                            "items": [{
                                "itemKind": "playlistDetailHeader",
                                "title": "Chill Indie"
                            }]
                        },
                        {
                            "items": [{
                                "title": "Clarity (feat. Foxes)",
                                "artistName": "Zedd",
                                "duration": 271000,
                                "tertiaryLinks": [{ "title": "Clarity" }]
                            }]
                        }
                    ]
                }
            }
        ]);
        let apl = parse_apple_serialized_data(&apple_fixture).expect("apple parsed");
        assert_eq!(apl.title, "Chill Indie");
        assert_eq!(apl.tracks.len(), 1);
        assert_eq!(apl.tracks[0].duration_secs, Some(271));
        assert_eq!(apl.tracks[0].album.as_deref(), Some("Clarity"));

        let csv = "\
Track Name,Artist Name(s),Album Name,Duration (ms)
\"Die For You\",\"The Weeknd\",\"Starboy\",260253
\"Happier\",\"Marshmello, Bastille\",\"Happier\",214289
";
        let parsed_csv = parse_text_or_csv_playlist(csv, "My Export").expect("csv parsed");
        assert_eq!(parsed_csv.source_name, "CSV");
        assert_eq!(parsed_csv.tracks.len(), 2);
        assert_eq!(parsed_csv.tracks[1].artists, vec!["Marshmello", "Bastille"]);
        assert_eq!(parsed_csv.tracks[1].duration_secs, Some(214));
    }
}
