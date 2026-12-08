//! Everything that waits on the network runs here, on a Tokio runtime in its own thread: the session, the sign-in
//! code, profiles, the catalog and pictures. The UI thread sends [`Command`]s and picks up [`Event`]s once a frame,
//! so a slow request never holds a frame.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use anyhow::{Context, Result};
use crunchy_core::account::{self, Album, Profiles};
use crunchy_core::auth::{self, Poll};
use crunchy_core::catalog::{self, RowSpec};
use crunchy_core::content::{Browse, Ctx, Hero, MusicRow, Named, Page, Show, SkipEvent};
use crunchy_core::crunchyroll_rs::Locale;
use crunchy_core::model::{Card, Kind};
use crunchy_core::platform::Platform;
use crunchy_core::session::Session;
use crunchy_core::store::Store;
use serde_json::Value;
use tokio::sync::{Mutex, Semaphore, mpsc};

use crate::gfx::PixelFormat;
use crate::player::{self, Playback, Wanted};

use super::i18n::{self, Text};

/// Sign-in codes shown one after another (5 minutes each) before the screen asks for OK.
const CODE_RENEWALS: usize = 6;
/// The picture cache on disk is trimmed to this at launch, least recently used first.
const IMAGE_CACHE_BYTES: u64 = 300 * 1024 * 1024;
/// How long a show's hero facts (logo, art, rating) are kept before asking again: keyart rarely changes.
const HERO_DAYS: u64 = 14;
/// Shows whose hero facts are kept on disk at most.
const HERO_MAX: usize = 1500;

#[derive(Debug)]
pub enum Command {
    Start,
    RequestCode,
    /// the profiles again, to switch
    Profiles,
    SelectProfile(String),
    /// the home rows; `continue_first` puts "continue watching" first. `key` (from [`next_key`]) comes back with the
    /// answers, so a page only takes its own (a home made before a profile switch, or in the other order, doesn't)
    LoadHome { key: u64, continue_first: bool, locale: String },
    LoadRow { key: u64, index: usize, spec: RowSpec },
    /// a show's page (series or movie listing)
    Show(String),
    /// a season's episodes, or a movie listing's movies
    Episodes(String, Kind),
    SetWatchlist(String, bool),
    Rate(String, Kind, u8),
    /// marks a season (then sends its episodes again) or a whole series watched
    MarkWatched { id: String, season: bool },
    /// a page of a grid; `key` comes back with it so a screen only takes its own answers
    Grid { key: u64, query: Query, start: usize, count: usize },
    Categories,
    SeasonalTags,
    MusicFeed { key: u64 },
    MusicRow { key: u64, index: usize, row: MusicRow },
    /// a show's songs
    Featured(String),
    /// a show's genres
    Genres(String),
    Artist(String),
    UpdateProfile { id: String, fields: Value },
    CreateProfile { fields: Value },
    DeleteProfile(String),
    Avatars,
    Usernames,
    Languages,
    /// a picture, decoded to at most this width; `soon` when it's on screen (else it's for later)
    Image { url: String, width: u32, soon: bool },
    /// pictures to have on disk, most wanted first, in place of what was asked before (only what's near the focus
    /// now is worth the network): two at a time; ones already downloading finish
    Download(Vec<String>),
    /// an episode or movie to play: its id, and the audio, subtitles, height and start wanted. `request` (from
    /// [`next_key`]) comes back with the answer; a newer one (or [`Command::StopPlay`]) cancels it, since the TV has
    /// one decoder and every stream opened counts against the account
    Play { id: String, wanted: Wanted, request: u64 },
    /// the player closed: no request up to this one is wanted any more
    StopPlay { request: u64 },
    /// a subtitle file to draw (its link and format)
    Subtitles { url: String, format: String },
    /// where an episode or movie was left, in seconds
    SavePlayhead { id: String, seconds: u32 },
    /// the episode after (or before) this one
    Adjacent { id: String, forward: bool },
    SkipEvents(String),
    /// a stream's seek thumbnails (a BIF file at `url`), kept under `key`; its frames are then pictures
    /// `bif:{key}:{index}`
    Bif { key: String, url: String },
    /// an episode a play button would start, looked up ahead in the version `audio` wants
    Warm { id: String, audio: Option<String> },
    EpisodeRating(String),
    /// "up", "down", or `None` to take the thumb back
    RateEpisode { id: String, rating: Option<String> },
    SignOut,
}

/// What a grid shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Query {
    Browse(Browse),
    /// the watchlist, as its series and movies
    MyList,
    MusicSearch(String),
    Similar(String),
}

pub enum Event {
    NeedsSignIn,
    /// the saved session couldn't be checked (no network, Crunchyroll down): it's kept, and starting goes again
    StartFailed(Text),
    Code { user_code: String },
    CodeExpired,
    /// no code could be had, or asking whether it was entered kept failing: OK asks again
    CodeFailed(Text),
    Profiles(Profiles),
    /// the profile chosen is the session's now: the catalog can load (and whether the account pays)
    ProfileReady(String, bool),
    /// switching to this profile failed: the profiles stay
    ProfileFailed(String),
    Home { key: u64, specs: Vec<RowSpec> },
    HomeFailed(u64),
    Row { key: u64, index: usize, cards: Vec<Card> },
    RowFailed { key: u64, index: usize },
    /// logos, art and facts for the hero, by show id
    Heroes(HashMap<String, Hero>),
    Show(Show),
    ShowFailed(String),
    Episodes(String, Vec<Card>),
    /// a season's (or movie listing's) list couldn't be had: asking again is up to the page
    EpisodesFailed(String),
    Watchlist(String, bool),
    MarkedWatched(String),
    Grid { key: u64, start: usize, page: Page },
    GridFailed(u64),
    Categories(Vec<Named>),
    SeasonalTags(Vec<Named>),
    MusicFeed { key: u64, rows: Vec<MusicRow> },
    MusicFeedFailed(u64),
    MusicRow { key: u64, index: usize, cards: Vec<Card> },
    MusicRowFailed { key: u64, index: usize },
    Featured(String, Vec<Card>),
    Genres(String, Vec<String>),
    Artist { card: Card, videos: Vec<Card>, concerts: Vec<Card> },
    /// a profile change went through; the profiles follow
    ProfileSaved,
    /// a profile change (or a new profile) didn't go through
    ProfileSaveFailed,
    Avatars(Vec<Album>),
    Usernames(Vec<String>),
    Languages { audio: Vec<(String, String)>, subtitles: Vec<(String, String)> },
    /// the profile shown changed its content language: the catalog reloads
    ContentLanguage,
    Image { url: String, width: u32, height: u32, format: PixelFormat, pixels: Vec<u8> },
    ImageFailed(String),
    Error(Text),
    /// a toast that isn't an error
    Info(Text),
    /// the video asked for is playing (its id, the request it answers, the playback to control)
    Playback(String, u64, Arc<Playback>),
    /// it couldn't be played (its id, the request, why)
    PlaybackFailed(String, u64, Text),
    /// a subtitle file, read (by its link)
    Subtitles(String, Arc<crunchy_core::subtitles::Track>),
    SubtitlesFailed(String),
    /// the episode after (or before) the one with this id, if there's one; `failed`: it couldn't be looked up (so
    /// `None` doesn't mean there's none)
    Adjacent { id: String, forward: bool, card: Option<Card>, failed: bool },
    SkipEvents(String, Vec<SkipEvent>),
    /// a BIF loaded: its key and when each frame is, in milliseconds
    Bif { key: String, times: Vec<u32> },
    EpisodeRating(String, Option<String>),
}

