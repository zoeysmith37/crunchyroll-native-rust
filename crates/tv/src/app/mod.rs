//! The app: a screen at a time before the catalog (start, sign-in code, profiles), then the catalog: a top bar of
//! tabs over the tab's page. Pages opened from them (a show, an artist, settings from the profiles) stack on top,
//! and a dialog can cover everything. Driven by the remote and by what the worker sends back; drawing is immediate
//! mode, each frame draws the current state. docs/state-machines.md has the screens' transitions.

mod alert;
mod artist;
mod controls;
mod feed;
mod grid;
mod home;
pub mod i18n;
mod images;
mod keyboard;
mod languages;
mod music;
mod player;
pub mod pointer;
mod profile_edit;
mod profiles;
mod settings;
mod show;
mod signin;
mod theme;
mod topbar;
mod ui;
pub mod worker;

use std::collections::HashMap;
use std::time::Instant;

use crunchy_core::account::{Profile, Profiles};
use crunchy_core::model::{Card, Kind};

use crate::gfx::{Font, Rect, Renderer};
use crate::platform::{self, Input, Key};
use alert::{Alert, AlertAction, Choice};
use i18n::Text;
use images::Images;
use pointer::{Act, Hit, Hits, Layer, Spot};
use settings::Settings;
use theme::*;
use topbar::{BarNav, Tab, TopBar};
use ui::Ui;
use worker::{Command, Event, Worker};

/// What a page asks of the app after a key.
pub enum Nav {
    Stay,
    /// focus goes up to the top bar
    Bar,
    /// the page has nothing to do with Back: the app goes back
    Back,
    /// open what a card shows (a show page, an artist)
    Open(Card),
    /// a page over the current one
    Push(Box<dyn Page>),
    /// the settings changed: save them and let every page know
    SettingsChanged,
    /// back to the profiles
    SwitchProfile,
    SelectProfile(String),
    Alert(Alert),
    Toast(Text),
    /// play an episode or movie (from where it was left)
    Play(Card),
}

/// What the account is: its profiles, the one chosen, and the language lists once loaded.
#[derive(Default)]
pub struct Account {
    pub profiles: Profiles,
    pub current: Option<String>,
    pub premium: bool,
    pub languages: Option<(Vec<(String, String)>, Vec<(String, String)>)>,
}

impl Account {
    pub fn profile(&self) -> Option<&Profile> {
        self.current.as_ref().and_then(|id| self.profiles.list.iter().find(|p| &p.id == id))
    }

    /// The audio the profile plays in, as the player asks for it (also what episodes are looked up ahead in).
    pub fn audio(&self) -> Option<String> {
        self.profile().map(|profile| profile.audio_language.clone()).filter(|audio| !audio.is_empty())
    }
}

pub struct State {
    pub settings: Settings,
    pub account: Account,
    /// how many times the player closed after playing: pages showing progress reload when it moves
    pub watched: u64,
}

/// What a page gets to act with.
pub struct Env<'a> {
    pub worker: &'a Worker,
    pub state: &'a mut State,
}

pub trait Page {
    /// Draws the page. `focused` is false while the top bar has the focus.
    fn draw(&mut self, ui: &mut Ui, state: &State, focused: bool);
    fn key(&mut self, key: Key, env: &mut Env) -> Nav;
    /// The pointer is on something the page drew with `spot`: the focus goes there.
    fn hover(&mut self, _spot: Spot) {}
    /// The pointer moved (anywhere). Returns whether that brought something up (what's under it is looked at again).
    fn moved(&mut self) -> bool {
        false
    }
    /// A click on something the page drew (after `hover`), `at` where in it (0 to 1 across and down). `None`: the
    /// click is OK.
    fn click(&mut self, _spot: Spot, _at: (f32, f32), _env: &mut Env) -> Option<Nav> {
        None
    }
    /// A notch of the wheel. `None`: it's Down (or Up), as the arrows.
    fn wheel(&mut self, _down: bool, _env: &mut Env) -> Option<Nav> {
        None
    }
    fn event(&mut self, _event: &Event, _env: &mut Env) {}
    /// The page became the one shown (to load what it needs the first time).
    fn shown(&mut self, _env: &mut Env) {}
    /// The settings changed.
    fn settings_changed(&mut self, _env: &mut Env) {}
    /// Asked each frame while the top bar has the focus: the page wants it (its content just arrived).
    fn take_focus(&mut self) -> bool {
        false
    }
    /// The page is done (a form saved): the app closes it.
    fn finished(&self) -> bool {
        false
    }
    /// The page shows video under it: the frame starts transparent.
    fn transparent(&self) -> bool {
        false
    }
    /// The page played something (when it closes, progress shown elsewhere is out of date).
    fn played(&self) -> bool {
        false
    }
}

enum Screen {
    /// launch, and after signing out: the saved session is being checked. When that fails (no network yet,
    /// Crunchyroll down) it says so and goes again by itself, sooner with OK.
    Starting { failed: Option<Text>, failures: u32, retry_at: Option<Instant> },
    /// a profile was chosen: the skeleton until it's the session's (Back goes back to the profiles)
    Switching(String),
    /// `failed`: no code could be had (OK asks again)
    SignIn { code: Option<String>, expired: bool, failed: Option<Text> },
    Profiles(profiles::ProfilesScreen),
    Main(Box<Main>),
}

