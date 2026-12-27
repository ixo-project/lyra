use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::broadcast;

use crate::audio::HlsSegment;

pub const DEFAULT_STREAM_TTL: Duration = Duration::from_secs(4 * 60 * 60);
/// Keep at most 24 resolved stream entries in RAM.
const MAX_CACHED_STREAMS: usize = 24;
/// Keep at most 2 pre-warmed HLS first segments in RAM (~160 KB total).
const MAX_WARM_FIRST_SEGMENTS: usize = 2;

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedStream {
    pub url: String,
    pub ext: Option<String>,
    pub headers: Vec<(String, String)>,
    pub mime_type: Option<String>,
    pub bitrate_kbps: Option<u32>,
    pub content_length: Option<u64>,
    pub duration_secs: Option<u32>,
    pub hls_segments: Option<Vec<HlsSegment>>,
    /// Pre-fetched bytes of HLS segment 0 (~80 KB) for instant click-to-sound playback.
    pub first_segment: Option<Arc<[u8]>>,
    pub expires_at: Instant,
}

impl ResolvedStream {
    pub fn is_valid_at(&self, now: Instant) -> bool {
        now < self.expires_at
    }
}

/// Guard that removes a `video_id` from `in_flight` even if the leader task is aborted or panics.
struct InFlightGuard<'a, E: Clone + Send + 'static> {
    in_flight: &'a Mutex<HashMap<String, broadcast::Sender<Result<ResolvedStream, E>>>>,
    video_id: String,
    armed: bool,
}

impl<E: Clone + Send + 'static> InFlightGuard<'_, E> {
    fn disarm(mut self) {
        self.armed = false;
    }
}

impl<E: Clone + Send + 'static> Drop for InFlightGuard<'_, E> {
    fn drop(&mut self) {
        if self.armed {
            let mut map = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
            map.remove(&self.video_id);
        }
    }
}

/// TTL cache with per-video_id single-flight deduplication so rapid double-clicks
/// never spawn duplicate yt-dlp processes.
pub struct StreamCache<E: Clone + Send + 'static> {
    entries: Mutex<HashMap<String, ResolvedStream>>,
    warm_first_segments: Mutex<VecDeque<String>>,
    in_flight: Mutex<HashMap<String, broadcast::Sender<Result<ResolvedStream, E>>>>,
}

impl<E: Clone + Send + 'static> Default for StreamCache<E> {
    fn default() -> Self {
        Self::new()
    }
}

