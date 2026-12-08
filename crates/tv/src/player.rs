//! Opening an episode or movie for the player: the version in the audio wanted, its stream (with subtitles burned in,
//! in the language wanted, when the audio isn't already that language), the best renditions up to the height wanted,
//! their init segments, a Widevine license from the TV's own CDM, and the video window, then [`crunchy_player`]'s
//! engine on it. Only the TV plays; the simulator has a stand-in that only keeps time ([`Playback::simulated`]).

use std::time::Duration;

use anyhow::Result;
use crunchy_core::crunchyroll_rs::Crunchyroll;
use crunchy_core::crunchyroll_rs::media::Stream;
use crunchy_player::Status;

use std::sync::Arc;

/// What to play: the audio and subtitles wanted, the tallest picture, and where to start.
#[derive(Clone, Debug)]
pub struct Wanted {
    /// plays an episode's version in this language ("ja-JP") when it has one, else its original one
    pub audio: Option<String>,
    /// burned in, unless the audio is already in this language ("off" or `None` for none)
    pub subtitles: Option<String>,
    pub max_height: u32,
    pub from: Duration,
    /// subtitles drawn by the app where it can (Settings: "Drawn by the app"), else burned into the picture
    pub drawn: bool,
    /// the quality follows the network (up to `max_height`), else the best up to `max_height` throughout
    pub adaptive: bool,
}

/// A subtitle file the app can draw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoftSub {
    pub locale: String,
    pub url: String,
    pub format: String,
}

/// What becomes of the subtitles wanted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubtitlePlan {
    None,
    /// the app draws this file over a clean picture
    Drawn(SoftSub),
    /// the stream with this language burned in
    Burned(String),
}

/// The subtitles `wanted` with audio in `audio`: none when off or the audio's language already; drawn when that's
/// wanted (`drawn`) and the font has the language; else burned in when the stream has it that way; else drawn
/// anyway when there's a file (better than nothing).
pub fn plan(wanted: Option<&str>, audio: &str, drawn: bool, soft: &[SoftSub], hard: &[String]) -> SubtitlePlan {
    let Some(wanted) = wanted.filter(|wanted| *wanted != "off" && *wanted != audio) else { return SubtitlePlan::None };
    let file = soft.iter().find(|sub| sub.locale == wanted && crunchy_core::subtitles::drawable(&sub.locale));
    match file {
        Some(file) if drawn => SubtitlePlan::Drawn(file.clone()),
        _ if hard.iter().any(|locale| locale == wanted) => SubtitlePlan::Burned(wanted.to_string()),
        Some(file) => SubtitlePlan::Drawn(file.clone()),
        None => SubtitlePlan::None,
    }
}

/// What a stream offers the player's menus: the audio versions and the subtitles that can be burned in.
#[derive(Clone, Debug, Default)]
pub struct Tracks {
    /// the version playing (its id goes with the license, the skip events and the rating)
    pub id: String,
    pub audio: String,
    /// every version: its audio language and its id
    pub audios: Vec<(String, String)>,
    /// the language burned in, if any
    pub subtitle: Option<String>,
    /// the languages that can be burned in
    pub subtitles: Vec<String>,
    /// the subtitle files the app can draw (every language the stream has a file for)
    pub soft: Vec<SoftSub>,
    /// the file drawn over the picture from the start, if any
    pub drawn: Option<SoftSub>,
}

impl Tracks {
    /// Every subtitle language there is, either way, sorted.
    pub fn languages(&self) -> Vec<String> {
        let mut all: Vec<String> = self
            .subtitles
            .iter()
            .cloned()
            .chain(self.soft.iter().filter(|sub| crunchy_core::subtitles::drawable(&sub.locale)).map(|sub| sub.locale.clone()))
            .collect();
        all.sort();
        all.dedup();
        all
    }
}