impl Screen {
    fn starting() -> Screen {
        Screen::Starting { failed: None, failures: 0, retry_at: None }
    }

    fn sign_in() -> Screen {
        Screen::SignIn { code: None, expired: false, failed: None }
    }
}

struct Main {
    bar: TopBar,
    /// the bar has the focus (else the page does)
    in_bar: bool,
    pages: HashMap<Tab, Box<dyn Page>>,
}

pub struct CrunchyApp {
    worker: Worker,
    images: Images,
    screen: Screen,
    state: State,
    /// pages over the screen, the last one shown
    stack: Vec<Box<dyn Page>>,
    alert: Option<Alert>,
    message: Option<(Text, Instant)>,
    last: Instant,
    started: Instant,
    /// when a profile was chosen, to log how long the home's first row took
    profile_at: Option<Instant>,
    frame: u64,
    /// what can be clicked, as drawn: this frame's being filled, the last one's looked in
    hits: Hits,
    drawn: Vec<Hit>,
    /// what the pointer last focused, so standing still on it doesn't focus it again
    hovered: Option<(Layer, Spot)>,
    /// the last OK and whether it came as a click: one press can come as both the pointer's button and the key
    pressed: Option<(Instant, bool)>,
}

impl CrunchyApp {
    pub fn new() -> CrunchyApp {
        let dir = platform::data_dir();
        eprintln!("crunchy: data in {}", dir.display());
        let worker = Worker::start(dir.clone());
        CrunchyApp::with_worker(worker, &dir)
    }

    fn with_worker(worker: Worker, dir: &std::path::Path) -> CrunchyApp {
        let dir = dir.to_path_buf();
        let settings = Settings::load(&dir);
        crunchy_player::set_debug(settings.debug_log || std::env::var("CRUNCHY_DEBUG").is_ok_and(|v| v != "0"));
        // overrides for the TV's Widevine library and the secure video path, if drm.json is there
        #[cfg(target_os = "linux")]
        crunchy_player::cdm::configure(crunchy_player::cdm::Config::from_file(&dir.join("drm.json")).unwrap_or_default());
        // before the first frame, which is drawn in it
        i18n::apply(&settings.ui_language);
        let (width, height) = settings.surface_size();
        platform::set_surface_size(width, height);
        // CRUNCHY_DEMO=player (simulator): the player on a made-up episode, nothing signed in; player-last: the
        // series' last episode
        let demo_kind = std::env::var("CRUNCHY_DEMO").unwrap_or_default();
        let demo = cfg!(not(target_os = "linux")) && demo_kind.starts_with("player");
        if !demo {
            worker.send(Command::Start);
        }
        let app = CrunchyApp {
            worker,
            images: Images::default(),
            screen: Screen::starting(),
            state: State { settings, account: Account::default(), watched: 0 },
            stack: Vec::new(),
            alert: None,
            message: None,
            last: Instant::now(),
            started: Instant::now(),
            profile_at: None,
            frame: 0,
            hits: Hits::default(),
            drawn: Vec::new(),
            hovered: None,
            pressed: None,
        };
        #[cfg(not(target_os = "linux"))]
        let app = {
            let mut app = app;
            if demo {
                app.apply(Nav::Push(Box::new(player::PlayerPage::demo(demo_kind == "player-last"))));
            }
            app
        };
        app
    }

    fn toast(&mut self, message: Text) {
        self.message = Some((message, Instant::now()));
    }

    fn open_main(&mut self) {
        let mut main = Main { bar: TopBar::new(&self.state), in_bar: false, pages: HashMap::new() };
        let mut env = Env { worker: &self.worker, state: &mut self.state };
        show_tab(&mut main, Tab::Home, &mut env);
        self.screen = Screen::Main(Box::new(main));
    }

