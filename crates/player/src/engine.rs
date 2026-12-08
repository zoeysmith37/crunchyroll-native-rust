//! Playback of one stream: segments are fetched ahead on the async runtime and turned into what the pipeline takes
//! (demuxed, rewritten, through the CDM), then fed in presentation order from a thread of its own, which also
//! answers the controls and follows the pipeline's events.

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::cdm::{Encrypted, PipelineDrm, Scheme, Widevine};
use crate::mp4::{self, Codec, Sample, Track};
use crate::starfish::{EVENT_POSITION, Fed, Pipeline};
use crate::{State, Status, Subsample, es};

/// Pipeline event types (webOS 5 on).
const EVENT_ERROR: i32 = 18;
const EVENT_END_OF_STREAM: i32 = 28;
/// Pipelines loaded and not yet unloaded. The TV has one video decoder: a new pipeline waits (a while) for the last
/// one to let it go, or its load fails with "Resource Allocation Error" (601).
static LOADED: (Mutex<u32>, Condvar) = (Mutex::new(0), Condvar::new());
/// How long a new pipeline waits for the last one to be unloaded.
const UNLOAD_WAIT: Duration = Duration::from_secs(5);
/// How far the picture may move on after a pause before it's taken for still playing.
const PAUSE_SLIP: i64 = 1_500_000_000;

/// Waits until no other pipeline is loaded (or `UNLOAD_WAIT` has passed), then counts this one in.
fn take_decoder() {
    let (count, unloaded) = &LOADED;
    let started = Instant::now();
    let mut loaded = count.lock().unwrap();
    while *loaded > 0 && started.elapsed() < UNLOAD_WAIT {
        loaded = unloaded.wait_timeout(loaded, UNLOAD_WAIT - started.elapsed()).unwrap().0;
    }
    if *loaded > 0 {
        eprintln!("player: {} pipeline(s) still loaded after {UNLOAD_WAIT:?}; loading anyway", *loaded);
    } else if started.elapsed() > Duration::from_millis(5) {
        eprintln!("player: waited {:?} for the last pipeline to be unloaded", started.elapsed());
    }
    *loaded += 1;
}

fn give_decoder_back() {
    let (count, unloaded) = &LOADED;
    let mut loaded = count.lock().unwrap();
    *loaded = loaded.saturating_sub(1);
    unloaded.notify_all();
}

/// Segments prepared ahead of the one being fed.
const AHEAD: usize = 2;
/// Video fed before playing starts (unless the pipeline is full first).
const PREROLL: Duration = Duration::from_secs(2);
/// How far past the position the pipeline is fed (it takes far more, and then plays out a minute before asking again).
const FEED_AHEAD: Duration = Duration::from_secs(20);

/// One media segment: a byte range of a file (or the whole file).
#[derive(Clone, Debug)]
pub struct Segment {
    pub url: String,
    pub range: Option<(u64, u64)>,
    pub duration: Duration,
}

/// A track and its segments, the init segment already parsed into `track`.
pub struct Rendition {
    pub track: Track,
    pub segments: Vec<Segment>,
    /// bits a second, as the manifest gives it
    pub bandwidth: u64,
}

pub struct Media {
    /// the video qualities to choose between, lowest bandwidth first: one for a fixed quality, several for
    /// automatic. Their segments line up (same count, same lengths), so any segment can come from any of them.
    pub videos: Vec<Rendition>,
    pub audio: Rendition,
}

impl Media {
    /// The rendition times go by (any: they line up).
    fn timeline(&self) -> &Rendition {
        &self.videos[0]
    }

    pub fn duration(&self) -> Duration {
        self.timeline().segments.iter().map(|segment| segment.duration).sum()
    }

    /// The largest picture of the renditions (what the pipeline is told to expect).
    fn largest(&self) -> (u16, u16) {
        let width = self.videos.iter().map(|video| video.track.width).max().unwrap_or(1920);
        let height = self.videos.iter().map(|video| video.track.height).max().unwrap_or(1080);
        (width, height)
    }

