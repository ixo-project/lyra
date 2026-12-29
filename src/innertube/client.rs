use std::sync::RwLock;
use std::time::Duration;

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, COOKIE, ORIGIN, REFERER, USER_AGENT};
use serde_json::{Map, Value, json};

use crate::auth::{AuthCookies, YOUTUBE_MUSIC_ORIGIN, now_unix_secs};
use crate::innertube::InnertubeError;
use crate::innertube::models::{
    AccountProfile, HomeFeed, InnertubeLyrics, LibraryFeed, SearchFilter, SearchPage, ShelfCard,
    Track, WatchNextPage,
};
use crate::innertube::parse::{
    parse_account_menu, parse_accounts_list, parse_collection_tracks, parse_home_or_explore,
    parse_library_playlists, parse_lyrics_response, parse_search_response, parse_watch_next,
};

const DEFAULT_BASE_URL: &str = "https://music.youtube.com/youtubei/v1";
const CLIENT_NAME: &str = "WEB_REMIX";
const CLIENT_NAME_ID: &str = "67";
const CLIENT_VERSION: &str = "1.20261006.10.00";
const DEFAULT_USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64; rv:132.0) Gecko/20100101 Firefox/132.0";

pub struct InnertubeClient {
    http: reqwest::Client,
    base_url: String,
    visitor_data: RwLock<String>,
    auth: RwLock<AuthCookies>,
    page_id: RwLock<String>,
}

impl InnertubeClient {
    /// Uses the app's single shared `reqwest::Client` (`rustls-tls`) to avoid duplicate TLS stacks.
    pub fn with_http(http: reqwest::Client) -> Self {
        Self {
            http,
            base_url: DEFAULT_BASE_URL.to_string(),
            visitor_data: RwLock::new(String::new()),
            auth: RwLock::new(AuthCookies::default()),
            page_id: RwLock::new(String::new()),
        }
    }

    pub fn set_auth(&self, auth: AuthCookies) {
        if let Ok(mut guard) = self.auth.write() {
            *guard = auth;
        }
    }

    pub fn set_page_id(&self, page_id: String) {
        if let Ok(mut guard) = self.page_id.write() {
            *guard = page_id.trim().to_string();
        }
    }