    fn handle_event(&mut self, event: Event) {
        match event {
            Event::NeedsSignIn => {
                self.stack.clear();
                self.screen = Screen::sign_in();
                self.worker.send(Command::RequestCode);
            }
            Event::StartFailed(message) => {
                if let Screen::Starting { failed, failures, retry_at } = &mut self.screen {
                    *failures += 1;
                    *retry_at = Some(Instant::now() + feed::retry_delay(*failures));
                    *failed = Some(message);
                }
            }
            Event::Code { user_code } => {
                if let Screen::SignIn { code, expired, failed } = &mut self.screen {
                    *code = Some(user_code);
                    *expired = false;
                    *failed = None;
                }
            }
            Event::CodeFailed(message) => {
                if let Screen::SignIn { code, failed, .. } = &mut self.screen {
                    *code = None;
                    *failed = Some(message);
                }
            }
            Event::CodeExpired => {
                if let Screen::SignIn { expired, .. } = &mut self.screen {
                    *expired = true;
                }
            }
            Event::Profiles(profiles) => {
                let launching = matches!(self.screen, Screen::Starting { .. });
                if launching {
                    eprintln!("crunchy: profiles {:.2} s after start", self.started.elapsed().as_secs_f32());
                }
                self.state.account.profiles = profiles;
                if matches!(self.screen, Screen::Starting { .. } | Screen::SignIn { .. }) {
                    self.screen = Screen::Profiles(profiles::ProfilesScreen::new());
                }
                self.route(&Event::ProfileSaved);
                // the setting: at launch only (Back from Home still comes to the picker), and only a profile still there
                let last = self.state.settings.last_profile.clone().filter(|id| {
                    self.state.settings.open_last_profile && self.state.account.profiles.list.iter().any(|p| &p.id == id)
                });
                if launching && let Some(id) = last {
                    self.apply(Nav::SelectProfile(id));
                }
            }
            // only the profile still being switched to: Back may have left for the profiles meanwhile
            Event::ProfileReady(id, premium) => match &self.screen {
                Screen::Switching(wanted) if *wanted == id => {
                    self.profile_at = Some(Instant::now());
                    self.state.account.current = Some(id);
                    self.state.account.premium = premium;
                    self.open_main();
                }
                _ => eprintln!("crunchy: profile {id} ready, but no longer wanted"),
            },
            Event::ProfileFailed(id) => {
                if matches!(&self.screen, Screen::Switching(wanted) if *wanted == id) {
                    self.screen = Screen::Profiles(profiles::ProfilesScreen::new());
                }
            }
            Event::ContentLanguage => {
                // everything shown was in the old language: start the catalog over, staying on the tab
                if let Screen::Main(main) = &mut self.screen {
                    let tab = main.bar.tab;
                    let kept = main.pages.remove(&tab);
                    let mut fresh = Main { bar: TopBar::new(&self.state), in_bar: main.in_bar, pages: HashMap::new() };
                    fresh.bar.select(tab, &self.state);
                    if let Some(page) = kept.filter(|_| tab == Tab::Settings) {
                        fresh.pages.insert(tab, page);
                    } else {
                        let mut env = Env { worker: &self.worker, state: &mut self.state };
                        show_tab(&mut fresh, tab, &mut env);
                    }
                    self.screen = Screen::Main(Box::new(fresh));
                }
            }
            Event::Languages { audio, subtitles } => self.state.account.languages = Some((audio, subtitles)),
            Event::Image { url, width, height, format, pixels } => self.images.arrived(url, width, height, format, pixels),
            Event::ImageFailed(url) => self.images.failed(url),
            Event::Error(message) => self.toast(message),
            Event::Info(message) => self.toast(message),
            other => {
                if let Event::Row { index: 0, .. } = &other
                    && let Some(at) = self.profile_at.take()
                {
                    eprintln!("crunchy: the home's first row {:.2} s after the profile", at.elapsed().as_secs_f32());
                }
                self.route(&other)
            }
        }
    }

    /// Hands an event to every page open (each takes what's its own).
    fn route(&mut self, event: &Event) {
        let mut env = Env { worker: &self.worker, state: &mut self.state };
        if let Screen::Main(main) = &mut self.screen {
            for page in main.pages.values_mut() {
                page.event(event, &mut env);
            }
        }
        for page in self.stack.iter_mut() {
            page.event(event, &mut env);
        }
    }

    /// Returns `false` to quit.
    fn handle_key(&mut self, key: Key) -> bool {
        if let Some(alert) = self.alert.as_mut() {
            match alert.key(key) {
                Choice::Open => {}
                Choice::Cancel => self.alert = None,
                Choice::Accept(action) => {
                    self.alert = None;
                    match action {
                        AlertAction::Quit => return false,
                        AlertAction::SignOut => {
                            self.stack.clear();
                            self.screen = Screen::starting();
                            self.worker.send(Command::SignOut);
                        }
                        AlertAction::DeleteProfile(id) => {
                            self.worker.send(Command::DeleteProfile(id));
                            self.stack.pop();
                        }
                        AlertAction::Close => {}
                    }
                }
            }
            return true;
        }
        let mut env = Env { worker: &self.worker, state: &mut self.state };
        let nav = if let Some(page) = self.stack.last_mut() {
            match page.key(key, &mut env) {
                Nav::Back | Nav::Bar => {
                    if self.stack.pop().is_some_and(|page| page.played()) {
                        env.state.watched += 1;
                    }
                    Nav::Stay
                }
                other => other,
            }
        } else {
            match &mut self.screen {
                Screen::Starting { failed, retry_at, .. } => {
                    // OK after a failure: again now rather than when it's due
                    if key == Key::Ok && failed.is_some() {
                        *retry_at = None;
                        self.worker.send(Command::Start);
                    }
                    return key != Key::Back;
                }
                Screen::Switching(_) => {
                    if key == Key::Back {
                        self.screen = Screen::Profiles(profiles::ProfilesScreen::new());
                    }
                    return true;
                }
                Screen::SignIn { expired, failed, .. } => {
                    match key {
                        Key::Back => return false,
                        Key::Ok if *expired || failed.is_some() => {
                            self.screen = Screen::sign_in();
                            self.worker.send(Command::RequestCode);
                        }
                        _ => {}
                    }
                    return true;
                }
                Screen::Profiles(screen) => screen.key(key, &mut env),
                Screen::Main(main) => {
                    if main.in_bar {
                        match main.bar.key(key) {
                            BarNav::Stay => Nav::Stay,
                            BarNav::Show(tab) => {
                                main.bar.select(tab, env.state);
                                show_tab(main, tab, &mut env);
                                Nav::Stay
                            }
                            BarNav::Down => {
                                main.in_bar = false;
                                Nav::Stay
                            }
                            BarNav::Back => back_to_home(main, &mut env),
                            BarNav::Nav(nav) => nav,
                        }
                    } else {
                        let tab = main.bar.tab;
                        match main.pages.get_mut(&tab).map(|page| page.key(key, &mut env)).unwrap_or(Nav::Bar) {
                            Nav::Bar => {
                                main.in_bar = true;
                                main.bar.enter();
                                Nav::Stay
                            }
                            Nav::Back => back_to_home(main, &mut env),
                            other => other,
                        }
                    }
                }
            }
        };
        self.apply(nav);
        true
    }