    /// The segment holding `time`, and where it starts.
    fn segment_at(&self, time: Duration) -> (usize, Duration) {
        let mut start = Duration::ZERO;
        for (index, segment) in self.timeline().segments.iter().enumerate() {
            if time < start + segment.duration {
                return (index, start);
            }
            start += segment.duration;
        }
        (self.timeline().segments.len().saturating_sub(1), start)
    }
}

/// Whether `other`'s segments line up with `reference`'s (as many, each as long, within a frame or two), so any
/// segment can come from either.
pub fn aligned(reference: &[Segment], other: &[Segment]) -> bool {
    reference.len() == other.len()
        && reference.iter().zip(other).all(|(a, b)| a.duration.abs_diff(b.duration) <= Duration::from_millis(80))
}

/// The share of the measured throughput a rendition may use (the rest is headroom for the network's ups and downs).
const ABR_SAFETY: f64 = 0.7;
/// Segments in a row that have to allow the next quality up before it's taken (going down is at once).
const ABR_UPS: u32 = 2;
/// Without a measurement yet: the best rendition up to this (about 720p).
const ABR_FIRST_BPS: u64 = 2_500_000;
/// Downloads this short say little about the network (a cache hit, a tiny segment).
const ABR_MIN_SAMPLE: Duration = Duration::from_millis(30);

/// The throughput measured last, kept for the next video so it starts at a quality that fits.
static LAST_ESTIMATE: Mutex<Option<f64>> = Mutex::new(None);

/// Automatic quality: which rendition the next segment comes from, by the throughput the last ones came at.
#[derive(Debug, Clone)]
pub struct Abr {
    /// the renditions' bandwidths, lowest first
    bandwidths: Vec<u64>,
    current: usize,
    /// bits a second
    estimate: Option<f64>,
    ups: u32,
}

impl Abr {
    pub fn new(bandwidths: Vec<u64>, estimate: Option<f64>) -> Abr {
        let mut abr = Abr { bandwidths, current: 0, estimate, ups: 0 };
        abr.current = match estimate {
            Some(_) => abr.fitting(),
            None => abr.bandwidths.iter().rposition(|bandwidth| *bandwidth <= ABR_FIRST_BPS).unwrap_or(0),
        };
        abr
    }

    /// The rendition the next segment comes from.
    pub fn current(&self) -> usize {
        self.current
    }

    /// The best rendition the estimate allows.
    fn fitting(&self) -> usize {
        let budget = self.estimate.unwrap_or(0.0) * ABR_SAFETY;
        self.bandwidths.iter().rposition(|bandwidth| *bandwidth as f64 <= budget).unwrap_or(0)
    }

    /// A segment of `bytes` came in `took`: the estimate follows (down fast, up slowly), and so does the quality
    /// (down at once to what fits, up one step once it has fitted `ABR_UPS` segments in a row). Whether it changed.
    pub fn record(&mut self, bytes: usize, took: Duration) -> bool {
        if took < ABR_MIN_SAMPLE || bytes == 0 || self.bandwidths.len() < 2 {
            return false;
        }
        let sample = bytes as f64 * 8.0 / took.as_secs_f64();
        let estimate = match self.estimate {
            None => sample,
            // slower: believed at once (a top-quality segment at a third of its bitrate drains the buffer fast)
            Some(estimate) if sample < estimate => sample,
            Some(estimate) => 0.8 * estimate + 0.2 * sample,
        };
        self.estimate = Some(estimate);
        let target = self.fitting();
        let before = self.current;
        if target < self.current {
            self.current = target;
            self.ups = 0;
        } else if target > self.current {
            self.ups += 1;
            if self.ups >= ABR_UPS {
                self.current += 1;
                self.ups = 0;
            }
        } else {
            self.ups = 0;
        }
        self.current != before
    }

    pub fn estimate(&self) -> Option<f64> {
        self.estimate
    }
}

enum Control {
    Pause,
    Resume,
    Seek(Duration),
    Stop,
}

/// What `Player::start` needs besides the media.
pub struct Setup {
    pub app_id: String,
    /// the exported video window the picture goes to
    pub window_id: String,
    pub from: Duration,
}

/// A playing stream; dropping it stops playback.
pub struct Player {
    control: Sender<Control>,
    status: Arc<Mutex<Status>>,
}

