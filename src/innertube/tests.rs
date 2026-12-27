use serde_json::json;

use crate::innertube::models::{InnertubeLyrics, InnertubeTimedLyric};
use crate::innertube::parse::{
    parse_collection_tracks, parse_duration_secs, parse_home_or_explore, parse_lyrics_response,
    parse_search_response, parse_watch_next, upgrade_google_thumb_url,
};

#[test]
fn parses_duration_mm_ss_and_hh_mm_ss() {
    assert_eq!(parse_duration_secs("3:25"), Some(205));
    assert_eq!(parse_duration_secs("0:09"), Some(9));
    assert_eq!(parse_duration_secs("1:02:03"), Some(3723));
    assert_eq!(parse_duration_secs("Song"), None);
    assert_eq!(parse_duration_secs("704M plays"), None);
    assert_eq!(parse_duration_secs(""), None);
}

#[test]
fn parses_search_songs_fixture_and_continuation() {
    let fixture = json!({
        "contents": {
            "tabbedSearchResultsRenderer": {
                "tabs": [{
                    "tabRenderer": {
                        "content": {
                            "sectionListRenderer": {
                                "contents": [{
                                    "musicShelfRenderer": {
                                        "continuations": [{
                                            "nextContinuationData": {
                                                "continuation": "token_next_page_1"
                                            }
                                        }],
                                        "contents": [{
                                            "musicResponsiveListItemRenderer": {
                                                "playlistItemData": { "videoId": "abc123XYZ01" },
                                                "thumbnail": {
                                                    "musicThumbnailRenderer": {
                                                        "thumbnail": {
                                                            "thumbnails": [
                                                                { "url": "https://img/60.jpg", "width": 60, "height": 60 },
                                                                { "url": "https://img/120.jpg", "width": 120, "height": 120 },
                                                                { "url": "https://img/544.jpg", "width": 544, "height": 544 }
                                                            ]
                                                        }
                                                    }
                                                },
                                                "flexColumns": [
                                                    {
                                                        "musicResponsiveListItemFlexColumnRenderer": {
                                                            "text": { "runs": [{ "text": "Paris in the Rain" }] }
                                                        }
                                                    },
                                                    {
                                                        "musicResponsiveListItemFlexColumnRenderer": {
                                                            "text": {
                                                                "runs": [
                                                                    {
                                                                        "text": "Lauv",
                                                                        "navigationEndpoint": {
                                                                            "browseEndpoint": {
                                                                                "browseEndpointContextSupportedConfigs": {
                                                                                    "browseEndpointContextMusicConfig": {
                                                                                        "pageType": "MUSIC_PAGE_TYPE_ARTIST"
                                                                                    }
                                                                                }
                                                                            }
                                                                        }
                                                                    },
                                                                    { "text": " • " },
                                                                    {
                                                                        "text": "I met you when I was 18.",
                                                                        "navigationEndpoint": {
                                                                            "browseEndpoint": {
                                                                                "browseEndpointContextSupportedConfigs": {
                                                                                    "browseEndpointContextMusicConfig": {
                                                                                        "pageType": "MUSIC_PAGE_TYPE_ALBUM"
                                                                                    }
                                                                                }
                                                                            }
                                                                        }
                                                                    },
                                                                    { "text": " • " },
                                                                    { "text": "3:25" }
                                                                ]
                                                            }
                                                        }
                                                    }
                                                ]
                                            }
                                        }]
                                    }
                                }]
                            }
                        }
                    }
                }]
            }
        }
    });

    let page = parse_search_response(&fixture);
    assert_eq!(page.continuation.as_deref(), Some("token_next_page_1"));
    assert_eq!(page.tracks.len(), 1);
    let track = &page.tracks[0];
    assert_eq!(track.video_id, "abc123XYZ01");
    assert_eq!(track.title, "Paris in the Rain");
    assert_eq!(track.artists, vec!["Lauv"]);
    assert_eq!(track.album.as_deref(), Some("I met you when I was 18."));
    assert_eq!(track.duration_secs, Some(205));
    assert_eq!(track.thumbnail_url.as_deref(), Some("https://img/120.jpg"));
}

