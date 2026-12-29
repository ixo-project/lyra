use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use reqwest::StatusCode;
use reqwest::header::{CONTENT_RANGE, HeaderName, HeaderValue, RANGE};
use ringbuf::traits::{Consumer, Producer};
use ringbuf::{HeapCons, HeapProd};
use symphonia::core::io::MediaSource;

/// 256 KB bounded streaming ring buffer (~16 s of 128 kbps AAC; well inside <= 2 MB budget
/// and above glibc's locked 128 KB M_MMAP_THRESHOLD so it munmaps cleanly on track switch).
pub const AUDIO_RING_CAPACITY: usize = 256 * 1024;
/// Small first window (64 KB) gets headers + initial audio frames immediately without waiting on a big range.
const FIRST_CHUNK_BYTES: u64 = 64 * 1024;
/// 192 KB steady-state Range windows keep progressive HTTP roundtrips fast while minimizing RAM.
const RANGE_CHUNK_BYTES: u64 = 192 * 1024;
/// Prebuffer 16 KB (MP4 ftyp + moov header) so symphonia probe starts with minimal latency.
const PREBUFFER_READY_BYTES: usize = 16 * 1024;
/// Skip forward up to 128 KB in-place without tearing down or reopening the HTTP Range stream.
const SMALL_FORWARD_SKIP_MAX: u64 = 128 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamFetchError {
    Http403,
    Network(String),
}

struct StreamState {
    ready: bool,
    eof: bool,
    aborted: bool,
    error: Option<StreamFetchError>,
    stream_pos: u64,
    total_len: Option<u64>,
    generation: u64,
    pending_seek: Option<(u64, u64)>, // (generation, byte_offset)
}

pub struct StreamShared {
    state: Mutex<StreamState>,
    /// Serializes `prod.push_slice` against `cons.clear` during a large seek generation bump,
    /// guaranteeing stale HTTP chunks can never enter the ring buffer after a seek clear.
    io_gen: Mutex<u64>,
    condvar: Condvar,
}

impl StreamShared {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(StreamState {
                ready: false,
                eof: false,
                aborted: false,
                error: None,
                stream_pos: 0,
                total_len: None,
                generation: 0,
                pending_seek: None,
            }),
            io_gen: Mutex::new(0),
            condvar: Condvar::new(),
        }
    }

    pub fn abort(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.aborted = true;
        self.condvar.notify_all();
    }

    pub fn is_aborted(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .aborted
    }

    pub fn take_error(&self) -> Option<StreamFetchError> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .error
            .clone()
    }

    /// Blocks the audio decode thread until HTTP headers and initial prebuffer bytes arrive,
    /// so `MediaSourceStream::new` observes `is_seekable() == true` and `byte_len()`.
    pub fn wait_ready(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while !st.ready && !st.aborted && !st.eof && st.error.is_none() {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (guard, _) = self
                .condvar
                .wait_timeout(st, rem.min(Duration::from_millis(40)))
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
        }
        (st.ready || st.eof) && st.error.is_none() && !st.aborted
    }
}

/// Summarizes non-sensitive stream URL fields (itag and IP family) for 403 diagnostics.
pub fn summarize_stream_url_for_log(url: &str) -> String {
    let query = url.split_once('?').map(|(_, q)| q).unwrap_or("");
    let mut itag = "unknown";
    let mut ip_family = "unknown";
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == "itag" {
                itag = v;
            } else if k == "ip" {
                ip_family = if v.contains(':') || v.contains("%3A") || v.contains("%3a") {
                    "ipv6"
                } else if v.contains('.') {
                    "ipv4"
                } else {
                    "other"
                };
            }
        }
    }
    format!("itag={itag} ip_family={ip_family}")
}