impl Player {
    pub fn start(media: Media, cdm: Widevine, setup: Setup, runtime: tokio::runtime::Handle) -> Result<Player> {
        let media = Arc::new(media);
        let duration = media.duration();
        let from = setup.from.min(duration.saturating_sub(Duration::from_secs(5)));
        let status = Arc::new(Mutex::new(Status { state: State::Loading, position: from, duration }));
        take_decoder();
        let loading = Instant::now();
        let drm = Widevine::pipeline_drm();
        let payload = load_payload(media.largest(), &setup, from, &drm);
        crate::debug_log!("player: load payload {payload}");
        if drm != PipelineDrm::default() {
            eprintln!("player: secure video path {drm:?}");
        }
        let loaded = Pipeline::new().and_then(|mut pipeline| Ok((pipeline.load(&payload)?, pipeline)));
        let (events, pipeline) = match loaded {
            Ok(loaded) => loaded,
            Err(error) => {
                give_decoder_back();
                return Err(error);
            }
        };
        crate::debug_log!("player: pipeline loaded in {:?}, from {from:?} of {duration:?}", loading.elapsed());
        let (control, controls) = channel();
        let bandwidths = media.videos.iter().map(|video| video.bandwidth).collect();
        let abr = Abr::new(bandwidths, *LAST_ESTIMATE.lock().unwrap());
        if media.videos.len() > 1 {
            let heights: Vec<u16> = media.videos.iter().map(|video| video.track.height).collect();
            eprintln!("player: automatic quality over {heights:?}, starting at {}p", heights[abr.current()]);
        }
        let fetcher = Fetcher {
            media,
            cdm: Arc::new(Mutex::new(cdm)),
            http: reqwest::Client::new(),
            runtime,
            abr: Arc::new(Mutex::new(abr)),
        };
        let thread_status = status.clone();
        std::thread::Builder::new().name("player".into()).spawn(move || {
            let mut feeder = Feeder::new(pipeline, events, fetcher, thread_status);
            feeder.run(from, controls);
            give_decoder_back();
        })?;
        Ok(Player { control, status })
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    pub fn pause(&self) {
        let _ = self.control.send(Control::Pause);
    }

    pub fn resume(&self) {
        let _ = self.control.send(Control::Resume);
    }

    pub fn seek(&self, to: Duration) {
        let _ = self.control.send(Control::Seek(to));
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.control.send(Control::Stop);
    }
}

/// The TV's Chromium sends this for Crunchyroll (captured with ls-monitor on webOS 6), the video window and start
/// included. With the newer Widevine library the secure video path is named too (`svpVersion`, `drm.type`), as
/// Kodi's webOS pipeline does for Widevine.
fn load_payload((width, height): (u16, u16), setup: &Setup, from: Duration, drm: &PipelineDrm) -> String {
    let mut payload = serde_json::json!({"args": [{
        "mediaTransportType": "BUFFERSTREAM",
        "option": {
            "adaptiveStreaming": {"maxFrameRate": 60, "maxHeight": height.max(1080), "maxWidth": width.max(1920)},
            "appId": setup.app_id,
            "externalStreamingInfo": {
                "contents": {
                    "codec": {"audio": "AAC", "video": "H264"},
                    "esInfo": {"ptsToDecode": from.as_nanos() as u64, "seperatedPTS": true},
                    "format": "RAW",
                    "provider": "Chrome"
                },
                "streamQualityInfo": true
            },
            "queryPosition": true,
            "windowId": setup.window_id
        }
    }]});
    let option = &mut payload["args"][0]["option"];
    if let Some(version) = drm.svp_version {
        option["externalStreamingInfo"]["svpVersion"] = version.into();
    }
    if let Some(kind) = &drm.drm_type {
        option["drm"] = serde_json::json!({"type": kind});
    }
    payload.to_string()
}

/// One access unit ready to feed.
struct Unit {
    data: Vec<u8>,
    pts: u64,
    video: bool,
}

/// The units of one video segment and the audio segment of the same index.
struct Chunk {
    video: Vec<Unit>,
    audio: Vec<Unit>,
}

#[derive(Clone)]
struct Fetcher {
    media: Arc<Media>,
    cdm: Arc<Mutex<Widevine>>,
    http: reqwest::Client,
    runtime: tokio::runtime::Handle,
    /// which video rendition each segment comes from
    abr: Arc<Mutex<Abr>>,
}

impl Fetcher {
    /// Prepares segments from `index` on, a few ahead; `None` arrives… never: the channel closes at the end.
    fn start(&self, index: usize) -> (mpsc::Receiver<Result<Chunk>>, JoinHandle<()>) {
        let (sender, receiver) = mpsc::channel(AHEAD);
        let fetcher = self.clone();
        let task = self.runtime.spawn(async move {
            let count = fetcher.media.timeline().segments.len().max(fetcher.media.audio.segments.len());
            for index in index..count {
                let chunk = fetcher.chunk(index).await;
                let failed = chunk.is_err();
                if sender.send(chunk).await.is_err() || failed {
                    return;
                }
            }
        });
        (receiver, task)
    }