impl<E: Clone + Send + 'static> StreamCache<E> {
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            warm_first_segments: Mutex::new(VecDeque::new()),
            in_flight: Mutex::new(HashMap::new()),
        }
    }

    pub fn get_valid(&self, video_id: &str, now: Instant) -> Option<ResolvedStream> {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(stream) = entries.get(video_id) {
            if stream.is_valid_at(now) {
                return Some(stream.clone());
            }
            entries.remove(video_id);
        }
        None
    }

    pub fn insert(&self, video_id: String, stream: ResolvedStream) {
        let has_seg = stream.first_segment.is_some();
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.insert(video_id.clone(), stream);
        if entries.len() > MAX_CACHED_STREAMS {
            let now = Instant::now();
            entries.retain(|_, v| v.is_valid_at(now));
            while entries.len() > MAX_CACHED_STREAMS {
                let oldest = entries
                    .iter()
                    .filter(|(k, _)| *k != &video_id)
                    .min_by_key(|(_, v)| v.expires_at)
                    .map(|(k, _)| k.clone());
                if let Some(evict) = oldest {
                    entries.remove(&evict);
                } else {
                    break;
                }
            }
        }
        if has_seg {
            self.track_warm_segment(&mut entries, video_id);
        }
    }

    /// Attaches pre-fetched segment-0 bytes to a cached stream while keeping at most
    /// `MAX_WARM_FIRST_SEGMENTS` segment buffers resident in RAM.
    pub fn attach_first_segment(&self, video_id: &str, bytes: Arc<[u8]>) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = entries.get_mut(video_id) {
            entry.first_segment = Some(bytes);
            self.track_warm_segment(&mut entries, video_id.to_string());
        }
    }

    fn track_warm_segment(
        &self,
        entries: &mut HashMap<String, ResolvedStream>,
        video_id: String,
    ) {
        let mut warm = self
            .warm_first_segments
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        warm.retain(|id| id != &video_id);
        warm.push_back(video_id);
        while warm.len() > MAX_WARM_FIRST_SEGMENTS {
            if let Some(evict_id) = warm.pop_front()
                && let Some(entry) = entries.get_mut(&evict_id)
            {
                entry.first_segment = None;
            }
        }
    }

    pub fn invalidate(&self, video_id: &str) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.remove(video_id);
        let mut warm = self
            .warm_first_segments
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        warm.retain(|id| id != video_id);
    }

    pub fn clear(&self) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.clear();
        let mut warm = self
            .warm_first_segments
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        warm.clear();
    }

    pub async fn resolve_single_flight<F, Fut>(
        &self,
        video_id: &str,
        fetch: F,
    ) -> Result<ResolvedStream, E>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<ResolvedStream, E>>,
    {
        if let Some(hit) = self.get_valid(video_id, Instant::now()) {
            return Ok(hit);
        }

        // Either subscribe to an existing in-flight resolution or become the leader
        // in a synchronous scope so the MutexGuard is never held across an .await.
        enum FlightRole<E> {
            Leader(broadcast::Sender<Result<ResolvedStream, E>>),
            Follower(broadcast::Receiver<Result<ResolvedStream, E>>),
        }

        let role = {
            let mut inflight = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(tx) = inflight.get(video_id) {
                FlightRole::Follower(tx.subscribe())
            } else {
                let (tx, _) = broadcast::channel(1);
                inflight.insert(video_id.to_string(), tx.clone());
                FlightRole::Leader(tx)
            }
        };

        let leader_tx = match role {
            FlightRole::Follower(mut rx) => {
                if let Ok(res) = rx.recv().await {
                    return res;
                }
                // Previous leader was aborted or dropped; re-check cache then run fetch.
                if let Some(hit) = self.get_valid(video_id, Instant::now()) {
                    return Ok(hit);
                }
                let res = fetch().await;
                if let Ok(stream) = &res {
                    self.insert(video_id.to_string(), stream.clone());
                }
                return res;
            }
            FlightRole::Leader(tx) => tx,
        };

        let guard = InFlightGuard {
            in_flight: &self.in_flight,
            video_id: video_id.to_string(),
            armed: true,
        };

        let result = fetch().await;
        if let Ok(stream) = &result {
            self.insert(video_id.to_string(), stream.clone());
        }

        {
            let mut inflight = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
            inflight.remove(video_id);
        }
        guard.disarm();

        let _ = leader_tx.send(result.clone());
        result
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use super::{DEFAULT_STREAM_TTL, ResolvedStream, StreamCache};

    fn test_rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("test runtime should build")
    }

    #[test]
    fn ttl_cache_returns_hit_before_expiry_and_misses_after_expiry() {
        let cache = StreamCache::<String>::new();
        let now = Instant::now();
        let stream = ResolvedStream {
            url: "https://audio.example/stream.m4a".to_string(),
            ext: Some("m4a".to_string()),
            headers: Vec::new(),
            mime_type: Some("audio/mp4".to_string()),
            bitrate_kbps: Some(128),
            content_length: None,
            duration_secs: None,
            hls_segments: None,
            first_segment: None,
            expires_at: now + DEFAULT_STREAM_TTL,
        };
        cache.insert("vid_1".to_string(), stream.clone());

        assert_eq!(cache.get_valid("vid_1", now + Duration::from_secs(60)), Some(stream));
        assert_eq!(
            cache.get_valid("vid_1", now + DEFAULT_STREAM_TTL + Duration::from_secs(1)),
            None
        );
    }

    #[test]
    fn invalidate_evicts_entry_for_403_retry() {
        let cache = StreamCache::<String>::new();
        let now = Instant::now();
        cache.insert(
            "vid_403".to_string(),
            ResolvedStream {
                url: "https://audio.example/expired".to_string(),
                ext: None,
                headers: Vec::new(),
                mime_type: None,
                bitrate_kbps: None,
                content_length: None,
                duration_secs: None,
                hls_segments: None,
                first_segment: None,
                expires_at: now + DEFAULT_STREAM_TTL,
            },
        );
        assert!(cache.get_valid("vid_403", now).is_some());

        cache.invalidate("vid_403");
        assert!(cache.get_valid("vid_403", now).is_none());
    }

    #[test]
    fn single_flight_deduplicates_concurrent_resolutions() {
        let rt = test_rt();
        rt.block_on(async {
            let cache = Arc::new(StreamCache::<String>::new());
            let invocations = Arc::new(AtomicUsize::new(0));

            let mut handles = Vec::new();
            for _ in 0..8 {
                let cache = Arc::clone(&cache);
                let invocations = Arc::clone(&invocations);
                handles.push(tokio::spawn(async move {
                    cache
                        .resolve_single_flight("vid_shared", || async move {
                            invocations.fetch_add(1, Ordering::SeqCst);
                            tokio::time::sleep(Duration::from_millis(40)).await;
                            Ok(ResolvedStream {
                                url: "https://audio.example/shared.m4a".to_string(),
                                ext: Some("m4a".to_string()),
                                headers: Vec::new(),
                                mime_type: Some("audio/mp4".to_string()),
                                bitrate_kbps: Some(128),
                                content_length: None,
                                duration_secs: None,
                                hls_segments: None,
                                first_segment: None,
                                expires_at: Instant::now() + DEFAULT_STREAM_TTL,
                            })
                        })
                        .await
                }));
            }

            for handle in handles {
                let stream = handle.await.expect("task join").expect("resolve ok");
                assert_eq!(stream.url, "https://audio.example/shared.m4a");
            }
            assert_eq!(invocations.load(Ordering::SeqCst), 1);
        });
    }

    #[test]
    fn aborted_leader_cleans_up_in_flight_so_next_caller_never_deadlocks() {
        let rt = test_rt();
        rt.block_on(async {
            let cache = Arc::new(StreamCache::<String>::new());
            let cache_aborted = Arc::clone(&cache);
            let handle = tokio::spawn(async move {
                let _ = cache_aborted
                    .resolve_single_flight("vid_abort", || async {
                        tokio::time::sleep(Duration::from_secs(60)).await;
                        Err("never".to_string())
                    })
                    .await;
            });

            tokio::time::sleep(Duration::from_millis(20)).await;
            handle.abort();
            let _ = handle.await;

            let res = tokio::time::timeout(
                Duration::from_secs(1),
                cache.resolve_single_flight("vid_abort", || async {
                    Ok(ResolvedStream {
                        url: "https://audio.example/recovered.m4a".to_string(),
                        ext: Some("m4a".to_string()),
                        headers: Vec::new(),
                        mime_type: None,
                        bitrate_kbps: None,
                        content_length: None,
                        duration_secs: None,
                        hls_segments: None,
                        first_segment: None,
                        expires_at: Instant::now() + DEFAULT_STREAM_TTL,
                    })
                }),
            )
            .await
            .expect("must not deadlock after leader abort")
            .expect("resolve should succeed");

            assert_eq!(res.url, "https://audio.example/recovered.m4a");
        });
    }

    #[test]
    fn warm_first_segment_cache_caps_resident_buffers_to_two() {
        let cache = StreamCache::<String>::new();
        let now = Instant::now();
        for i in 0..3 {
            cache.insert(
                format!("vid_{i}"),
                ResolvedStream {
                    url: format!("https://audio.example/{i}.m3u8"),
                    ext: Some("aac".to_string()),
                    headers: Vec::new(),
                    mime_type: Some("audio/aac".to_string()),
                    bitrate_kbps: Some(128),
                    content_length: None,
                    duration_secs: Some(180),
                    hls_segments: None,
                    first_segment: None,
                    expires_at: now + DEFAULT_STREAM_TTL,
                },
            );
            cache.attach_first_segment(&format!("vid_{i}"), Arc::from(vec![i as u8; 64]));
        }

        // Oldest segment buffer is trimmed while its resolved URL stays cached
        let v0 = cache.get_valid("vid_0", now).expect("vid_0 still cached");
        assert!(v0.first_segment.is_none());
        assert!(cache.get_valid("vid_1", now).unwrap().first_segment.is_some());
        assert!(cache.get_valid("vid_2", now).unwrap().first_segment.is_some());
    }
}
