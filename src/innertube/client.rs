use std::sync::RwLock;
use std::time::Duration;

use reqwest::header::{CONTENT_TYPE, COOKIE, ORIGIN, REFERER, USER_AGENT};
use serde_json::{Map, Value, json};

use crate::innertube::InnertubeError;
use crate::innertube::models::{
    HomeFeed, InnertubeLyrics, SearchFilter, SearchPage, Track, WatchNextPage,
};
use crate::innertube::parse::{
    parse_collection_tracks, parse_home_or_explore, parse_lyrics_response, parse_search_response,
    parse_watch_next,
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
}

impl InnertubeClient {
    /// Uses the app's single shared `reqwest::Client` (`rustls-tls`) to avoid duplicate TLS stacks.
    pub fn with_http(http: reqwest::Client) -> Self {
        Self {
            http,
            base_url: DEFAULT_BASE_URL.to_string(),
            visitor_data: RwLock::new(String::new()),
        }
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
        mut body: Map<String, Value>,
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

        let url = format!("{}/{}?prettyPrint=false", self.base_url, endpoint);
        let resp = self
            .http
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .header(USER_AGENT, DEFAULT_USER_AGENT)
            .header(ORIGIN, "https://music.youtube.com")
            .header(REFERER, "https://music.youtube.com/")
            .header("X-YouTube-Client-Name", CLIENT_NAME_ID)
            .header("X-YouTube-Client-Version", CLIENT_VERSION)
            .header(COOKIE, "SOCS=CAISAiAD")
            .timeout(Duration::from_secs(12))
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
        Ok(parse_search_response(&json))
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
        Ok(parse_collection_tracks(&json))
    }

    pub async fn watch_next(&self, video_id: &str) -> Result<WatchNextPage, InnertubeError> {
        let mut body = Map::new();
        body.insert("videoId".to_string(), Value::String(video_id.to_string()));
        body.insert("isAudioOnly".to_string(), Value::Bool(true));
        body.insert("enablePersistentPlaylistPanel".to_string(), Value::Bool(true));
        let json = self.post_endpoint("next", body).await?;
        Ok(parse_watch_next(&json))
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
        Ok(parse_watch_next(&json).tracks)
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
