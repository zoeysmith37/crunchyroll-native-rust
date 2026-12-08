//! The player, laid out like the web app's (moonstone's video player in its Apple TV skin). The video fills the
//! screen; a key brings up, over a fade at the bottom, the title and the times, a white progress bar and a row of
//! round buttons: information, mark as watched and the thumbs on the left; the previous episode, play/pause and the
//! next one in the middle; subtitles, their size, timing and colour, audio and quality on the right, each with its
//! menu above it. The controls always come up on play/pause. With the controls hidden,
//! OK is play/pause and left and right jump (5 seconds a press; held, further the longer it's held, up to 30); on the
//! bar they move the knob (up to 90 s a jump with the thumbnails in view); either way the video goes there once the
//! arrows rest, or at once with OK on the bar.
//! "Saltar intro" (and the recap, credits and preview) comes up on its own, focused, where Crunchyroll marked them,
//! for the seconds Settings say, and after them shows with the controls until that part ends; over the credits and
//! the preview it's "Siguiente episodio" when there's one, and "Terminar" after the last, through the whole of them.
//! Where the video was left is saved every 15 seconds and on the way out, and at the end the next episode plays.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crunchy_core::content::SkipEvent;
use crunchy_core::model::{Card, Kind};
use crunchy_player::State as PlayState;

use crate::gfx::{Color, Font, Icon, Rect};
use crate::platform::{self, Key};
use crate::player::Tracks;
use crate::player::{Playback, SoftSub, StreamHandle, SubtitlePlan, Wanted, plan};

use super::i18n::{Text, t, tr};
use super::languages;
use super::pointer::{Act, Spot};
use super::settings::{subtitle_colour_of, subtitle_colours, subtitle_delays, subtitle_scale_of, subtitle_sizes};
use super::theme::*;
use super::worker::{Command, Event, Worker};
use super::ui::Ui;
use super::{Env, Nav, Page, State};

/// The controls hide this long after the last key (unless paused).
const HIDE_AFTER: Duration = Duration::from_secs(5);
/// A jump is made once the arrows rest this long.
const JUMP_SETTLE: Duration = Duration::from_millis(700);
/// A held arrow jumps further the longer it's held, doubling every `JUMP_DOUBLES` (5, 10, 20, 40, 80, 160, 300 s a
/// jump): about 3 s of holding goes 10 minutes, a whole episode about 3.5. A jump is at most a tenth of the video
/// (so the end isn't flown past), and with the controls away (only the time to go by) at most `JUMP_BLIND_MAX`.
/// Every new press starts at 5 again.
const JUMP_FIRST: u64 = 5;
const JUMP_DOUBLES: Duration = Duration::from_millis(500);
const JUMP_MAX: u64 = 300;
/// A held arrow repeats ~10 times a second: it jumps at most this often (5 a second: 25 s of video a second at
/// first, 1500 at the top).
const JUMP_HELD_EVERY: Duration = Duration::from_millis(200);
const JUMP_BLIND_MAX: u64 = 60;
/// After a seek the bar stays where it was sent until the picture's position comes within this of it (it lands on
/// the keyframe before), or this long has passed: until the player has taken the seek in, it still reports where it
/// was, and the knob jumped back for a few frames.
const SEEK_NEAR: Duration = Duration::from_secs(3);
const SEEK_HOLD: Duration = Duration::from_secs(3);
/// The seek thumbnails are asked for this long after the picture starts (its first segments get the network).
const THUMBS_AFTER: Duration = Duration::from_secs(4);
const THUMB_W: f32 = 384.0;
const THUMB_H: f32 = 216.0;
/// A rebuffer shows the spinner once it has lasted this long (most are shorter).
const SPINNER_AFTER: Duration = Duration::from_millis(350);
const SAVE_EVERY: Duration = Duration::from_secs(15);
/// The next episode starts this long after the end.
const NEXT_AFTER: Duration = Duration::from_secs(2);
/// "Previous" restarts the episode after this much of it, and goes to the one before only earlier.
const RESTART_AFTER: Duration = Duration::from_secs(30);

// Moonstone's layout at 1080p (1rem = 24 px): the controls 2.5rem from the sides and 1.25rem from the bottom.
const SIDE: f32 = 60.0;
const BUTTON: f32 = 84.0;
const GAP: f32 = 18.0;
const ROW_Y: f32 = 966.0;
const BAR_Y: f32 = 921.0;
const BAR_H: f32 = 9.0;
const TITLE_Y: f32 = 826.0;
/// Where the fade under the controls starts (23rem above the bottom).
const FADE_TOP: f32 = 528.0;
const SKIP_H: f32 = 84.0;
/// The controls' size with Settings' smaller ones (heights shrink towards the bottom edge).
const SMALL_CONTROLS: f32 = 0.8;
/// How long the still takes to fade away once the video shows.
const STILL_FADE: Duration = Duration::from_millis(600);
/// A start that fails is tried again this many times, this long after (once the app is in front again: the TV
/// takes the decoder from an app the screensaver covers).
const RETRIES: u32 = 2;
const RETRY_AFTER: Duration = Duration::from_millis(1500);
/// Times a video that stopped while playing (the network went, the CDN dropped it) is opened again where it was by
/// itself, before it waits for OK; counted again after a minute of playing.
const RESUMES: u32 = 3;
const RESUME_AFTER: Duration = Duration::from_secs(2);
const RESUMES_FORGOTTEN: Duration = Duration::from_secs(60);

