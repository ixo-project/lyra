use std::collections::HashSet;

use serde_json::Value;

use crate::innertube::models::{
    HomeFeed, InnertubeLyrics, InnertubeTimedLyric, MoodChipModel, SearchPage, ShelfCard, Track,
    WatchNextPage,
};

pub enum ParsedShelfItem {
    Track(Track),
    Card(ShelfCard),
}

/// Parses `"3:25"` or `"1:02:03"` into total seconds.
pub fn parse_duration_secs(label: &str) -> Option<u32> {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parts: Vec<&str> = trimmed.split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    let mut total: u32 = 0;
    for part in parts {
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let val = part.parse::<u32>().ok()?;
        total = total.checked_mul(60)?.checked_add(val)?;
    }
    Some(total)
}

/// Selects the smallest thumbnail meeting `target_min_width` (keeps decoded payloads small).
pub fn pick_thumbnail_url(thumbnails: &Value, target_min_width: u64) -> Option<String> {
    let list = thumbnails.as_array()?;
    if list.is_empty() {
        return None;
    }
    for entry in list {
        let width = entry.get("width").and_then(Value::as_u64).unwrap_or(0);
        if width >= target_min_width
            && let Some(url) = entry.get("url").and_then(Value::as_str)
        {
            return Some(url.to_string());
        }
    }
    list.last()
        .and_then(|e| e.get("url"))
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

/// Upgrades Google image CDN thumbnail size tokens (`=w120-h120...` or `=s120...`)
/// so album cards receive crisp source images before Lanczos3 downscaling.
pub fn upgrade_google_thumb_url(url: &str, target_px: u32) -> String {
    if !url.contains("googleusercontent.com/") && !url.contains("ggpht.com/") {
        return url.to_string();
    }
    let Some(slash_idx) = url.rfind('/') else {
        return url.to_string();
    };
    let tail = &url[slash_idx + 1..];
    let Some(eq_rel) = tail.rfind('=') else {
        return url.to_string();
    };
    let params = &tail[eq_rel + 1..];
    if params.starts_with('w') || params.starts_with('s') {
        let base = &url[..slash_idx + 1 + eq_rel];
        return format!("{base}=w{target_px}-h{target_px}-l90-rj");
    }
    url.to_string()
}

fn joined_runs(value: &Value) -> String {
    value
        .get("runs")
        .and_then(Value::as_array)
        .map(|runs| {
            runs.iter()
                .filter_map(|r| r.get("text").and_then(Value::as_str))
                .collect::<String>()
        })
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn run_page_type(run: &Value) -> Option<&str> {
    run.pointer(
        "/navigationEndpoint/browseEndpoint/browseEndpointContextSupportedConfigs/browseEndpointContextMusicConfig/pageType",
    )
    .and_then(Value::as_str)
}

fn is_separator_or_type_label(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() || t == "•" || t == "\u{2022}" || t == "&" || t == "," {
        return true;
    }
    matches!(
        t.to_ascii_lowercase().as_str(),
        "song" | "video" | "single" | "album" | "ep" | "playlist" | "artist" | "podcast"
    )
}

fn is_plays_or_views_text(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    lower.ends_with(" plays") || lower.ends_with(" views") || lower.ends_with(" monthly audience")
}

fn parse_metadata_runs(runs: &[Value]) -> (Vec<String>, Option<String>, Option<u32>) {
    let mut artists = Vec::new();
    let mut album = None;
    let mut duration_secs = None;
    let mut fallback_tokens = Vec::new();

    for run in runs {
        let Some(raw_text) = run.get("text").and_then(Value::as_str) else {
            continue;
        };
        let text = raw_text.trim();
        if text.is_empty() || text == "•" || text == "\u{2022}" {
            continue;
        }
        if let Some(secs) = parse_duration_secs(text) {
            duration_secs = Some(secs);
            continue;
        }
        match run_page_type(run) {
            Some("MUSIC_PAGE_TYPE_ARTIST" | "MUSIC_PAGE_TYPE_USER_CHANNEL") => {
                artists.push(text.to_string());
            }
            Some("MUSIC_PAGE_TYPE_ALBUM") => {
                album = Some(text.to_string());
            }
            _ => {
                if !is_separator_or_type_label(text) && !is_plays_or_views_text(text) {
                    fallback_tokens.push(text.to_string());
                }
            }
        }
    }

    if artists.is_empty()
        && let Some(first) = fallback_tokens.first()
    {
        artists.push(first.clone());
        if album.is_none()
            && let Some(second) = fallback_tokens.get(1)
        {
            album = Some(second.clone());
        }
    }

    (artists, album, duration_secs)
}

pub fn parse_responsive_track(item: &Value) -> Option<Track> {
    let video_id = item
        .pointer("/playlistItemData/videoId")
        .or_else(|| {
            item.pointer("/overlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint/videoId")
        })
        .or_else(|| {
            item.pointer("/flexColumns/0/musicResponsiveListItemFlexColumnRenderer/text/runs/0/navigationEndpoint/watchEndpoint/videoId")
        })
        .and_then(Value::as_str)?
        .to_string();

    let title = item
        .pointer("/flexColumns/0/musicResponsiveListItemFlexColumnRenderer/text")
        .map(joined_runs)
        .filter(|t| !t.is_empty())?;

    let mut artists = Vec::new();
    let mut album = None;
    let mut duration_secs = None;

    if let Some(runs) = item
        .pointer("/flexColumns/1/musicResponsiveListItemFlexColumnRenderer/text/runs")
        .and_then(Value::as_array)
    {
        let (a, alb, dur) = parse_metadata_runs(runs);
        artists = a;
        album = alb;
        duration_secs = dur;
    }

    if album.is_none()
        && let Some(runs) = item
            .pointer("/flexColumns/2/musicResponsiveListItemFlexColumnRenderer/text/runs")
            .and_then(Value::as_array)
    {
        let (extra_a, extra_alb, extra_dur) = parse_metadata_runs(runs);
        if artists.is_empty() {
            artists = extra_a;
        }
        if extra_alb.is_some() {
            album = extra_alb;
        }
        if duration_secs.is_none() {
            duration_secs = extra_dur;
        }
    }

    if duration_secs.is_none()
        && let Some(dur_text) = item
            .pointer("/fixedColumns/0/musicResponsiveListItemFixedColumnRenderer/text/runs/0/text")
            .and_then(Value::as_str)
    {
        duration_secs = parse_duration_secs(dur_text);
    }

    let thumbnail_url = item
        .pointer("/thumbnail/musicThumbnailRenderer/thumbnail/thumbnails")
        .and_then(|t| pick_thumbnail_url(t, 120))
        .map(|u| upgrade_google_thumb_url(&u, 160));

    Some(Track {
        video_id,
        title,
        artists,
        album,
        duration_secs,
        thumbnail_url,
    })
}

pub fn parse_responsive_card(item: &Value) -> Option<ShelfCard> {
    let browse_id = item
        .pointer("/navigationEndpoint/browseEndpoint/browseId")
        .and_then(Value::as_str)?
        .to_string();

    let title = item
        .pointer("/flexColumns/0/musicResponsiveListItemFlexColumnRenderer/text")
        .map(joined_runs)
        .filter(|t| !t.is_empty())?;

    let subtitle = item
        .pointer("/flexColumns/1/musicResponsiveListItemFlexColumnRenderer/text")
        .map(joined_runs)
        .unwrap_or_default();

    let thumbnail_url = item
        .pointer("/thumbnail/musicThumbnailRenderer/thumbnail/thumbnails")
        .and_then(|t| pick_thumbnail_url(t, 256))
        .map(|u| upgrade_google_thumb_url(&u, 320));

    Some(ShelfCard {
        id: browse_id,
        is_video: false,
        title,
        subtitle,
        thumbnail_url,
    })
}

pub fn parse_two_row_item(item: &Value) -> Option<ParsedShelfItem> {
    let title = item
        .get("title")
        .map(joined_runs)
        .filter(|t| !t.is_empty())?;
    let subtitle = item.get("subtitle").map(joined_runs).unwrap_or_default();
    let thumbs = item.pointer("/thumbnailRenderer/musicThumbnailRenderer/thumbnail/thumbnails");

    if let Some(video_id) = item
        .pointer("/navigationEndpoint/watchEndpoint/videoId")
        .or_else(|| {
            item.pointer("/thumbnailOverlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint/videoId")
        })
        .and_then(Value::as_str)
    {
        let thumbnail_url = thumbs
            .and_then(|t| pick_thumbnail_url(t, 120))
            .map(|u| upgrade_google_thumb_url(&u, 160));
        let (artists, album, duration_secs) = item
            .pointer("/subtitle/runs")
            .and_then(Value::as_array)
            .map(|r| parse_metadata_runs(r))
            .unwrap_or_default();
        return Some(ParsedShelfItem::Track(Track {
            video_id: video_id.to_string(),
            title,
            artists,
            album,
            duration_secs,
            thumbnail_url,
        }));
    }

    if let Some(browse_id) = item
        .pointer("/navigationEndpoint/browseEndpoint/browseId")
        .and_then(Value::as_str)
    {
        let thumbnail_url = thumbs
            .and_then(|t| pick_thumbnail_url(t, 256))
            .map(|u| upgrade_google_thumb_url(&u, 320));
        return Some(ParsedShelfItem::Card(ShelfCard {
            id: browse_id.to_string(),
            is_video: false,
            title,
            subtitle,
            thumbnail_url,
        }));
    }

    None
}

fn find_continuation(container: &Value) -> Option<String> {
    container
        .pointer("/continuations/0/nextContinuationData/continuation")
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

pub fn parse_search_response(root: &Value) -> SearchPage {
    let mut page = SearchPage::default();
    let mut seen_tracks = HashSet::new();
    let mut seen_cards = HashSet::new();

    if let Some(cont_shelf) = root.pointer("/continuationContents/musicShelfContinuation") {
        page.continuation = find_continuation(cont_shelf);
        if let Some(contents) = cont_shelf.get("contents").and_then(Value::as_array) {
            collect_responsive_entries(contents, &mut page.tracks, &mut page.cards, &mut seen_tracks, &mut seen_cards);
        }
        return page;
    }

    let Some(tabs) = root
        .pointer("/contents/tabbedSearchResultsRenderer/tabs")
        .and_then(Value::as_array)
    else {
        return page;
    };

    for tab in tabs {
        let Some(section_list) = tab.pointer("/tabRenderer/content/sectionListRenderer") else {
            continue;
        };
        if page.continuation.is_none() {
            page.continuation = find_continuation(section_list);
        }
        let Some(sections) = section_list.get("contents").and_then(Value::as_array) else {
            continue;
        };
        for section in sections {
            if let Some(shelf) = section.get("musicShelfRenderer") {
                if page.continuation.is_none() {
                    page.continuation = find_continuation(shelf);
                }
                if let Some(items) = shelf.get("contents").and_then(Value::as_array) {
                    collect_responsive_entries(items, &mut page.tracks, &mut page.cards, &mut seen_tracks, &mut seen_cards);
                }
            }
        }
    }

    page
}

fn collect_responsive_entries(
    items: &[Value],
    tracks: &mut Vec<Track>,
    cards: &mut Vec<ShelfCard>,
    seen_tracks: &mut HashSet<String>,
    seen_cards: &mut HashSet<String>,
) {
    for entry in items {
        let Some(renderer) = entry.get("musicResponsiveListItemRenderer") else {
            continue;
        };
        if let Some(track) = parse_responsive_track(renderer) {
            if seen_tracks.insert(track.video_id.clone()) {
                tracks.push(track);
            }
        } else if let Some(card) = parse_responsive_card(renderer)
            && seen_cards.insert(card.id.clone())
        {
            cards.push(card);
        }
    }
}

pub fn parse_home_or_explore(root: &Value) -> HomeFeed {
    let mut feed = HomeFeed::default();
    let mut seen_tracks = HashSet::new();
    let mut seen_cards = HashSet::new();

    let Some(section_list) = root
        .pointer("/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer")
    else {
        return feed;
    };

    if let Some(chips) = section_list
        .pointer("/header/chipCloudRenderer/chips")
        .and_then(Value::as_array)
    {
        for chip in chips {
            let Some(renderer) = chip.get("chipCloudChipRenderer") else {
                continue;
            };
            let label = renderer.get("text").map(joined_runs).unwrap_or_default();
            let params = renderer
                .pointer("/navigationEndpoint/browseEndpoint/params")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if !label.is_empty() && !params.is_empty() {
                feed.moods.push(MoodChipModel { label, params });
            }
        }
    }

    let Some(sections) = section_list.get("contents").and_then(Value::as_array) else {
        return feed;
    };

    for section in sections {
        let items = section
            .pointer("/musicCarouselShelfRenderer/contents")
            .or_else(|| section.pointer("/musicShelfRenderer/contents"))
            .and_then(Value::as_array);
        let Some(items) = items else {
            continue;
        };

        for item in items {
            if let Some(resp) = item.get("musicResponsiveListItemRenderer") {
                if let Some(track) = parse_responsive_track(resp)
                    && seen_tracks.insert(track.video_id.clone())
                {
                    feed.tracks.push(track);
                }
            } else if let Some(two_row) = item.get("musicTwoRowItemRenderer")
                && let Some(parsed) = parse_two_row_item(two_row)
            {
                match parsed {
                    ParsedShelfItem::Track(track) => {
                        if seen_tracks.insert(track.video_id.clone()) {
                            feed.tracks.push(track);
                        }
                    }
                    ParsedShelfItem::Card(card) => {
                        if seen_cards.insert(card.id.clone()) {
                            feed.cards.push(card);
                        }
                    }
                }
            }
        }
    }

    feed
}

pub fn parse_collection_tracks(root: &Value) -> Vec<Track> {
    let header_title = root
        .pointer("/header/musicDetailHeaderRenderer/title")
        .or_else(|| root.pointer("/header/musicResponsiveHeaderRenderer/title"))
        .or_else(|| {
            root.pointer("/contents/twoColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents/0/musicResponsiveHeaderRenderer/title")
        })
        .map(joined_runs)
        .filter(|s| !s.is_empty());

    let sections = root
        .pointer("/contents/twoColumnBrowseResultsRenderer/secondaryContents/sectionListRenderer/contents")
        .or_else(|| root.pointer("/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents"))
        .and_then(Value::as_array);

    let Some(sections) = sections else {
        return Vec::new();
    };

    let mut tracks = Vec::new();
    let mut seen = HashSet::new();

    for section in sections {
        let items = section
            .pointer("/musicPlaylistShelfRenderer/contents")
            .or_else(|| section.pointer("/musicShelfRenderer/contents"))
            .and_then(Value::as_array);
        let Some(items) = items else {
            continue;
        };
        for entry in items {
            if let Some(resp) = entry.get("musicResponsiveListItemRenderer")
                && let Some(mut track) = parse_responsive_track(resp)
                && seen.insert(track.video_id.clone())
            {
                if track.album.is_none() {
                    track.album = header_title.clone();
                }
                tracks.push(track);
            }
        }
    }

    tracks
}

pub fn parse_watch_next(root: &Value) -> WatchNextPage {
    let mut page = WatchNextPage::default();
    let Some(tabs) = root
        .pointer("/contents/singleColumnMusicWatchNextResultsRenderer/tabbedRenderer/watchNextTabbedResultsRenderer/tabs")
        .and_then(Value::as_array)
    else {
        return page;
    };

    let mut seen = HashSet::new();
    for tab in tabs {
        let Some(renderer) = tab.get("tabRenderer") else {
            continue;
        };

        // Check for Lyrics tab browseId
        let title = renderer.get("title").and_then(Value::as_str).unwrap_or("");
        let page_type = renderer
            .pointer("/endpoint/browseEndpoint/browseEndpointContextSupportedConfigs/browseEndpointContextMusicConfig/pageType")
            .and_then(Value::as_str);
        if (title.eq_ignore_ascii_case("Lyrics") || page_type == Some("MUSIC_PAGE_TYPE_TRACK_LYRICS"))
            && let Some(browse_id) = renderer
                .pointer("/endpoint/browseEndpoint/browseId")
                .and_then(Value::as_str)
        {
            page.lyrics_browse_id = Some(browse_id.to_string());
        }

        // Parse Up Next / Radio playlist panel
        let Some(items) = renderer
            .pointer("/content/musicQueueRenderer/content/playlistPanelRenderer/contents")
            .and_then(Value::as_array)
        else {
            continue;
        };

        for item in items {
            let Some(video) = item
                .pointer("/playlistPanelVideoWrapperRenderer/primaryRenderer/playlistPanelVideoRenderer")
                .or_else(|| item.get("playlistPanelVideoRenderer"))
            else {
                continue;
            };
            let Some(video_id) = video.get("videoId").and_then(Value::as_str) else {
                continue;
            };
            if !seen.insert(video_id.to_string()) {
                continue;
            }
            let Some(title) = video.get("title").map(joined_runs).filter(|s| !s.is_empty()) else {
                continue;
            };
            let (artists, album, _) = video
                .pointer("/longBylineText/runs")
                .and_then(Value::as_array)
                .map(|r| parse_metadata_runs(r))
                .unwrap_or_default();
            let duration_secs = video
                .pointer("/lengthText/runs/0/text")
                .and_then(Value::as_str)
                .and_then(parse_duration_secs);
            let thumbnail_url = video
                .pointer("/thumbnail/thumbnails")
                .and_then(|t| pick_thumbnail_url(t, 120))
                .map(|u| upgrade_google_thumb_url(&u, 160));

            page.tracks.push(Track {
                video_id: video_id.to_string(),
                title,
                artists,
                album,
                duration_secs,
                thumbnail_url,
            });
        }
    }

    page
}

fn find_json_field<'a>(value: &'a Value, target_key: &str) -> Option<&'a Value> {
    match value {
        Value::Object(map) => {
            if let Some(found) = map.get(target_key) {
                return Some(found);
            }
            for child in map.values() {
                if let Some(found) = find_json_field(child, target_key) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(items) => {
            for item in items {
                if let Some(found) = find_json_field(item, target_key) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn parse_u64_value(val: &Value) -> Option<u64> {
    val.as_u64()
        .or_else(|| val.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
}

/// Parses InnerTube `browse` responses for a track's lyrics tab (timed or plain text).
pub fn parse_lyrics_response(root: &Value) -> Option<InnertubeLyrics> {
    if let Some(timed_items) = find_json_field(root, "timedLyricsData").and_then(Value::as_array) {
        let mut timed = Vec::new();
        for item in timed_items {
            let text = item
                .get("lyricLine")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if text.is_empty() || text == "♪" {
                continue;
            }
            let Some(start_ms) = item
                .pointer("/cueRange/startTimeMilliseconds")
                .and_then(parse_u64_value)
            else {
                continue;
            };
            timed.push(InnertubeTimedLyric {
                start_ms,
                text: text.to_string(),
            });
        }
        if !timed.is_empty() {
            timed.sort_by_key(|l| l.start_ms);
            return Some(InnertubeLyrics::Timed(timed));
        }
    }

    let sections = root
        .pointer("/contents/sectionListRenderer/contents")
        .and_then(Value::as_array);
    if let Some(sections) = sections {
        for section in sections {
            if let Some(desc) = section.pointer("/musicDescriptionShelfRenderer/description") {
                let raw = joined_runs(desc);
                let lines: Vec<String> = raw
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .map(ToString::to_string)
                    .collect();
                if !lines.is_empty() {
                    return Some(InnertubeLyrics::Plain(lines));
                }
            }
        }
    }

    None
}