#[cfg(target_os = "linux")]
impl Tracks {
    fn of(id: &str, stream: &Stream, wanted: &Wanted) -> Tracks {
        let mut audios: Vec<(String, String)> =
            stream.versions.iter().map(|version| (version.audio_locale.to_string(), version.id.clone())).collect();
        if audios.is_empty() {
            audios.push((stream.audio_locale.to_string(), id.to_string()));
        }
        let mut hard_subs: Vec<String> = stream.hard_subs.keys().map(|locale| locale.to_string()).collect();
        hard_subs.sort();
        let soft: Vec<SoftSub> = stream
            .subtitles
            .iter()
            .map(|sub| SoftSub { locale: sub.locale.to_string(), url: sub.url.clone(), format: sub.format.clone() })
            .collect();
        let audio = stream.audio_locale.to_string();
        let (subtitle, drawn) = match plan(wanted.subtitles.as_deref(), &audio, wanted.drawn, &soft, &hard_subs) {
            SubtitlePlan::None => (None, None),
            SubtitlePlan::Drawn(file) => (None, Some(file)),
            SubtitlePlan::Burned(locale) => (Some(locale), None),
        };
        Tracks { id: id.to_string(), audio, audios, subtitle, subtitles: hard_subs, soft, drawn }
    }

    /// The burned-in language as the stream names it.
    fn burned(&self, stream: &Stream) -> Option<crunchy_core::crunchyroll_rs::Locale> {
        let wanted = self.subtitle.as_deref()?;
        stream.hard_subs.keys().find(|locale| locale.to_string() == wanted).cloned()
    }
}

/// A stream being played; dropping it stops playback, then releases the stream.
pub struct Playback {
    #[cfg(target_os = "linux")]
    player: crunchy_player::engine::Player,
    #[cfg(not(target_os = "linux"))]
    clock: std::sync::Mutex<Clock>,
    pub tracks: Tracks,
    /// where the stream's seek thumbnails are (a BIF file), when it has them
    pub bif: Option<String>,
    stream: Option<Arc<StreamHandle>>,
}

impl Playback {
    pub fn status(&self) -> Status {
        #[cfg(target_os = "linux")]
        return self.player.status();
        #[cfg(not(target_os = "linux"))]
        self.clock.lock().unwrap().status()
    }

    pub fn pause(&self) {
        #[cfg(target_os = "linux")]
        self.player.pause();
        #[cfg(not(target_os = "linux"))]
        self.clock.lock().unwrap().pause();
    }

    pub fn resume(&self) {
        #[cfg(target_os = "linux")]
        self.player.resume();
        #[cfg(not(target_os = "linux"))]
        self.clock.lock().unwrap().resume();
    }

    pub fn seek(&self, to: Duration) {
        #[cfg(target_os = "linux")]
        self.player.seek(to);
        #[cfg(not(target_os = "linux"))]
        self.clock.lock().unwrap().seek(to);
    }

    /// For the simulator: no picture, a clock that runs like the video would.
    #[cfg(not(target_os = "linux"))]
    pub fn simulated(duration: Duration, from: Duration, tracks: Tracks) -> Playback {
        // the first picture takes a moment, like a stream's
        let until = std::time::Instant::now() + Duration::from_secs(2);
        let clock = Clock { base: from, since: Some(until), duration, loading_until: Some(until) };
        Playback { clock: std::sync::Mutex::new(clock), tracks, bif: None, stream: None }
    }

    /// The stream session this plays from: held, it stays open (for [`open`] to use again) after this stops.
    pub fn stream_handle(&self) -> Option<Arc<StreamHandle>> {
        self.stream.clone()
    }
}

/// The simulator's stand-in for a video: a position that runs while playing, and half a second of loading after a
/// seek.
#[cfg(not(target_os = "linux"))]
struct Clock {
    base: Duration,
    since: Option<std::time::Instant>,
    duration: Duration,
    loading_until: Option<std::time::Instant>,
}

#[cfg(not(target_os = "linux"))]
impl Clock {
    fn position(&self) -> Duration {
        let now = std::time::Instant::now();
        let run = self.since.map_or(Duration::ZERO, |since| now.saturating_duration_since(since));
        (self.base + run).min(self.duration)
    }