    async fn chunk(&self, index: usize) -> Result<Chunk> {
        let rendition = self.abr.lock().unwrap().current();
        let video = self.media.videos[rendition].segments.get(index);
        let audio = self.media.audio.segments.get(index);
        let timed = async {
            let started = Instant::now();
            let bytes = self.fetch(video).await?;
            anyhow::Ok((bytes, started.elapsed()))
        };
        let (video, audio) = tokio::join!(timed, self.fetch(audio));
        let ((video, took), audio) = (video?, audio?);
        {
            let mut abr = self.abr.lock().unwrap();
            if abr.record(video.len(), took) {
                let height = self.media.videos[abr.current()].track.height;
                eprintln!(
                    "player: quality {}p → {height}p ({:.1} Mbit/s)",
                    self.media.videos[rendition].track.height,
                    abr.estimate().unwrap_or(0.0) / 1e6
                );
            }
            *LAST_ESTIMATE.lock().unwrap() = abr.estimate();
        }
        let fetcher = self.clone();
        tokio::task::spawn_blocking(move || {
            let cdm = fetcher.cdm.lock().unwrap();
            Ok(Chunk {
                // the segment's own rendition: its keyframes carry its parameter sets, so the decoder follows a switch
                video: units(&cdm, &video, &fetcher.media.videos[rendition].track)?,
                audio: units(&cdm, &audio, &fetcher.media.audio.track)?,
            })
        })
        .await?
    }

    async fn fetch(&self, segment: Option<&Segment>) -> Result<Vec<u8>> {
        let Some(segment) = segment else { return Ok(Vec::new()) };
        let mut last = None;
        for attempt in 0..3 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(500 * attempt)).await;
            }
            let mut request = self.http.get(&segment.url);
            if let Some((start, end)) = segment.range {
                request = request.header("Range", format!("bytes={start}-{end}"));
            }
            match request.send().await.and_then(|response| response.error_for_status()) {
                Ok(response) => match response.bytes().await {
                    Ok(bytes) => return Ok(bytes.to_vec()),
                    Err(error) => last = Some(error),
                },
                Err(error) => last = Some(error),
            }
        }
        Err(last.map(anyhow::Error::from).unwrap_or_else(|| anyhow::anyhow!("fetch failed"))).context("fetching a segment")
    }
}

/// A segment's samples as the pipeline takes them.
fn units(cdm: &Widevine, segment: &[u8], track: &Track) -> Result<Vec<Unit>> {
    if segment.is_empty() {
        return Ok(Vec::new());
    }
    let video = track.kind == mp4::Kind::Video;
    let mut units = Vec::new();
    for sample in mp4::parse_fragments(segment, track)? {
        let mut subsamples = sample.subsamples.clone();
        let data = match &track.codec {
            Codec::Avc { nal_length, sps, pps } => {
                let prefix = if sample.keyframe { es::parameter_sets(sps, pps) } else { Vec::new() };
                es::annex_b(sample.data(segment), *nal_length, &prefix, &mut subsamples)?
            }
            Codec::Aac(config) => es::adts(sample.data(segment), *config, !sample.iv.is_empty(), &mut subsamples),
            Codec::Unknown(kind) => bail!("unsupported codec {}", String::from_utf8_lossy(kind)),
        };
        let data = if sample.iv.is_empty() { data } else { cdm.decrypt(&encrypted(&data, &subsamples, &sample, track))? };
        units.push(Unit { data, pts: sample.pts_ns(track.timescale), video });
    }
    Ok(units)
}