fn should_skip_forwarded_header(name: &str) -> bool {
    name.eq_ignore_ascii_case("range")
        || name.eq_ignore_ascii_case("accept-encoding")
        || name.eq_ignore_ascii_case("host")
        || name.eq_ignore_ascii_case("connection")
        || name.eq_ignore_ascii_case("content-length")
}
/// Parses `"bytes 0-524287/3412984"` -> `Some(3_412_984)`.
pub fn parse_content_range_total(header_val: &str) -> Option<u64> {
    let (_, total_part) = header_val.trim().rsplit_once('/')?;
    if total_part == "*" {
        return None;
    }
    total_part.trim().parse::<u64>().ok()
}

fn is_googlevideo_url(url: &str) -> bool {
    let host = url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(url)
        .split(['/', ':', '?'])
        .next()
        .unwrap_or("");
    host.ends_with(".googlevideo.com")
}

fn build_googlevideo_range_url(url: &str, start: u64, end: u64) -> String {
    let sep = if url.contains('?') { '&' } else { '?' };
    format!("{url}{sep}range={start}-{end}")
}

/// Streams HTTP audio chunks into the bounded <= 2 MB ring buffer using 64 KB initial +
/// 256 KB steady-state Range windows (`&range=` query param on googlevideo, HTTP `Range`
/// header elsewhere) with natural backpressure and generation-safe seek support.
pub async fn run_http_streamer(
    http: reqwest::Client,
    url: String,
    headers: Vec<(String, String)>,
    known_content_length: Option<u64>,
    mut prod: HeapProd<u8>,
    shared: Arc<StreamShared>,
) {
    let mut cursor: u64 = 0;
    let mut active_gen: u64 = 0;
    let mut known_total: Option<u64> = known_content_length.filter(|&n| n > 0);
    let mut initial_pushed: usize = 0;
    let mut signaled_ready = false;
    let use_query_range = is_googlevideo_url(&url);

    if let Some(total) = known_total {
        let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        st.total_len = Some(total);
    }

    'outer: loop {
        {
            let st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.aborted {
                return;
            }
        }

        if let Some(total) = known_total
            && cursor >= total
        {
            {
                let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.generation == active_gen {
                    st.eof = true;
                    st.ready = true;
                    shared.condvar.notify_all();
                }
            }
            loop {
                tokio::time::sleep(Duration::from_millis(25)).await;
                if let Some((new_gen, new_offset)) = check_seek_or_abort(&shared, active_gen) {
                    if new_gen == u64::MAX {
                        return;
                    }
                    active_gen = new_gen;
                    cursor = new_offset;
                    continue 'outer;
                }
            }
        }

        let chunk_bytes = if cursor == 0 {
            FIRST_CHUNK_BYTES
        } else {
            RANGE_CHUNK_BYTES
        };
        let range_end = match known_total {
            Some(total) => cursor
                .saturating_add(chunk_bytes - 1)
                .min(total.saturating_sub(1)),
            None => cursor.saturating_add(chunk_bytes - 1),
        };
        let expected_window_bytes = range_end.saturating_sub(cursor).saturating_add(1);

        let mut req = if use_query_range {
            http.get(build_googlevideo_range_url(&url, cursor, range_end))
        } else {
            http.get(&url)
                .header(RANGE, format!("bytes={cursor}-{range_end}"))
        };
        for (k, v) in &headers {
            if should_skip_forwarded_header(k) {
                continue;
            }
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                req = req.header(name, val);
            }
        }

        let mut resp = match req.send().await {
            Ok(r) => r,
            Err(err) => {
                let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                st.error = Some(StreamFetchError::Network(err.to_string()));
                shared.condvar.notify_all();
                return;
            }
        };

        let status = resp.status();
        if status == StatusCode::FORBIDDEN {
            eprintln!(
                "[lyra-stream] HTTP 403 at byte {cursor} ({})",
                summarize_stream_url_for_log(&url)
            );
            let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            st.error = Some(StreamFetchError::Http403);
            shared.condvar.notify_all();
            return;
        }

        if status == StatusCode::RANGE_NOT_SATISFIABLE {
            let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            st.eof = true;
            st.ready = true;
            shared.condvar.notify_all();
            return;
        }

        if !status.is_success() {
            let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            st.error = Some(StreamFetchError::Network(format!("HTTP {status}")));
            shared.condvar.notify_all();
            return;
        }

        let is_partial = status == StatusCode::PARTIAL_CONTENT;
        let range_total = resp
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range_total);

        if let Some(total) = range_total {
            known_total = Some(total);
        } else if !use_query_range
            && !is_partial
            && let Some(len) = resp.content_length()
        {
            known_total = Some(cursor.saturating_add(len));
        }

        {
            let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(total) = known_total {
                st.total_len = Some(total);
            }
        }

        let mut received_in_window: u64 = 0;
        loop {
            if let Some((new_gen, new_offset)) = check_seek_or_abort(&shared, active_gen) {
                if new_gen == u64::MAX {
                    return;
                }
                active_gen = new_gen;
                cursor = new_offset;
                continue 'outer;
            }

            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    received_in_window = received_in_window.saturating_add(chunk.len() as u64);
                    let mut idx = 0;
                    while idx < chunk.len() {
                        if let Some((new_gen, new_offset)) =
                            check_seek_or_abort(&shared, active_gen)
                        {
                            if new_gen == u64::MAX {
                                return;
                            }
                            active_gen = new_gen;
                            cursor = new_offset;
                            continue 'outer;
                        }

                        // Guard push with `io_gen` so stale chunks never land after a seek clear.
                        let written = {
                            let guard = shared.io_gen.lock().unwrap_or_else(|e| e.into_inner());
                            if *guard != active_gen {
                                drop(guard);
                                if let Some((new_gen, new_offset)) =
                                    check_seek_or_abort(&shared, active_gen)
                                {
                                    if new_gen == u64::MAX {
                                        return;
                                    }
                                    active_gen = new_gen;
                                    cursor = new_offset;
                                    continue 'outer;
                                }
                                0
                            } else {
                                prod.push_slice(&chunk[idx..])
                            }
                        };

                        if written > 0 {
                            idx += written;
                            if !signaled_ready {
                                initial_pushed = initial_pushed.saturating_add(written);
                                if initial_pushed >= PREBUFFER_READY_BYTES
                                    || known_total
                                        .is_some_and(|t| initial_pushed as u64 >= t)
                                {
                                    let mut st =
                                        shared.state.lock().unwrap_or_else(|e| e.into_inner());
                                    st.ready = true;
                                    signaled_ready = true;
                                }
                            }
                            shared.condvar.notify_all();
                        } else {
                            // 2 MB ring buffer full: backpressure pause
                            tokio::time::sleep(Duration::from_millis(12)).await;
                        }
                    }
                }
                Ok(None) => {
                    cursor = cursor.saturating_add(received_in_window);
                    if use_query_range {
                        if received_in_window == 0 || received_in_window < expected_window_bytes {
                            known_total = Some(cursor);
                        }
                    } else if !is_partial || received_in_window == 0 {
                        known_total = Some(cursor);
                    }
                    if !signaled_ready {
                        let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                        st.ready = true;
                        signaled_ready = true;
                        shared.condvar.notify_all();
                    }
                    continue 'outer;
                }
                Err(err) => {
                    let aborted = shared
                        .state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .aborted;
                    if aborted {
                        return;
                    }
                    // If the server closed an idle TCP connection after receiving bytes
                    // (e.g. during a long pause), resume transparently from the updated cursor.
                    if received_in_window > 0 {
                        cursor = cursor.saturating_add(received_in_window);
                        tokio::time::sleep(Duration::from_millis(120)).await;
                        continue 'outer;
                    }
                    let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                    if !st.aborted {
                        st.error = Some(StreamFetchError::Network(err.to_string()));
                    }
                    shared.condvar.notify_all();
                    return;
                }
            }
        }
    }
}