#[test]
fn parses_home_feed_mood_chips_tracks_and_album_cards() {
    let fixture = json!({
        "contents": {
            "singleColumnBrowseResultsRenderer": {
                "tabs": [{
                    "tabRenderer": {
                        "content": {
                            "sectionListRenderer": {
                                "header": {
                                    "chipCloudRenderer": {
                                        "chips": [{
                                            "chipCloudChipRenderer": {
                                                "text": { "runs": [{ "text": "Focus" }] },
                                                "navigationEndpoint": {
                                                    "browseEndpoint": {
                                                        "browseId": "FEmusic_home",
                                                        "params": "ggMPOg1uX1JOQWZFeDByc2Jm"
                                                    }
                                                }
                                            }
                                        }]
                                    }
                                },
                                "contents": [
                                    {
                                        "musicCarouselShelfRenderer": {
                                            "contents": [{
                                                "musicResponsiveListItemRenderer": {
                                                    "playlistItemData": { "videoId": "vid_home_1" },
                                                    "flexColumns": [
                                                        {
                                                            "musicResponsiveListItemFlexColumnRenderer": {
                                                                "text": { "runs": [{ "text": "Night Drive" }] }
                                                            }
                                                        },
                                                        {
                                                            "musicResponsiveListItemFlexColumnRenderer": {
                                                                "text": {
                                                                    "runs": [
                                                                        { "text": "Artist A" },
                                                                        { "text": " • " },
                                                                        { "text": "12M plays" }
                                                                    ]
                                                                }
                                                            }
                                                        }
                                                    ]
                                                }
                                            }]
                                        }
                                    },
                                    {
                                        "musicCarouselShelfRenderer": {
                                            "contents": [{
                                                "musicTwoRowItemRenderer": {
                                                    "title": { "runs": [{ "text": "Replay Mix" }] },
                                                    "subtitle": { "runs": [{ "text": "Playlist • YouTube Music" }] },
                                                    "navigationEndpoint": {
                                                        "browseEndpoint": { "browseId": "VLRDCLAK5uy" }
                                                    },
                                                    "thumbnailRenderer": {
                                                        "musicThumbnailRenderer": {
                                                            "thumbnail": {
                                                                "thumbnails": [{ "url": "https://img/card.jpg", "width": 226, "height": 226 }]
                                                            }
                                                        }
                                                    }
                                                }
                                            }]
                                        }
                                    }
                                ]
                            }
                        }
                    }
                }]
            }
        }
    });

    let feed = parse_home_or_explore(&fixture);
    assert_eq!(feed.moods.len(), 1);
    assert_eq!(feed.moods[0].label, "Focus");
    assert_eq!(feed.moods[0].params, "ggMPOg1uX1JOQWZFeDByc2Jm");
    assert_eq!(feed.tracks.len(), 1);
    assert_eq!(feed.tracks[0].video_id, "vid_home_1");
    assert_eq!(feed.tracks[0].artists, vec!["Artist A"]);
    assert_eq!(feed.tracks[0].album, None); // plays text must not become album
    assert_eq!(feed.cards.len(), 1);
    assert_eq!(feed.cards[0].id, "VLRDCLAK5uy");
    assert_eq!(feed.cards[0].title, "Replay Mix");
}

#[test]
fn parses_two_column_playlist_browse_fixture() {
    let fixture = json!({
        "contents": {
            "twoColumnBrowseResultsRenderer": {
                "tabs": [{
                    "tabRenderer": {
                        "content": {
                            "sectionListRenderer": {
                                "contents": [{
                                    "musicResponsiveHeaderRenderer": {
                                        "title": { "runs": [{ "text": "Late Night Album" }] }
                                    }
                                }]
                            }
                        }
                    }
                }],
                "secondaryContents": {
                    "sectionListRenderer": {
                        "contents": [{
                            "musicPlaylistShelfRenderer": {
                                "contents": [{
                                    "musicResponsiveListItemRenderer": {
                                        "playlistItemData": { "videoId": "pl_track_1" },
                                        "flexColumns": [
                                            {
                                                "musicResponsiveListItemFlexColumnRenderer": {
                                                    "text": { "runs": [{ "text": "Opening Track" }] }
                                                }
                                            },
                                            {
                                                "musicResponsiveListItemFlexColumnRenderer": {
                                                    "text": { "runs": [{ "text": "Band X" }] }
                                                }
                                            }
                                        ],
                                        "fixedColumns": [{
                                            "musicResponsiveListItemFixedColumnRenderer": {
                                                "text": { "runs": [{ "text": "4:10" }] }
                                            }
                                        }]
                                    }
                                }]
                            }
                        }]
                    }
                }
            }
        }
    });

    let tracks = parse_collection_tracks(&fixture);
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].video_id, "pl_track_1");
    assert_eq!(tracks[0].album.as_deref(), Some("Late Night Album"));
    assert_eq!(tracks[0].duration_secs, Some(250));
}