fn encrypted<'a>(data: &'a [u8], subsamples: &'a [Subsample], sample: &'a Sample, track: &'a Track) -> Encrypted<'a> {
    let protection = track.protection.as_ref();
    Encrypted {
        data,
        scheme: if protection.is_some_and(|p| &p.scheme == b"cbcs") { Scheme::Cbcs } else { Scheme::Cenc },
        key_id: protection.map_or(&[][..], |p| &p.key_id[..]),
        iv: &sample.iv,
        subsamples,
        pattern: protection.map_or((0, 0), |p| (p.crypt_blocks as u32, p.skip_blocks as u32)),
        timestamp_us: (sample.pts_ns(track.timescale) / 1000) as i64,
        video: track.kind == mp4::Kind::Video,
    }
}

struct Feeder {
    pipeline: Pipeline,
    events: Receiver<crate::starfish::Event>,
    fetcher: Fetcher,
    status: Arc<Mutex<Status>>,
    chunks: Option<mpsc::Receiver<Result<Chunk>>>,
    task: Option<JoinHandle<()>>,
    video: VecDeque<Unit>,
    audio: VecDeque<Unit>,
    /// play once the preroll is fed (false while paused by the user)
    play_when_ready: bool,
    started: bool,
    /// first video pts fed since the start or the last seek
    first_video: Option<u64>,
    end_sent: bool,
    /// units fed (video, audio), for the log
    fed: (u64, u64),
    /// the position last read, when it last changed, when it was read
    position: i64,
    moved_at: Instant,
    polled_at: Instant,
    position_logged: Instant,
    /// playing was asked for before the load completed
    play_pending: bool,
    /// where the picture was when the user paused, and how often the pause was asked again since
    paused_at: Option<i64>,
    pause_retries: u8,
    state_logged: Instant,
}

impl Feeder {
    fn new(pipeline: Pipeline, events: Receiver<crate::starfish::Event>, fetcher: Fetcher, status: Arc<Mutex<Status>>) -> Feeder {
        Feeder {
            pipeline,
            events,
            fetcher,
            status,
            chunks: None,
            task: None,
            video: VecDeque::new(),
            audio: VecDeque::new(),
            play_when_ready: true,
            started: false,
            first_video: None,
            end_sent: false,
            fed: (0, 0),
            position: -1,
            moved_at: Instant::now(),
            polled_at: Instant::now(),
            position_logged: Instant::now(),
            play_pending: false,
            paused_at: None,
            pause_retries: 0,
            state_logged: Instant::now(),
        }
    }

    fn run(&mut self, from: Duration, controls: Receiver<Control>) {
        eprintln!("player: from {from:?}");
        self.fetch_from(from);
        loop {
            match controls.try_recv() {
                Ok(Control::Stop) | Err(TryRecvError::Disconnected) => {
                    crate::debug_log!("player: stop");
                    break;
                }
                Ok(Control::Pause) => {
                    self.play_when_ready = false;
                    let paused = self.started && self.pipeline.pause();
                    self.paused_at = Some(self.pipeline.position());
                    self.pause_retries = 0;
                    crate::debug_log!("player: pause (started {}, pipeline {paused}) at {:?}", self.started, self.paused_at);
                    self.set_state(State::Paused);
                }
                Ok(Control::Resume) => {
                    crate::debug_log!("player: resume (started {})", self.started);
                    self.play_when_ready = true;
                    self.paused_at = None;
                    if self.started {
                        self.play_now();
                    } else {
                        self.set_state(State::Loading);
                    }
                }
                Ok(Control::Seek(to)) => {
                    crate::debug_log!("player: seek to {to:?}");
                    self.seek(to);
                }
                Err(TryRecvError::Empty) => {}
            }
            if !self.pipeline_events() {
                break;
            }
            match self.feed_one() {
                Ok(true) => {}
                Ok(false) => std::thread::sleep(Duration::from_millis(15)),
                Err(error) => {
                    eprintln!("player: {error:#}");
                    self.set_state(State::Failed(format!("{error:#}")));
                    break;
                }
            }
            self.poll_position();
            // playing, yet the position stood still this long: the pipeline is stuck
            if self.started && self.play_when_ready && !self.end_sent && self.moved_at.elapsed() > Duration::from_secs(20) {
                self.set_state(State::Failed("the video stopped".into()));
                break;
            }
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
        let unloading = Instant::now();
        self.pipeline.unload();
        crate::debug_log!("player: unloaded in {:?} (fed {:?})", unloading.elapsed(), self.fed);
    }

    fn fetch_from(&mut self, time: Duration) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        let (index, _) = self.fetcher.media.segment_at(time);
        let (chunks, task) = self.fetcher.start(index);
        self.chunks = Some(chunks);
        self.task = Some(task);
    }