pub struct Worker {
    commands: mpsc::UnboundedSender<Command>,
    pub events: Receiver<Event>,
}

struct Shared {
    dir: PathBuf,
    session: Mutex<Option<Session>>,
    platform: Mutex<Option<Platform>>,
    /// requests for the catalog, made once a profile is chosen
    ctx: Mutex<Option<Ctx>>,
    /// hero facts asked for already
    heroes_asked: Mutex<HashSet<String>>,
    /// hero facts kept on disk (`heroes.json`), in the content language they're in
    hero_store: Mutex<Option<HeroStore>>,
    http: reqwest::Client,
    /// pictures: HTTP/2 from the first byte, so a row's pictures asked at once share one connection (over ALPN
    /// each would make its own TLS handshake first: a row took 1-2 s instead of a third of one)
    pictures: reqwest::Client,
    events: Sender<Event>,
    /// pictures on screen decoded at once (decoding is CPU work on a 4-core TV; the UI keeps a core)
    decoding: Semaphore,
    /// pictures asked ahead of time get one core of their own, so they never hold up what's on screen
    background: Semaphore,
    /// the last [`Command::Download`]: an earlier one stops when it sees it changed
    downloads: AtomicU64,
    /// the seek thumbnails of the stream playing, and their key
    bif: std::sync::Mutex<Option<(String, Arc<Bif>)>>,
    /// the profiles fetched last and the session they're of (`session_gen`): the catalog's context takes the content
    /// language from them rather than asking again on the way to Home
    profiles: Mutex<Option<(u64, Profiles)>>,
    /// bumped whenever the session is replaced or dropped: an answer about the account that took its time (the
    /// profiles) is only sent if the session it was asked of is still the one
    session_gen: AtomicU64,
    /// which [`Command::Play`] is wanted: requests only grow, so the newest one asked and the newest one stopped
    /// decide it whatever order the commands' tasks run in ([`PlayRequests`])
    plays: PlayRequests,
    /// the stream session played last, while the player still holds it: the same version opened again (other
    /// subtitles, another quality) plays from it instead of a new one
    open_stream: std::sync::Mutex<std::sync::Weak<player::StreamHandle>>,
}

/// Keys for requests whose answers have to be told from older ones of the same kind.
pub fn next_key() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1 << 50);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// How often the session's refresh token is checked for a renewed one to save.
const TOKEN_CHECK: std::time::Duration = std::time::Duration::from_secs(15);

/// Asking whether the code was entered: how many failures in a row (a network blip) are waited out before giving up.
const POLL_FAILURES: u32 = 5;

impl Worker {
    pub fn start(dir: PathBuf) -> Worker {
        let (commands, mut receiver) = mpsc::unbounded_channel::<Command>();
        let (events, events_rx) = channel();
        std::thread::Builder::new()
            .name("crunchy-worker".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("tokio runtime");
                runtime.block_on(async move {
                    let shared = Arc::new(Shared {
                        dir,
                        session: Mutex::new(None),
                        platform: Mutex::new(None),
                        ctx: Mutex::new(None),
                        heroes_asked: Mutex::new(HashSet::new()),
                        hero_store: Mutex::new(None),
                        http: reqwest::Client::builder().build().expect("http client"),
                        pictures: reqwest::Client::builder()
                            .http2_prior_knowledge()
                            .http2_keep_alive_interval(std::time::Duration::from_secs(30))
                            .http2_keep_alive_while_idle(true)
                            .pool_idle_timeout(std::time::Duration::from_secs(600))
                            .build()
                            .expect("picture client"),
                        events,
                        decoding: Semaphore::new(3),
                        background: Semaphore::new(1),
                        downloads: AtomicU64::new(0),
                        bif: std::sync::Mutex::new(None),
                        session_gen: AtomicU64::new(0),
                        profiles: Mutex::new(None),
                        plays: PlayRequests::default(),
                        open_stream: std::sync::Mutex::new(std::sync::Weak::new()),
                    });
                    let images = shared.dir.join("images");
                    tokio::task::spawn_blocking(move || trim_images(&images));
                    // the refresh token renews while the app runs: the one on disk follows
                    let keeper = shared.clone();
                    tokio::spawn(async move {
                        let mut tick = tokio::time::interval(TOKEN_CHECK);
                        loop {
                            tick.tick().await;
                            if let Some(session) = keeper.session.lock().await.as_mut() {
                                match session.save_rotated_token().await {
                                    Ok(true) => crunchy_player::debug_log!("crunchy: saved the renewed session"),
                                    Ok(false) => {}
                                    Err(error) => eprintln!("crunchy: {error:#}"),
                                }
                            }
                        }
                    });
                    while let Some(command) = receiver.recv().await {
                        let shared = shared.clone();
                        tokio::spawn(async move {
                            // the detailed log: each request, how long it took, how it ended
                            let asked = crunchy_player::debug().then(|| {
                                let mut what = without_queries(&format!("{command:?}"));
                                what.truncate(what.char_indices().nth(160).map_or(what.len(), |(at, _)| at));
                                (what, std::time::Instant::now())
                            });
                            let result = handle(&shared, command).await;
                            if let Some((what, at)) = asked {
                                let outcome = result.as_ref().map_or_else(|error| format!("failed: {error:#}"), |_| "done".into());
                                crunchy_player::debug_log!("worker: {what} {outcome} in {:?}", at.elapsed());
                            }
                            if let Err(error) = result {
                                eprintln!("crunchy: {error:#}");
                                let _ = shared.events.send(Event::Error(short_error(&error)));
                            }
                        });
                    }
                });
            })
            .expect("worker thread");
        Worker { commands, events: events_rx }
    }

    pub fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    /// A worker with nothing behind it, for tests: what's sent to it comes out of the receiver, and events go in
    /// through the sender.
    #[cfg(test)]
    pub fn detached() -> (Worker, mpsc::UnboundedReceiver<Command>, Sender<Event>) {
        let (commands, receiver) = mpsc::unbounded_channel();
        let (events, events_rx) = channel();
        (Worker { commands, events: events_rx }, receiver, events)
    }
}