    pub fn page_id(&self) -> String {
        self.page_id
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn is_authenticated(&self) -> bool {
        self.auth
            .read()
            .map(|g| g.is_authenticated())
            .unwrap_or(false)
    }

    pub fn visitor_data(&self) -> String {
        self.visitor_data
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    fn capture_visitor_data(&self, json: &Value) {
        if let Some(vd) = json
            .pointer("/responseContext/visitorData")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && let Ok(mut guard) = self.visitor_data.write()
        {
            *guard = vd.to_string();
        }
    }

    async fn post_endpoint(
        &self,
        endpoint: &str,
        body: Map<String, Value>,
    ) -> Result<Value, InnertubeError> {
        self.post_endpoint_inner(endpoint, body, true).await
    }

    async fn post_endpoint_inner(
        &self,
        endpoint: &str,
        mut body: Map<String, Value>,
        include_auth: bool,
    ) -> Result<Value, InnertubeError> {
        body.insert(
            "context".to_string(),
            json!({
                "client": {
                    "clientName": CLIENT_NAME,
                    "clientVersion": CLIENT_VERSION,
                    "hl": "en",
                    "gl": "US"
                }
            }),
        );

        let (cookie_hdr, auth_hdr) = if include_auth {
            let guard = self.auth.read().ok();
            match guard.as_deref() {
                Some(auth) if !auth.cookie_header.is_empty() => (
                    auth.cookie_header.clone(),
                    auth.authorization_header(now_unix_secs(), YOUTUBE_MUSIC_ORIGIN),
                ),
                _ => ("SOCS=CAISAiAD".to_string(), None),
            }
        } else {
            ("SOCS=CAISAiAD".to_string(), None)
        };
        let visitor_id = self.visitor_data();

        let url = format!("{}/{}?prettyPrint=false", self.base_url, endpoint);
        let mut req = self
            .http
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .header(USER_AGENT, DEFAULT_USER_AGENT)
            .header(ORIGIN, YOUTUBE_MUSIC_ORIGIN)
            .header(REFERER, "https://music.youtube.com/")
            .header("X-YouTube-Client-Name", CLIENT_NAME_ID)
            .header("X-YouTube-Client-Version", CLIENT_VERSION)
            .header(COOKIE, cookie_hdr)
            .timeout(Duration::from_secs(12));

        if let Some(authorization) = auth_hdr {
            req = req
                .header(AUTHORIZATION, authorization)
                .header("X-Origin", YOUTUBE_MUSIC_ORIGIN)
                .header("X-Goog-AuthUser", "0");
            let active_page_id = self.page_id();
            if !active_page_id.is_empty() {
                req = req.header("X-Goog-PageId", active_page_id);
            }
        }
        if !visitor_id.is_empty() {
            req = req.header("X-Goog-Visitor-Id", visitor_id);
        }

        let resp = req
            .json(&Value::Object(body))
            .send()
            .await
            .map_err(|e| InnertubeError::Http(e.to_string()))?;

        let status = resp.status();
        if !status.is_success() {
            return Err(InnertubeError::Http(format!("HTTP {status}")));
        }

        let json = resp
            .json::<Value>()
            .await
            .map_err(|e| InnertubeError::Parse(e.to_string()))?;
        self.capture_visitor_data(&json);
        Ok(json)
    }

    pub async fn search(
        &self,
        query: &str,
        filter: SearchFilter,
    ) -> Result<SearchPage, InnertubeError> {
        let mut body = Map::new();
        body.insert("query".to_string(), Value::String(query.to_string()));
        if let Some(params) = filter.innertube_params() {
            body.insert("params".to_string(), Value::String(params.to_string()));
        }
        let json = self.post_endpoint("search", body).await?;
        let page = parse_search_response(&json);
        drop(json);
        crate::core::mem::trim_heap();
        Ok(page)
    }

    /// Searches the public YouTube Music catalog without personal account cookies so
    /// bulk playlist transfer never receives `"From your library"` clutter or per-account
    /// search throttling, with 1 automatic retry on transient HTTP/network hiccups.
    pub async fn search_catalog(
        &self,
        query: &str,
        filter: SearchFilter,
    ) -> Result<SearchPage, InnertubeError> {
        for attempt in 0..2 {
            let mut body = Map::new();
            body.insert("query".to_string(), Value::String(query.to_string()));
            if let Some(params) = filter.innertube_params() {
                body.insert("params".to_string(), Value::String(params.to_string()));
            }
            match self.post_endpoint_inner("search", body, false).await {
                Ok(json) => {
                    let page = parse_search_response(&json);
                    drop(json);
                    return Ok(page);
                }
                Err(_) if attempt == 0 => {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                Err(err) => return Err(err),
            }
        }
        Ok(SearchPage::default())
    }

    pub async fn browse_home(&self, mood_params: Option<&str>) -> Result<HomeFeed, InnertubeError> {
        let mut body = Map::new();
        body.insert("browseId".to_string(), Value::String("FEmusic_home".to_string()));
        if let Some(params) = mood_params
            && !params.is_empty()
        {
            body.insert("params".to_string(), Value::String(params.to_string()));
        }
        let json = self.post_endpoint("browse", body).await?;
        let mut feed = parse_home_or_explore(&json);
        drop(json);
        crate::core::mem::trim_heap();

        // Unauthenticated FEmusic_home often returns only editorial playlist cards without
        // individual track rows. Hydrate Song mixes from the first 1-2 playlist cards.
        if feed.tracks.is_empty() && !feed.cards.is_empty() {
            let mut seen = std::collections::HashSet::new();
            for card in feed.cards.iter().filter(|c| !c.is_video).take(2) {
                if let Ok(tracks) = self.browse_collection(&card.id).await {
                    for track in tracks {
                        if seen.insert(track.video_id.clone()) {
                            feed.tracks.push(track);
                            if feed.tracks.len() >= 24 {
                                break;
                            }
                        }
                    }
                }
                if feed.tracks.len() >= 24 {
                    break;
                }
            }
        }

        Ok(feed)
    }

    pub async fn browse_explore(&self) -> Result<HomeFeed, InnertubeError> {
        let mut body = Map::new();
        body.insert(
            "browseId".to_string(),
            Value::String("FEmusic_explore".to_string()),
        );
        let json = self.post_endpoint("browse", body).await?;
        Ok(parse_home_or_explore(&json))
    }

    pub async fn browse_collection(&self, browse_id: &str) -> Result<Vec<Track>, InnertubeError> {
        let mut body = Map::new();
        body.insert("browseId".to_string(), Value::String(browse_id.to_string()));
        let json = self.post_endpoint("browse", body).await?;
        let tracks = parse_collection_tracks(&json);
        drop(json);
        crate::core::mem::trim_heap();
        Ok(tracks)
    }

    pub async fn browse_liked_music(&self) -> Result<Vec<Track>, InnertubeError> {
        let primary = self.browse_collection("VLLM").await;
        let mut tracks = match primary {
            Ok(tracks) if !tracks.is_empty() => tracks,
            Ok(_) => self.browse_collection("FEmusic_liked_videos").await?,
            Err(err) => self
                .browse_collection("FEmusic_liked_videos")
                .await
                .or(Err(err))?,
        };
        tracks.truncate(120);
        Ok(tracks)
    }

    pub async fn browse_library_playlists(&self) -> Result<Vec<ShelfCard>, InnertubeError> {
        let mut body = Map::new();
        body.insert(
            "browseId".to_string(),
            Value::String("FEmusic_liked_playlists".to_string()),
        );
        let json = self.post_endpoint("browse", body).await?;
        Ok(parse_library_playlists(&json))
    }

    pub async fn browse_history(&self) -> Result<Vec<Track>, InnertubeError> {
        let mut tracks = self.browse_collection("FEmusic_history").await?;
        tracks.truncate(24);
        Ok(tracks)
    }

    pub async fn browse_library(&self) -> Result<LibraryFeed, InnertubeError> {
        let liked_res = self.browse_liked_music().await;
        let playlists_res = self.browse_library_playlists().await;
        let history_tracks = self.browse_history().await.unwrap_or_default();
        match (liked_res, playlists_res) {
            (Ok(liked_tracks), Ok(playlists)) => Ok(LibraryFeed {
                liked_tracks,
                playlists,
                history_tracks,
            }),
            (Ok(liked_tracks), Err(_)) => Ok(LibraryFeed {
                liked_tracks,
                playlists: Vec::new(),
                history_tracks,
            }),
            (Err(_), Ok(playlists)) => Ok(LibraryFeed {
                liked_tracks: Vec::new(),
                playlists,
                history_tracks,
            }),
            (Err(err), Err(_)) => {
                if history_tracks.is_empty() {
                    Err(err)
                } else {
                    Ok(LibraryFeed {
                        liked_tracks: Vec::new(),
                        playlists: Vec::new(),
                        history_tracks,
                    })
                }
            }
        }
    }

    /// Fetches the signed-in Google/YouTube account name, handle, avatar, and managed channels.
    pub async fn fetch_account_profile(&self) -> Result<AccountProfile, InnertubeError> {
        if !self.is_authenticated() {
            return Err(InnertubeError::Http("Not signed in".to_string()));
        }

        let menu_json = self.post_endpoint("account/account_menu", Map::new()).await;
        let mut profile = menu_json
            .ok()
            .as_ref()
            .and_then(parse_account_menu)
            .unwrap_or_default();

        let mut channels = self
            .post_endpoint("account/accounts_list", Map::new())
            .await
            .ok()
            .map(|v| parse_accounts_list(&v))
            .unwrap_or_default();

        if channels.is_empty()
            && let Ok(web_list) = self.post_youtube_web_accounts_list().await
        {
            channels = parse_accounts_list(&web_list);
        }

        let active_page_id = self.page_id();
        for ch in &mut channels {
            ch.selected = ch.page_id == active_page_id;
        }
        if !channels.is_empty() && !channels.iter().any(|c| c.selected) {
            channels[0].selected = true;
        }

        if let Some(sel) = channels.iter().find(|c| c.selected) {
            if profile.name.is_empty() {
                profile.name = sel.name.clone();
            }
            if profile.handle.is_empty() {
                profile.handle = sel.handle.clone();
            }
            if profile.avatar_url.is_none() {
                profile.avatar_url = sel.avatar_url.clone();
            }
        }

        profile.page_id = active_page_id;
        profile.channels = channels;

        if profile.name.is_empty() && profile.handle.is_empty() && profile.email.is_empty() {
            profile.name = "YouTube Music Account".to_string();
        }
        Ok(profile)
    }

    async fn post_youtube_web_accounts_list(&self) -> Result<Value, InnertubeError> {
        const YT_WEB_ORIGIN: &str = "https://www.youtube.com";
        const YT_WEB_VERSION: &str = "2.20261006.01.00";

        let (cookie_hdr, auth_hdr) = {
            let guard = self.auth.read().ok();
            match guard.as_deref() {
                Some(auth) if auth.is_authenticated() => (
                    auth.cookie_header.clone(),
                    auth.authorization_header(now_unix_secs(), YT_WEB_ORIGIN),
                ),
                _ => return Err(InnertubeError::Http("Not signed in".to_string())),
            }
        };

        let body = json!({
            "context": {
                "client": {
                    "clientName": "WEB",
                    "clientVersion": YT_WEB_VERSION,
                    "hl": "en",
                    "gl": "US"
                }
            }
        });

        let mut req = self
            .http
            .post("https://www.youtube.com/youtubei/v1/account/accounts_list?prettyPrint=false")
            .header(CONTENT_TYPE, "application/json")
            .header(USER_AGENT, DEFAULT_USER_AGENT)
            .header(ORIGIN, YT_WEB_ORIGIN)
            .header(REFERER, "https://www.youtube.com/")
            .header("X-YouTube-Client-Name", "1")
            .header("X-YouTube-Client-Version", YT_WEB_VERSION)
            .header(COOKIE, cookie_hdr)
            .timeout(Duration::from_secs(10));

        if let Some(authorization) = auth_hdr {
            req = req
                .header(AUTHORIZATION, authorization)
                .header("X-Origin", YT_WEB_ORIGIN)
                .header("X-Goog-AuthUser", "0");
        }

        let resp = req
            .json(&body)
            .send()
            .await
            .map_err(|e| InnertubeError::Http(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(InnertubeError::Http(format!("HTTP {}", resp.status())));
        }
        resp.json::<Value>()
            .await
            .map_err(|e| InnertubeError::Parse(e.to_string()))
    }

    /// Creates a YouTube Music playlist and populates it with `video_ids` in batches of 50.
    pub async fn create_playlist(
        &self,
        title: &str,
        description: &str,
        privacy: &str,
        video_ids: &[String],
    ) -> Result<String, InnertubeError> {
        if !self.is_authenticated() {
            return Err(InnertubeError::Http(
                "Sign in to your YouTube Music account first to create playlists.".to_string(),
            ));
        }

        let mut unique_ids = Vec::with_capacity(video_ids.len());
        let mut seen = std::collections::HashSet::new();
        for id in video_ids {
            let trimmed = id.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                unique_ids.push(trimmed.to_string());
            }
        }

        let clean_title = title.trim();
        let title_str = if clean_title.is_empty() {
            "Imported Playlist"
        } else {
            clean_title
        };
        let privacy_status = match privacy.trim().to_ascii_uppercase().as_str() {
            "PUBLIC" => "PUBLIC",
            "UNLISTED" => "UNLISTED",
            _ => "PRIVATE",
        };

        let first_chunk_len = unique_ids.len().min(50);
        let mut body = Map::new();
        body.insert("title".to_string(), Value::String(title_str.to_string()));
        body.insert(
            "description".to_string(),
            Value::String(description.trim().to_string()),
        );
        body.insert(
            "privacyStatus".to_string(),
            Value::String(privacy_status.to_string()),
        );
        if first_chunk_len > 0 {
            body.insert(
                "videoIds".to_string(),
                Value::Array(
                    unique_ids[..first_chunk_len]
                        .iter()
                        .cloned()
                        .map(Value::String)
                        .collect(),
                ),
            );
        }

        let resp = self.post_endpoint("playlist/create", body).await?;
        let playlist_id = resp
            .get("playlistId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                InnertubeError::Parse("YouTube Music did not return a playlistId".to_string())
            })?
            .to_string();

        for chunk in unique_ids[first_chunk_len..].chunks(50) {
            self.add_playlist_videos(&playlist_id, chunk).await?;
        }

        Ok(playlist_id)
    }

    pub async fn add_playlist_videos(
        &self,
        playlist_id: &str,
        video_ids: &[String],
    ) -> Result<(), InnertubeError> {
        if video_ids.is_empty() {
            return Ok(());
        }
        let bare_id = playlist_id
            .trim()
            .strip_prefix("VL")
            .unwrap_or(playlist_id.trim());
        let actions: Vec<Value> = video_ids
            .iter()
            .map(|id| {
                json!({
                    "action": "ACTION_ADD_VIDEO",
                    "addedVideoId": id,
                    "dedupeOption": "DEDUPE_OPTION_SKIP"
                })
            })
            .collect();
        let mut body = Map::new();
        body.insert("playlistId".to_string(), Value::String(bare_id.to_string()));
        body.insert("actions".to_string(), Value::Array(actions));
        let _ = self.post_endpoint("browse/edit_playlist", body).await?;
        Ok(())
    }

    pub async fn set_track_liked(&self, video_id: &str, liked: bool) -> Result<(), InnertubeError> {
        let endpoint = if liked {
            "like/like"
        } else {
            "like/removelike"
        };
        let mut body = Map::new();
        body.insert("target".to_string(), json!({ "videoId": video_id }));
        let _ = self.post_endpoint(endpoint, body).await?;
        Ok(())
    }

    pub async fn watch_next(&self, video_id: &str) -> Result<WatchNextPage, InnertubeError> {
        let mut body = Map::new();
        body.insert("videoId".to_string(), Value::String(video_id.to_string()));
        body.insert("isAudioOnly".to_string(), Value::Bool(true));
        body.insert("enablePersistentPlaylistPanel".to_string(), Value::Bool(true));
        let json = self.post_endpoint("next", body).await?;
        let page = parse_watch_next(&json);
        drop(json);
        crate::core::mem::trim_heap();
        Ok(page)
    }

    /// Fetches YouTube Music's personalized Up Next / Radio mix (`RDAMVM{video_id}`) for autoplay.
    pub async fn radio(&self, video_id: &str) -> Result<Vec<Track>, InnertubeError> {
        let mut body = Map::new();
        body.insert(
            "playlistId".to_string(),
            Value::String(format!("RDAMVM{video_id}")),
        );
        body.insert("params".to_string(), Value::String("wAEB8gECeAE%3D".to_string()));
        body.insert("isAudioOnly".to_string(), Value::Bool(true));
        body.insert("enablePersistentPlaylistPanel".to_string(), Value::Bool(true));
        body.insert(
            "tunerSettingValue".to_string(),
            Value::String("AUTOMIX_SETTING_NORMAL".to_string()),
        );
        let json = self.post_endpoint("next", body).await?;
        let tracks = parse_watch_next(&json).tracks;
        drop(json);
        crate::core::mem::trim_heap();
        Ok(tracks)
    }

    /// Fetches YouTube Music's timed lyrics via `ANDROID_MUSIC` (`fields`-projected so the
    /// payload stays a few KB) before falling back to `WEB_REMIX` plain lyrics.
    pub async fn browse_lyrics(
        &self,
        browse_id: &str,
    ) -> Result<Option<InnertubeLyrics>, InnertubeError> {
        if let Ok(Some(timed)) = self.browse_timed_lyrics(browse_id).await {
            return Ok(Some(timed));
        }
        let mut body = Map::new();
        body.insert("browseId".to_string(), Value::String(browse_id.to_string()));
        let json = self.post_endpoint("browse", body).await?;
        Ok(parse_lyrics_response(&json))
    }

    async fn browse_timed_lyrics(
        &self,
        browse_id: &str,
    ) -> Result<Option<InnertubeLyrics>, InnertubeError> {
        const ANDROID_MUSIC_VERSION: &str = "9.50.51";
        const TIMED_FIELDS: &str = "contents/elementRenderer/newElement/type/componentType/model/timedLyricsModel/lyricsData/timedLyricsData(lyricLine,cueRange)";

        let body = json!({
            "context": {
                "client": {
                    "clientName": "ANDROID_MUSIC",
                    "clientVersion": ANDROID_MUSIC_VERSION,
                    "hl": "en",
                    "gl": "US"
                }
            },
            "browseId": browse_id
        });

        let url = format!("{}/browse", self.base_url);
        let resp = self
            .http
            .post(url)
            .query(&[("prettyPrint", "false"), ("fields", TIMED_FIELDS)])
            .header(CONTENT_TYPE, "application/json")
            .header(
                USER_AGENT,
                format!("com.google.android.apps.youtube.music/{ANDROID_MUSIC_VERSION} (Linux; U; Android 14) gzip"),
            )
            .header("X-YouTube-Client-Name", "21")
            .header("X-YouTube-Client-Version", ANDROID_MUSIC_VERSION)
            .timeout(Duration::from_secs(8))
            .json(&body)
            .send()
            .await
            .map_err(|e| InnertubeError::Http(e.to_string()))?;

        if !resp.status().is_success() {
            return Ok(None);
        }
        let json = resp
            .json::<Value>()
            .await
            .map_err(|e| InnertubeError::Parse(e.to_string()))?;
        Ok(parse_lyrics_response(&json))
    }
}