    fn seek(&mut self, to: Duration) {
        let duration = self.status.lock().unwrap().duration;
        let to = to.min(duration.saturating_sub(Duration::from_secs(3)));
        self.video.clear();
        self.audio.clear();
        self.end_sent = false;
        self.started = false;
        self.first_video = None;
        self.position = -1;
        if self.paused_at.is_some() {
            self.paused_at = Some(to.as_nanos() as i64);
        }
        self.pipeline.seek(to.as_millis() as u64);
        self.fetch_from(to);
        let mut status = self.status.lock().unwrap();
        status.position = to;
        if status.state != State::Paused {
            status.state = State::Loading;
        }
    }

    /// Reads the position a few times a second (once playing).
    fn poll_position(&mut self) {
        if self.polled_at.elapsed() < Duration::from_millis(250) {
            return;
        }
        self.polled_at = Instant::now();
        if self.play_pending && self.play_when_ready {
            self.play_now();
        }
        let position = self.pipeline.position();
        if position != self.position {
            self.position = position;
            self.moved_at = Instant::now();
        }
        if !self.started || self.status.lock().unwrap().state == State::Paused {
            self.moved_at = Instant::now();
        }
        if self.position_logged.elapsed() > Duration::from_secs(60) {
            self.position_logged = Instant::now();
            eprintln!("player: position {position}, fed {:?}", self.fed);
        }
        if self.started && position >= 0 {
            self.status.lock().unwrap().position = Duration::from_nanos(position as u64);
        }
        // paused, yet the picture moves on: the pause didn't take. Ask again, then believe the picture, so the
        // controls don't stay up over a video that plays
        if let Some(at) = self.paused_at
            && position > at.max(0) + PAUSE_SLIP
            && self.status.lock().unwrap().state == State::Paused
        {
            if self.pause_retries < 2 {
                self.pause_retries += 1;
                let paused = self.pipeline.pause();
                eprintln!("player: still playing after a pause ({position} from {at}); asked again: {paused}");
                self.paused_at = Some(position);
            } else {
                eprintln!("player: the pipeline won't pause, so it's playing");
                self.paused_at = None;
                self.play_when_ready = true;
                self.set_state(State::Playing);
            }
        }
        if crate::debug() && self.state_logged.elapsed() > Duration::from_secs(5) {
            self.state_logged = Instant::now();
            let state = self.status.lock().unwrap().state.clone();
            crate::debug_log!(
                "player: {state:?} at {position}, started {}, fed {:?}, queued {}/{}",
                self.started,
                self.fed,
                self.video.len(),
                self.audio.len()
            );
        }
    }

    /// Follows the pipeline; `false` when it failed.
    fn pipeline_events(&mut self) -> bool {
        while let Ok(event) = self.events.try_recv() {
            match event.kind {
                EVENT_POSITION => {
                    if self.started && event.number >= 0 {
                        self.position = event.number;
                        self.moved_at = Instant::now();
                        self.status.lock().unwrap().position = Duration::from_nanos(event.number as u64);
                    }
                }
                EVENT_END_OF_STREAM => self.set_state(State::Ended),
                EVENT_ERROR => {
                    eprintln!("player: pipeline error {} {}", event.number, event.text);
                    self.set_state(State::Failed(format!("{} ({})", event.text, event.number)));
                    return false;
                }
                kind => eprintln!("player: event {kind} {} {}", event.number, event.text),
            }
        }
        true
    }