/// Returns `Some((u64::MAX, 0))` if aborted, `Some((seek_gen, offset))` if a new seek arrived, else `None`.
fn check_seek_or_abort(shared: &StreamShared, active_gen: u64) -> Option<(u64, u64)> {
    let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
    if st.aborted {
        return Some((u64::MAX, 0));
    }
    if let Some((seek_gen, target)) = st.pending_seek
        && seek_gen != active_gen
    {
        st.pending_seek = None;
        st.eof = false;
        return Some((seek_gen, target));
    }
    None
}

/// Blocking `MediaSource` consumer for `symphonia` reading from the bounded 2 MB `ringbuf`.
pub struct RingMediaSource {
    cons: Mutex<HeapCons<u8>>,
    shared: Arc<StreamShared>,
}

impl RingMediaSource {
    pub fn new(cons: HeapCons<u8>, shared: Arc<StreamShared>) -> Self {
        Self {
            cons: Mutex::new(cons),
            shared,
        }
    }
}

impl Read for RingMediaSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }

        loop {
            {
                let mut cons = self.cons.lock().unwrap_or_else(|e| e.into_inner());
                let n = cons.pop_slice(buf);
                if n > 0 {
                    let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.stream_pos = st.stream_pos.saturating_add(n as u64);
                    return Ok(n);
                }
            }

            let st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.aborted {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "stream aborted"));
            }
            if let Some(err) = &st.error {
                let msg = match err {
                    StreamFetchError::Http403 => "HTTP 403 Forbidden".to_string(),
                    StreamFetchError::Network(m) => m.clone(),
                };
                return Err(io::Error::other(msg));
            }
            if st.eof {
                return Ok(0);
            }
            let _ = self
                .shared
                .condvar
                .wait_timeout(st, Duration::from_millis(40));
        }
    }
}