    fn apply(&mut self, nav: Nav) {
        match nav {
            Nav::Stay | Nav::Bar | Nav::Back => {}
            Nav::Open(card) => self.open(card),
            Nav::Push(mut page) => {
                page.shown(&mut Env { worker: &self.worker, state: &mut self.state });
                self.stack.push(page);
            }
            Nav::SettingsChanged => {
                self.state.settings.save();
                crunchy_player::set_debug(self.state.settings.debug_log || std::env::var("CRUNCHY_DEBUG").is_ok_and(|v| v != "0"));
                let (width, height) = self.state.settings.surface_size();
                platform::set_surface_size(width, height);
                if let Screen::Main(main) = &mut self.screen {
                    main.bar.settings_changed(&self.state);
                    let mut env = Env { worker: &self.worker, state: &mut self.state };
                    for page in main.pages.values_mut() {
                        page.settings_changed(&mut env);
                    }
                }
            }
            Nav::SwitchProfile => {
                self.stack.clear();
                self.screen = Screen::Profiles(profiles::ProfilesScreen::new());
                self.worker.send(Command::Profiles);
            }
            Nav::SelectProfile(id) => {
                self.worker.send(Command::SelectProfile(id.clone()));
                self.state.account.current = Some(id.clone());
                self.state.settings.last_profile = Some(id.clone());
                self.state.settings.save();
                // the skeleton until the profile is the session's
                self.screen = Screen::Switching(id);
            }
            Nav::Alert(alert) => self.alert = Some(alert),
            Nav::Toast(text) => self.toast(text),
            Nav::Play(card) => self.apply(Nav::Push(Box::new(player::PlayerPage::new(card)))),
        }
    }

    /// Opens what a card stands for.
    fn open(&mut self, card: Card) {
        let page: Box<dyn Page> = match card.kind {
            Kind::Series | Kind::MovieListing => Box::new(show::ShowPage::new(card.id.clone(), card.kind, card, None)),
            Kind::Episode | Kind::Season => match card.series_id.clone() {
                Some(id) => Box::new(show::ShowPage::new(id, Kind::Series, card.clone(), Some(card))),
                None => return,
            },
            Kind::Movie => match card.series_id.clone() {
                Some(id) => Box::new(show::ShowPage::new(id, Kind::MovieListing, card.clone(), Some(card))),
                None => return,
            },
            Kind::Artist => Box::new(artist::ArtistPage::new(card)),
            Kind::MusicVideo | Kind::Concert => {
                self.toast(show::NO_PLAYER);
                return;
            }
        };
        self.apply(Nav::Push(page));
    }
}

/// One press of OK can arrive both as the pointer's button and as the key: the second within this is the same press.
const SAME_PRESS: std::time::Duration = std::time::Duration::from_millis(250);

impl CrunchyApp {
    /// What the remote did. Returns `false` to quit.
    fn handle_input(&mut self, input: Input, now: Instant) -> bool {
        match input {
            Input::Key(key) => {
                if key == Key::Ok {
                    let clicked = self.pressed.is_some_and(|(at, click)| click && now.duration_since(at) < SAME_PRESS);
                    self.pressed = Some((now, false));
                    if clicked {
                        return true;
                    }
                    // OK while the pointer shows is a click where it is
                    if let Some((x, y)) = self.hits.at
                        && pointer::under(&self.drawn, x, y, self.alert.is_some()).is_some()
                    {
                        return self.click(x, y);
                    }
                } else if matches!(key, Key::Up | Key::Down | Key::Left | Key::Right) {
                    // the remote's arrows hide the pointer
                    self.pointer_gone();
                }
                pointer::set_led(false);
                self.handle_key(key)
            }
            Input::Move(x, y) => {
                self.hits.at = Some((x, y));
                if self.alert.is_none()
                    && let Some(page) = self.stack.last_mut()
                    && page.moved()
                {
                    self.hovered = None;
                }
                self.hover(x, y);
                true
            }
            Input::Click => {
                let keyed = self.pressed.is_some_and(|(at, click)| !click && now.duration_since(at) < SAME_PRESS);
                self.pressed = Some((now, true));
                if keyed {
                    return true;
                }
                match self.hits.at {
                    Some((x, y)) => self.click(x, y),
                    None => true,
                }
            }
            Input::Wheel(notches) => {
                // the wheel moves the focus as the arrows do, and lists follow it
                pointer::set_led(false);
                self.hovered = None;
                let down = notches > 0;
                for _ in 0..notches.unsigned_abs().min(5) {
                    if !self.wheel(down) {
                        return false;
                    }
                }
                true
            }
            Input::Leave => {
                self.pointer_gone();
                true
            }
        }
    }