    /// Feeds the next unit; `false` when there was nothing to do (or the pipeline is full).
    fn feed_one(&mut self) -> Result<bool> {
        self.receive()?;
        let more_coming = self.chunks.is_some();
        let take_video = match (self.video.front(), self.audio.front()) {
            (Some(video), Some(audio)) => video.pts <= audio.pts,
            // one queue ran dry while more is coming: wait for it instead of running ahead with the other
            (Some(_), None) | (None, Some(_)) if more_coming => return Ok(false),
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => {
                if !more_coming && !self.end_sent {
                    self.pipeline.end_of_stream();
                    self.end_sent = true;
                    self.start_playing();
                }
                return Ok(false);
            }
        };
        let queue = if take_video { &mut self.video } else { &mut self.audio };
        let unit = queue.front().unwrap();
        if self.started && self.position > 0 && unit.pts > self.position as u64 + FEED_AHEAD.as_nanos() as u64 {
            return Ok(false);
        }
        match self.pipeline.feed(&unit.data, unit.pts, unit.video) {
            Fed::Ok => {
                if unit.video { self.fed.0 += 1 } else { self.fed.1 += 1 }
                if unit.video && self.first_video.is_none() {
                    self.first_video = Some(unit.pts);
                }
                let pts = unit.pts;
                let video = unit.video;
                queue.pop_front();
                if !self.started
                    && video
                    && self.first_video.is_some_and(|first| pts.saturating_sub(first) >= PREROLL.as_nanos() as u64)
                {
                    self.start_playing();
                }
                Ok(true)
            }
            Fed::Full => {
                self.start_playing();
                Ok(false)
            }
            Fed::Other(reply) => bail!("the pipeline refused data: {reply}"),
        }
    }

    /// Moves a prepared chunk into the queues when they run low.
    fn receive(&mut self) -> Result<()> {
        if self.video.len() > 10 && self.audio.len() > 10 {
            return Ok(());
        }
        let Some(chunks) = self.chunks.as_mut() else { return Ok(()) };
        match chunks.try_recv() {
            Ok(chunk) => {
                let chunk = chunk?;
                self.video.extend(chunk.video);
                self.audio.extend(chunk.audio);
            }
            Err(mpsc::error::TryRecvError::Empty) => {}
            Err(mpsc::error::TryRecvError::Disconnected) => self.chunks = None,
        }
        Ok(())
    }

    fn start_playing(&mut self) {
        if self.started {
            return;
        }
        self.started = true;
        eprintln!(
            "player: starting after {} video / {} audio units, first video at {:?}",
            self.fed.0,
            self.fed.1,
            self.first_video.map(Duration::from_nanos)
        );
        if self.play_when_ready {
            self.play_now();
        }
    }

    /// `Play` once loading completed; until then it's asked again on every poll.
    fn play_now(&mut self) {
        self.play_pending = !self.pipeline.load_completed();
        if !self.play_pending {
            let played = self.pipeline.play();
            eprintln!("player: play {played}");
        }
        self.set_state(State::Playing);
    }

    fn set_state(&self, state: State) {
        self.status.lock().unwrap().state = state;
    }
}

#[cfg(test)]
mod abr_tests {
    use super::*;

    /// 240p … 1080p, Crunchyroll's usual ladder
    fn ladder() -> Vec<u64> {
        vec![400_000, 800_000, 1_500_000, 2_500_000, 4_000_000, 7_000_000]
    }

    /// a segment downloaded at `mbps`
    fn at(abr: &mut Abr, mbps: f64) -> bool {
        // 4 s of the rendition playing, as bytes, took this long at `mbps`
        let bytes = 2_000_000usize;
        abr.record(bytes, Duration::from_secs_f64(bytes as f64 * 8.0 / (mbps * 1e6)))
    }