impl Seek for RingMediaSource {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let (current_pos, target_u64) = {
            let st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(total) = st.total_len else {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "stream length unknown",
                ));
            };

            let target: i128 = match pos {
                SeekFrom::Start(n) => n as i128,
                SeekFrom::Current(d) => st.stream_pos as i128 + d as i128,
                SeekFrom::End(d) => total as i128 + d as i128,
            };
            if target < 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "negative seek position",
                ));
            }
            (st.stream_pos, (target as u64).min(total))
        };

        if target_u64 == current_pos {
            return Ok(target_u64);
        }

        // Small forward skips (e.g. IsoMp4Reader skipping metadata boxes during probing)
        // drain directly from the existing ring buffer with zero HTTP reconnects or races.
        if target_u64 > current_pos && (target_u64 - current_pos) <= SMALL_FORWARD_SKIP_MAX {
            let mut remaining = (target_u64 - current_pos) as usize;
            let mut scratch = [0u8; 4096];
            while remaining > 0 {
                let to_read = remaining.min(scratch.len());
                let n = self.read(&mut scratch[..to_read])?;
                if n == 0 {
                    break;
                }
                remaining -= n;
            }
            let pos_now = self
                .shared
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .stream_pos;
            return Ok(pos_now);
        }

        // Large jump or backward seek: bump `io_gen` atomically before clearing `cons`.
        let new_gen = {
            let mut g = self.shared.io_gen.lock().unwrap_or_else(|e| e.into_inner());
            *g = g.wrapping_add(1);
            let mut cons = self.cons.lock().unwrap_or_else(|e| e.into_inner());
            cons.clear();
            *g
        };

        let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        st.generation = new_gen;
        st.stream_pos = target_u64;
        st.eof = false;
        st.pending_seek = Some((new_gen, target_u64));
        self.shared.condvar.notify_all();
        Ok(target_u64)
    }
}

impl MediaSource for RingMediaSource {
    fn is_seekable(&self) -> bool {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .total_len
            .is_some()
    }