    fn status(&self) -> Status {
        use crunchy_player::State;
        let position = self.position();
        let state = if position >= self.duration {
            State::Ended
        } else if self.loading_until.is_some_and(|until| until > std::time::Instant::now()) {
            State::Loading
        } else if self.since.is_some() {
            State::Playing
        } else {
            State::Paused
        };
        Status { state, position, duration: self.duration }
    }

    fn pause(&mut self) {
        self.base = self.position();
        self.since = None;
    }

    fn resume(&mut self) {
        if self.since.is_none() {
            self.since = Some(self.loading_until.unwrap_or_else(std::time::Instant::now));
        }
    }

    fn seek(&mut self, to: Duration) {
        let playing = self.since.is_some();
        let until = std::time::Instant::now() + Duration::from_millis(500);
        self.base = to.min(self.duration);
        self.loading_until = Some(until);
        self.since = playing.then_some(until);
    }
}

/// A stream session open at Crunchyroll (they count against the account): released when the last holder drops it.
/// Changing the subtitles or the quality of the same version plays from it again instead of opening another.
pub struct StreamHandle {
    /// the version it's of
    id: String,
    #[cfg(target_os = "linux")]
    stream: Option<Stream>,
    #[cfg(target_os = "linux")]
    runtime: tokio::runtime::Handle,
}

impl StreamHandle {
    pub fn id(&self) -> &str {
        &self.id
    }
}