    #[test]
    fn it_starts_around_720p_and_climbs_a_step_at_a_time() {
        let mut abr = Abr::new(ladder(), None);
        assert_eq!(abr.current(), 3, "about 720p before anything's measured");
        at(&mut abr, 50.0);
        assert_eq!(abr.current(), 3, "one good segment isn't enough to go up");
        at(&mut abr, 50.0);
        assert_eq!(abr.current(), 4, "two in a row: one step");
        at(&mut abr, 50.0);
        at(&mut abr, 50.0);
        assert_eq!(abr.current(), 5);
        at(&mut abr, 50.0);
        assert_eq!(abr.current(), 5, "the top stays the top");
    }

    #[test]
    fn it_drops_at_once_when_the_network_does() {
        let mut abr = Abr::new(ladder(), Some(50e6));
        assert_eq!(abr.current(), 5, "a fast network measured before: straight to the top");
        // the connection falls to 2 Mbit/s: down with the very next segment
        assert!(at(&mut abr, 2.0));
        assert!(abr.current() <= 1, "at {}", abr.current());
        assert!(abr.bandwidths[abr.current()] as f64 <= abr.estimate().unwrap() * ABR_SAFETY);
    }

    #[test]
    fn a_slow_network_gets_the_lowest_and_a_single_quality_never_changes() {
        let mut abr = Abr::new(ladder(), None);
        for _ in 0..5 {
            at(&mut abr, 0.3);
        }
        assert_eq!(abr.current(), 0);
        let mut fixed = Abr::new(vec![7_000_000], None);
        assert!(!at(&mut fixed, 0.3));
        assert_eq!(fixed.current(), 0);
    }

    #[test]
    fn only_renditions_whose_segments_line_up_are_mixed() {
        let segments = |lengths: &[u64]| -> Vec<Segment> {
            lengths.iter().map(|ms| Segment { url: String::new(), range: None, duration: Duration::from_millis(*ms) }).collect()
        };
        let reference = segments(&[4000, 4000, 2500]);
        assert!(aligned(&reference, &segments(&[4000, 4000, 2500])));
        assert!(aligned(&reference, &segments(&[4021, 3979, 2500])), "a frame's difference is the same segment");
        assert!(!aligned(&reference, &segments(&[4000, 4000])), "fewer segments");
        assert!(!aligned(&reference, &segments(&[6000, 2000, 2500])), "cut elsewhere");
    }

    #[test]
    fn tiny_or_instant_downloads_are_ignored() {
        let mut abr = Abr::new(ladder(), None);
        assert!(!abr.record(2_000_000, Duration::from_millis(1)), "a cache hit says nothing");
        assert!(!abr.record(0, Duration::from_secs(1)));
        assert!(abr.estimate().is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> Setup {
        Setup { app_id: "com.crunchyroll.webos.native".into(), window_id: "_window_1".into(), from: Duration::ZERO }
    }

    #[test]
    fn the_legacy_payload_is_the_one_chromium_sent_on_webos_6() {
        let payload: serde_json::Value =
            serde_json::from_str(&load_payload((1920, 1080), &setup(), Duration::from_secs(3), &PipelineDrm::default()))
                .unwrap();
        let option = &payload["args"][0]["option"];
        assert_eq!(payload["args"][0]["mediaTransportType"], "BUFFERSTREAM");
        assert_eq!(option["windowId"], "_window_1");
        assert_eq!(option["externalStreamingInfo"]["contents"]["esInfo"]["ptsToDecode"], 3_000_000_000u64);
        assert!(option["externalStreamingInfo"].get("svpVersion").is_none());
        assert!(option.get("drm").is_none());
    }

    #[test]
    fn the_wrapper_payload_names_the_secure_video_path_like_kodi() {
        let drm = PipelineDrm { svp_version: Some(40), drm_type: Some("WIDEVINE_MODULAR".into()) };
        let payload: serde_json::Value =
            serde_json::from_str(&load_payload((1920, 1080), &setup(), Duration::ZERO, &drm)).unwrap();
        let option = &payload["args"][0]["option"];
        assert_eq!(option["externalStreamingInfo"]["svpVersion"], 40);
        assert_eq!(option["drm"]["type"], "WIDEVINE_MODULAR");
        // the rest is untouched
        assert_eq!(option["externalStreamingInfo"]["contents"]["format"], "RAW");
        assert_eq!(option["appId"], "com.crunchyroll.webos.native");
    }
}