    fn byte_len(&self) -> Option<u64> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .total_len
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Seek, SeekFrom};
    use std::thread;

    use ringbuf::HeapRb;
    use ringbuf::traits::Split;

    use super::*;

    #[test]
    fn ring_buffer_capacity_is_at_most_2mb() {
        const {
            assert!(AUDIO_RING_CAPACITY <= 2 * 1024 * 1024);
            assert!(AUDIO_RING_CAPACITY >= 64 * 1024);
        }
    }

    #[test]
    fn parses_content_range_total_length() {
        assert_eq!(
            parse_content_range_total("bytes 0-524287/3412984"),
            Some(3_412_984)
        );
        assert_eq!(parse_content_range_total("bytes 0-100/*"), None);
        assert_eq!(parse_content_range_total("invalid"), None);
    }

    #[test]
    fn ring_media_source_reads_streamed_chunks_until_eof() {
        let rb = HeapRb::<u8>::new(4096);
        let (mut prod, cons) = rb.split();
        let shared = Arc::new(StreamShared::new());
        let shared_prod = Arc::clone(&shared);

        let expected: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
        let expected_clone = expected.clone();

        let writer = thread::spawn(move || {
            {
                let mut st = shared_prod.state.lock().unwrap();
                st.ready = true;
                shared_prod.condvar.notify_all();
            }
            let mut idx = 0;
            while idx < expected_clone.len() {
                let end = (idx + 512).min(expected_clone.len());
                let n = prod.push_slice(&expected_clone[idx..end]);
                if n > 0 {
                    idx += n;
                    shared_prod.condvar.notify_all();
                } else {
                    thread::sleep(Duration::from_millis(2));
                }
            }
            let mut st = shared_prod.state.lock().unwrap();
            st.eof = true;
            shared_prod.condvar.notify_all();
        });

        let mut source = RingMediaSource::new(cons, shared);
        let mut received = Vec::new();
        source.read_to_end(&mut received).expect("read to eof");
        writer.join().expect("writer join");
        assert_eq!(received, expected);
    }

    #[test]
    fn forward_small_seek_skips_in_place_without_clearing_stream() {
        let rb = HeapRb::<u8>::new(4096);
        let (mut prod, cons) = rb.split();
        let shared = Arc::new(StreamShared::new());
        let data: Vec<u8> = (0..1000u32).map(|i| (i % 256) as u8).collect();
        assert_eq!(prod.push_slice(&data), 1000);
        {
            let mut st = shared.state.lock().unwrap();
            st.total_len = Some(1000);
            st.ready = true;
            st.eof = true;
        }

        let mut source = RingMediaSource::new(cons, Arc::clone(&shared));
        let mut first = [0u8; 4];
        source.read_exact(&mut first).expect("read first 4");
        assert_eq!(first, [0, 1, 2, 3]);

        // Small forward skip of 100 bytes must drain in-place without triggering pending_seek
        let new_pos = source.seek(SeekFrom::Start(104)).expect("forward skip");
        assert_eq!(new_pos, 104);
        assert!(shared.state.lock().unwrap().pending_seek.is_none());

        let mut after = [0u8; 4];
        source.read_exact(&mut after).expect("read after skip");
        assert_eq!(after, [104, 105, 106, 107]);
    }

    #[test]
    fn summarizes_url_without_leaking_tokens_and_filters_headers() {
        let url = "https://rr1.googlevideo.com/videoplayback?expire=123&ip=2001%3Adb8%3A1&itag=140&sig=SECRET";
        let summary = summarize_stream_url_for_log(url);
        assert_eq!(summary, "itag=140 ip_family=ipv6");
        assert!(!summary.contains("SECRET"));

        assert!(should_skip_forwarded_header("Accept-Encoding"));
        assert!(should_skip_forwarded_header("Range"));
        assert!(!should_skip_forwarded_header("User-Agent"));

        assert!(is_googlevideo_url(url));
        assert!(!is_googlevideo_url("https://cdn.example.com/audio.mp3"));
        assert_eq!(
            build_googlevideo_range_url("https://rr1.googlevideo.com/videoplayback?itag=140", 0, 65535),
            "https://rr1.googlevideo.com/videoplayback?itag=140&range=0-65535"
        );
    }
}