#[cfg(target_os = "linux")]
impl Drop for StreamHandle {
    fn drop(&mut self) {
        if let Some(stream) = self.stream.take() {
            self.runtime.spawn(async move {
                let _ = stream.invalidate().await;
            });
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub async fn open(_: &Crunchyroll, _: &str, _: &Wanted, _: Option<Arc<StreamHandle>>) -> Result<Playback> {
    // a key of the interface's table: the screen says it in its language
    anyhow::bail!(crate::app::i18n::Text::Key("Videos play on the TV"))
}

#[cfg(not(target_os = "linux"))]
pub async fn warm(_: &Crunchyroll, _: &str, _: Option<&str>) {}

/// An episode looked up ahead of being played, in the version `audio` wants: (its id, audio, when, the episode).
#[cfg(target_os = "linux")]
type Warmed = (String, Option<String>, std::time::Instant, crunchy_core::crunchyroll_rs::media::Episode);

/// The episode a play button with the focus would start, already looked up (and its version picked): pressing it
/// goes straight to asking for the stream.
#[cfg(target_os = "linux")]
static WARM: std::sync::Mutex<Option<Warmed>> = std::sync::Mutex::new(None);
/// How long a looked-up episode stays good to start from.
#[cfg(target_os = "linux")]
const WARM_FOR: Duration = Duration::from_secs(600);

/// Looks up `content_id` (an episode; anything else is left for [`open`]) in the version `audio` wants, for a play
/// that may follow.
#[cfg(target_os = "linux")]
pub async fn warm(crunchy: &Crunchyroll, content_id: &str, audio: Option<&str>) {
    use crunchy_core::crunchyroll_rs::media::Episode;
    let fresh = |held: &Option<Warmed>| {
        held.as_ref().is_some_and(|(id, held_audio, at, _)| id == content_id && held_audio.as_deref() == audio && at.elapsed() < WARM_FOR)
    };
    if fresh(&WARM.lock().unwrap()) {
        return;
    }
    let Ok(episode) = crunchy.media_from_id::<Episode>(content_id).await else { return };
    let episode = version(crunchy, episode, audio).await;
    *WARM.lock().unwrap() = Some((content_id.to_string(), audio.map(str::to_string), std::time::Instant::now(), episode));
}

#[cfg(target_os = "linux")]
pub async fn open(
    crunchy: &Crunchyroll,
    content_id: &str,
    wanted: &Wanted,
    reuse: Option<Arc<StreamHandle>>,
) -> Result<Playback> {
    use anyhow::Context;
    use crunchy_core::crunchyroll_rs::media::{Episode, Movie};

    let started = std::time::Instant::now();
    // the same version again (other subtitles, another quality): the stream session already open, no lookups
    if let Some(handle) = reuse.filter(|handle| handle.id == content_id)
        && let Some(stream) = handle.stream.as_ref()
    {
        let tracks = Tracks::of(&handle.id, stream, wanted);
        let bif = bif_link(&stream.bifs);
        let burn = tracks.burned(stream);
        let player = tv::start(crunchy, &handle.id, stream, burn, wanted.max_height, wanted.adaptive, wanted.from).await?;
        eprintln!("player: the stream open already, played again in {:?}", started.elapsed());
        return Ok(Playback { player, tracks, bif, stream: Some(handle) });
    }
    let warmed = WARM.lock().unwrap().take().filter(|(id, audio, at, _)| {
        id == content_id && audio.as_deref() == wanted.audio.as_deref() && at.elapsed() < WARM_FOR
    });
    let looked_up = match warmed {
        Some((.., episode)) => Ok(episode),
        None => crunchy.media_from_id::<Episode>(content_id).await,
    };
    let (id, stream) = match looked_up {
        Ok(episode) => {
            let episode = version(crunchy, episode, wanted.audio.as_deref()).await;
            eprintln!("player: episode looked up in {:?}", started.elapsed());
            (episode.id.clone(), episode.stream().await)
        }
        Err(_) => {
            let movie = crunchy.media_from_id::<Movie>(content_id).await.context("the video")?;
            (content_id.to_string(), movie.stream().await)
        }
    };
    let stream = stream.context("asking for the stream")?;
    eprintln!("player: stream answered in {:?}", started.elapsed());
    let tracks = Tracks::of(&id, &stream, wanted);
    let bif = bif_link(&stream.bifs);
    eprintln!("player: seek thumbnails {}", if bif.is_some() { "in the stream" } else { "none" });
    let burn = tracks.burned(&stream);
    let handle = Arc::new(StreamHandle { id: id.clone(), stream: Some(stream), runtime: tokio::runtime::Handle::current() });
    let stream = handle.stream.as_ref().expect("stream");
    let player = tv::start(crunchy, &id, stream, burn, wanted.max_height, wanted.adaptive, wanted.from).await?;
    Ok(Playback { player, tracks, bif, stream: Some(handle) })
}

/// The seek thumbnails' link in a play answer: a string, or a list whose first entry is one.
#[cfg(target_os = "linux")]
fn bif_link(value: &serde_json::Value) -> Option<String> {
    let link = value.as_str().or_else(|| value.as_array()?.first()?.as_str())?;
    link.starts_with("http").then(|| link.to_string())
}

/// The episode's version in `audio`, else its original-language one, else the episode as it is.
#[cfg(target_os = "linux")]
async fn version(
    crunchy: &Crunchyroll,
    episode: crunchy_core::crunchyroll_rs::media::Episode,
    audio: Option<&str>,
) -> crunchy_core::crunchyroll_rs::media::Episode {
    let wanted = audio
        .and_then(|audio| episode.versions.iter().find(|version| version.audio_locale.to_string() == audio))
        .or_else(|| episode.versions.iter().find(|version| version.original))
        .map(|version| version.id.clone());
    match wanted {
        Some(id) if id != episode.id => crunchy.media_from_id(&id).await.unwrap_or(episode),
        _ => episode,
    }
}

#[cfg(target_os = "linux")]
mod tv {
    use std::time::{Duration, Instant};

    use anyhow::{Context, Result, bail};
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD as B64;
    use crunchy_core::crunchyroll_rs::Crunchyroll;
    use crunchy_core::crunchyroll_rs::media::{MediaStreamDRMType, Stream, StreamSegment};
    use crunchy_core::play;
    use crunchy_player::cdm::Widevine;
    use crunchy_player::engine::{Media, Player, Rendition, Segment, Setup};
    use crunchy_player::mp4::{self, Init, Kind};

    #[allow(clippy::too_many_arguments)]
    pub async fn start(
        crunchy: &Crunchyroll,
        content_id: &str,
        stream: &Stream,
        burn: Option<crunchy_core::crunchyroll_rs::Locale>,
        max_height: u32,
        adaptive: bool,
        from: Duration,
    ) -> Result<Player> {
        let started = Instant::now();
        let data = match burn {
            Some(locale) => stream.stream_data(Some(locale)).await?,
            None => None,
        };
        let data = match data {
            Some(data) => data,
            None => stream.stream_data(None).await?.context("no stream data")?,
        };
        // the qualities up to the height wanted, lowest first: all of them for automatic, the best one otherwise
        let mut fitting: Vec<_> = data.video.iter().filter(|video| video.resolution.height <= u64::from(max_height)).collect();
        if fitting.is_empty() {
            fitting.extend(data.video.iter().min_by_key(|video| video.resolution.height));
        }
        fitting.sort_by_key(|video| video.bandwidth);
        fitting.dedup_by_key(|video| video.resolution.height);
        let best = *fitting.last().context("no video")?;
        let chosen: Vec<_> = if adaptive { fitting } else { vec![best] };
        let audio = data.audio.iter().max_by_key(|audio| audio.bandwidth).context("no audio")?;
        let heights: Vec<u64> = chosen.iter().map(|video| video.resolution.height).collect();
        eprintln!("player: video {heights:?} (best {}kbps), audio {}kbps", best.bandwidth / 1000, audio.bandwidth / 1000);

        // every quality's segments and init segment at once, and the audio's
        let videos = futures_util::future::try_join_all(chosen.iter().map(|video| async move {
            let segments = video.segments().await?;
            let (rendition, init) = rendition(&segments, Kind::Video, video.bandwidth).await?;
            anyhow::Ok((rendition, init))
        }));
        let audio_rendition = async {
            let segments = audio.segments().await?;
            anyhow::Ok(rendition(&segments, Kind::Audio, audio.bandwidth).await?.0)
        };
        let (videos, audio_rendition) = tokio::try_join!(videos, audio_rendition)?;
        let (mut videos, inits): (Vec<Rendition>, Vec<Init>) = videos.into_iter().unzip();

        // Widevine's init data: the best quality's init segment's pssh boxes, else the manifest's
        let mut pssh = inits.last().map(|init| init.pssh_for(&mp4::WIDEVINE)).unwrap_or_default();
        if pssh.is_empty() {
            for drm in best.drm.iter().flat_map(|drm| &drm.types) {
                if let MediaStreamDRMType::Widevine { pssh: boxes } = drm {
                    for pssh_box in boxes {
                        pssh.extend(B64.decode(pssh_box.trim())?);
                    }
                }
            }
        }
        let (mut cdm, challenge) = tokio::task::spawn_blocking(move || -> Result<(Widevine, Vec<u8>)> {
            let mut cdm = Widevine::new()?;
            cdm.set_server_certificate(&play::service_certificate())?;
            let challenge = cdm.license_request(&pssh)?;
            Ok((cdm, challenge))
        })
        .await??;
        let license = play::widevine_license(crunchy, &stream.drm.drm_url, content_id, &stream.token, challenge).await?;
        let (cdm, keys) = tokio::task::spawn_blocking(move || -> Result<(Widevine, Vec<crunchy_player::cdm::Key>)> {
            let keys = cdm.update(&license)?;
            if !keys.is_empty() && keys.iter().all(|key| key.status != 0) {
                bail!("the license's keys can't be used here");
            }
            Ok((cdm, keys))
        })
        .await??;
        eprintln!("player: licensed in {:?}", started.elapsed());

        // only qualities whose key came with the license, and whose segments line up with the best one's
        let reference = videos.last().map(|best| best.segments.clone()).unwrap_or_default();
        let usable_keys: Vec<Vec<u8>> = keys.iter().filter(|key| key.status == 0).map(|key| key.id.clone()).collect();
        let count = videos.len();
        videos = videos
            .into_iter()
            .enumerate()
            .filter(|(index, video)| {
                *index + 1 == count
                    || (playable(&video.track, &usable_keys, keys.is_empty())
                        && crunchy_player::engine::aligned(&reference, &video.segments))
            })
            .map(|(_, video)| video)
            .collect();
        if videos.len() < count {
            eprintln!("player: {} of {count} qualities left out (no key for them, or segments that don't line up)", count - videos.len());
        }

        // the page asked for the window before asking for the video: its id is normally here by now
        let window_id = loop {
            if let Some(id) = crate::platform::video_window() {
                break id;
            }
            if started.elapsed() > Duration::from_secs(15) {
                bail!("no video window");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let media = Media { videos, audio: audio_rendition };
        let setup = Setup { app_id: crate::platform::app_id(), window_id, from };
        // blocking: it waits for the last pipeline to give the decoder back (up to 5 s) and loads over luna, which
        // would hold one of the worker's two threads (pictures and the catalog) all that time. If this request is
        // cancelled meanwhile, the player is dropped when it's made, which unloads it.
        let runtime = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || Player::start(media, cdm, setup, runtime)).await?
    }

    /// Whether the license unlocks `track`: clear, or its key came with status usable (or the CDM listed none).
    fn playable(track: &mp4::Track, usable: &[Vec<u8>], none_listed: bool) -> bool {
        match &track.protection {
            None => true,
            Some(protection) => none_listed || usable.iter().any(|id| id[..] == protection.key_id[..]),
        }
    }

    /// A rendition's track (from its init segment) and media segments.
    async fn rendition(segments: &[StreamSegment], kind: Kind, bandwidth: u64) -> Result<(Rendition, Init)> {
        let (first, rest) = segments.split_first().context("no segments")?;
        let init = Init::parse(&first.data().await?)?;
        let track = init.track(kind).context("no track of that kind")?.clone();
        let segments = rest
            .iter()
            .map(|segment| Segment { url: segment.url.clone(), range: segment.range, duration: segment.length })
            .collect();
        Ok((Rendition { track, segments, bandwidth }, init))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sub(locale: &str) -> SoftSub {
        SoftSub { locale: locale.into(), url: format!("u/{locale}"), format: "ass".into() }
    }

    #[test]
    fn which_subtitles_are_drawn_and_which_burned_in() {
        let soft = [sub("en-US"), sub("ar-SA"), sub("fr-FR")];
        let hard = ["en-US".to_string(), "ar-SA".to_string()];
        assert_eq!(plan(Some("en-US"), "ja-JP", true, &soft, &hard), SubtitlePlan::Drawn(sub("en-US")));
        assert_eq!(plan(Some("en-US"), "ja-JP", false, &soft, &hard), SubtitlePlan::Burned("en-US".into()));
        assert_eq!(plan(Some("ar-SA"), "ja-JP", true, &soft, &hard), SubtitlePlan::Burned("ar-SA".into()), "the font has no Arabic");
        assert_eq!(plan(Some("fr-FR"), "ja-JP", false, &soft, &hard), SubtitlePlan::Drawn(sub("fr-FR")), "no burned-in French: drawn anyway");
        assert_eq!(plan(Some("en-US"), "en-US", true, &soft, &hard), SubtitlePlan::None, "not over audio in the same language");
        assert_eq!(plan(Some("off"), "ja-JP", true, &soft, &hard), SubtitlePlan::None);
        assert_eq!(plan(None, "ja-JP", true, &soft, &hard), SubtitlePlan::None);
        assert_eq!(plan(Some("pt-BR"), "ja-JP", true, &soft, &hard), SubtitlePlan::None, "a language there's neither of");
    }
}