#[test]
fn parses_watch_next_queue_and_lyrics_browse_id() {
    let fixture = json!({
        "contents": {
            "singleColumnMusicWatchNextResultsRenderer": {
                "tabbedRenderer": {
                    "watchNextTabbedResultsRenderer": {
                        "tabs": [
                            {
                                "tabRenderer": {
                                    "title": "Up next",
                                    "content": {
                                        "musicQueueRenderer": {
                                            "content": {
                                                "playlistPanelRenderer": {
                                                    "contents": [
                                                        {
                                                            "playlistPanelVideoRenderer": {
                                                                "videoId": "next_vid_1",
                                                                "title": { "runs": [{ "text": "Radio Followup" }] },
                                                                "longBylineText": { "runs": [{ "text": "Artist B" }] },
                                                                "lengthText": { "runs": [{ "text": "2:58" }] }
                                                            }
                                                        },
                                                        {
                                                            "playlistPanelVideoWrapperRenderer": {
                                                                "primaryRenderer": {
                                                                    "playlistPanelVideoRenderer": {
                                                                        "videoId": "next_vid_2",
                                                                        "title": { "runs": [{ "text": "Wrapped Radio Song" }] },
                                                                        "longBylineText": { "runs": [{ "text": "Artist C" }] },
                                                                        "lengthText": { "runs": [{ "text": "3:12" }] }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    ]
                                                }
                                            }
                                        }
                                    }
                                }
                            },
                            {
                                "tabRenderer": {
                                    "title": "Lyrics",
                                    "endpoint": {
                                        "browseEndpoint": {
                                            "browseId": "MPLYt_abc123",
                                            "browseEndpointContextSupportedConfigs": {
                                                "browseEndpointContextMusicConfig": {
                                                    "pageType": "MUSIC_PAGE_TYPE_TRACK_LYRICS"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        ]
                    }
                }
            }
        }
    });

    let next = parse_watch_next(&fixture);
    assert_eq!(next.lyrics_browse_id.as_deref(), Some("MPLYt_abc123"));
    assert_eq!(next.tracks.len(), 2);
    assert_eq!(next.tracks[0].video_id, "next_vid_1");
    assert_eq!(next.tracks[0].duration_secs, Some(178));
    assert_eq!(next.tracks[1].video_id, "next_vid_2");
    assert_eq!(next.tracks[1].duration_secs, Some(192));
}

#[test]
fn upgrades_google_cdn_thumbnail_dimensions_without_touching_ytimg() {
    let lh3 = "https://lh3.googleusercontent.com/abc123=w120-h120-l90-rj";
    assert_eq!(
        upgrade_google_thumb_url(lh3, 320),
        "https://lh3.googleusercontent.com/abc123=w320-h320-l90-rj"
    );

    let ytimg = "https://i.ytimg.com/vi/abc123/hqdefault.jpg";
    assert_eq!(upgrade_google_thumb_url(ytimg, 320), ytimg);
}

#[test]
fn parses_innertube_plain_and_timed_lyrics_fixtures() {
    let plain_fixture = json!({
        "contents": {
            "sectionListRenderer": {
                "contents": [{
                    "musicDescriptionShelfRenderer": {
                        "description": {
                            "runs": [{ "text": "Line one\n\n  Line two  \nLine three" }]
                        }
                    }
                }]
            }
        }
    });
    assert_eq!(
        parse_lyrics_response(&plain_fixture),
        Some(InnertubeLyrics::Plain(vec![
            "Line one".to_string(),
            "Line two".to_string(),
            "Line three".to_string(),
        ]))
    );

    let timed_fixture = json!({
        "contents": {
            "elementRenderer": {
                "newElement": {
                    "type": {
                        "componentType": {
                            "model": {
                                "timedLyricsModel": {
                                    "lyricsData": {
                                        "timedLyricsData": [
                                            {
                                                "lyricLine": "Second line",
                                                "cueRange": { "startTimeMilliseconds": "15200" }
                                            },
                                            {
                                                "lyricLine": "First line",
                                                "cueRange": { "startTimeMilliseconds": "4100" }
                                            }
                                        ]
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    });
    assert_eq!(
        parse_lyrics_response(&timed_fixture),
        Some(InnertubeLyrics::Timed(vec![
            InnertubeTimedLyric {
                start_ms: 4100,
                text: "First line".to_string(),
            },
            InnertubeTimedLyric {
                start_ms: 15200,
                text: "Second line".to_string(),
            },
        ]))
    );

    assert_eq!(parse_lyrics_response(&json!({})), None);
}