    /// A notch of the wheel: the page's own scrolling, else Down or Up. Returns `false` to quit.
    fn wheel(&mut self, down: bool) -> bool {
        if self.alert.is_none() {
            let mut env = Env { worker: &self.worker, state: &mut self.state };
            let page = match (self.stack.last_mut(), &mut self.screen) {
                (Some(page), _) => Some(page),
                (None, Screen::Main(main)) if !main.in_bar => main.pages.get_mut(&main.bar.tab),
                _ => None,
            };
            if let Some(nav) = page.and_then(|page| page.wheel(down, &mut env)) {
                self.apply(nav);
                return true;
            }
        }
        self.handle_key(if down { Key::Down } else { Key::Up })
    }

    fn pointer_gone(&mut self) {
        self.hits.at = None;
        self.hovered = None;
    }

    /// The pointer is at `(x, y)`: whatever it's on takes the focus.
    fn hover(&mut self, x: f32, y: f32) {
        let Some(hit) = pointer::under(&self.drawn, x, y, self.alert.is_some()) else {
            self.hovered = None;
            return;
        };
        if hit.act != Act::Focus || self.hovered == Some((hit.layer, hit.spot)) {
            return;
        }
        self.hovered = Some((hit.layer, hit.spot));
        pointer::set_led(true);
        self.focus(hit);
    }