/// An error for a toast: its first line, without the request's details. One of ours ([`Text`]) shows in the
/// interface's language; the rest as they came.
fn short_error(error: &anyhow::Error) -> Text {
    if let Some(text) = error.downcast_ref::<Text>() {
        return text.clone();
    }
    let text = format!("{error}");
    let text: String = text.lines().next().unwrap_or("").chars().take(140).collect();
    if text.is_empty() { Text::Key("Something went wrong") } else { Text::Plain(text) }
}

/// The locale sessions are signed in with (what crunchyroll-rs localises by default) and the catalog's fallback
/// when the profile names no content language: the interface's. It was Spanish (es-419) whatever the interface was.
fn locale() -> Locale {
    Locale::from(i18n::lang().locale().to_string())
}

async fn platform(shared: &Shared, refresh: bool) -> Result<Platform> {
    let mut slot = shared.platform.lock().await;
    if refresh || slot.is_none() {
        *slot = Some(Platform::load(&shared.dir, refresh).await?);
    }
    Ok(slot.clone().expect("platform"))
}

async fn crunchy(shared: &Shared) -> Result<crunchy_core::crunchyroll_rs::Crunchyroll> {
    Ok(shared.session.lock().await.as_ref().context("not signed in")?.crunchy.clone())
}

/// The catalog context of the signed-in profile, in its content language.
async fn ctx(shared: &Shared) -> Result<Ctx> {
    let mut slot = shared.ctx.lock().await;
    if let Some(ctx) = slot.as_ref() {
        return Ok(ctx.clone());
    }
    let (crunchy, profile_id) = {
        let guard = shared.session.lock().await;
        let session = guard.as_ref().context("not signed in")?;
        (session.crunchy.clone(), session.profile_id().map(String::from))
    };
    let language = match known_profiles(shared, &crunchy).await {
        Ok(profiles) => profiles
            .list
            .iter()
            .find(|p| Some(&p.id) == profile_id.as_ref())
            .or(profiles.list.first())
            .map(|p| p.content_language.clone())
            .filter(|l| !l.is_empty()),
        Err(_) => None,
    };
    let ctx = Ctx::new(crunchy, language.unwrap_or_else(|| locale().to_string())).await?;
    *slot = Some(ctx.clone());
    Ok(ctx)
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct HeroStore {
    locale: String,
    /// show id -> (when it was asked, seconds since 1970; the trimmed object)
    items: HashMap<String, (u64, Value)>,
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// The shows behind a row's cards that the hero hasn't got facts for yet: from the disk when they're recent,
/// else asked for (and kept).
async fn send_heroes(shared: &Shared, cards: &[Card]) -> Result<()> {
    let ids: Vec<String> = {
        let mut asked = shared.heroes_asked.lock().await;
        let mut ids = Vec::new();
        for card in cards {
            let id = match card.kind {
                Kind::Series | Kind::MovieListing => Some(card.id.clone()),
                Kind::Episode | Kind::Movie | Kind::Season => card.series_id.clone(),
                _ => None,
            };
            if let Some(id) = id
                && asked.insert(id.clone())
            {
                ids.push(id);
            }
        }
        ids
    };
    if ids.is_empty() {
        return Ok(());
    }
    let ctx = ctx(shared).await?;
    let path = shared.dir.join("heroes.json");
    let mut known = HashMap::new();
    let mut missing = Vec::new();
    {
        let mut slot = shared.hero_store.lock().await;
        if slot.as_ref().is_none_or(|store| store.locale != ctx.locale) {
            let saved: Option<HeroStore> =
                tokio::fs::read(&path).await.ok().and_then(|bytes| serde_json::from_slice(&bytes).ok());
            *slot = Some(saved.filter(|store| store.locale == ctx.locale).unwrap_or(HeroStore { locale: ctx.locale.clone(), ..Default::default() }));
        }
        let store = slot.as_ref().expect("store");
        let fresh_after = now_secs().saturating_sub(HERO_DAYS * 86400);
        for id in ids {
            match store.items.get(&id).filter(|(at, _)| *at > fresh_after).and_then(|(_, object)| Hero::from_object(object)) {
                Some(hero) => {
                    known.insert(id, hero);
                }
                None => missing.push(id),
            }
        }
    }
    if !known.is_empty() {
        let _ = shared.events.send(Event::Heroes(known));
    }
    if missing.is_empty() {
        return Ok(());
    }
    let objects = ctx.hero_objects(&missing).await?;
    let heroes: HashMap<String, Hero> =
        objects.iter().filter_map(Hero::from_object).map(|hero| (hero.card.id.clone(), hero)).collect();
    let _ = shared.events.send(Event::Heroes(heroes));
    let json = {
        let mut slot = shared.hero_store.lock().await;
        let store = slot.as_mut().expect("store");
        let now = now_secs();
        for object in objects {
            if let Some(id) = object.get("id").and_then(Value::as_str) {
                store.items.insert(id.to_string(), (now, object));
            }
        }
        if store.items.len() > HERO_MAX {
            let mut by_age: Vec<(u64, String)> = store.items.iter().map(|(id, (at, _))| (*at, id.clone())).collect();
            by_age.sort();
            for (_, id) in by_age.into_iter().take(store.items.len() - HERO_MAX) {
                store.items.remove(&id);
            }
        }
        serde_json::to_vec(&*store)?
    };
    let tmp = path.with_extension("json.tmp");
    if tokio::fs::write(&tmp, json).await.is_ok() {
        let _ = tokio::fs::rename(tmp, path).await;
    }
    Ok(())
}

async fn send_profiles(shared: &Shared) -> Result<()> {
    let generation = shared.session_gen.load(Ordering::SeqCst);
    let crunchy = crunchy(shared).await?;
    let profiles = account::profiles(&crunchy).await?;
    // signed out (or in again) meanwhile: these are another session's
    if shared.session_gen.load(Ordering::SeqCst) == generation {
        *shared.profiles.lock().await = Some((generation, profiles.clone()));
        let _ = shared.events.send(Event::Profiles(profiles));
    }
    Ok(())
}

/// The account's profiles: the ones fetched last for this session, else asked for.
async fn known_profiles(shared: &Shared, crunchy: &crunchy_core::crunchyroll_rs::Crunchyroll) -> Result<Profiles> {
    let generation = shared.session_gen.load(Ordering::SeqCst);
    if let Some((held, profiles)) = shared.profiles.lock().await.as_ref()
        && *held == generation
    {
        return Ok(profiles.clone());
    }
    account::profiles(crunchy).await
}

/// Makes `session` the one in use (or none), so answers about the one before are told apart.
async fn set_session(shared: &Shared, session: Option<Session>) -> Option<Session> {
    let mut slot = shared.session.lock().await;
    shared.session_gen.fetch_add(1, Ordering::SeqCst);
    std::mem::replace(&mut *slot, session)
}

/// Forgets what belongs to the profile shown: its catalog context and the hero facts asked for.
async fn forget_profile(shared: &Shared) {
    *shared.ctx.lock().await = None;
    shared.heroes_asked.lock().await.clear();
}

/// `text` with every link's query cut off: signed links (seek thumbnails, pictures) carry access keys in it.
fn without_queries(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_query = false;
    for c in text.chars() {
        match c {
            '?' if !in_query => {
                in_query = true;
                out.push_str("?…");
            }
            '"' | ' ' | ',' if in_query => {
                in_query = false;
                out.push(c);
            }
            _ if in_query => {}
            _ => out.push(c),
        }
    }
    out
}

async fn handle(shared: &Arc<Shared>, command: Command) -> Result<()> {
    match command {
        Command::Start => {
            if let Err(error) = start(shared).await {
                // the session on disk is kept: the start screen says so and goes again
                let _ = shared.events.send(Event::StartFailed(short_error(&error)));
                return Err(error);
            }
        }
        Command::RequestCode => {
            if let Err(error) = sign_in(shared).await {
                let _ = shared.events.send(Event::CodeFailed(short_error(&error)));
                return Err(error);
            }
        }
        Command::Profiles => send_profiles(shared).await?,
        Command::SelectProfile(id) => {
            {
                let mut guard = shared.session.lock().await;
                let Some(session) = guard.as_mut() else {
                    let _ = shared.events.send(Event::ProfileFailed(id));
                    anyhow::bail!("not signed in");
                };
                if session.profile_id() != Some(id.as_str())
                    && let Err(error) = session.select_profile(&id).await
                {
                    // back to the list the screen left for the skeleton
                    let _ = shared.events.send(Event::ProfileFailed(id));
                    return Err(error);
                }
            }
            // another profile has its own lists, progress and languages
            forget_profile(shared).await;
            let premium = ctx(shared).await.map(|ctx| ctx.premium).unwrap_or(true);
            let _ = shared.events.send(Event::ProfileReady(id, premium));
        }
        Command::LoadHome { key, continue_first, locale } => {
            let specs = async { catalog::home(&crunchy(shared).await?, continue_first, &locale).await }.await;
            match specs {
                Ok(specs) => {
                    let _ = shared.events.send(Event::Home { key, specs });
                }
                Err(error) => {
                    let _ = shared.events.send(Event::HomeFailed(key));
                    return Err(error);
                }
            }
        }
        Command::LoadRow { key, index, spec } => {
            let started = std::time::Instant::now();
            let cards = async {
                let fast = match spec {
                    RowSpec::ContinueWatching => ctx(shared).await?.continue_watching().await.inspect_err(|error| {
                        eprintln!("crunchy: continue watching from the discover history: {error:#}");
                    }),
                    _ => Err(anyhow::anyhow!("no quick way")),
                };
                anyhow::Ok(match fast {
                    Ok(cards) => cards,
                    Err(_) => catalog::load_row(&crunchy(shared).await?, &spec).await?,
                })
            }
            .await;
            let cards = match cards {
                Ok(cards) => cards,
                Err(error) => {
                    let _ = shared.events.send(Event::RowFailed { key, index });
                    return Err(error);
                }
            };
            eprintln!("crunchy: row {index} in {:.2} s", started.elapsed().as_secs_f32());
            let _ = shared.events.send(Event::Row { key, index, cards: cards.clone() });
            send_heroes(shared, &cards).await?;
        }
        Command::Show(id) => match ctx(shared).await?.show(&id).await {
            Ok(show) => {
                let _ = shared.events.send(Event::Show(show));
            }
            Err(error) => {
                let _ = shared.events.send(Event::ShowFailed(id));
                return Err(error);
            }
        },
        Command::Episodes(id, kind) => {
            let cards = async {
                let ctx = ctx(shared).await?;
                if kind == Kind::MovieListing { ctx.movies(&id).await } else { ctx.episodes(&id).await }
            }
            .await;
            match cards {
                Ok(cards) => {
                    let _ = shared.events.send(Event::Episodes(id, cards));
                }
                Err(error) => {
                    let _ = shared.events.send(Event::EpisodesFailed(id));
                    return Err(error);
                }
            }
        }
        Command::SetWatchlist(id, on) => {
            let result = ctx(shared).await?.set_watchlist(&id, on).await;
            // the page changed it already; on failure it goes back
            let _ = shared.events.send(Event::Watchlist(id, if result.is_ok() { on } else { !on }));
            result?;
        }
        Command::Rate(id, kind, stars) => {
            ctx(shared).await?.rate(&id, kind, Some(stars)).await?;
        }
        Command::MarkWatched { id, season } => {
            let marked = async {
                let ctx = ctx(shared).await?;
                ctx.mark_watched(&id).await?;
                if season { ctx.episodes(&id).await.map(Some) } else { Ok(None) }
            }
            .await;
            let cards = match marked {
                Ok(cards) => cards,
                Err(error) => {
                    // the season page stops showing it as being marked
                    if season {
                        let _ = shared.events.send(Event::EpisodesFailed(id));
                    }
                    return Err(error);
                }
            };
            if let Some(cards) = cards {
                let _ = shared.events.send(Event::Episodes(id.clone(), cards));
            } else {
                let _ = shared.events.send(Event::Info(Text::Key("Marked as watched")));
            }
            let _ = shared.events.send(Event::MarkedWatched(id));
        }
        Command::Grid { key, query, start, count } => {
            let result = grid(shared, &query, start, count).await;
            match result {
                Ok(page) => {
                    let _ = shared.events.send(Event::Grid { key, start, page });
                }
                Err(error) => {
                    let _ = shared.events.send(Event::GridFailed(key));
                    return Err(error);
                }
            }
        }
        Command::Categories => {
            let list = ctx(shared).await?.categories().await?;
            let _ = shared.events.send(Event::Categories(list));
        }
        Command::SeasonalTags => {
            let list = ctx(shared).await?.seasonal_tags().await?;
            let _ = shared.events.send(Event::SeasonalTags(list));
        }
        Command::MusicFeed { key } => match async { ctx(shared).await?.music_feed().await }.await {
            Ok(rows) => {
                let _ = shared.events.send(Event::MusicFeed { key, rows });
            }
            Err(error) => {
                let _ = shared.events.send(Event::MusicFeedFailed(key));
                return Err(error);
            }
        },
        Command::MusicRow { key, index, row } => match async { ctx(shared).await?.music(row.kind, &row.ids).await }.await {
            Ok(cards) => {
                let _ = shared.events.send(Event::MusicRow { key, index, cards });
            }
            Err(error) => {
                let _ = shared.events.send(Event::MusicRowFailed { key, index });
                return Err(error);
            }
        },
        Command::Featured(id) => {
            let cards = ctx(shared).await?.featured_music(&id).await?;
            let _ = shared.events.send(Event::Featured(id, cards));
        }
        Command::Genres(id) => {
            let genres = ctx(shared).await?.genres_of(&id).await?;
            let _ = shared.events.send(Event::Genres(id, genres));
        }
        Command::Artist(id) => {
            let (card, videos, concerts) = ctx(shared).await?.artist(&id).await?;
            let _ = shared.events.send(Event::Artist { card, videos, concerts });
        }
        Command::UpdateProfile { id, fields } => {
            // changed: the next context mustn't take its language from the list before
            *shared.profiles.lock().await = None;
            let updated = async { account::update_profile(&crunchy(shared).await?, &id, fields.clone()).await }.await;
            if let Err(error) = updated {
                let _ = shared.events.send(Event::ProfileSaveFailed);
                return Err(error);
            }
            let current = shared.session.lock().await.as_ref().and_then(|s| s.profile_id().map(String::from));
            if let Some(language) = fields.get("preferred_communication_language").and_then(Value::as_str)
                && current.as_deref() == Some(id.as_str())
            {
                forget_profile(shared).await;
                let _ = language;
                let _ = shared.events.send(Event::ContentLanguage);
            }
            let _ = shared.events.send(Event::ProfileSaved);
            send_profiles(shared).await?;
        }
        Command::CreateProfile { fields } => {
            // changed: the next context mustn't take its language from the list before
            *shared.profiles.lock().await = None;
            let created = async { account::create_profile(&crunchy(shared).await?, fields).await }.await;
            if let Err(error) = created {
                let _ = shared.events.send(Event::ProfileSaveFailed);
                return Err(error);
            }
            let _ = shared.events.send(Event::ProfileSaved);
            send_profiles(shared).await?;
        }
        Command::DeleteProfile(id) => {
            // changed: the next context mustn't take its language from the list before
            *shared.profiles.lock().await = None;
            let crunchy = crunchy(shared).await?;
            account::delete_profile(&crunchy, &id).await?;
            let _ = shared.events.send(Event::ProfileSaved);
            send_profiles(shared).await?;
        }
        Command::Avatars => {
            let crunchy = crunchy(shared).await?;
            // the albums' names in the interface's language
            let albums = account::avatars(&crunchy, i18n::lang().locale()).await?;
            let _ = shared.events.send(Event::Avatars(albums));
        }
        Command::Usernames => {
            let crunchy = crunchy(shared).await?;
            let names = account::usernames(&crunchy).await?;
            let _ = shared.events.send(Event::Usernames(names));
        }
        Command::Languages => {
            let (audio, subtitles) =
                futures_util::join!(account::languages(&shared.http, false), account::languages(&shared.http, true));
            let _ = shared.events.send(Event::Languages { audio: audio?, subtitles: subtitles? });
        }
        Command::Download(urls) => {
            let generation = shared.downloads.fetch_add(1, Ordering::SeqCst) + 1;
            let queue = Arc::new(std::sync::Mutex::new(VecDeque::from(urls)));
            let runners: Vec<_> = (0..2)
                .map(|_| {
                    let (shared, queue) = (shared.clone(), queue.clone());
                    tokio::spawn(async move {
                        while shared.downloads.load(Ordering::SeqCst) == generation {
                            let Some(url) = queue.lock().unwrap().pop_front() else { break };
                            if let Err(error) = picture_bytes(&shared, &url).await {
                                eprintln!("crunchy: download {url}: {error:#}");
                            }
                        }
                    })
                })
                .collect();
            for runner in runners {
                let _ = runner.await;
            }
        }
        Command::Image { url, width, soon } => match picture(shared, &url, width, soon).await {
            Ok((w, h, format, pixels)) => {
                let _ = shared.events.send(Event::Image { url, width: w, height: h, format, pixels });
            }
            Err(error) => {
                eprintln!("crunchy: picture {url}: {error:#}");
                let _ = shared.events.send(Event::ImageFailed(url));
            }
        },
        Command::Play { id, wanted, request } => play(shared, id, wanted, request).await,
        Command::StopPlay { request } => shared.plays.stop(request),
        Command::Subtitles { url, format } => {
            let read = async {
                let bytes = fetch(&shared.http, &url).await?;
                tokio::task::spawn_blocking(move || crunchy_core::subtitles::parse(&bytes, &format)).await?
            }
            .await;
            match read {
                Ok(track) => {
                    eprintln!("crunchy: subtitles: {} lines", track.cues.len());
                    let _ = shared.events.send(Event::Subtitles(url, Arc::new(track)));
                }
                Err(error) => {
                    let _ = shared.events.send(Event::SubtitlesFailed(url));
                    return Err(error);
                }
            }
        }
        Command::Warm { id, audio } => player::warm(&crunchy(shared).await?, &id, audio.as_deref()).await,
        // the player's own requests go on quietly when they fail: the video plays on without them
        Command::SavePlayhead { id, seconds } => {
            if let Err(error) = ctx(shared).await?.save_playhead(&id, seconds).await {
                eprintln!("crunchy: saving where {id} was left: {error:#}");
            }
        }
        Command::Adjacent { id, forward } => {
            // always answered: the player waits on it to go on (or to say it can't)
            let (card, failed) = match async { ctx(shared).await?.adjacent_episode(&id, forward).await }.await {
                Ok(card) => (card, false),
                Err(error) => {
                    eprintln!("crunchy: the episode next to {id}: {error:#}");
                    (None, true)
                }
            };
            let _ = shared.events.send(Event::Adjacent { id, forward, card, failed });
        }
        Command::SkipEvents(id) => {
            let events = ctx(shared).await?.skip_events(&id).await.unwrap_or_else(|error| {
                eprintln!("crunchy: skip events of {id}: {error:#}");
                Vec::new()
            });
            let _ = shared.events.send(Event::SkipEvents(id, events));
        }
        Command::Bif { key, url } => {
            let started = std::time::Instant::now();
            let bytes = match fetch(&shared.pictures, &url).await {
                Ok(bytes) => bytes,
                Err(_) => fetch(&shared.http, &url).await?,
            };
            let bif = tokio::task::spawn_blocking(move || Bif::parse(bytes)).await??;
            eprintln!("crunchy: seek thumbnails: {} frames in {:.1} s", bif.frames.len(), started.elapsed().as_secs_f32());
            let times = bif.frames.iter().map(|frame| frame.0).collect();
            *shared.bif.lock().unwrap() = Some((key.clone(), Arc::new(bif)));
            let _ = shared.events.send(Event::Bif { key, times });
        }
        Command::EpisodeRating(id) => match ctx(shared).await?.episode_rating(&id).await {
            Ok(rating) => {
                let _ = shared.events.send(Event::EpisodeRating(id, rating));
            }
            Err(error) => eprintln!("crunchy: the rating of {id}: {error:#}"),
        },
        Command::RateEpisode { id, rating } => {
            let ctx = ctx(shared).await?;
            if let Err(error) = ctx.rate_episode(&id, rating.as_deref()).await {
                // the thumb shown goes back to what Crunchyroll has
                let rating = ctx.episode_rating(&id).await.unwrap_or(None);
                let _ = shared.events.send(Event::EpisodeRating(id, rating));
                return Err(error);
            }
        }
        Command::SignOut => {
            forget_profile(shared).await;
            if let Some(session) = set_session(shared, None).await {
                session.sign_out()?;
            }
            let _ = shared.events.send(Event::NeedsSignIn);
        }
    }
    Ok(())
}

/// The session saved last time, or the sign-in screen when there's none (or it was refused).
async fn start(shared: &Shared) -> Result<()> {
    let mut restored = Session::restore(Store::new(&shared.dir), platform(shared, false).await?, locale()).await;
    if restored.is_err() {
        // the app credentials may have been switched off: fetch the current ones once and retry
        restored = Session::restore(Store::new(&shared.dir), platform(shared, true).await?, locale()).await;
    }
    match restored? {
        Some(session) => {
            set_session(shared, Some(session)).await;
            send_profiles(shared).await
        }
        None => {
            let _ = shared.events.send(Event::NeedsSignIn);
            Ok(())
        }
    }
}

/// Shows sign-in codes until one is entered (then signs in) or they've run out ([`Event::CodeExpired`]).
async fn sign_in(shared: &Shared) -> Result<()> {
    let platform = platform(shared, false).await?;
    let client = platform.http_client()?;
    let store = Store::new(&shared.dir);
    let device = Session::device_for(&store)?;
    // a code lasts 5 minutes: show a fresh one when it runs out, and only after half an hour ask for OK
    for _ in 0..CODE_RENEWALS {
        let code = auth::request_code(&client, &platform).await?;
        let _ = shared.events.send(Event::Code { user_code: code.user_code.clone() });
        let deadline = tokio::time::Instant::now() + code.expires_in;
        let mut failures = PollFailures::default();
        while tokio::time::Instant::now() < deadline {
            tokio::time::sleep(code.interval).await;
            let polled = auth::poll(&client, &platform, &device, &code).await;
            match failures.check(polled)? {
                None | Some(Poll::Pending) => continue,
                Some(Poll::Expired) => break,
                Some(Poll::Authorized { refresh_token }) => {
                    let session = Session::from_refresh_token(store, platform, locale(), refresh_token).await?;
                    set_session(shared, Some(session)).await;
                    return send_profiles(shared).await;
                }
            }
        }
    }
    let _ = shared.events.send(Event::CodeExpired);
    Ok(())
}

/// Which play request is wanted, and the task opening one: a newer request or a stop cancels the task of an older
/// one, and an older one never cancels a newer one's (the commands' tasks can start in any order).
#[derive(Default)]
struct PlayRequests {
    /// the newest request asked for
    newest: AtomicU64,
    /// the newest request stopped (the player closed): none up to it is wanted
    stopped: AtomicU64,
    /// the request being opened and its task
    opening: std::sync::Mutex<Option<(u64, tokio::task::AbortHandle)>>,
}

impl PlayRequests {
    fn want(&self, request: u64) {
        self.newest.fetch_max(request, Ordering::SeqCst);
    }

    fn stop(&self, request: u64) {
        self.stopped.fetch_max(request, Ordering::SeqCst);
        let mut opening = self.opening.lock().unwrap();
        if opening.as_ref().is_some_and(|(held, _)| *held <= request)
            && let Some((_, task)) = opening.take()
        {
            task.abort();
        }
    }

    fn is_current(&self, request: u64) -> bool {
        self.newest.load(Ordering::SeqCst) == request && self.stopped.load(Ordering::SeqCst) < request
    }

    /// `task` opens `request`: it replaces (and cancels) an older one's; if it's the older one, or no longer wanted,
    /// it's cancelled itself.
    fn opening(&self, request: u64, task: tokio::task::AbortHandle) {
        let mut opening = self.opening.lock().unwrap();
        if !self.is_current(request) || opening.as_ref().is_some_and(|(held, _)| *held > request) {
            task.abort();
            return;
        }
        if let Some((_, previous)) = opening.replace((request, task)) {
            previous.abort();
        }
    }
}

/// Polls that failed in a row: a few are waited out (the code is still good, the phone may be entering it), more is
/// an error.
#[derive(Default)]
struct PollFailures(u32);

impl PollFailures {
    /// The poll's answer, `None` for a failure waited out, or the error once there have been too many.
    fn check(&mut self, polled: Result<Poll>) -> Result<Option<Poll>> {
        match polled {
            Ok(poll) => {
                self.0 = 0;
                Ok(Some(poll))
            }
            Err(error) => {
                self.0 += 1;
                if self.0 >= POLL_FAILURES {
                    return Err(error.context(format!("{} checks in a row failed", self.0)));
                }
                eprintln!("crunchy: checking the code failed ({}/{POLL_FAILURES}): {error:#}", self.0);
                Ok(None)
            }
        }
    }
}

/// Opens `id` for the player, cancelling what was being opened before (and dropping the answer if another request
/// came meanwhile): one pipeline and one stream at a time.
async fn play(shared: &Arc<Shared>, id: String, wanted: Wanted, request: u64) {
    shared.plays.want(request);
    let crunchy = match crunchy(shared).await {
        Ok(crunchy) => crunchy,
        Err(error) => {
            if shared.plays.is_current(request) {
                let _ = shared.events.send(Event::PlaybackFailed(id, request, short_error(&error)));
            }
            return;
        }
    };
    let reuse = shared.open_stream.lock().unwrap().upgrade().filter(|handle| handle.id() == id);
    let task = {
        let (id, wanted) = (id.clone(), wanted.clone());
        tokio::spawn(async move {
            let reused = reuse.is_some();
            match player::open(&crunchy, &id, &wanted, reuse).await {
                // the session may have run out meanwhile: a fresh one
                Err(error) if reused => {
                    eprintln!("crunchy: playing again from the open stream failed ({error:#}); opening it anew");
                    player::open(&crunchy, &id, &wanted, None).await
                }
                opened => opened,
            }
        })
    };
    shared.plays.opening(request, task.abort_handle());
    let opened = task.await;
    let current = shared.plays.is_current(request);
    let event = match opened {
        // cancelled by a newer request or by the player closing
        Err(error) if error.is_cancelled() => return,
        Err(error) => Event::PlaybackFailed(id, request, Text::Plain(format!("{error}"))),
        Ok(Ok(playback)) if current => {
            if let Some(handle) = playback.stream_handle() {
                *shared.open_stream.lock().unwrap() = Arc::downgrade(&handle);
            }
            Event::Playback(id, request, Arc::new(playback))
        }
        // opened just as it stopped being wanted: dropping it here unloads it at once
        Ok(Ok(_)) => return,
        Ok(Err(error)) => {
            eprintln!("crunchy: playing {id}: {error:#}");
            Event::PlaybackFailed(id, request, short_error(&error))
        }
    };
    if current {
        let _ = shared.events.send(event);
    }
}

async fn grid(shared: &Shared, query: &Query, start: usize, count: usize) -> Result<Page> {
    let ctx = ctx(shared).await?;
    Ok(match query {
        Query::Browse(browse) => ctx.browse(browse, start, count).await?,
        Query::MyList => {
            let page = ctx.watchlist(start, count).await?;
            let cards = ctx.shows_of(&page.cards).await?;
            Page { total: page.total, cards }
        }
        Query::MusicSearch(text) => {
            let cards = ctx.music_search(text, count).await?;
            Page { total: cards.len(), cards }
        }
        Query::Similar(id) => {
            let cards = ctx.similar(id, count).await?;
            Page { total: cards.len(), cards }
        }
    })
}

/// Keeps the picture cache under its size, dropping the files used longest ago.
fn trim_images(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            let used = meta.accessed().or_else(|_| meta.modified()).ok()?;
            Some((used, meta.len(), entry.path()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|(_, size, _)| size).sum();
    if total <= IMAGE_CACHE_BYTES {
        return;
    }
    files.sort();
    for (_, size, path) in files {
        if total <= IMAGE_CACHE_BYTES * 8 / 10 {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total -= size;
        }
    }
}

/// A picture from the disk cache or the network, decoded and shrunk to `max_width`.
async fn picture(shared: &Shared, url: &str, max_width: u32, soon: bool) -> Result<(u32, u32, PixelFormat, Vec<u8>)> {
    let started = std::time::Instant::now();
    let (bytes, cached) = picture_bytes(shared, url).await?;
    let fetched = started.elapsed();
    let _permit = if soon { shared.decoding.acquire().await? } else { shared.background.acquire().await? };
    let waited = started.elapsed();
    let url_tail: String = url.chars().rev().take(48).collect::<String>().chars().rev().collect();
    tokio::task::spawn_blocking(move || -> Result<(u32, u32, PixelFormat, Vec<u8>)> {
        let t0 = std::time::Instant::now();
        let mut image = image::load_from_memory(&bytes).context("decoding")?;
        let started = fetched;
        let decoded = t0.elapsed();
        let (w0, h0) = (image.width(), image.height());
        // the GPU shrinks a picture up to half again its size well enough; past that, a quick averaging pass
        // (a filtered resize costs seconds on this CPU)
        if image.width() > max_width * 3 / 2 {
            let height = (image.height() as u64 * max_width as u64 / image.width() as u64) as u32;
            image = image.thumbnail_exact(max_width, height.max(1));
        }
        let (width, height) = (image.width(), image.height());
        // big opaque pictures (backdrops) go to the GPU at 2 bytes a pixel, dithered so their gradients don't band
        let (format, pixels) = if !image.color().has_alpha() && width * height >= 1280 * 720 {
            (PixelFormat::Rgb565, rgb565_dithered(&image.into_rgb8()))
        } else {
            (PixelFormat::Rgba, image.into_rgba8().into_raw())
        };
        // only the slow ones are worth a line
        if started + t0.elapsed() > std::time::Duration::from_millis(600) {
            eprintln!(
            "crunchy: picture {}KB {} fetch {:?} queue {:?} decode {w0}x{h0} {:?} resize->{} {:?} …{url_tail}",
            bytes.len() / 1024,
            if cached { "disk" } else { "net" },
            fetched,
            waited - fetched,
            decoded,
            width,
            t0.elapsed() - decoded,
            );
        }
        Ok((width, height, format, pixels))
    })
    .await?
}

/// A picture's file: from the disk cache (true), or downloaded into it. A seek thumbnail (`bif:{key}:{index}`)
/// comes out of the stream's BIF, in memory.
async fn picture_bytes(shared: &Shared, url: &str) -> Result<(Vec<u8>, bool)> {
    if let Some(frame) = url.strip_prefix("bif:") {
        let (key, index) = frame.rsplit_once(':').context("a seek thumbnail's link")?;
        let index: usize = index.parse()?;
        let bif = shared.bif.lock().unwrap().clone().filter(|(held, _)| held == key).context("no such seek thumbnails")?;
        return Ok((bif.1.frame(index).context("no such seek thumbnail")?.to_vec(), true));
    }
    let mut hasher = DefaultHasher::new();
    url.hash(&mut hasher);
    let path = shared.dir.join("images").join(format!("{:016x}", hasher.finish()));
    if let Ok(bytes) = tokio::fs::read(&path).await {
        return Ok((bytes, true));
    }
    let bytes = match fetch(&shared.pictures, url).await {
        Ok(bytes) => bytes,
        // a host that doesn't speak HTTP/2 straight away
        Err(_) => fetch(&shared.http, url).await?,
    };
    let _ = tokio::fs::create_dir_all(path.parent().expect("images dir")).await;
    // whole or not at all: a file cut short by the app closing would be read back as a broken picture
    let partial = path.with_extension("part");
    if tokio::fs::write(&partial, &bytes).await.is_ok() {
        let _ = tokio::fs::rename(&partial, &path).await;
    }
    Ok((bytes, false))
}

/// A file over HTTP, as a picture would be asked for.
async fn fetch(client: &reqwest::Client, url: &str) -> Result<Vec<u8>> {
    let response = client.get(url).header("Accept", "image/webp,image/*;q=0.8").send().await?;
    Ok(response.error_for_status()?.bytes().await?.to_vec())
}

/// Seek thumbnails in Roku's BIF format: a 64-byte header (magic, version, frame count, milliseconds per
/// timestamp unit), then an index of (timestamp, offset) pairs ending with 0xffffffff, then the JPEGs.
pub struct Bif {
    data: Vec<u8>,
    /// each frame's time in milliseconds, and where its JPEG starts and ends
    frames: Vec<(u32, usize, usize)>,
}

impl Bif {
    fn parse(data: Vec<u8>) -> Result<Bif> {
        const MAGIC: [u8; 8] = [0x89, b'B', b'I', b'F', 0x0d, 0x0a, 0x1a, 0x0a];
        anyhow::ensure!(data.len() >= 64 && data[..8] == MAGIC, "not a BIF file");
        let word = |at: usize| -> Option<u32> { Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?)) };
        let count = word(12).context("BIF header")? as usize;
        let unit = match word(16).context("BIF header")? {
            0 => 1000,
            unit => unit,
        };
        let mut frames = Vec::with_capacity(count);
        for index in 0..count {
            let at = 64 + index * 8;
            let (Some(time), Some(start), Some(end)) = (word(at), word(at + 4), word(at + 12)) else { break };
            let (start, end) = (start as usize, end as usize);
            if time == u32::MAX || start >= end || end > data.len() {
                break;
            }
            frames.push((time.saturating_mul(unit), start, end));
        }
        anyhow::ensure!(!frames.is_empty(), "a BIF file with no frames");
        Ok(Bif { data, frames })
    }

    fn frame(&self, index: usize) -> Option<&[u8]> {
        let (_, start, end) = *self.frames.get(index)?;
        self.data.get(start..end)
    }
}

/// RGB 5-6-5 (native-endian 16-bit words, as GL takes them), with a 4x4 ordered dither: at 4K its pattern is too
/// fine to see, and it keeps dark gradients from banding.
fn rgb565_dithered(rgb: &image::RgbImage) -> Vec<u8> {
    const BAYER: [u32; 16] = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5];
    let mut out = Vec::with_capacity(rgb.width() as usize * rgb.height() as usize * 2);
    for (y, row) in rgb.rows().enumerate() {
        let thresholds = &BAYER[(y & 3) * 4..(y & 3) * 4 + 4];
        for (x, pixel) in row.enumerate() {
            let threshold = thresholds[x & 3] * 255 / 16 + 8;
            let r = ((pixel[0] as u32 * 31 + threshold) / 255).min(31);
            let g = ((pixel[1] as u32 * 63 + threshold) / 255).min(63);
            let b = ((pixel[2] as u32 * 31 + threshold) / 255).min(31);
            out.extend_from_slice(&((r << 11 | g << 5 | b) as u16).to_ne_bytes());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{Poll, PlayRequests, PollFailures, POLL_FAILURES};

    fn pending_task(runtime: &tokio::runtime::Runtime) -> tokio::task::JoinHandle<()> {
        runtime.spawn(std::future::pending::<()>())
    }

    fn cancelled(runtime: &tokio::runtime::Runtime, task: tokio::task::JoinHandle<()>) -> bool {
        runtime.block_on(async {
            tokio::time::timeout(std::time::Duration::from_millis(200), task).await.is_ok_and(|joined| joined.is_err_and(|error| error.is_cancelled()))
        })
    }

    #[test]
    fn a_newer_play_request_cancels_an_older_one_whatever_order_they_run_in() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let plays = PlayRequests::default();
        // request 2 gets going before request 1 does
        plays.want(2);
        let newer = pending_task(&runtime);
        plays.opening(2, newer.abort_handle());
        plays.want(1);
        assert!(!plays.is_current(1));
        let older = pending_task(&runtime);
        plays.opening(1, older.abort_handle());
        assert!(cancelled(&runtime, older), "the older one stops");
        assert!(plays.is_current(2), "before: the last to start won, even when it was the older request");
        // a third replaces the second
        plays.want(3);
        let third = pending_task(&runtime);
        plays.opening(3, third.abort_handle());
        assert!(cancelled(&runtime, newer));
        // the player closes
        plays.stop(3);
        assert!(!plays.is_current(3));
        assert!(cancelled(&runtime, third));
    }

    #[test]
    fn a_stop_that_runs_before_its_play_still_stops_it() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let plays = PlayRequests::default();
        plays.stop(5);
        plays.want(5);
        assert!(!plays.is_current(5));
        let task = pending_task(&runtime);
        plays.opening(5, task.abort_handle());
        assert!(cancelled(&runtime, task), "no pipeline is loaded for a player that already closed");
        plays.want(6);
        assert!(plays.is_current(6), "the next player's request is unaffected");
    }

    #[test]
    fn a_few_failed_checks_of_the_code_are_waited_out() {
        let mut failures = PollFailures::default();
        for _ in 1..POLL_FAILURES {
            assert!(matches!(failures.check(Err(anyhow::anyhow!("blip"))), Ok(None)));
        }
        // a success in between starts the count over
        assert!(matches!(failures.check(Ok(Poll::Pending)), Ok(Some(Poll::Pending))));
        for _ in 1..POLL_FAILURES {
            assert!(matches!(failures.check(Err(anyhow::anyhow!("blip"))), Ok(None)));
        }
        // before: the first one ended the sign-in, with the code still on screen
        assert!(failures.check(Err(anyhow::anyhow!("down"))).is_err());
    }

    #[test]
    fn links_lose_their_queries() {
        let text = r#"Bif { key: "G1", url: "https://x/a.bif?Policy=abc&Signature=def" }"#;
        assert_eq!(super::without_queries(text), r#"Bif { key: "G1", url: "https://x/a.bif?…" }"#);
    }

    use super::Bif;

    /// A BIF with `frames` (timestamp, bytes), 10-second units, laid out as Roku's spec has it.
    fn bif(frames: &[(u32, &[u8])]) -> Vec<u8> {
        let mut out = vec![0x89, b'B', b'I', b'F', 0x0d, 0x0a, 0x1a, 0x0a];
        out.extend(0u32.to_le_bytes());
        out.extend((frames.len() as u32).to_le_bytes());
        out.extend(10_000u32.to_le_bytes());
        out.resize(64, 0);
        let mut offset = 64 + (frames.len() as u32 + 1) * 8;
        for (time, data) in frames {
            out.extend(time.to_le_bytes());
            out.extend(offset.to_le_bytes());
            offset += data.len() as u32;
        }
        out.extend(u32::MAX.to_le_bytes());
        out.extend(offset.to_le_bytes());
        for (_, data) in frames {
            out.extend_from_slice(data);
        }
        out
    }

    #[test]
    fn frames_come_with_their_times() {
        let bif = Bif::parse(bif(&[(0, b"first"), (1, b"second!"), (2, b"third")])).unwrap();
        assert_eq!(bif.frames.iter().map(|frame| frame.0).collect::<Vec<_>>(), [0, 10_000, 20_000]);
        assert_eq!(bif.frame(1), Some(&b"second!"[..]));
        assert_eq!(bif.frame(3), None);
    }

    #[test]
    fn anything_else_is_refused() {
        assert!(Bif::parse(b"not a bif file at all, just some bytes that are long enough to be read".to_vec()).is_err());
        assert!(Bif::parse(bif(&[])).is_err());
    }
}