/// The qualities the menu offers, as the setting stores them.
const QUALITIES: [&str; 6] = ["adaptive", "1080p", "720p", "480p", "360p", "240p"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Control {
    Info,
    Watched,
    ThumbDown,
    ThumbUp,
    Previous,
    PlayPause,
    Next,
    Subtitles,
    /// size, timing and colour of drawn subtitles
    SubtitleStyle,
    Audio,
    Quality,
}

impl Control {
    fn name(self, paused: bool) -> &'static str {
        match self {
            Control::Info => t("Info"),
            Control::Watched => t("Mark as watched"),
            Control::ThumbDown => t("Dislike"),
            Control::ThumbUp => t("Like"),
            Control::Previous => t("Previous episode"),
            Control::PlayPause if paused => t("Play"),
            Control::PlayPause => t("Pause"),
            Control::Next => t("Next episode"),
            Control::Subtitles => t("Subtitles"),
            Control::SubtitleStyle => t("Subtitle settings"),
            Control::Audio => t("Audio"),
            Control::Quality => t("Quality"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Focus {
    Bar,
    Button(Control),
    Skip,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MenuKind {
    Subtitles,
    Audio,
    Quality,
    /// the subtitle settings button's menu: size, timing and colour, each opening its own menu over the same button,
    /// where the subtitles change as the focus moves, OK keeps it (in the settings too) and Back puts it back
    SubtitleStyle,
    SubtitleSize,
    SubtitleTiming,
    SubtitleColour,
}

/// The subtitle settings menu's lines.
const SIZE_LINE: &str = "@size";
const TIMING_LINE: &str = "@timing";
const COLOUR_LINE: &str = "@colour";
/// A menu shows at most this many lines (it scrolls).
const MENU_LINES: usize = 6;

/// A menu over its button: the values it offers (named as it's drawn, in the interface's language).
struct Menu {
    kind: MenuKind,
    options: Vec<String>,
    selected: usize,
    focus: usize,
    /// the first line in view
    first: usize,
}

impl Menu {
    fn new(kind: MenuKind, options: Vec<String>, selected: usize) -> Menu {
        // `selected` past the end: nothing ticked, the focus on the first line
        let focus = if selected < options.len() { selected } else { 0 };
        let mut menu = Menu { kind, options, selected, focus, first: 0 };
        menu.keep_in_view();
        menu
    }

    /// Scrolls just enough to show the focus (so a line under the pointer stays where it is).
    fn keep_in_view(&mut self) {
        let visible = self.options.len().min(MENU_LINES);
        if self.focus < self.first {
            self.first = self.focus;
        } else if self.focus >= self.first + visible {
            self.first = self.focus + 1 - visible;
        }
        self.first = self.first.min(self.options.len() - visible);
    }
}

/// The pointer's areas: the picture under everything, a button (its place in the row), the bar, a menu's line, the
/// skip button.
const PICTURE_AREA: u8 = 64;
const BUTTON_AREA: u8 = 60;
const BAR_AREA: u8 = 61;
const MENU_AREA: u8 = 62;
const SKIP_AREA: u8 = 63;

/// Where the arrows are taking the video: it goes there once they rest.
#[derive(Clone, Copy)]
struct Jump {
    to: Duration,
    at: Instant,
}

pub struct PlayerPage {
    /// what plays (the previous and next buttons change it)
    card: Card,
    wanted: Wanted,
    /// the id last asked of the worker, and that request's key: only its answer is taken (an earlier request for the
    /// same id, with other subtitles or quality, may answer later)
    requested: Option<String>,
    request: u64,
    playback: Option<Arc<Playback>>,
    failed: Option<Text>,
    /// the picture has shown (until then the page draws its own background)
    started: bool,
    /// when the version playing was asked for, and when its picture showed (the still fades away over it)
    opened_at: Instant,
    started_at: Option<Instant>,
    playing_since: Option<Instant>,
    /// anything played while the page was open (progress elsewhere needs reloading when it closes)
    ever_played: bool,
    /// where the picture was when it stopped after playing (the TV took the decoder back while paused under the
    /// screensaver, the network went): OK opens it again there
    stopped_at: Option<Duration>,
    /// tries of this start that failed, and when the next one goes
    retries: u32,
    retry_at: Option<Instant>,
    /// a seek sent and not yet taken in by the player: where to, and when
    seeking: Option<(Duration, Instant)>,
    /// the stream session of what played, kept while the same version is opened again (other subtitles, another
    /// quality) so the worker plays from it instead of opening another
    held_stream: Option<Arc<StreamHandle>>,
    /// the subtitle file drawn over the picture (switched at once, without reopening), and once read, its lines
    drawn_sub: Option<SoftSub>,
    subs: Option<(String, Arc<crunchy_core::subtitles::Track>)>,
    /// the position the player reported last and when it changed: subtitles go by it between its updates (4 a
    /// second), so they don't come up to a quarter of a second late
    clock: Option<(Duration, Instant)>,
    /// the settings' subtitle size, timing (shown this much later; earlier when negative) and colour
    subtitle_scale: f32,
    subtitle_delay_ms: i32,
    subtitle_colour: Color,
    /// it was playing (not paused) when last seen, and the times it was picked up again after stopping
    was_playing: bool,
    resumes: u32,
    /// the playback state logged last (detailed log)
    state_logged: Option<PlayState>,
    /// since when the picture has been waiting for data (a seek, a slow network)
    loading_since: Option<Instant>,
    /// seek thumbnails: wanted (the setting), asked for (the stream's key), and when they came, their times
    previews: bool,
    thumbs_asked: Option<String>,
    thumbs: Option<(String, Vec<u32>)>,
    /// the thumbnail shown last, kept while the next one decodes
    thumb_shown: Option<usize>,
    /// the controls show (they fade in and out)
    controls: bool,
    shown: f32,
    /// the last key
    activity: Instant,
    /// the last key the remote pressed (none yet: `activity` also counts the video arriving)
    last_key: Option<Instant>,
    focus: Focus,
    /// the button the focus goes back to from the bar
    last_button: Control,
    menu: Option<Menu>,
    info: bool,
    jump: Option<Jump>,
    /// the jump direction held, since when, the key releases counted then (a release means a new press), and when
    /// it last jumped
    steps: Option<(bool, Instant, u32, Instant)>,
    /// the skip events of the version playing (its id)
    skips: Vec<SkipEvent>,
    skips_for: String,
    skip_active: Option<usize>,
    /// the part skipped last: its button doesn't come back until the video is past it
    skip_dismissed: Option<usize>,
    /// when the skip button came up on its own: it stays `skip_for` seconds (over the end, all of it) unless Back
    /// puts it away, and the controls show it the whole time
    skip_alone: Option<Instant>,
    skip_for: f32,
    /// how far the skip button has faded in
    skip_shown: f32,
    /// the controls' size: 1, or smaller (the setting)
    scale: f32,
    /// the profile's thumb on the episode: "up", "down" or none
    rating: Option<String>,
    saved_at: Instant,
    ended_at: Option<Instant>,
    /// the next (true) or previous (false) episode was asked for, to go there
    adjacent: Option<bool>,
    /// the episode after this one, asked for as it starts playing: unknown, none, or it
    next: Option<Option<Card>>,
    next_asked: bool,
    notice: Option<(Text, Instant)>,
    /// nothing comes after the end: the page closes
    done: bool,
    /// the simulator's stand-in: no worker requests, a clock instead of a video
    demo: bool,
}

impl PlayerPage {
    /// Plays `card` from where it was left (unless it was watched, or nearly).
    pub fn new(card: Card) -> PlayerPage {
        let duration = card.episode.as_ref().map_or(0, |episode| episode.duration_secs) as f32;
        let from = match card.progress {
            Some(progress) if !card.watched && progress > 0.0 && progress < 0.95 => {
                Duration::from_secs_f32(duration * progress)
            }
            _ => Duration::ZERO,
        };
        let now = Instant::now();
        PlayerPage {
            card,
            wanted: Wanted { audio: None, subtitles: None, max_height: 1080, from, drawn: true, adaptive: true },
            requested: None,
            request: 0,
            playback: None,
            failed: None,
            started: false,
            opened_at: now,
            started_at: None,
            playing_since: None,
            ever_played: false,
            stopped_at: None,
            retries: 0,
            retry_at: None,
            seeking: None,
            held_stream: None,
            drawn_sub: None,
            subs: None,
            clock: None,
            subtitle_scale: 1.0,
            subtitle_delay_ms: 0,
            subtitle_colour: Color(1.0, 1.0, 1.0, 1.0),
            was_playing: false,
            resumes: 0,
            state_logged: None,
            loading_since: None,
            previews: true,
            thumbs_asked: None,
            thumbs: None,
            thumb_shown: None,
            controls: true,
            shown: 0.0,
            activity: now,
            last_key: None,
            focus: Focus::Button(Control::PlayPause),
            last_button: Control::PlayPause,
            menu: None,
            info: false,
            jump: None,
            steps: None,
            skips: Vec::new(),
            skips_for: String::new(),
            skip_active: None,
            skip_dismissed: None,
            skip_alone: None,
            skip_for: 10.0,
            skip_shown: 0.0,
            scale: 1.0,
            rating: None,
            saved_at: now,
            ended_at: None,
            adjacent: None,
            next: None,
            next_asked: false,
            notice: None,
            done: false,
            demo: false,
        }
    }

    /// The player on a made-up episode with a clock for a video, to see the controls in the simulator (`last`: the
    /// series' last episode, nothing after it).
    #[cfg(not(target_os = "linux"))]
    pub fn demo(last: bool) -> PlayerPage {
        let card = Card {
            id: "DEMO".into(),
            kind: Kind::Episode,
            title: "Frieren: Beyond Journey's End".into(),
            episode: Some(crunchy_core::model::EpisodeInfo {
                season: 1,
                season_id: String::new(),
                number: "26".into(),
                name: "La altura de la magia".into(),
                duration_secs: 24 * 60,
            }),
            description: "El examen de magos de primera clase entra en su etapa final. Frieren y sus compañeros \
                          descubren que la mazmorra copia a quien entra en ella."
                .into(),
            ..Card::default()
        };
        let mut next = card.clone();
        next.id = "DEMO2".into();
        if let Some(episode) = next.episode.as_mut() {
            episode.number = "27".into();
            episode.name = "Un verdadero mago".into();
        }
        let mut page = PlayerPage::new(card);
        page.demo = true;
        page.next = Some(if last { None } else { Some(next) });
        page
    }

    fn send(&self, worker: &Worker, command: Command) {
        if !self.demo {
            worker.send(command);
        }
    }

    // ---- playing ----

    /// Asks for `id` (a version of the card) with what's wanted, dropping what played.
    fn play(&mut self, worker: &Worker, id: String) {
        self.playback = None;
        self.started = false;
        self.started_at = None;
        self.playing_since = None;
        self.loading_since = None;
        self.thumb_shown = None;
        self.opened_at = Instant::now();
        self.failed = None;
        self.jump = None;
        self.seeking = None;
        self.clock = None;
        self.ended_at = None;
        self.menu = None;
        self.skip_active = None;
        self.skip_alone = None;
        platform::want_video_window(true);
        if self.demo {
            #[cfg(not(target_os = "linux"))]
            self.play_demo();
            return;
        }
        crunchy_player::debug_log!("crunchy: asking for {id} from {:?} (try {})", self.wanted.from, self.retries + 1);
        self.requested = Some(id.clone());
        self.request = super::worker::next_key();
        worker.send(Command::Play { id, wanted: self.wanted.clone(), request: self.request });
    }

    #[cfg(not(target_os = "linux"))]
    fn play_demo(&mut self) {
        let audio = self.wanted.audio.clone().unwrap_or_else(|| "ja-JP".into());
        let subtitles = vec!["en-US".to_string(), "es-419".into(), "pt-BR".into()];
        let tracks = Tracks {
            id: "DEMO".into(),
            subtitle: self.wanted.subtitles.clone().filter(|wanted| *wanted != audio && subtitles.contains(wanted)),
            audio,
            audios: vec![("ja-JP".into(), "DEMO".into()), ("es-419".into(), "DEMO".into()), ("en-US".into(), "DEMO".into())],
            subtitles,
            soft: Vec::new(),
            drawn: None,
        };
        let duration = Duration::from_secs(self.card.episode.as_ref().map_or(1440, |e| e.duration_secs) as u64);
        self.playback = Some(Arc::new(Playback::simulated(duration, self.wanted.from, tracks)));
        self.skips = vec![
            SkipEvent { kind: "intro".into(), start: 2.0, end: 30.0 },
            SkipEvent { kind: "credits".into(), start: 32.0, end: 60.0 },
        ];
        self.rating = Some("up".into());
    }

    /// Plays the same card again from where it is, after a menu changed what's wanted (`id`: another version).
    fn reopen(&mut self, worker: &Worker, id: Option<String>) {
        let position = self.position();
        self.save(worker, position);
        self.wanted.from = position;
        // the same version: its stream session is played from again (this one stops, the session stays open)
        self.held_stream = self.playback.as_ref().and_then(|playback| playback.stream_handle());
        let id = id
            .or_else(|| self.playback.as_ref().map(|playback| playback.tracks.id.clone()))
            .unwrap_or_else(|| self.card.id.clone());
        self.play(worker, id);
    }

    /// Plays another episode from its start, the one playing left at `left_at`.
    fn change(&mut self, worker: &Worker, card: Card, left_at: Duration) {
        self.save(worker, left_at);
        self.held_stream = None;
        self.card = card;
        self.wanted.from = Duration::ZERO;
        self.rating = None;
        self.skips.clear();
        self.skips_for.clear();
        self.skip_dismissed = None;
        self.adjacent = None;
        self.next = None;
        self.next_asked = false;
        self.controls = true;
        self.retries = 0;
        self.retry_at = None;
        crunchy_player::debug_log!("crunchy: on to {} ({}), the last one left at {left_at:?}", self.card.id, self.card.title);
        if self.card.kind == Kind::Episode {
            self.send(worker, Command::EpisodeRating(self.card.id.clone()));
        }
        let id = self.card.id.clone();
        self.play(worker, id);
    }

    fn position(&self) -> Duration {
        match (&self.jump, &self.playback) {
            (Some(jump), _) => jump.to,
            (None, Some(playback)) if self.started => shown_position(self.seeking, playback.status().position, Instant::now()).0,
            _ => self.wanted.from,
        }
    }

    /// Sends the picture to `to`; the bar shows it there from now on.
    fn seek_to(&mut self, playback: &Playback, to: Duration) {
        playback.seek(to);
        self.seeking = Some((to, Instant::now()));
    }

    /// Tells Crunchyroll where the video was left.
    fn save(&mut self, worker: &Worker, position: Duration) {
        self.saved_at = Instant::now();
        if self.started && position > Duration::ZERO {
            let seconds = position.as_secs() as u32;
            crunchy_player::debug_log!("crunchy: playhead {} at {seconds} s", self.card.id);
            self.send(worker, Command::SavePlayhead { id: self.card.id.clone(), seconds });
        }
    }

    fn leave(&mut self, worker: &Worker) -> Nav {
        let position = self.position();
        self.leave_at(worker, position)
    }

    fn leave_at(&mut self, worker: &Worker, position: Duration) -> Nav {
        self.save(worker, position);
        // a version still being opened would load a pipeline and hold a stream for nothing
        if self.request != 0 {
            self.send(worker, Command::StopPlay { request: self.request });
        }
        Nav::Back
    }

    /// Asks for the episode after this one, so the credits know what to offer.
    fn prefetch_next(&mut self, worker: &Worker) {
        if self.card.kind == Kind::Episode && self.next.is_none() && !self.next_asked {
            self.next_asked = true;
            self.send(worker, Command::Adjacent { id: self.card.id.clone(), forward: true });
        }
    }

    /// Goes to the next (or previous) episode: at once when it's known, else once it arrives.
    fn ask_adjacent(&mut self, worker: &Worker, forward: bool) {
        if forward && let Some(next) = self.next.clone() {
            self.go(worker, forward, next);
        } else if self.adjacent.is_none() {
            self.adjacent = Some(forward);
            self.send(worker, Command::Adjacent { id: self.card.id.clone(), forward });
        }
    }

    fn go(&mut self, worker: &Worker, forward: bool, card: Option<Card>) {
        match card {
            Some(card) => {
                let position = self.position();
                self.change(worker, card, position);
            }
            None if self.ended_at.is_some() => self.done = true,
            None if forward => self.say(Text::Key("There’s no next episode")),
            None => self.say(Text::Key("There’s no previous episode")),
        }
    }

    /// Whether a skip event comes at the end (credits, the next episode's preview).
    fn ending(event: &SkipEvent) -> bool {
        event.kind == "credits" || event.kind == "preview"
    }

    /// What a skip button says and shows: over the end, the next episode or the way out once they're known.
    fn skip_look(&self, event: &SkipEvent) -> (&'static str, Icon) {
        if Self::ending(event) {
            match &self.next {
                Some(Some(_)) => return (t("Next Episode"), Icon::NextEpisode),
                Some(None) => return (t("Finish"), Icon::Xmark),
                None => {}
            }
        }
        let label = match event.kind.as_str() {
            "recap" => t("Skip recap"),
            "intro" => t("Skip intro"),
            "credits" => t("Skip credits"),
            _ => t("Skip preview"),
        };
        (label, Icon::Skip)
    }

    fn say(&mut self, text: Text) {
        self.notice = Some((text, Instant::now()));
    }

    // ---- controls ----

    fn show_controls(&mut self) {
        if !self.controls {
            self.controls = true;
            // they always come up on play/pause
            self.set_focus(Focus::Button(Control::PlayPause));
        }
    }

    fn set_focus(&mut self, focus: Focus) {
        let focus = match focus {
            Focus::Button(control) if !self.order().contains(&control) => Focus::Button(Control::PlayPause),
            other => other,
        };
        if let Focus::Button(control) = focus {
            self.last_button = control;
        }
        self.focus = focus;
    }

    /// The buttons: left, middle and right groups.
    fn groups(&self) -> [Vec<Control>; 3] {
        let episode = self.card.kind == Kind::Episode;
        let mut left = vec![Control::Info];
        let mut middle = vec![Control::PlayPause];
        if episode {
            left.extend([Control::Watched, Control::ThumbDown, Control::ThumbUp]);
            middle = vec![Control::Previous, Control::PlayPause, Control::Next];
        }
        let tracks = self.playback.as_ref().map(|playback| &playback.tracks);
        let mut right = Vec::new();
        if tracks.is_some_and(|tracks| !tracks.languages().is_empty()) {
            right.push(Control::Subtitles);
            // burned-in subtitles are part of the picture: nothing to set
            if self.wanted.drawn {
                right.push(Control::SubtitleStyle);
            }
        }
        if tracks.is_some_and(|tracks| tracks.audios.len() > 1) {
            right.push(Control::Audio);
        }
        right.push(Control::Quality);
        [left, middle, right]
    }

    fn order(&self) -> Vec<Control> {
        self.groups().concat()
    }

    /// A size in the controls, as big as Settings want them.
    fn size(&self, value: f32) -> f32 {
        value * self.scale
    }

    /// A height in the controls' layout, nearer the bottom edge when they're smaller.
    fn y(&self, value: f32) -> f32 {
        SCREEN_H - (SCREEN_H - value) * self.scale
    }

    /// Each button's centre along the row.
    fn layout(&self) -> Vec<(Control, f32)> {
        let [left, middle, right] = self.groups();
        let (button, gap) = (self.size(BUTTON), self.size(GAP));
        let step = button + gap;
        let mut out = Vec::new();
        for (index, control) in left.iter().enumerate() {
            out.push((*control, SIDE + button / 2.0 + index as f32 * step));
        }
        let width = middle.len() as f32 * step - gap;
        for (index, control) in middle.iter().enumerate() {
            out.push((*control, (SCREEN_W - width) / 2.0 + button / 2.0 + index as f32 * step));
        }
        for (index, control) in right.iter().enumerate() {
            let from_end = (right.len() - 1 - index) as f32;
            out.push((*control, SCREEN_W - SIDE - button / 2.0 - from_end * step));
        }
        out
    }

    /// A start that failed (before the picture showed): tried again a moment later, a few times, before saying so.
    /// The video stopped at `at` after playing. While it was playing, it's opened again there by itself (a few
    /// times): the network coming back is the usual end of it. Paused (the TV took the decoder under the screensaver)
    /// or after those tries, it waits for OK.
    fn stopped(&mut self, worker: &Worker, at: Duration, message: Text, now: Instant) {
        self.save(worker, at);
        platform::want_video_window(false);
        if self.was_playing && self.resumes < RESUMES {
            self.resumes += 1;
            eprintln!("crunchy: playback stopped at {at:?} ({}); picking it up again ({}/{RESUMES})", message.get(), self.resumes);
            self.wanted.from = at;
            self.playback = None;
            self.retry_at = Some(now + RESUME_AFTER);
            self.say(Text::Key("Reconnecting…"));
            return;
        }
        self.stopped_at = Some(at);
        self.failed = Some(message);
    }

    /// Subtitles in `value` ("off" for none): drawn ones change at once; only going to or from burned-in ones
    /// opens the stream again.
    fn choose_subtitles(&mut self, worker: &Worker, value: String) {
        self.wanted.subtitles = Some(value.clone());
        let Some(tracks) = self.playback.as_ref().map(|playback| playback.tracks.clone()) else {
            return self.reopen(worker, None);
        };
        match subtitle_change(&tracks, &value, self.wanted.drawn) {
            SubtitleChange::Draw(file) => self.draw_subtitles_from(worker, file),
            SubtitleChange::Reopen => {
                self.draw_subtitles_from(worker, None);
                self.reopen(worker, None);
            }
        }
    }

    /// Draws `file` over the picture from now on (asked for if it isn't read yet), or nothing.
    fn draw_subtitles_from(&mut self, worker: &Worker, file: Option<SoftSub>) {
        if self.drawn_sub == file {
            return;
        }
        if self.subs.as_ref().is_some_and(|(url, _)| file.as_ref().is_none_or(|file| file.url != *url)) {
            self.subs = None;
        }
        if let Some(file) = &file
            && self.subs.is_none()
        {
            self.send(worker, Command::Subtitles { url: file.url.clone(), format: file.format.clone() });
        }
        self.drawn_sub = file;
    }

    fn failed_to_start(&mut self, message: Text) {
        platform::want_video_window(false);
        self.playback = None;
        if self.retries < RETRIES {
            self.retries += 1;
            self.retry_at = Some(Instant::now() + RETRY_AFTER);
            eprintln!("crunchy: couldn't start ({}); trying again ({}/{RETRIES})", message.get(), self.retries);
        } else {
            eprintln!("crunchy: couldn't start ({}); giving up", message.get());
            self.failed = Some(message);
            self.held_stream = None;
        }
    }

    fn toggle(&mut self, playback: &Playback) {
        if playback.status().state == PlayState::Paused {
            playback.resume();
        } else {
            playback.pause();
        }
        self.show_controls();
    }

    /// One more jump: 5 seconds, then twice as far each press in a row the same way, up to 30.
    fn jump(&mut self, playback: &Playback, forward: bool) {
        let status = playback.status();
        let now = Instant::now();
        // the bar in view: the time it's going to is shown (and the thumbnail, when the stream has them)
        let seeing = self.focus == Focus::Bar && self.controls;
        // the same arrow still held (no key let go since): further the longer it's held; a new press starts over
        let releases = platform::releases();
        let held_since = match self.steps {
            Some((direction, since, seen, last)) if direction == forward && seen == releases => {
                if now - last < JUMP_HELD_EVERY {
                    return;
                }
                since
            }
            _ => now,
        };
        self.steps = Some((forward, held_since, releases, now));
        let step = Duration::from_secs(jump_step(now - held_since, seeing, status.duration));
        let base = self.jump.map_or_else(|| shown_position(self.seeking, status.position, now).0, |jump| jump.to);
        let to = if forward {
            (base + step).min(status.duration.saturating_sub(Duration::from_secs(1)))
        } else {
            base.saturating_sub(step)
        };
        self.jump = Some(Jump { to, at: now });
    }

    /// OK on the skip button. Over the end it plays the next episode, or leaves after the last (`Nav::Back`), the
    /// episode counted as watched to its end.
    fn skip(&mut self, worker: &Worker, playback: &Playback) -> Nav {
        let ending = self.skip_active.and_then(|index| self.skips.get(index)).is_some_and(Self::ending);
        if ending {
            let end = playback.status().duration;
            match self.next.clone() {
                Some(Some(card)) => {
                    self.change(worker, card, end);
                    return Nav::Stay;
                }
                Some(None) => return self.leave_at(worker, end),
                None => {}
            }
        }
        if let Some(event) = self.skip_active.and_then(|index| self.skips.get(index)) {
            // a few seconds before the end, where there are that many, so nothing after it is lost
            let to = if event.end - event.start > 5.0 { event.end - 5.0 } else { event.end };
            playback.seek(Duration::from_secs_f32(to.max(0.0)));
            self.jump = None;
        }
        self.skip_dismissed = self.skip_active;
        self.skip_alone = None;
        self.controls = false;
        self.set_focus(Focus::Button(Control::PlayPause));
        Nav::Stay
    }

    /// Whether the skip button shows without the controls: for its first `skip_for` seconds, or all of the end.
    fn skip_alone_shows(&self) -> bool {
        let Some(event) = self.skip_active.and_then(|index| self.skips.get(index)) else { return false };
        self.skip_alone.is_some_and(|at| Self::ending(event) || at.elapsed().as_secs_f32() < self.skip_for)
    }

    fn activate(&mut self, control: Control, playback: &Playback, env: &mut Env) {
        match control {
            Control::Info => self.info = true,
            Control::Watched => {
                self.send(env.worker, Command::MarkWatched { id: self.card.id.clone(), season: false });
                self.ask_adjacent(env.worker, true);
            }
            Control::ThumbDown | Control::ThumbUp => {
                let thumb = if control == Control::ThumbUp { "up" } else { "down" };
                let rating = if self.rating.as_deref() == Some(thumb) { None } else { Some(thumb.to_string()) };
                self.rating = rating.clone();
                self.send(env.worker, Command::RateEpisode { id: self.card.id.clone(), rating });
            }
            Control::Previous => {
                if playback.status().position > RESTART_AFTER {
                    playback.seek(Duration::ZERO);
                    playback.resume();
                    self.jump = None;
                } else {
                    self.ask_adjacent(env.worker, false);
                }
            }
            Control::PlayPause => self.toggle(playback),
            Control::Next => self.ask_adjacent(env.worker, true),
            Control::Subtitles => self.open_menu(MenuKind::Subtitles, env.state),
            Control::SubtitleStyle => self.open_menu(MenuKind::SubtitleStyle, env.state),
            Control::Audio => self.open_menu(MenuKind::Audio, env.state),
            Control::Quality => self.open_menu(MenuKind::Quality, env.state),
        }
    }

    // ---- menus ----

    fn open_menu(&mut self, kind: MenuKind, state: &State) {
        match kind {
            MenuKind::SubtitleStyle => {
                let lines = [SIZE_LINE, TIMING_LINE, COLOUR_LINE].map(String::from).to_vec();
                self.menu = Some(Menu::new(kind, lines, usize::MAX));
                return;
            }
            MenuKind::SubtitleSize | MenuKind::SubtitleTiming | MenuKind::SubtitleColour => {
                return self.open_subtitle_menu(kind, state);
            }
            _ => {}
        }
        let Some(tracks) = self.playback.as_ref().map(|playback| &playback.tracks) else { return };
        let (options, current): (Vec<String>, String) = match kind {
            MenuKind::Subtitles => {
                let options = std::iter::once("off".to_string()).chain(tracks.languages()).collect();
                let current = self.drawn_sub.as_ref().map(|sub| sub.locale.clone()).or_else(|| tracks.subtitle.clone());
                (options, current.unwrap_or_else(|| "off".into()))
            }
            MenuKind::Audio => (tracks.audios.iter().map(|(code, _)| code.clone()).collect(), tracks.audio.clone()),
            MenuKind::Quality => {
                let current = &state.settings.video_quality;
                let current = if QUALITIES.contains(&current.as_str()) { current.clone() } else { "adaptive".into() };
                (QUALITIES.iter().map(|value| value.to_string()).collect(), current)
            }
            _ => return,
        };
        let selected = options.iter().position(|value| *value == current).unwrap_or(0);
        self.menu = Some(Menu::new(kind, options, selected));
    }

    /// The size or timing menu, over the subtitles button.
    fn open_subtitle_menu(&mut self, kind: MenuKind, state: &State) {
        let (options, current) = match kind {
            MenuKind::SubtitleSize => (subtitle_sizes(), state.settings.subtitle_size.clone()),
            MenuKind::SubtitleColour => (subtitle_colours(), state.settings.subtitle_colour.clone()),
            _ => (subtitle_delays(), state.settings.subtitle_delay_ms.to_string()),
        };
        let options: Vec<String> = options.into_iter().map(|(value, _)| value).collect();
        let selected = options.iter().position(|value| *value == current).unwrap_or(options.len() / 2);
        self.menu = Some(Menu::new(kind, options, selected));
    }

    /// Back to the subtitle settings menu from one of its menus, on the line that opened it.
    fn back_to_style(&mut self, from: MenuKind, state: &State) {
        self.open_menu(MenuKind::SubtitleStyle, state);
        let line = match from {
            MenuKind::SubtitleSize => SIZE_LINE,
            MenuKind::SubtitleColour => COLOUR_LINE,
            _ => TIMING_LINE,
        };
        if let Some(menu) = self.menu.as_mut()
            && let Some(index) = menu.options.iter().position(|value| value == line)
        {
            menu.focus = index;
            menu.keep_in_view();
        }
    }

    /// The subtitles drawn as the focus of the size, timing or colour menu says, for now (else as saved).
    fn preview_subtitles(&mut self, settings: &super::settings::Settings) {
        self.subtitle_scale = settings.subtitle_scale();
        self.subtitle_delay_ms = settings.subtitle_delay_ms;
        self.subtitle_colour = subtitle_colour_of(&settings.subtitle_colour);
        let Some(menu) = &self.menu else { return };
        let value = &menu.options[menu.focus];
        match menu.kind {
            MenuKind::SubtitleSize => self.subtitle_scale = subtitle_scale_of(value),
            MenuKind::SubtitleTiming => self.subtitle_delay_ms = value.parse().unwrap_or(0),
            MenuKind::SubtitleColour => self.subtitle_colour = subtitle_colour_of(value),
            _ => {}
        }
    }

    fn menu_key(&mut self, key: Key, env: &mut Env) {
        let Some(menu) = self.menu.as_mut() else { return };
        let kind = menu.kind;
        let sub = matches!(kind, MenuKind::SubtitleSize | MenuKind::SubtitleTiming | MenuKind::SubtitleColour);
        match key {
            Key::Up | Key::Down => {
                menu.focus = if key == Key::Up {
                    menu.focus.saturating_sub(1)
                } else {
                    (menu.focus + 1).min(menu.options.len().saturating_sub(1))
                };
                menu.keep_in_view();
                if sub {
                    self.preview_subtitles(&env.state.settings);
                }
            }
            Key::Ok => {
                let (value, changed) = (menu.options[menu.focus].clone(), menu.focus != menu.selected);
                self.menu = None;
                match value.as_str() {
                    SIZE_LINE if kind == MenuKind::SubtitleStyle => self.open_subtitle_menu(MenuKind::SubtitleSize, env.state),
                    TIMING_LINE if kind == MenuKind::SubtitleStyle => self.open_subtitle_menu(MenuKind::SubtitleTiming, env.state),
                    COLOUR_LINE if kind == MenuKind::SubtitleStyle => self.open_subtitle_menu(MenuKind::SubtitleColour, env.state),
                    _ if sub => {
                        if changed {
                            self.choose(kind, value, env);
                        }
                        self.back_to_style(kind, env.state);
                    }
                    _ if changed => self.choose(kind, value, env),
                    _ => {}
                }
            }
            // the size or timing goes back as it was; Back returns to the subtitles menu
            Key::Back if sub => {
                self.menu = None;
                self.preview_subtitles(&env.state.settings);
                self.back_to_style(kind, env.state);
            }
            Key::Back | Key::Left | Key::Right => {
                self.menu = None;
                if sub {
                    self.preview_subtitles(&env.state.settings);
                }
            }
            _ => {}
        }
    }

    fn choose(&mut self, kind: MenuKind, value: String, env: &mut Env) {
        match kind {
            MenuKind::Subtitles => self.choose_subtitles(env.worker, value),
            MenuKind::Audio => {
                let id = self
                    .playback
                    .as_ref()
                    .and_then(|playback| playback.tracks.audios.iter().find(|(code, _)| *code == value))
                    .map(|(_, id)| id.clone());
                self.wanted.audio = Some(value);
                self.reopen(env.worker, id);
            }
            MenuKind::SubtitleSize => {
                env.state.settings.subtitle_size = value;
                env.state.settings.save();
                self.subtitle_scale = env.state.settings.subtitle_scale();
            }
            MenuKind::SubtitleTiming => {
                env.state.settings.subtitle_delay_ms = value.parse().unwrap_or(0);
                env.state.settings.save();
                self.subtitle_delay_ms = env.state.settings.subtitle_delay_ms;
            }
            MenuKind::SubtitleColour => {
                self.subtitle_colour = subtitle_colour_of(&value);
                env.state.settings.subtitle_colour = value;
                env.state.settings.save();
            }
            MenuKind::SubtitleStyle => {}
            MenuKind::Quality => {
                let (height, adaptive) = (max_height(&value), value == "adaptive");
                env.state.settings.video_quality = value;
                env.state.settings.save();
                if height != self.wanted.max_height || adaptive != self.wanted.adaptive {
                    self.wanted.max_height = height;
                    self.wanted.adaptive = adaptive;
                    self.reopen(env.worker, None);
                }
            }
        }
    }

    // ---- drawing ----

    fn title(&self) -> String {
        match &self.card.episode {
            Some(episode) if !episode.number.is_empty() => {
                format!("{} - {} - {}", self.card.title, tr!("E{}", episode.number), episode.name)
            }
            Some(episode) if !episode.name.is_empty() => format!("{} - {}", self.card.title, episode.name),
            _ => self.card.title.clone(),
        }
    }

    /// The title without the episode's name, which can give the story away: "One Piece - E1164".
    fn short_title(&self) -> String {
        match &self.card.episode {
            Some(episode) if !episode.number.is_empty() => format!("{} - {}", self.card.title, tr!("E{}", episode.number)),
            _ => self.card.title.clone(),
        }
    }

    /// Before the picture: black, the series and the episode's number where the controls' title will be (not the
    /// episode's name: no spoilers before it plays) and a spinner, or why it can't play. `k` fades it all, over the
    /// video once it starts.
    fn draw_loading(&self, ui: &mut Ui, failed: Option<&str>, k: f32) {
        let screen = Rect::new(0.0, 0.0, SCREEN_W, SCREEN_H);
        ui.gfx.rect(screen, 0.0, Color(0.0, 0.0, 0.0, k));
        ui.gfx.text(Font::SemiBold, 42.0, SIDE, TITLE_Y, &self.short_title(), TEXT.alpha(k), Some(SCREEN_W - 2.0 * SIDE));
        if let Some(message) = failed {
            match self.stopped_at {
                Some(at) => {
                    ui.gfx.text(Font::SemiBold, 28.0, SIDE, BAR_Y - 10.0, t("Playback stopped"), TEXT, None);
                    let hint = tr!("OK to resume from {} · Back to return", clock(at));
                    ui.gfx.text(Font::Regular, 24.0, SIDE, BAR_Y + 34.0, &hint, MUTED, None);
                }
                None => {
                    ui.gfx.text(Font::SemiBold, 28.0, SIDE, BAR_Y - 10.0, t("Couldn’t play this"), TEXT, None);
                    ui.gfx.text(Font::Regular, 24.0, SIDE, BAR_Y + 34.0, message, MUTED, Some(SCREEN_W - 2.0 * SIDE));
                    ui.gfx.text(Font::Regular, 22.0, SIDE, BAR_Y + 80.0, t("OK to try again · Back to return"), DIM, None);
                }
            }
            return;
        }
        let status = if self.wanted.from > Duration::from_secs(5) {
            tr!("Resuming from {}", clock(self.wanted.from))
        } else {
            t("Loading…").to_string()
        };
        ui.gfx.text(Font::Regular, 26.0, SIDE, TITLE_Y + 62.0, &status, MUTED.alpha(k), None);
        spinner(ui, SCREEN_W / 2.0, SCREEN_H / 2.0, k);
    }

    /// The seek thumbnail for where the bar is being moved to (the one shown last while it decodes), with the
    /// ones beside it asked for ahead.
    fn scrub_thumb(&mut self, ui: &mut Ui) -> Option<crate::gfx::Texture> {
        let jump = self.jump.filter(|_| self.focus == Focus::Bar && self.controls)?;
        let (key, times) = self.thumbs.as_ref()?;
        let ms = jump.to.as_millis().min(u32::MAX as u128) as u32;
        let index = times.partition_point(|time| *time <= ms).saturating_sub(1);
        let link = |index: usize| format!("bif:{key}:{index}");
        for near in [index + 1, index.wrapping_sub(1), index + 2, index.wrapping_sub(2)] {
            if near < times.len() {
                ui.images.prefetch(ui.worker, &link(near), THUMB_W as u32);
            }
        }
        match ui.images.get(ui.worker, &link(index), THUMB_W as u32) {
            Some(texture) => {
                self.thumb_shown = Some(index);
                Some(texture)
            }
            None => self.thumb_shown.and_then(|shown| ui.images.get(ui.worker, &link(shown), THUMB_W as u32)),
        }
    }

    /// The subtitle lines on screen at `at`: dialogue at the bottom (above the controls while they show), signs at
    /// the top, white with a dark outline.
    fn draw_subtitles(&self, ui: &mut Ui, at: Duration) {
        let Some((_, track)) = &self.subs else { return };
        let size = 46.0 * self.subtitle_scale;
        let line_h = size * 1.3;
        let max_w = SCREEN_W - 2.0 * 160.0;
        let mut bottom_lines = Vec::new();
        let mut top_lines = Vec::new();
        for cue in track.at(at) {
            let lines = if cue.top { &mut top_lines } else { &mut bottom_lines };
            for line in cue.text.lines() {
                lines.extend(ui.gfx.wrap(Font::SemiBold, size, line, max_w, 4));
            }
        }
        if bottom_lines.is_empty() && top_lines.is_empty() {
            return;
        }
        // above the title and bar while the controls show, low on the picture while they don't
        let lowest = SCREEN_H - 72.0 - (SCREEN_H - 72.0 - self.y(TITLE_Y) + 32.0) * self.shown;
        let first = lowest - line_h * bottom_lines.len() as f32;
        for (index, line) in bottom_lines.iter().enumerate() {
            outlined(ui, line, size, first + index as f32 * line_h, self.subtitle_colour);
        }
        for (index, line) in top_lines.iter().enumerate() {
            outlined(ui, line, size, 64.0 + index as f32 * line_h, self.subtitle_colour);
        }
    }

    fn draw_controls(&self, ui: &mut Ui, position: Duration, duration: Duration, paused: bool, k: f32, thumb: Option<crate::gfx::Texture>) {
        fade_bottom(ui, self.y(FADE_TOP), 0.8, k);
        let shown = self.jump.map_or(position, |jump| jump.to);
        let times = format!("{} / {}", clock(shown), clock(duration));
        let (title_size, times_size) = (self.size(42.0), self.size(24.0));
        let times_w = ui.gfx.measure(Font::Regular, times_size, &times);
        let title_w = SCREEN_W - 2.0 * SIDE - times_w - self.size(48.0);
        let scrubbing = self.focus == Focus::Bar && self.jump.is_some();
        // the time over the knob takes the title's place while the bar is moved
        let title_y = self.y(TITLE_Y);
        if !scrubbing {
            ui.gfx.text(Font::SemiBold, title_size, SIDE, title_y, &self.title(), TEXT.alpha(k), Some(title_w));
        }
        // the times stand on the title's baseline
        let baseline = title_y + ui.gfx.ascent(Font::SemiBold, title_size);
        let times_y = baseline - ui.gfx.ascent(Font::Regular, times_size);
        ui.gfx.text(Font::Regular, times_size, SCREEN_W - SIDE - times_w, times_y, &times, Color(0.8, 0.8, 0.8, k), None);

        // the bar: white over a translucent track
        let (bar_y, bar_h) = (self.y(BAR_Y), self.size(BAR_H));
        let width = SCREEN_W - 2.0 * SIDE;
        let share = if duration.is_zero() { 0.0 } else { (shown.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0) };
        if self.controls {
            // a generous strip around the thin bar; a click goes where it is along it
            ui.hit(Rect::new(SIDE, bar_y - self.size(22.0), width, bar_h + self.size(44.0)), Spot::new(BAR_AREA, 0, 0));
        }
        ui.gfx.rect(Rect::new(SIDE, bar_y, width, bar_h), bar_h / 2.0, Color(1.0, 1.0, 1.0, 0.3 * k));
        ui.gfx.rect(Rect::new(SIDE, bar_y, (width * share).max(bar_h), bar_h), bar_h / 2.0, Color(0.96, 0.96, 0.97, 0.85 * k));
        let knob_x = SIDE + width * share;
        if self.focus == Focus::Bar && self.controls {
            let d = self.size(if self.jump.is_some() { 40.0 } else { 26.0 });
            let cy = bar_y + bar_h / 2.0;
            ui.gfx.rect(Rect::new(knob_x - d / 2.0, cy - d / 2.0 + 3.0, d, d), d / 2.0, Color(0.0, 0.0, 0.0, 0.35 * k));
            ui.gfx.rect(Rect::new(knob_x - d / 2.0, cy - d / 2.0, d, d), d / 2.0, Color(1.0, 1.0, 1.0, k));
            if scrubbing && let Some(texture) = thumb {
                let (w, h) = (self.size(THUMB_W), self.size(THUMB_H));
                let x = (knob_x - w / 2.0).clamp(SIDE, SCREEN_W - SIDE - w);
                let r = Rect::new(x, bar_y - self.size(86.0) - h, w, h);
                ui.gfx.rect(Rect::new(r.x - 2.0, r.y + 4.0, r.w + 4.0, r.h + 6.0), 16.0, Color(0.0, 0.0, 0.0, 0.35 * k));
                ui.gfx.image(&texture, r, 12.0, k);
                ui.gfx.ring(r, 12.0, 1.5, Color(1.0, 1.0, 1.0, 0.30 * k));
            }
            if scrubbing {
                let label = clock(shown);
                let size = self.size(26.0);
                let w = ui.gfx.measure(Font::SemiBold, size, &label) + self.size(36.0);
                let x = (knob_x - w / 2.0).clamp(SIDE, SCREEN_W - SIDE - w);
                let r = Rect::new(x, bar_y - self.size(74.0), w, self.size(50.0));
                ui.gfx.rect(r, r.h / 2.0, Color(0.141, 0.141, 0.165, 0.92 * k));
                ui.gfx.text(Font::SemiBold, size, r.x + self.size(18.0), r.y + self.size(9.0), &label, TEXT.alpha(k), None);
            }
        }

        // the buttons
        let order = self.order();
        for (control, cx) in self.layout() {
            let focused = self.controls && self.focus == Focus::Button(control);
            if self.controls && let Some(index) = order.iter().position(|c| *c == control) {
                let (button, y) = (self.size(BUTTON), self.y(ROW_Y));
                ui.hit(Rect::new(cx - button / 2.0 - 4.0, y - 4.0, button + 8.0, button + 8.0), Spot::new(BUTTON_AREA, 0, index));
            }
            let (icon, selected) = match control {
                Control::Info => (Icon::Info, false),
                Control::Watched => (Icon::CheckCircle, false),
                Control::ThumbDown if self.rating.as_deref() == Some("down") => (Icon::ThumbsDown, true),
                Control::ThumbDown => (Icon::ThumbsDownOutline, false),
                Control::ThumbUp if self.rating.as_deref() == Some("up") => (Icon::ThumbsUp, true),
                Control::ThumbUp => (Icon::ThumbsUpOutline, false),
                Control::Previous => (Icon::PrevEpisode, false),
                Control::PlayPause if paused => (Icon::Play, false),
                Control::PlayPause => (Icon::Pause, false),
                Control::Next => (Icon::NextEpisode, false),
                Control::Subtitles => (Icon::Bubble, false),
                Control::SubtitleStyle => (Icon::TextSize, false),
                Control::Audio => (Icon::Speaker, false),
                Control::Quality => (Icon::Gear, false),
            };
            let (row_y, button) = (self.y(ROW_Y), self.size(BUTTON));
            draw_button(ui, cx, row_y + button / 2.0, button, icon, focused, selected, k);
        }
    }

    /// A jump with the controls hidden: where it goes, top left.
    fn draw_jump(&self, ui: &mut Ui, forward: bool) {
        let Some(jump) = self.jump else { return };
        let label = clock(jump.to);
        let w = 18.0 + 34.0 + 12.0 + ui.gfx.measure(Font::Bold, 34.0, &label) + 22.0;
        let r = Rect::new(30.0, 30.0, w, 60.0);
        ui.gfx.rect(r, 30.0, Color(0.29, 0.29, 0.29, 0.7));
        ui.gfx.icon(if forward { Icon::Skip } else { Icon::Rewind }, r.x + 18.0, r.y + 13.0, 34.0, TEXT);
        ui.gfx.text(Font::Bold, 34.0, r.x + 18.0 + 34.0 + 12.0, r.y + 9.0, &label, TEXT, None);
    }

    fn draw_skip(&self, ui: &mut Ui, event: &SkipEvent, k: f32) {
        let (label, icon) = self.skip_look(event);
        let w = 44.0 + 32.0 + 14.0 + ui.gfx.measure(Font::Bold, 30.0, label) + 44.0;
        // over the bottom edge, or above the title while the controls show
        let low = SCREEN_H - 60.0 - SKIP_H;
        let high = self.y(TITLE_Y) - 36.0 - SKIP_H;
        let y = low + (high - low) * self.shown;
        let focused = self.focus == Focus::Skip;
        let r = Rect::new(SCREEN_W - PAD - w, y, w, SKIP_H);
        ui.hit(r, Spot::new(SKIP_AREA, 0, 0));
        let r = if focused { r.scaled(1.08) } else { r };
        // a soft shadow under it
        for (grow, drop, alpha) in [(6.0, 10.0, 0.08), (3.0, 6.0, 0.10), (0.0, 3.0, 0.12)] {
            ui.gfx.rect(Rect::new(r.x - grow, r.y + drop - grow, r.w + 2.0 * grow, r.h + 2.0 * grow), r.h / 2.0 + grow, Color(0.0, 0.0, 0.0, alpha * k));
        }
        ui.gfx.rect(r, r.h / 2.0, if focused { Color(1.0, 1.0, 1.0, 1.0) } else { Color(0.96, 0.96, 0.97, 0.92) }.alpha(k));
        let size = if focused { 32.0 * 1.08 } else { 32.0 };
        let text_size = if focused { 30.0 * 1.08 } else { 30.0 };
        let x = r.x + r.h * 0.52;
        ui.gfx.icon(icon, x, r.y + (r.h - size) / 2.0, size, BG.alpha(k));
        ui.gfx.text(Font::Bold, text_size, x + size + 14.0, r.y + r.h / 2.0 - text_size * 0.62, label, BG.alpha(k), None);
    }

    fn draw_menu(&self, ui: &mut Ui, menu: &Menu, state: &State) {
        let control = match menu.kind {
            MenuKind::Subtitles => Control::Subtitles,
            MenuKind::SubtitleStyle | MenuKind::SubtitleSize | MenuKind::SubtitleTiming | MenuKind::SubtitleColour => {
                Control::SubtitleStyle
            }
            MenuKind::Audio => Control::Audio,
            MenuKind::Quality => Control::Quality,
        };
        let title = match menu.kind {
            MenuKind::SubtitleSize => t("Subtitle size"),
            MenuKind::SubtitleTiming => t("Subtitle timing"),
            MenuKind::SubtitleColour => t("Subtitle colour"),
            _ => control.name(false),
        };
        let cx = self.layout().iter().find(|(c, _)| *c == control).map_or(SCREEN_W - SIDE, |(_, x)| *x);
        let row_h = 60.0;
        let visible = menu.options.len().min(MENU_LINES);
        let first = menu.first;
        let labels: Vec<String> = menu.options.iter().map(|value| option_name(menu.kind, value)).collect();
        // the size and timing lines say what they're set to, after the name
        let value_of = |value: &str| match value {
            SIZE_LINE => subtitle_sizes().into_iter().find(|(v, _)| *v == state.settings.subtitle_size).map(|(_, label)| label),
            TIMING_LINE => {
                let ms = state.settings.subtitle_delay_ms.to_string();
                subtitle_delays().into_iter().find(|(v, _)| *v == ms).map(|(_, label)| label)
            }
            COLOUR_LINE => {
                subtitle_colours().into_iter().find(|(v, _)| *v == state.settings.subtitle_colour).map(|(_, label)| label)
            }
            _ => None,
        };
        let widest = menu
            .options
            .iter()
            .zip(&labels)
            .map(|(value, label)| {
                let after = value_of(value).map_or(0.0, |v| ui.gfx.measure(Font::Regular, 24.0, &v) + 40.0);
                ui.gfx.measure(Font::Regular, 27.0, label) + after
            })
            .fold(0.0, f32::max);
        let w = (widest + 110.0).clamp(360.0, 640.0);
        let h = 12.0 + 48.0 + visible as f32 * row_h + 12.0;
        let x = (cx - w / 2.0).clamp(PAD, SCREEN_W - PAD - w);
        let panel = Rect::new(x, self.y(ROW_Y) - 20.0 - h, w, h);
        ui.hit_as(panel, Spot::new(MENU_AREA, 0, usize::MAX), Act::Nothing);
        ui.gfx.rect(Rect::new(panel.x, panel.y + 8.0, panel.w, panel.h), 24.0, Color(0.0, 0.0, 0.0, 0.35));
        ui.gfx.rect(panel.inset(-1.0), 25.0, Color(1.0, 1.0, 1.0, 0.10));
        ui.gfx.rect(panel, 24.0, Color(0.141, 0.141, 0.165, 0.96));
        // the button's name
        ui.gfx.text(Font::SemiBold, 20.0, panel.x + 30.0, panel.y + 22.0, &title.to_uppercase(), DIM, None);
        for (slot, index) in (first..first + visible).enumerate() {
            let r = Rect::new(panel.x + 12.0, panel.y + 60.0 + slot as f32 * row_h, panel.w - 24.0, row_h - 4.0);
            ui.hit(Rect::new(r.x, r.y - 2.0, r.w, row_h), Spot::new(MENU_AREA, 0, index));
            let focused = index == menu.focus;
            if focused {
                ui.gfx.rect(r, 14.0, TEXT);
            }
            let ink = if focused { BG } else { TEXT };
            let value = &menu.options[index];
            match value_of(value) {
                Some(set) => {
                    let soft = if focused { Color(0.043, 0.043, 0.055, 0.62) } else { MUTED };
                    let set_w = ui.gfx.measure(Font::Regular, 24.0, &set);
                    ui.gfx.icon(Icon::ChevronRight, r.x + r.w - 40.0, r.y + 18.0, 20.0, soft);
                    ui.gfx.text(Font::Regular, 24.0, r.x + r.w - 52.0 - set_w, r.y + 14.0, &set, soft, None);
                    ui.gfx.text(Font::Regular, 27.0, r.x + 18.0, r.y + 12.0, &labels[index], ink, Some(r.w - 90.0 - set_w));
                }
                None => {
                    ui.gfx.text(Font::Regular, 27.0, r.x + 18.0, r.y + 12.0, &labels[index], ink, Some(r.w - 70.0));
                    if index == menu.selected {
                        ui.gfx.icon(Icon::Check, r.x + r.w - 44.0, r.y + 16.0, 24.0, ink);
                    }
                }
            }
        }
    }

    /// What's playing, in a sheet from the bottom.
    fn draw_info(&self, ui: &mut Ui) {
        // a click anywhere closes it, as OK does
        ui.hit_as(Rect::new(0.0, 0.0, SCREEN_W, SCREEN_H), Spot::new(PICTURE_AREA, 0, 1), Act::Press(Key::Ok));
        ui.gfx.rect(Rect::new(0.0, 0.0, SCREEN_W, SCREEN_H), 0.0, Color(0.0, 0.0, 0.0, 0.45));
        let x = PAD * 2.0;
        let width = SCREEN_W - 4.0 * PAD;
        let named = self.card.episode.as_ref().is_some_and(|episode| !episode.name.is_empty());
        let lines = ui.gfx.wrap(Font::Regular, 26.0, &self.card.description, width, 4).len();
        let h = 52.0
            + if self.card.episode.is_some() { 44.0 } else { 0.0 }
            + 66.0
            + if named { 56.0 } else { 0.0 }
            + lines as f32 * 38.0
            + 64.0;
        let sheet = Rect::new(0.0, SCREEN_H - h, SCREEN_W, h + 40.0);
        ui.gfx.rect(sheet, 30.0, Color(0.11, 0.11, 0.13, 1.0));
        let mut y = sheet.y + 52.0;
        if let Some(episode) = &self.card.episode {
            let mut facts = Vec::new();
            if episode.season > 0 {
                facts.push(tr!("Season {}", episode.season));
            }
            if !episode.number.is_empty() {
                facts.push(tr!("Episode {}", episode.number));
            }
            if episode.duration_secs > 0 {
                facts.push(tr!("{} min", (episode.duration_secs + 30) / 60));
            }
            ui.gfx.text(Font::SemiBold, 22.0, x, y, &facts.join("  ·  ").to_uppercase(), DIM, Some(width));
            y += 44.0;
        }
        ui.gfx.text(Font::Bold, 46.0, x, y, &self.card.title, TEXT, Some(width));
        y += 66.0;
        if let Some(episode) = self.card.episode.as_ref().filter(|episode| !episode.name.is_empty()) {
            ui.gfx.text(Font::SemiBold, 30.0, x, y, &episode.name, TEXT, Some(width));
            y += 56.0;
        }
        if !self.card.description.is_empty() {
            ui.gfx.paragraph(Font::Regular, 26.0, x, y, &self.card.description, MUTED, width, 4, 38.0);
        }
    }

    fn draw_notice(&mut self, ui: &mut Ui) {
        let Some((text, at)) = &self.notice else { return };
        if at.elapsed() > Duration::from_millis(3000) {
            self.notice = None;
            return;
        }
        let text = text.get();
        let w = ui.gfx.measure(Font::Regular, 24.0, &text) + 64.0;
        let r = Rect::new((SCREEN_W - w) / 2.0, 48.0, w, 64.0);
        ui.gfx.rect(r, 32.0, SURFACE.alpha(0.96));
        ui.gfx.text(Font::Regular, 24.0, r.x + 32.0, r.y + 17.0, &text, TEXT, None);
    }
}

impl Drop for PlayerPage {
    fn drop(&mut self) {
        // the playback stops with the last reference to it (this page's)
        self.playback = None;
        platform::want_video_window(false);
    }
}

impl Page for PlayerPage {
    fn shown(&mut self, env: &mut Env) {
        if self.requested.is_some() || self.playback.is_some() {
            return;
        }
        self.previews = env.state.settings.previews;
        self.skip_for = env.state.settings.skip_for as f32;
        self.scale = if env.state.settings.small_controls { SMALL_CONTROLS } else { 1.0 };
        let profile = env.state.account.profile();
        self.wanted.audio = env.state.account.audio();
        self.wanted.subtitles = profile.map(|profile| profile.subtitle_language.clone()).filter(|s| !s.is_empty());
        self.wanted.max_height = max_height(&env.state.settings.video_quality);
        self.wanted.adaptive = env.state.settings.video_quality == "adaptive";
        self.wanted.drawn = env.state.settings.subtitles != "hardsub";
        self.subtitle_scale = env.state.settings.subtitle_scale();
        self.subtitle_delay_ms = env.state.settings.subtitle_delay_ms;
        self.subtitle_colour = subtitle_colour_of(&env.state.settings.subtitle_colour);
        if self.card.kind == Kind::Episode {
            self.send(env.worker, Command::EpisodeRating(self.card.id.clone()));
        }
        let id = self.card.id.clone();
        self.play(env.worker, id);
    }

    fn event(&mut self, event: &Event, env: &mut Env) {
        match event {
            Event::Playback(id, request, playback)
                if *request == self.request && self.requested.as_ref() == Some(id) && self.playback.is_none() =>
            {
                self.playback = Some(playback.clone());
                self.held_stream = None;
                self.draw_subtitles_from(env.worker, playback.tracks.drawn.clone());
                self.saved_at = Instant::now();
                self.activity = Instant::now();
                self.prefetch_next(env.worker);
                let version = playback.tracks.id.clone();
                if self.skips_for != version {
                    self.skips.clear();
                    self.skips_for = version.clone();
                    self.send(env.worker, Command::SkipEvents(version));
                }
            }
            Event::PlaybackFailed(id, request, message) if *request == self.request && self.requested.as_ref() == Some(id) => {
                self.failed_to_start(message.clone())
            }
            Event::Subtitles(url, track) if self.drawn_sub.as_ref().is_some_and(|sub| sub.url == *url) => {
                self.subs = Some((url.clone(), track.clone()));
            }
            Event::SubtitlesFailed(url) if self.drawn_sub.as_ref().is_some_and(|sub| sub.url == *url) => {
                let locale = self.drawn_sub.take().map(|sub| sub.locale).unwrap_or_default();
                let burnable =
                    self.playback.as_ref().is_some_and(|playback| playback.tracks.subtitles.iter().any(|l| *l == locale));
                if burnable {
                    // burned into the picture instead, for this episode
                    eprintln!("crunchy: the {locale} subtitle file couldn't be read; burned in instead");
                    self.wanted.drawn = false;
                    self.reopen(env.worker, None);
                } else {
                    self.say(Text::Key("Couldn’t load the subtitles"));
                }
            }
            Event::SkipEvents(id, events) if *id == self.skips_for => {
                let parts: Vec<String> = events.iter().map(|e| format!("{} {:.0}-{:.0} s", e.kind, e.start, e.end)).collect();
                eprintln!("crunchy: skip events: {}", parts.join(", "));
                self.skips = events.clone();
            }
            Event::Bif { key, times } if self.thumbs_asked.as_ref() == Some(key) => {
                self.thumbs = Some((key.clone(), times.clone()));
            }
            Event::EpisodeRating(id, rating) if *id == self.card.id => self.rating = rating.clone(),
            Event::Adjacent { id, forward, failed: true, .. } if *id == self.card.id => {
                // unknown, not "none": the end asks again; a button press says it couldn't
                if *forward {
                    self.next_asked = false;
                }
                if self.adjacent == Some(*forward) {
                    self.adjacent = None;
                    if self.ended_at.is_some() {
                        self.done = true;
                    } else {
                        self.say(Text::Key("Couldn’t load the episode"));
                    }
                }
            }
            Event::Adjacent { id, forward, card, failed: false } if *id == self.card.id => {
                // the last episode can answer with itself
                let card = card.clone().filter(|card| card.id != self.card.id);
                if *forward {
                    self.next = Some(card.clone());
                    // looked up ahead, so it starts sooner when this one ends
                    if let Some(next) = &card {
                        self.send(env.worker, Command::Warm { id: next.id.clone(), audio: self.wanted.audio.clone() });
                    }
                }
                if self.adjacent == Some(*forward) {
                    self.adjacent = None;
                    self.go(env.worker, *forward, card);
                }
            }
            _ => {}
        }
    }

    fn moved(&mut self) -> bool {
        // the pointer moving is someone using the controls: up they come, and they stay while it moves
        self.activity = Instant::now();
        self.last_key = Some(self.activity);
        let hidden = !self.controls;
        if self.started && self.failed.is_none() && !self.info {
            self.show_controls();
        }
        hidden && self.controls
    }

    fn hover(&mut self, spot: Spot) {
        if self.info {
            return;
        }
        if let Some(menu) = self.menu.as_mut() {
            if spot.area == MENU_AREA && spot.index < menu.options.len() && menu.focus != spot.index {
                menu.focus = spot.index;
                menu.keep_in_view();
                let value = menu.options[menu.focus].clone();
                // as the arrows do: the subtitles show it
                match menu.kind {
                    MenuKind::SubtitleSize => self.subtitle_scale = subtitle_scale_of(&value),
                    MenuKind::SubtitleTiming => self.subtitle_delay_ms = value.parse().unwrap_or(0),
                    MenuKind::SubtitleColour => self.subtitle_colour = subtitle_colour_of(&value),
                    _ => {}
                }
            }
            return;
        }
        if !self.controls && spot.area != SKIP_AREA {
            return;
        }
        match spot.area {
            BUTTON_AREA => {
                if let Some(control) = self.order().get(spot.index).copied() {
                    self.set_focus(Focus::Button(control));
                }
            }
            BAR_AREA => self.set_focus(Focus::Bar),
            SKIP_AREA if self.skip_active.is_some() => self.set_focus(Focus::Skip),
            _ => {}
        }
    }

    fn click(&mut self, spot: Spot, at: (f32, f32), env: &mut Env) -> Option<Nav> {
        self.activity = Instant::now();
        self.last_key = Some(self.activity);
        if self.menu.is_some() && spot.area != MENU_AREA {
            // beside an open menu: it closes, as Back does (the size and timing go back as they were)
            self.menu_key(Key::Back, env);
            if self.menu.is_some() {
                self.menu_key(Key::Back, env);
            }
            return Some(Nav::Stay);
        }
        let playback = self.playback.clone().filter(|_| self.started && self.failed.is_none());
        match spot.area {
            // the bar: the video goes where the click is along it
            BAR_AREA => {
                let playback = playback?;
                let duration = playback.status().duration;
                let to = duration.mul_f32(at.0.clamp(0.0, 1.0)).min(duration.saturating_sub(Duration::from_secs(1)));
                self.jump = None;
                self.seek_to(&playback, to);
                Some(Nav::Stay)
            }
            // the picture: play/pause (before the picture, or after it stopped, it's OK: try again, resume)
            PICTURE_AREA => {
                let playback = playback?;
                self.toggle(&playback);
                Some(Nav::Stay)
            }
            _ => None,
        }
    }

    fn key(&mut self, key: Key, env: &mut Env) -> Nav {
        self.activity = Instant::now();
        self.last_key = Some(self.activity);
        if self.info {
            if matches!(key, Key::Back | Key::Ok) {
                self.info = false;
            }
            return Nav::Stay;
        }
        if self.menu.is_some() {
            self.menu_key(key, env);
            return Nav::Stay;
        }
        // stopped after playing: OK (or Play) opens it again where it was
        if self.failed.is_some()
            && let Some(at) = self.stopped_at
            && matches!(key, Key::Ok | Key::Other(207) | Key::Other(164))
        {
            let id = self.playback.as_ref().map_or_else(|| self.card.id.clone(), |playback| playback.tracks.id.clone());
            self.stopped_at = None;
            self.wanted.from = at;
            self.play(env.worker, id);
            return Nav::Stay;
        }
        // couldn't start: OK tries again
        if self.failed.is_some() && self.stopped_at.is_none() && key == Key::Ok {
            self.retries = 0;
            let id = self.requested.clone().unwrap_or_else(|| self.card.id.clone());
            self.play(env.worker, id);
            return Nav::Stay;
        }
        let Some(playback) = self.playback.clone().filter(|_| self.started && self.failed.is_none()) else {
            return if key == Key::Back { self.leave(env.worker) } else { Nav::Stay };
        };
        // the remote's media keys, where it has them (evdev codes)
        match key {
            Key::Other(164) => self.toggle(&playback),
            Key::Other(207) => playback.resume(),
            Key::Other(119) => playback.pause(),
            Key::Other(208) => self.jump(&playback, true),
            Key::Other(168) => self.jump(&playback, false),
            Key::Other(128) => return self.leave(env.worker),
            _ => {}
        }
        if let Key::Other(_) = key {
            return Nav::Stay;
        }

        if self.focus == Focus::Skip {
            match key {
                Key::Ok => return self.skip(env.worker, &playback),
                // put away: from then on it only shows with the controls
                Key::Back => {
                    self.skip_alone = None;
                    self.controls = false;
                    self.set_focus(Focus::Button(self.last_button));
                }
                Key::Up => {}
                Key::Down => {
                    self.show_controls();
                    self.set_focus(Focus::Bar);
                }
                _ => {
                    self.set_focus(Focus::Button(self.last_button));
                    self.show_controls();
                }
            }
            return Nav::Stay;
        }
        if !self.controls {
            match key {
                Key::Left => self.jump(&playback, false),
                Key::Right => self.jump(&playback, true),
                Key::Back => return self.leave(env.worker),
                // OK over the picture: play/pause, like the remote's own key
                Key::Ok => self.toggle(&playback),
                _ => self.show_controls(),
            }
            return Nav::Stay;
        }
        match self.focus {
            Focus::Bar => match key {
                Key::Left => self.jump(&playback, false),
                Key::Right => self.jump(&playback, true),
                // OK on the bar goes where the knob was moved to, at once; otherwise it does nothing (play/pause is
                // the button below)
                Key::Ok => {
                    if let Some(jump) = self.jump.take() {
                        self.seek_to(&playback, jump.to);
                    }
                }
                Key::Up if self.skip_active.is_some() => self.set_focus(Focus::Skip),
                // nothing above the bar to go to: Up puts the controls away
                Key::Up => self.controls = false,
                Key::Down => self.set_focus(Focus::Button(self.last_button)),
                Key::Back => self.controls = false,
                _ => {}
            },
            Focus::Button(control) => match key {
                Key::Left | Key::Right => {
                    let order = self.order();
                    let index = order.iter().position(|c| *c == control).unwrap_or(0);
                    let next = if key == Key::Left { index.saturating_sub(1) } else { (index + 1).min(order.len() - 1) };
                    self.set_focus(Focus::Button(order[next]));
                }
                Key::Up => self.set_focus(Focus::Bar),
                Key::Ok => self.activate(control, &playback, env),
                Key::Back => self.controls = false,
                _ => {}
            },
            Focus::Skip => {}
        }
        Nav::Stay
    }

    fn draw(&mut self, ui: &mut Ui, state: &State, _focused: bool) {
        // under everything: the pointer anywhere brings the controls up, a click there is play/pause
        ui.hit(Rect::new(0.0, 0.0, SCREEN_W, SCREEN_H), Spot::new(PICTURE_AREA, 0, 0));
        if let Some(at) = self.retry_at
            && Instant::now() >= at
            && platform::foreground()
        {
            self.retry_at = None;
            let id = self.requested.clone().unwrap_or_else(|| self.card.id.clone());
            self.play(ui.worker, id);
        }
        if let Some(message) = self.failed.clone() {
            self.draw_loading(ui, Some(&message.get()), 1.0);
            return;
        }
        let Some(playback) = self.playback.clone() else {
            self.draw_loading(ui, None, 1.0);
            self.draw_notice(ui);
            return;
        };
        if let Some(jump) = self.jump
            && jump.at.elapsed() >= JUMP_SETTLE
        {
            self.seek_to(&playback, jump.to);
            self.jump = None;
        }
        let status = playback.status();
        let now = Instant::now();
        if self.clock.is_none_or(|(at, _)| at != status.position) {
            self.clock = Some((status.position, now));
        }
        let (shown, still_seeking) = shown_position(self.seeking, status.position, now);
        if !still_seeking {
            self.seeking = None;
        }
        if self.state_logged.as_ref() != Some(&status.state) {
            crunchy_player::debug_log!("crunchy: playback {:?} at {:?} of {:?}", status.state, status.position, status.duration);
            self.state_logged = Some(status.state.clone());
        }
        match &status.state {
            PlayState::Failed(message) => {
                eprintln!("crunchy: playback stopped: {message}");
                if !self.started {
                    self.failed_to_start(Text::Plain(message.clone()));
                    self.draw_loading(ui, None, 1.0);
                    return;
                }
                let at = self.jump.map_or(status.position, |jump| jump.to);
                self.stopped(ui.worker, at, Text::Plain(message.clone()), Instant::now());
                if self.playback.is_none() {
                    self.draw_loading(ui, None, 1.0);
                    self.draw_notice(ui);
                }
                return;
            }
            PlayState::Playing if !self.started => {
                self.started = true;
                self.retries = 0;
                self.started_at = Some(Instant::now());
                self.playing_since = Some(Instant::now());
                self.ever_played = true;
                eprintln!("crunchy: playing {:.1} s after it was asked for", self.opened_at.elapsed().as_secs_f32());
            }
            _ => {}
        }
        if !self.started {
            self.draw_loading(ui, None, 1.0);
            return;
        }
        match status.state {
            PlayState::Playing => self.was_playing = true,
            PlayState::Paused => self.was_playing = false,
            _ => {}
        }
        if self.resumes > 0 && self.playing_since.is_some_and(|since| since.elapsed() >= RESUMES_FORGOTTEN) {
            self.resumes = 0;
        }
        let paused = status.state == PlayState::Paused;
        if status.state == PlayState::Playing && self.saved_at.elapsed() >= SAVE_EVERY {
            self.save(ui.worker, status.position);
        }
        // the end: the next episode a moment later, or back to where the player was opened
        if status.state == PlayState::Ended {
            if self.ended_at.is_none() {
                self.ended_at = Some(Instant::now());
                self.save(ui.worker, status.duration);
            }
            if self.ended_at.is_some_and(|at| at.elapsed() >= NEXT_AFTER) && self.adjacent.is_none() && !self.done {
                if self.card.kind == Kind::Episode && !self.demo {
                    self.ask_adjacent(ui.worker, true);
                } else {
                    self.done = true;
                }
            }
        }

        // a skip button through the whole of what it skips: on its own when that starts, with the controls after
        let at = status.position.as_secs_f32();
        if let Some(event) = self.skip_dismissed.and_then(|index| self.skips.get(index))
            && at >= event.end
        {
            self.skip_dismissed = None;
        }
        let active = self
            .skips
            .iter()
            .position(|event| at > 0.0 && event.start <= at && at < event.end)
            .filter(|index| Some(*index) != self.skip_dismissed);
        if active != self.skip_active {
            self.skip_alone = active.map(|_| Instant::now());
            // coming up, it takes over from controls nobody is using (they show as the video starts)
            if active.is_some()
                && self.menu.is_none()
                && !self.info
                && self.jump.is_none()
                && !self.last_key.is_some_and(|at| at.elapsed() < HIDE_AFTER)
            {
                self.controls = false;
            } else if active.is_none() && self.focus == Focus::Skip {
                self.set_focus(Focus::Button(self.last_button));
            }
            self.skip_active = active;
        }

        if self.controls && !paused && self.menu.is_none() && self.jump.is_none() && self.activity.elapsed() >= HIDE_AFTER {
            self.controls = false;
        }
        // on its own it has the focus (unless a menu, the sheet or the arrows are in use); put away, it gives it back
        let alone = self.skip_alone_shows();
        if !self.controls && self.menu.is_none() && !self.info && self.jump.is_none() {
            if alone && self.focus != Focus::Skip {
                self.set_focus(Focus::Skip);
            } else if !alone && self.focus == Focus::Skip {
                self.set_focus(Focus::Button(self.last_button));
            }
        }
        let target = if self.skip_active.is_some() && !self.info && (alone || self.controls) { 1.0 } else { 0.0 };
        self.skip_shown += (target - self.skip_shown) * (1.0 - (-ui.dt * 9.0).exp());
        if (target - self.skip_shown).abs() < 0.01 {
            self.skip_shown = target;
        }
        // the information sheet covers them
        let target = if self.controls && !self.info { 1.0 } else { 0.0 };
        self.shown += (target - self.shown) * (1.0 - (-ui.dt * 9.0).exp());
        if (target - self.shown).abs() < 0.01 {
            self.shown = target;
        }

        // the seek thumbnails, asked for once the picture has played a moment
        if self.previews
            && let Some(url) = playback.bif.clone()
            && self.playing_since.is_some_and(|at| at.elapsed() >= THUMBS_AFTER)
            && self.thumbs_asked.as_ref() != Some(&playback.tracks.id)
        {
            let key = playback.tracks.id.clone();
            self.thumbs_asked = Some(key.clone());
            self.thumbs = None;
            self.send(ui.worker, Command::Bif { key, url });
        }
        let thumb = self.scrub_thumb(ui);

        if self.demo {
            draw_demo_picture(ui);
        }
        if self.jump.is_none() && subtitles_follow(self.seeking, status.position) {
            let at = subtitle_time(smooth_position(self.clock, status.state == PlayState::Playing, now), self.subtitle_delay_ms);
            self.draw_subtitles(ui, at);
        }
        if self.shown > 0.0 {
            self.draw_controls(ui, shown, status.duration, paused, self.shown, thumb);
        }
        // waiting for data (after a seek, or a slow network): the spinner, once it isn't just a blink
        if status.state == PlayState::Loading {
            let since = *self.loading_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= SPINNER_AFTER {
                let k = ((since.elapsed() - SPINNER_AFTER).as_secs_f32() / 0.25).min(1.0);
                spinner(ui, SCREEN_W / 2.0, SCREEN_H / 2.0, k);
            }
        } else {
            self.loading_since = None;
        }
        if !self.controls
            && let Some((forward, _, _, _)) = self.steps.filter(|_| self.jump.is_some())
        {
            self.draw_jump(ui, forward);
        }
        if let Some(event) = self.skip_active.and_then(|index| self.skips.get(index)).filter(|_| self.skip_shown > 0.0) {
            self.draw_skip(ui, event, self.skip_shown);
        }
        if let Some(menu) = &self.menu {
            self.draw_menu(ui, menu, state);
        }
        if self.info {
            self.draw_info(ui);
        }
        // the still fades away over the first frames instead of cutting to them
        if let Some(at) = self.started_at {
            let t = at.elapsed().as_secs_f32() / STILL_FADE.as_secs_f32();
            if t < 1.0 {
                let k = 1.0 - t;
                self.draw_loading(ui, None, k * k * (3.0 - 2.0 * k));
            } else {
                self.started_at = None;
            }
        }
        self.draw_notice(ui);
    }

    fn transparent(&self) -> bool {
        self.started && self.failed.is_none() && self.playback.is_some()
    }

    fn played(&self) -> bool {
        self.ever_played && !self.demo
    }

    fn finished(&self) -> bool {
        self.done
    }
}

/// What choosing subtitles in `value` takes, with `tracks` playing.
#[derive(Debug, PartialEq, Eq)]
enum SubtitleChange {
    /// drawn ones (or none) over the same picture: at once
    Draw(Option<SoftSub>),
    /// to, from or between burned-in ones: another picture
    Reopen,
}

fn subtitle_change(tracks: &Tracks, value: &str, drawn: bool) -> SubtitleChange {
    let burned = tracks.subtitle.is_some();
    match plan(Some(value), &tracks.audio, drawn, &tracks.soft, &tracks.subtitles) {
        SubtitlePlan::Drawn(file) if !burned => SubtitleChange::Draw(Some(file)),
        SubtitlePlan::None if !burned => SubtitleChange::Draw(None),
        _ => SubtitleChange::Reopen,
    }
}

/// A line centred across the picture at `y`, in `fill` over a dark outline (readable on any picture).
fn outlined(ui: &mut Ui, text: &str, size: f32, y: f32, fill: Color) {
    let w = ui.gfx.measure(Font::SemiBold, size, text);
    let x = (SCREEN_W - w) / 2.0;
    let edge = Color(0.0, 0.0, 0.0, 0.85);
    for (dx, dy) in [(-2.5, 0.0), (2.5, 0.0), (0.0, -2.5), (0.0, 2.5), (-1.8, -1.8), (1.8, -1.8), (-1.8, 1.8), (1.8, 1.8)] {
        ui.gfx.text(Font::SemiBold, size, x + dx, y + dy, text, edge, None);
    }
    ui.gfx.text(Font::SemiBold, size, x, y, text, fill, None);
}

/// The time the subtitles are looked up at: `delay_ms` later shows them later (they're looked up as of earlier).
fn subtitle_time(at: Duration, delay_ms: i32) -> Duration {
    let delay = Duration::from_millis(delay_ms.unsigned_abs() as u64);
    if delay_ms >= 0 { at.saturating_sub(delay) } else { at + delay }
}

/// The picture's position for the subtitles: the last one reported, run on while it plays (the player reports 4
/// times a second), never more than half a second past it.
fn smooth_position(clock: Option<(Duration, Instant)>, playing: bool, now: Instant) -> Duration {
    match clock {
        Some((at, since)) if playing => at + now.duration_since(since).min(Duration::from_millis(500)),
        Some((at, _)) => at,
        None => Duration::ZERO,
    }
}

/// Seconds a jump goes after the arrow was held `held`: doubling from `JUMP_FIRST` every `JUMP_DOUBLES`, up to
/// `JUMP_MAX`, a tenth of the video, and with the bar out of view `JUMP_BLIND_MAX`.
fn jump_step(held: Duration, seeing: bool, duration: Duration) -> u64 {
    let doublings = (held.as_millis() / JUMP_DOUBLES.as_millis()).min(16) as u32;
    let step = JUMP_FIRST.saturating_mul(1 << doublings).min(JUMP_MAX);
    // a tenth of the video, but never under the first steps (a short clip still moves)
    let step = step.min((duration.as_secs() / 10).max(2 * JUMP_FIRST));
    if seeing { step } else { step.min(JUMP_BLIND_MAX) }
}

/// How far before a seek's target the picture can start: it starts on the keyframe before it (segments are a few
/// seconds long).
const KEYFRAME_SLACK: Duration = Duration::from_secs(10);

/// Whether the subtitles can go by the position the player reports: not while it still reports where the picture
/// was before a seek. Unlike the bar, they don't wait for it to come within `SEEK_NEAR` of the target: the picture
/// starts on the keyframe before it, often further back than that, and the line it's in is the one to show (they
/// used to stay away for up to `SEEK_HOLD`, past the end of most lines).
fn subtitles_follow(seeking: Option<(Duration, Instant)>, reported: Duration) -> bool {
    match seeking {
        Some((target, _)) => reported + KEYFRAME_SLACK >= target && reported <= target + SEEK_NEAR,
        None => true,
    }
}

/// Where the bar shows the picture: the target of a seek not yet taken in (`seeking`), until the player reports a
/// position near it or `SEEK_HOLD` has passed, else what it reports. Also whether the seek is still waited on.
fn shown_position(seeking: Option<(Duration, Instant)>, reported: Duration, now: Instant) -> (Duration, bool) {
    match seeking {
        Some((target, at)) if now.duration_since(at) < SEEK_HOLD && reported.abs_diff(target) > SEEK_NEAR => (target, true),
        _ => (reported, false),
    }
}

/// A round button `button` wide, centred on (`cx`, `cy`): glass, or white with a dark icon when focused.
#[allow(clippy::too_many_arguments)]
fn draw_button(ui: &mut Ui, cx: f32, cy: f32, button: f32, icon: Icon, focused: bool, selected: bool, k: f32) {
    let d = if focused { button * 1.08 } else { button };
    let (fill, ink) = if focused {
        (TEXT.alpha(k), BG.alpha(k))
    } else if selected {
        (Color(1.0, 1.0, 1.0, 0.34 * k), TEXT.alpha(k))
    } else {
        (Color(1.0, 1.0, 1.0, 0.18 * k), TEXT.alpha(k))
    };
    ui.gfx.rect(Rect::new(cx - d / 2.0, cy - d / 2.0, d, d), d / 2.0, fill);
    ui.gfx.icon_centered(icon, cx, cy, d * 0.42, ink);
}

/// A ring of dots, one bright and the ones behind it dimmer, going round (the TV's own "loading").
fn spinner(ui: &mut Ui, cx: f32, cy: f32, k: f32) {
    const DOTS: usize = 12;
    let head = (ui.t * 1.2).fract() * DOTS as f32;
    for index in 0..DOTS {
        let angle = index as f32 / DOTS as f32 * std::f32::consts::TAU;
        let behind = (head - index as f32).rem_euclid(DOTS as f32) / DOTS as f32;
        let alpha = 0.18 + 0.82 * (1.0 - behind).powi(2);
        let (x, y) = (cx + 30.0 * angle.sin(), cy - 30.0 * angle.cos());
        ui.gfx.rect(Rect::new(x - 4.5, y - 4.5, 9.0, 9.0), 4.5, Color(1.0, 1.0, 1.0, alpha * 0.9 * k));
    }
}

/// The fade under the controls, from `top` down: clear, to 42% black at 40% of its height, to `darkest` at the bottom.
fn fade_bottom(ui: &mut Ui, top: f32, darkest: f32, k: f32) {
    // the two stretches meet on a whole pixel: overlapping, they'd draw a darker line
    let top = top.round();
    let split = top + ((SCREEN_H - top) * 0.4).round();
    let middle = Color(0.0, 0.0, 0.0, 0.42 * k);
    ui.gfx.gradient(Rect::new(0.0, top, SCREEN_W, split - top), Color(0.0, 0.0, 0.0, 0.0), middle, true);
    ui.gfx.gradient(Rect::new(0.0, split, SCREEN_W, SCREEN_H - split), middle, Color(0.0, 0.0, 0.0, darkest * k), true);
}

/// Something bright where the video would be, so the simulator shows the controls over a picture.
fn draw_demo_picture(ui: &mut Ui) {
    ui.gfx.gradient(Rect::new(0.0, 0.0, SCREEN_W, SCREEN_H), Color(0.36, 0.55, 0.62, 1.0), Color(0.62, 0.52, 0.38, 1.0), true);
    ui.gfx.rect(Rect::new(1180.0, 160.0, 420.0, 420.0), 210.0, Color(1.0, 0.93, 0.78, 0.55));
    ui.gfx.rect(Rect::new(0.0, 700.0, SCREEN_W, 380.0), 0.0, Color(0.20, 0.30, 0.22, 1.0));
}

/// The tallest picture a quality setting allows: Crunchyroll's streams top out at 1080p.
fn max_height(quality: &str) -> u32 {
    quality.trim_end_matches('p').parse().ok().filter(|height| *height < 1080).unwrap_or(1080)
}

/// What a menu calls one of its values, in the interface's language.
fn option_name(kind: MenuKind, value: &str) -> String {
    let named = |list: Vec<(String, String)>| list.into_iter().find(|(v, _)| v == value).map_or_else(|| value.to_string(), |(_, l)| l);
    match kind {
        MenuKind::SubtitleStyle if value == SIZE_LINE => t("Subtitle size").into(),
        MenuKind::SubtitleStyle if value == TIMING_LINE => t("Subtitle timing").into(),
        MenuKind::SubtitleStyle => t("Subtitle colour").into(),
        MenuKind::SubtitleSize => named(subtitle_sizes()),
        MenuKind::SubtitleTiming => named(subtitle_delays()),
        MenuKind::SubtitleColour => named(subtitle_colours()),
        MenuKind::Subtitles if value == "off" => t("Off").into(),
        MenuKind::Subtitles | MenuKind::Audio => language_name(value),
        MenuKind::Quality if value == "adaptive" => t("Auto").into(),
        MenuKind::Quality => value.into(),
    }
}

/// A language's name in the interface's language ("Spanish (Latin America)"), the region left out where it adds
/// nothing ("Japanese"); else as Settings name it. Not Crunchyroll's names: each is in its own script, which the
/// font may not have.
fn language_name(code: &str) -> String {
    let known = match code {
        "ja-JP" => t("Japanese"),
        "en-US" => t("English"),
        "en-IN" => t("English (India)"),
        "es-419" => t("Spanish (Latin America)"),
        "es-ES" => t("Spanish (Spain)"),
        "pt-BR" => t("Portuguese (Brazil)"),
        "pt-PT" => t("Portuguese (Portugal)"),
        "fr-FR" => t("French"),
        "de-DE" => t("German"),
        "it-IT" => t("Italian"),
        "ru-RU" => t("Russian"),
        "ar-SA" | "ar-ME" => t("Arabic"),
        "hi-IN" => t("Hindi"),
        "zh-CN" => t("Chinese (Mandarin)"),
        "ko-KR" => t("Korean"),
        _ => return languages::language_name(code),
    };
    known.to_string()
}

/// 1:02:03 or 2:03.
fn clock(time: Duration) -> String {
    let seconds = time.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 { format!("{hours}:{minutes:02}:{seconds:02}") } else { format!("{minutes}:{seconds:02}") }
}

const SCREEN_W: f32 = crate::gfx::SCREEN_W;
const SCREEN_H: f32 = crate::gfx::SCREEN_H;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::{sent, state};
    use crate::app::worker::Worker;

    fn episode(id: &str) -> Card {
        Card { id: id.into(), kind: Kind::Episode, ..Default::default() }
    }

    fn requested(commands: &[Command]) -> u64 {
        commands
            .iter()
            .find_map(|command| match command {
                Command::Play { request, .. } => Some(*request),
                _ => None,
            })
            .expect("a Play")
    }

    #[test]
    fn subtitle_timing_in_the_player_shows_as_it_moves_and_keeps_only_with_ok() {
        let (worker, _commands, _events) = Worker::detached();
        let mut state = state();
        let mut page = PlayerPage::new(episode("E1"));
        let mut env = Env { worker: &worker, state: &mut state };
        page.open_subtitle_menu(MenuKind::SubtitleTiming, env.state);
        assert_eq!(page.menu.as_ref().unwrap().options[page.menu.as_ref().unwrap().focus], "0", "opens on in sync");
        page.menu_key(Key::Down, &mut env);
        assert_eq!(page.subtitle_delay_ms, 100, "the subtitles move as the focus does");
        assert_eq!(env.state.settings.subtitle_delay_ms, 0, "but nothing's kept yet");
        page.menu_key(Key::Back, &mut env);
        assert_eq!(page.subtitle_delay_ms, 0, "Back puts it back");
        page.open_subtitle_menu(MenuKind::SubtitleTiming, env.state);
        page.menu_key(Key::Down, &mut env);
        page.menu_key(Key::Down, &mut env);
        page.menu_key(Key::Ok, &mut env);
        assert_eq!((page.subtitle_delay_ms, env.state.settings.subtitle_delay_ms), (200, 200), "OK keeps it, in the settings too");
        let dir = env.state.settings.path.parent().unwrap().to_path_buf();
        let saved = crate::app::settings::Settings::load(&dir);
        assert_eq!(saved.subtitle_delay_ms, 200, "saved for next time");
    }

    #[test]
    fn subtitle_size_follows_the_pointer_and_a_click_beside_the_menu_puts_it_back() {
        let (worker, _commands, _events) = Worker::detached();
        let mut state = state();
        let mut page = PlayerPage::new(episode("E1"));
        let mut env = Env { worker: &worker, state: &mut state };
        page.open_subtitle_menu(MenuKind::SubtitleSize, env.state);
        let huge = page.menu.as_ref().unwrap().options.iter().position(|v| v == "huge").unwrap();
        page.hover(Spot::new(MENU_AREA, 0, huge));
        assert_eq!(page.subtitle_scale, 1.5, "hovering a size shows it");
        assert!(page.click(Spot::new(PICTURE_AREA, 0, 0), (0.5, 0.5), &mut env).is_some());
        assert!(page.menu.is_none(), "a click on the picture closes the menu");
        assert_eq!(page.subtitle_scale, 1.0, "and the size goes back as it was");
        assert_eq!(env.state.settings.subtitle_size, "normal");
    }

    #[test]
    fn after_a_seek_the_subtitles_follow_the_picture_from_its_keyframe() {
        let target = Duration::from_secs(812);
        let seeking = Some((target, Instant::now()));
        // the picture starts on the keyframe 3.6 s before: before, nothing showed until the bar's 3 s hold ran out
        assert!(subtitles_follow(seeking, Duration::from_millis(808_400)));
        assert!(subtitles_follow(seeking, target));
        assert!(!subtitles_follow(seeking, Duration::from_secs(700)), "where it was before the seek: not yet");
        assert!(!subtitles_follow(seeking, Duration::from_secs(900)));
        assert!(subtitles_follow(None, Duration::from_secs(700)));
    }

    #[test]
    fn the_subtitle_settings_button_has_size_timing_and_colour() {
        let (worker, _commands, _events) = Worker::detached();
        let mut state = state();
        let mut page = PlayerPage::new(episode("E1"));
        let mut env = Env { worker: &worker, state: &mut state };
        page.open_menu(MenuKind::SubtitleStyle, env.state);
        let menu = page.menu.as_ref().unwrap();
        assert_eq!(menu.options, [SIZE_LINE, TIMING_LINE, COLOUR_LINE]);
        assert_eq!(menu.focus, 0, "nothing ticked: the focus starts at the top");
        page.menu_key(Key::Down, &mut env);
        page.menu_key(Key::Down, &mut env);
        page.menu_key(Key::Ok, &mut env);
        assert_eq!(page.menu.as_ref().unwrap().kind, MenuKind::SubtitleColour);
        page.menu_key(Key::Down, &mut env);
        assert_eq!(page.subtitle_colour, subtitle_colour_of("yellow"), "the subtitles show it as it's focused");
        page.menu_key(Key::Ok, &mut env);
        assert_eq!(env.state.settings.subtitle_colour, "yellow", "kept");
        let menu = page.menu.as_ref().unwrap();
        assert_eq!((menu.kind, menu.focus), (MenuKind::SubtitleStyle, 2), "back on the colour line");
    }

    #[test]
    fn a_menu_under_the_pointer_holds_still() {
        let mut menu = Menu::new(MenuKind::SubtitleTiming, (0..13).map(|i| i.to_string()).collect(), 12);
        assert_eq!(menu.first, 7, "the end in view");
        menu.focus = 8;
        menu.keep_in_view();
        assert_eq!(menu.first, 7, "before: the list slid so the focus sat at its bottom, under a still pointer");
        menu.focus = 3;
        menu.keep_in_view();
        assert_eq!(menu.first, 3);
    }

    #[test]
    fn only_the_newest_request_for_a_version_is_answered() {
        let (worker, mut commands, _events) = Worker::detached();
        let mut state = state();
        let mut page = PlayerPage::new(episode("E1"));
        page.play(&worker, "E1".into());
        let first = requested(&sent(&mut commands));
        // the subtitles changed before the first answer: the same version asked for again
        page.play(&worker, "E1".into());
        let second = requested(&sent(&mut commands));
        assert_ne!(first, second);
        let mut env = Env { worker: &worker, state: &mut state };
        // before: an answer was taken by id alone, so the first (old subtitles) won
        page.event(&Event::PlaybackFailed("E1".into(), first, Text::Plain("late".into())), &mut env);
        assert_eq!(page.retries, 0, "the older request's answer is dropped");
        page.event(&Event::PlaybackFailed("E1".into(), second, Text::Plain("now".into())), &mut env);
        assert_eq!(page.retries, 1);
    }

    #[test]
    fn a_video_that_stops_while_playing_picks_up_where_it_was_by_itself() {
        let (worker, mut commands, _events) = Worker::detached();
        let mut page = PlayerPage::new(episode("E1"));
        page.play(&worker, "E1".into());
        sent(&mut commands);
        page.started = true;
        page.was_playing = true;
        let now = Instant::now();
        let at = Duration::from_secs(600);
        // before: the network going for a moment meant an error screen and OK
        for _ in 0..RESUMES {
            page.stopped(&worker, at, Text::Plain("connection reset".into()), now);
            assert!(page.failed.is_none(), "no error screen");
            assert_eq!(page.retry_at, Some(now + RESUME_AFTER), "opened again in a moment");
            assert_eq!(page.wanted.from, at, "from where it stopped");
            assert!(page.playback.is_none());
        }
        assert!(sent(&mut commands).iter().any(|command| matches!(command, Command::SavePlayhead { seconds: 600, .. })));
        // a stream that keeps failing stops trying and waits for OK
        page.retry_at = None;
        page.stopped(&worker, at, Text::Plain("connection reset".into()), now);
        assert!(page.failed.is_some());
        assert_eq!(page.stopped_at, Some(at));
        assert!(page.retry_at.is_none());
    }

    #[test]
    fn a_video_that_stops_while_paused_waits_for_ok() {
        let (worker, _commands, _events) = Worker::detached();
        let mut page = PlayerPage::new(episode("E1"));
        page.started = true;
        page.was_playing = false;
        // paused under the screensaver, the TV took the decoder: it doesn't start playing by itself
        page.stopped(&worker, Duration::from_secs(60), Text::Plain("decoder taken".into()), Instant::now());
        assert!(page.retry_at.is_none());
        assert!(page.failed.is_some());
        assert_eq!(page.stopped_at, Some(Duration::from_secs(60)));
    }

    #[test]
    fn holding_an_arrow_speeds_up_exponentially() {
        let episode = Duration::from_secs(24 * 60);
        let step = |held_ms: u64, seeing: bool| jump_step(Duration::from_millis(held_ms), seeing, episode);
        assert_eq!(step(0, true), 5, "a tap is still 5 s");
        assert_eq!(step(600, true), 10);
        assert_eq!(step(1200, true), 20);
        assert_eq!(step(1800, true), 40);
        assert_eq!(step(2400, true), 80);
        assert_eq!(step(3000, true), 144, "a tenth of a 24-minute episode at most");
        assert_eq!(step(60_000, true), 144);
        assert_eq!(jump_step(Duration::from_secs(60), true, Duration::from_secs(2 * 3600)), JUMP_MAX, "a film goes faster");
        assert_eq!(step(3000, false), JUMP_BLIND_MAX, "with the bar away, at most a minute a jump");
        assert_eq!(jump_step(Duration::from_secs(60), true, Duration::from_secs(30)), 10, "a short clip still moves");
        // how far holding goes, jumping every JUMP_HELD_EVERY: before, 4 s of holding went about 2 minutes
        let mut went = 0;
        let mut held = Duration::ZERO;
        while held < Duration::from_secs(3) {
            went += jump_step(held, true, episode);
            held += JUMP_HELD_EVERY;
        }
        assert!(went >= 600, "3 s of holding goes at least 10 minutes, went {went} s");
    }

    #[test]
    fn the_bar_doesnt_jump_back_while_a_seek_is_taken_in() {
        let now = Instant::now();
        let target = Duration::from_secs(600);
        let seeking = Some((target, now));
        // the player still reports where it was for a few frames: the bar stays at the target (before: it showed
        // the old position for those frames)
        assert_eq!(shown_position(seeking, Duration::from_secs(120), now + Duration::from_millis(100)), (target, true));
        // it landed on the keyframe before: that's taken
        assert_eq!(shown_position(seeking, Duration::from_secs(598), now + Duration::from_millis(400)), (Duration::from_secs(598), false));
        // never held for long, whatever the player says
        assert_eq!(shown_position(seeking, Duration::from_secs(120), now + SEEK_HOLD), (Duration::from_secs(120), false));
        assert_eq!(shown_position(None, Duration::from_secs(120), now), (Duration::from_secs(120), false));
    }

    fn sub(locale: &str) -> SoftSub {
        SoftSub { locale: locale.into(), url: format!("https://cdn/{locale}.ass"), format: "ass".into() }
    }

    fn tracks(burned: Option<&str>) -> Tracks {
        Tracks {
            id: "V".into(),
            audio: "ja-JP".into(),
            audios: vec![("ja-JP".into(), "V".into())],
            subtitle: burned.map(String::from),
            subtitles: vec!["ar-SA".into(), "en-US".into(), "es-419".into()],
            soft: vec![sub("en-US"), sub("es-419"), sub("ar-SA"), sub("de-DE")],
            drawn: None,
        }
    }

    #[test]
    fn drawn_subtitles_change_at_once_and_burned_ones_reopen() {
        let drawn = tracks(None);
        // before: every change reopened the stream (the picture went black)
        assert_eq!(subtitle_change(&drawn, "es-419", true), SubtitleChange::Draw(Some(sub("es-419"))));
        assert_eq!(subtitle_change(&drawn, "off", true), SubtitleChange::Draw(None), "off is instant too");
        assert_eq!(subtitle_change(&drawn, "de-DE", true), SubtitleChange::Draw(Some(sub("de-DE"))), "a file but no burned-in stream");
        // the font has no Arabic: burned in, so another picture
        assert_eq!(subtitle_change(&drawn, "ar-SA", true), SubtitleChange::Reopen);
        // from burned-in ones, anything takes another picture (the text is in it)
        assert_eq!(subtitle_change(&tracks(Some("en-US")), "es-419", true), SubtitleChange::Reopen);
        assert_eq!(subtitle_change(&tracks(Some("en-US")), "off", true), SubtitleChange::Reopen);
        // "Burned into the video" in Settings: as before
        assert_eq!(subtitle_change(&drawn, "es-419", false), SubtitleChange::Reopen);
    }

    #[test]
    fn the_menu_offers_every_language_either_way() {
        assert_eq!(tracks(None).languages(), vec!["ar-SA", "de-DE", "en-US", "es-419"]);
    }

    #[test]
    fn a_subtitle_file_is_asked_for_once_and_switching_drops_the_old_one() {
        let (worker, mut commands, _events) = Worker::detached();
        let mut state = state();
        let mut page = PlayerPage::new(episode("E1"));
        page.draw_subtitles_from(&worker, Some(sub("en-US")));
        assert!(matches!(&sent(&mut commands)[..], [Command::Subtitles { url, .. }] if url.ends_with("en-US.ass")));
        page.draw_subtitles_from(&worker, Some(sub("en-US")));
        assert!(sent(&mut commands).is_empty(), "the same file isn't asked for twice");
        let track = Arc::new(crunchy_core::subtitles::Track::default());
        let mut env = Env { worker: &worker, state: &mut state };
        // a late answer for another file isn't taken
        page.event(&Event::Subtitles("https://cdn/es-419.ass".into(), track.clone()), &mut env);
        assert!(page.subs.is_none());
        page.event(&Event::Subtitles(sub("en-US").url, track), &mut env);
        assert!(page.subs.is_some());
        page.draw_subtitles_from(&worker, Some(sub("es-419")));
        assert!(page.subs.is_none(), "the English lines don't stay up under Spanish");
        page.draw_subtitles_from(&worker, None);
        assert!(page.drawn_sub.is_none());
    }

    #[test]
    fn the_timing_setting_moves_the_subtitles() {
        let at = Duration::from_secs(10);
        // "0.2 s later": at 10 s the lines of 9.8 s show, so each comes up 0.2 s later
        assert_eq!(subtitle_time(at, 200), Duration::from_millis(9800));
        assert_eq!(subtitle_time(at, -500), Duration::from_millis(10_500));
        assert_eq!(subtitle_time(at, 0), at);
        assert_eq!(subtitle_time(Duration::from_millis(100), 1000), Duration::ZERO, "no time before the start");
    }

    #[test]
    fn subtitles_keep_time_between_the_players_updates() {
        let now = Instant::now();
        let clock = Some((Duration::from_secs(10), now));
        assert_eq!(smooth_position(clock, true, now + Duration::from_millis(200)), Duration::from_millis(10_200));
        assert_eq!(smooth_position(clock, true, now + Duration::from_secs(5)), Duration::from_millis(10_500), "never runs far ahead");
        assert_eq!(smooth_position(clock, false, now + Duration::from_millis(200)), Duration::from_secs(10), "paused stays put");
    }

    #[test]
    fn leaving_stops_what_was_still_being_opened() {
        let (worker, mut commands, _events) = Worker::detached();
        let mut page = PlayerPage::new(episode("E1"));
        page.play(&worker, "E1".into());
        let request = requested(&sent(&mut commands));
        assert!(matches!(page.leave(&worker), Nav::Back));
        // before: nothing told the worker, which loaded a pipeline and opened a stream for no one
        assert!(sent(&mut commands).iter().any(|command| matches!(command, Command::StopPlay { request: r } if *r == request)));
    }

    #[test]
    fn a_next_episode_that_couldnt_be_looked_up_doesnt_jam_the_button() {
        let (worker, mut commands, _events) = Worker::detached();
        let mut state = state();
        let mut page = PlayerPage::new(episode("E1"));
        page.ask_adjacent(&worker, true);
        assert!(sent(&mut commands).iter().any(|command| matches!(command, Command::Adjacent { forward: true, .. })));
        let failed = Event::Adjacent { id: "E1".into(), forward: true, card: None, failed: true };
        page.event(&failed, &mut Env { worker: &worker, state: &mut state });
        assert!(page.adjacent.is_none(), "before: no answer came, and Next was ignored from then on");
        assert!(!page.done, "a failed lookup isn't \"there's no next episode\"");
        page.ask_adjacent(&worker, true);
        assert!(sent(&mut commands).iter().any(|command| matches!(command, Command::Adjacent { .. })), "Next asks again");
        // at the end, a failure closes the player like the last episode does
        page.ended_at = Some(Instant::now());
        page.event(&failed, &mut Env { worker: &worker, state: &mut state });
        assert!(page.done);
    }
}