    /// Moves the focus to what `hit` is.
    fn focus(&mut self, hit: Hit) {
        match hit.layer {
            Layer::Alert => {
                if let Some(alert) = self.alert.as_mut() {
                    alert.hover(hit.spot);
                }
            }
            Layer::Bar => {
                if self.stack.is_empty()
                    && let Screen::Main(main) = &mut self.screen
                {
                    main.in_bar = true;
                    main.bar.hover(hit.spot);
                }
            }
            Layer::Page => {
                if let Some(page) = self.stack.last_mut() {
                    page.hover(hit.spot);
                } else {
                    match &mut self.screen {
                        Screen::Profiles(screen) => screen.hover(hit.spot),
                        Screen::Main(main) => {
                            main.in_bar = false;
                            main.bar.leave();
                            if let Some(page) = main.pages.get_mut(&main.bar.tab) {
                                page.hover(hit.spot);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    /// A click at `(x, y)`. Returns `false` to quit.
    fn click(&mut self, x: f32, y: f32) -> bool {
        let Some(hit) = pointer::under(&self.drawn, x, y, self.alert.is_some()) else {
            // the screens before the catalog have nothing to point at: a click anywhere is OK (try again)
            if self.alert.is_none()
                && self.stack.is_empty()
                && matches!(self.screen, Screen::Starting { .. } | Screen::SignIn { .. })
            {
                return self.handle_key(Key::Ok);
            }
            return true;
        };
        let keep = match hit.act {
            Act::Nothing => true,
            Act::Press(key) => self.handle_key(key),
            Act::Scroll => {
                self.focus(hit);
                true
            }
            Act::Focus => {
                self.hovered = Some((hit.layer, hit.spot));
                self.focus(hit);
                let at = ((x - hit.rect.x) / hit.rect.w.max(1.0), (y - hit.rect.y) / hit.rect.h.max(1.0));
                let mut env = Env { worker: &self.worker, state: &mut self.state };
                let page = match hit.layer {
                    Layer::Page if self.alert.is_none() => match (self.stack.last_mut(), &mut self.screen) {
                        (Some(page), _) => Some(page),
                        (None, Screen::Main(main)) => main.pages.get_mut(&main.bar.tab),
                        _ => None,
                    },
                    _ => None,
                };
                match page.and_then(|page| page.click(hit.spot, at, &mut env)) {
                    Some(nav) => {
                        self.apply(nav);
                        true
                    }
                    None => self.handle_key(Key::Ok),
                }
            }
        };
        // what was clicked may have moved the focus: lists catch up with it
        pointer::set_led(false);
        keep
    }

    /// What happens each frame before the keys: the worker's answers, and a start that's due to go again.
    fn tick(&mut self, now: Instant) {
        while let Ok(event) = self.worker.events.try_recv() {
            self.handle_event(event);
        }
        if let Screen::Starting { retry_at, .. } = &mut self.screen
            && retry_at.is_some_and(|at| now >= at)
        {
            *retry_at = None;
            self.worker.send(Command::Start);
        }
    }
}

/// Back on a tab: from any tab to Inicio, and from Inicio to the profiles.
fn back_to_home(main: &mut Main, env: &mut Env) -> Nav {
    if main.bar.tab == Tab::Home {
        return Nav::SwitchProfile;
    }
    main.bar.select(Tab::Home, env.state);
    show_tab(main, Tab::Home, env);
    main.in_bar = false;
    Nav::Stay
}

/// Makes a tab the one shown, creating its page the first time.
fn show_tab(main: &mut Main, tab: Tab, env: &mut Env) {
    let page = main.pages.entry(tab).or_insert_with(|| new_page(tab));
    page.shown(env);
}

fn new_page(tab: Tab) -> Box<dyn Page> {
    match tab {
        Tab::Home => Box::new(home::HomePage::new()),
        Tab::Music => Box::new(music::MusicPage::new()),
        Tab::Settings => Box::new(settings::SettingsPage::new(false)),
        Tab::MyList => Box::new(grid::GridPage::my_list()),
        Tab::Simulcast => Box::new(grid::GridPage::simulcast()),
        other => Box::new(grid::GridPage::catalog(other)),
    }
}

impl platform::App for CrunchyApp {
    fn frame(&mut self, gfx: &mut Renderer, input: &[Input]) -> bool {
        let now = Instant::now();
        let dt = (now - self.last).as_secs_f32().min(0.1);
        self.last = now;
        // the screen's size decides how big pictures are asked for
        let (_, fb_height) = gfx.framebuffer();
        let scale = fb_height as f32 / 1080.0;
        if (scale - crunchy_core::model::display_scale()).abs() > 0.01 || self.frame == 0 {
            crunchy_core::model::set_display_scale(scale);
            self.images.set_scale(scale);
        }
        self.frame += 1;
        self.images.next_frame(gfx);
        self.tick(now);
        for input in input {
            if !self.handle_input(*input, now) {
                return false;
            }
        }
        if self.stack.last().is_some_and(|page| page.finished())
            && self.stack.pop().is_some_and(|page| page.played())
        {
            self.state.watched += 1;
        }

        let video = self.stack.last().is_some_and(|page| page.transparent());
        gfx.begin(if video { crate::gfx::Color(0.0, 0.0, 0.0, 0.0) } else { BG });
        let t = (now - self.started).as_secs_f32();
        let premium = self.state.account.premium;
        self.drawn = self.hits.take();
        let mut ui = Ui { gfx, images: &mut self.images, worker: &self.worker, dt, t, premium, hits: &mut self.hits };
        if let Some(page) = self.stack.last_mut() {
            page.draw(&mut ui, &self.state, self.alert.is_none());
        } else {
            match &mut self.screen {
                Screen::Starting { failed, .. } => {
                    let failed = failed.as_ref().map(|message| message.get());
                    signin::draw_starting(&mut ui, failed.as_deref());
                }
                Screen::Switching(_) => signin::draw_starting(&mut ui, None),
                Screen::SignIn { code, expired, failed } => {
                    let failed = failed.as_ref().map(|message| message.get());
                    signin::draw_sign_in(&mut ui, code.as_deref(), *expired, failed.as_deref());
                }
                Screen::Profiles(screen) => screen.draw(&mut ui, &self.state),
                Screen::Main(main) => {
                    let tab = main.bar.tab;
                    if main.in_bar && main.bar.idle() && main.pages.get_mut(&tab).is_some_and(|page| page.take_focus()) {
                        main.in_bar = false;
                    }
                    if let Some(page) = main.pages.get_mut(&tab) {
                        page.draw(&mut ui, &self.state, !main.in_bar && self.alert.is_none());
                    }
                    ui.hits.layer = Layer::Bar;
                    main.bar.draw(&mut ui, &self.state, main.in_bar && self.alert.is_none());
                    ui.hits.layer = Layer::Page;
                }
            }
        }
        if let Some(alert) = &self.alert {
            ui.hits.layer = Layer::Alert;
            alert.draw(&mut ui);
        }
        if let Some((message, at)) = &self.message {
            if now.duration_since(*at).as_secs_f32() < 3.5 {
                let message = message.get();
                let w = (ui.gfx.measure(Font::Regular, 24.0, &message) + 64.0).min(1920.0 - 96.0);
                let r = Rect::new((1920.0 - w) / 2.0, 1080.0 - 120.0, w, 64.0);
                ui.gfx.rect(r, 32.0, SURFACE.alpha(0.96));
                ui.gfx.text(Font::Regular, 24.0, r.x + 32.0, r.y + 17.0, &message, TEXT, Some(r.w - 64.0));
            } else {
                self.message = None;
            }
        }
        ui.gfx.end();
        true
    }
}

/// What the pages' tests act with: settings in a folder of their own, no account, a worker with nothing behind it.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    pub fn dir() -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("crunchy-test-{}-{n}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    pub fn state() -> State {
        State { settings: Settings::load(&dir()), account: Account::default(), watched: 0 }
    }

    /// The commands sent so far.
    pub fn sent(commands: &mut tokio::sync::mpsc::UnboundedReceiver<Command>) -> Vec<Command> {
        let mut out = Vec::new();
        while let Ok(command) = commands.try_recv() {
            out.push(command);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::testing::sent;
    use super::*;
    use crunchy_core::account::Profile;

    fn app() -> (CrunchyApp, tokio::sync::mpsc::UnboundedReceiver<Command>, std::sync::mpsc::Sender<Event>) {
        let (worker, commands, events) = Worker::detached();
        let app = CrunchyApp::with_worker(worker, &testing::dir());
        (app, commands, events)
    }

    fn profiles(ids: &[&str]) -> Profiles {
        Profiles {
            list: ids.iter().map(|id| Profile { id: id.to_string(), ..Default::default() }).collect(),
            ..Default::default()
        }
    }

    fn hit(x: f32, layer: Layer, spot: Spot) -> Hit {
        Hit { rect: Rect::new(x, 0.0, 100.0, 100.0), layer, spot, act: Act::Focus }
    }

    #[test]
    fn the_pointer_focuses_what_its_on_and_a_click_is_ok_there() {
        let (mut app, mut commands, events) = app();
        events.send(Event::Profiles(profiles(&["a", "b"]))).unwrap();
        app.tick(Instant::now());
        sent(&mut commands);
        // what the profiles screen drew: the two pictures (area 1)
        app.drawn = vec![hit(0.0, Layer::Page, Spot::new(1, 0, 0)), hit(200.0, Layer::Page, Spot::new(1, 0, 1))];
        let now = Instant::now();
        assert!(app.handle_input(Input::Move(250.0, 50.0), now));
        assert!(pointer::led(), "lists hold still while the pointer leads");
        assert!(app.handle_input(Input::Click, now));
        assert!(matches!(&app.screen, Screen::Switching(id) if id == "b"), "the one under the pointer, not the first");
        assert!(!pointer::led(), "after a click, lists catch up with the focus");
    }

    #[test]
    fn after_the_arrows_ok_is_the_focus_not_where_the_pointer_was() {
        let (mut app, mut commands, events) = app();
        events.send(Event::Profiles(profiles(&["a", "b"]))).unwrap();
        app.tick(Instant::now());
        sent(&mut commands);
        app.drawn = vec![hit(0.0, Layer::Page, Spot::new(1, 0, 0)), hit(200.0, Layer::Page, Spot::new(1, 0, 1))];
        let now = Instant::now();
        app.handle_input(Input::Move(250.0, 50.0), now);
        // the remote's arrows hide the pointer: OK is a key again, on what the arrows reached
        app.handle_input(Input::Key(Key::Left), now);
        app.handle_input(Input::Key(Key::Ok), now);
        assert!(matches!(&app.screen, Screen::Switching(id) if id == "a"));
    }

    #[test]
    fn one_press_that_comes_as_a_click_and_as_ok_counts_once() {
        let (mut app, mut commands, events) = app();
        sent(&mut commands);
        events.send(Event::StartFailed(Text::Plain("dns".into()))).unwrap();
        let now = Instant::now();
        app.tick(now);
        // nothing drawn to point at: a click is OK (try again)
        app.hits.at = Some((10.0, 10.0));
        app.handle_input(Input::Click, now);
        assert!(matches!(sent(&mut commands)[..], [Command::Start]));
        app.handle_input(Input::Key(Key::Ok), now + std::time::Duration::from_millis(40));
        assert!(sent(&mut commands).is_empty(), "the key half of the same press");
        app.handle_input(Input::Key(Key::Ok), now + std::time::Duration::from_millis(600));
        assert!(matches!(sent(&mut commands)[..], [Command::Start]), "a press of its own later");
    }

    #[test]
    fn under_a_dialog_only_its_buttons_answer_the_pointer() {
        let (mut app, mut commands, events) = app();
        events.send(Event::Profiles(profiles(&["a", "b"]))).unwrap();
        app.tick(Instant::now());
        sent(&mut commands);
        app.alert = Some(Alert::new(Text::Key("Exit the app?"), None, AlertAction::Quit));
        app.drawn = vec![hit(200.0, Layer::Page, Spot::new(1, 0, 1)), hit(0.0, Layer::Alert, Spot::new(0, 0, 0))];
        let now = Instant::now();
        assert!(app.handle_input(Input::Move(250.0, 50.0), now));
        assert!(app.handle_input(Input::Click, now), "a click on the profile behind doesn't reach it");
        assert!(matches!(app.screen, Screen::Profiles(_)));
        assert!(app.alert.is_some());
        app.handle_input(Input::Move(50.0, 50.0), now);
        assert!(app.handle_input(Input::Click, now), "Cancel under the pointer");
        assert!(app.alert.is_none(), "cancelled, not quit");
    }

    #[test]
    fn a_failed_start_goes_again_by_itself_and_sooner_with_ok() {
        let (mut app, mut commands, events) = app();
        assert!(matches!(sent(&mut commands)[..], [Command::Start]));
        events.send(Event::StartFailed(Text::Plain("dns".into()))).unwrap();
        let now = Instant::now();
        app.tick(now);
        assert!(matches!(&app.screen, Screen::Starting { failed: Some(_), failures: 1, retry_at: Some(_) }));
        // before: the skeleton stayed for good, with no way on but quitting
        assert!(app.handle_key(Key::Ok), "OK doesn't quit");
        assert!(matches!(sent(&mut commands)[..], [Command::Start]), "OK goes again now");
        events.send(Event::StartFailed(Text::Plain("dns".into()))).unwrap();
        app.tick(now);
        assert!(sent(&mut commands).is_empty(), "not straight away");
        app.tick(now + Duration::from_secs(3600));
        assert!(matches!(sent(&mut commands)[..], [Command::Start]), "again once it's due");
        app.tick(now + Duration::from_secs(7200));
        assert!(sent(&mut commands).is_empty(), "once per failure, not every frame");
    }

    #[test]
    fn a_sign_in_code_that_couldnt_be_had_is_asked_for_again_with_ok() {
        let (mut app, mut commands, events) = app();
        sent(&mut commands);
        events.send(Event::NeedsSignIn).unwrap();
        app.tick(Instant::now());
        assert!(matches!(sent(&mut commands)[..], [Command::RequestCode]));
        // the morning of 8 December: the TV's clock made every certificate "not valid yet"
        events.send(Event::CodeFailed(Text::Plain("certificate not valid yet".into()))).unwrap();
        app.tick(Instant::now());
        assert!(matches!(&app.screen, Screen::SignIn { code: None, failed: Some(_), .. }));
        assert!(app.handle_key(Key::Ok));
        assert!(matches!(sent(&mut commands)[..], [Command::RequestCode]), "before: OK did nothing");
        assert!(matches!(&app.screen, Screen::SignIn { code: None, expired: false, failed: None }));
        events.send(Event::Code { user_code: "ABC123".into() }).unwrap();
        app.tick(Instant::now());
        assert!(matches!(&app.screen, Screen::SignIn { code: Some(code), .. } if code == "ABC123"));
        assert!(app.handle_key(Key::Ok));
        assert!(sent(&mut commands).is_empty(), "a code on screen isn't replaced by OK");
    }

    #[test]
    fn back_while_a_profile_loads_goes_back_to_the_profiles_and_its_late_answer_is_dropped() {
        let (mut app, mut commands, events) = app();
        events.send(Event::Profiles(profiles(&["a", "b"]))).unwrap();
        app.tick(Instant::now());
        assert!(matches!(app.screen, Screen::Profiles(_)));
        sent(&mut commands);
        app.apply(Nav::SelectProfile("a".into()));
        assert!(matches!(&app.screen, Screen::Switching(id) if id == "a"));
        assert!(matches!(&sent(&mut commands)[..], [Command::SelectProfile(id)] if id == "a"));
        // before: Back on the skeleton quit the app
        assert!(app.handle_key(Key::Back), "Back doesn't quit");
        assert!(matches!(app.screen, Screen::Profiles(_)));
        events.send(Event::ProfileReady("a".into(), true)).unwrap();
        app.tick(Instant::now());
        assert!(matches!(app.screen, Screen::Profiles(_)), "the catalog doesn't open over the profiles");
        // another profile, with the first one's answer arriving late
        app.apply(Nav::SelectProfile("b".into()));
        events.send(Event::ProfileReady("a".into(), true)).unwrap();
        app.tick(Instant::now());
        assert!(matches!(&app.screen, Screen::Switching(id) if id == "b"));
        events.send(Event::ProfileReady("b".into(), false)).unwrap();
        app.tick(Instant::now());
        assert!(matches!(app.screen, Screen::Main(_)));
        assert_eq!(app.state.account.current.as_deref(), Some("b"));
    }

    #[test]
    fn the_last_profile_opens_at_launch_when_the_setting_says_so() {
        let (mut app, mut commands, events) = app();
        app.state.settings.open_last_profile = true;
        app.state.settings.last_profile = Some("b".into());
        sent(&mut commands);
        events.send(Event::Profiles(profiles(&["a", "b"]))).unwrap();
        app.tick(Instant::now());
        assert!(matches!(&app.screen, Screen::Switching(id) if id == "b"));
        assert!(matches!(&sent(&mut commands)[..], [Command::SelectProfile(id)] if id == "b"));
        // Back from the skeleton, or later from Home, reaches the picker and stays there
        assert!(app.handle_key(Key::Back));
        events.send(Event::Profiles(profiles(&["a", "b"]))).unwrap();
        app.tick(Instant::now());
        assert!(matches!(app.screen, Screen::Profiles(_)), "not reopened: only at launch");
    }

    #[test]
    fn a_last_profile_that_is_gone_or_a_setting_off_leaves_the_picker() {
        for (setting, last) in [(true, "deleted"), (false, "a")] {
            let (mut app, mut commands, events) = app();
            app.state.settings.open_last_profile = setting;
            app.state.settings.last_profile = Some(last.into());
            sent(&mut commands);
            events.send(Event::Profiles(profiles(&["a"]))).unwrap();
            app.tick(Instant::now());
            assert!(matches!(app.screen, Screen::Profiles(_)));
            assert!(sent(&mut commands).is_empty());
        }
    }

    #[test]
    fn a_profile_that_couldnt_be_switched_to_leaves_the_profiles_up() {
        let (mut app, mut commands, events) = app();
        events.send(Event::Profiles(profiles(&["a"]))).unwrap();
        app.tick(Instant::now());
        app.apply(Nav::SelectProfile("a".into()));
        sent(&mut commands);
        events.send(Event::ProfileFailed("a".into())).unwrap();
        app.tick(Instant::now());
        assert!(matches!(app.screen, Screen::Profiles(_)), "before: the skeleton until the profiles came back");
        // a stale failure for a profile no longer wanted changes nothing
        app.apply(Nav::SelectProfile("a".into()));
        events.send(Event::ProfileFailed("z".into())).unwrap();
        app.tick(Instant::now());
        assert!(matches!(&app.screen, Screen::Switching(id) if id == "a"));
    }
}
