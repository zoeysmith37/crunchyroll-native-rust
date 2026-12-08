//! The app's settings (saved in `settings.json` in the data folder) and the Settings page: a side column with the
//! gear tile, and a list of sections and rows; a row with options opens them in place of the list. The profile's
//! languages are saved on Crunchyroll instead.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::gfx::{Color, Font, Icon, Rect};
use crate::platform::Key;

use super::alert::{Alert, AlertAction};
use super::i18n::{self, Lang, Text, t, tr};
use super::languages::language_name;
use super::pointer::{self, Spot};
use super::theme::*;
use super::topbar::Tab;
use super::ui::Ui;
use super::worker::{Command, Event};
use super::{Env, Nav, Page, State};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    #[serde(skip)]
    pub(crate) path: PathBuf,
    /// adaptive (follows the network, up to 1080p: Crunchyroll has nothing taller), 1080p, 720p, 480p, 360p, 240p
    pub video_quality: String,
    /// softsub (drawn by the app where its font has the language, else burned in) or hardsub (always burned in)
    pub subtitles: String,
    /// seek thumbnails (for the player)
    pub previews: bool,
    /// seconds "Saltar intro" (and the like) shows on its own; after them, it shows with the controls
    pub skip_for: u32,
    /// drawn subtitles' size: small, normal, large, huge
    pub subtitle_size: String,
    /// drawn subtitles shown this many milliseconds later (earlier when negative)
    pub subtitle_delay_ms: i32,
    /// drawn subtitles' colour: white, yellow, cyan, green, pink
    pub subtitle_colour: String,
    /// the player's controls drawn smaller
    pub small_controls: bool,
    /// detailed log lines in crunchy.log (also `CRUNCHY_DEBUG=1`)
    pub debug_log: bool,
    /// "continue watching" first on the home, else second
    pub continue_first: bool,
    /// the lite interface drops Mi Lista's poster and genres
    pub lite: bool,
    pub clock_24h: bool,
    /// tabs hidden from the top bar, by key
    pub hidden_tabs: Vec<String>,
    /// the size the UI is drawn at: 1080p, 1440p or 2160p (the TV shows it at 1080p whatever it is)
    pub ui_resolution: String,
    /// the profile chosen last, focused first in the picker
    pub last_profile: Option<String>,
    /// at launch, straight to the profile chosen last instead of the profile picker
    pub open_last_profile: bool,
    /// the interface's language: "auto" (the TV's), or en, es, pt, fr, de or it
    pub ui_language: String,
    /// which of the one-time changes to saved settings ([`Settings::migrate`]) were made
    pub version: u32,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            path: PathBuf::new(),
            video_quality: "adaptive".into(),
            subtitles: "softsub".into(),
            previews: true,
            skip_for: 10,
            subtitle_size: "normal".into(),
            subtitle_delay_ms: 0,
            subtitle_colour: "white".into(),
            small_controls: false,
            debug_log: false,
            continue_first: false,
            lite: false,
            clock_24h: true,
            hidden_tabs: Vec::new(),
            ui_resolution: "1080p".into(),
            last_profile: None,
            open_last_profile: false,
            ui_language: "auto".into(),
            version: 0,
        }
    }
}

/// The settings' current version: see [`Settings::migrate`].
const VERSION: u32 = 1;

impl Settings {
    pub fn load(dir: &Path) -> Settings {
        let path = dir.join("settings.json");
        let mut settings: Settings =
            std::fs::read(&path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
        settings.path = path;
        settings.migrate();
        settings
    }

    /// One-time changes to saved settings. 1: subtitles drawn by the app (the setting existed, but nothing read it:
    /// every choice played burned-in ones, so it's set to the new default), and 4K, never played (Crunchyroll's
    /// streams stop at 1080p), is 1080p.
    fn migrate(&mut self) {
        if self.version < 1 {
            self.subtitles = "softsub".into();
            if self.video_quality == "2160p" {
                self.video_quality = "1080p".into();
            }
        }
        self.version = VERSION;
    }

    pub fn save(&self) {
        if let Ok(json) = serde_json::to_vec_pretty(self) {
            let tmp = self.path.with_extension("json.tmp");
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(tmp, &self.path);
            }
        }
    }

    /// The surface size for [`Settings::ui_resolution`].
    pub fn surface_size(&self) -> (i32, i32) {
        match self.ui_resolution.as_str() {
            "1440p" => (2560, 1440),
            "2160p" => (3840, 2160),
            _ => (1920, 1080),
        }
    }

    pub fn tab_hidden(&self, tab: Tab) -> bool {
        self.hidden_tabs.iter().any(|key| key == tab.key())
    }
}

/// What a row does.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Row {
    Quality,
    Subtitles,
    Previews,
    SkipFor,
    SubtitleSize,
    SubtitleTiming,
    SubtitleColour,
    ControlsSize,
    DebugLog,
    FirstRow,
    Interface,
    Clock,
    Resolution,
    TabShown(Tab),
    UiLanguage,
    ContentLanguage,
    AudioLanguage,
    SubtitleLanguage,
    OpenLastProfile,
    SignOut,
}

impl Row {
    fn label(self) -> &'static str {
        match self {
            Row::Quality => t("Video quality"),
            Row::Subtitles => t("Subtitles"),
            Row::Previews => t("Previews"),
            Row::SkipFor => t("Show “Skip intro”"),
            Row::SubtitleSize => t("Subtitle size"),
            Row::SubtitleTiming => t("Subtitle timing"),
            Row::SubtitleColour => t("Subtitle colour"),
            Row::ControlsSize => t("Controls size"),
            Row::DebugLog => t("Detailed log"),
            Row::FirstRow => t("First row"),
            Row::Interface => t("Interface"),
            Row::Clock => t("Clock"),
            Row::Resolution => t("Interface resolution"),
            Row::TabShown(tab) => tab.label(),
            Row::UiLanguage => t("Interface language"),
            Row::ContentLanguage => t("Titles and synopses"),
            Row::AudioLanguage => t("Preferred audio"),
            Row::SubtitleLanguage => t("Preferred subtitles"),
            Row::OpenLastProfile => t("Open my last profile"),
            Row::SignOut => t("Sign Out"),
        }
    }

    fn icon(self) -> Icon {
        match self {
            Row::Quality => Icon::Tv,
            Row::Subtitles | Row::SubtitleLanguage => Icon::Bubble,
            Row::Previews => Icon::Photo,
            Row::SkipFor => Icon::Skip,
            Row::SubtitleSize => Icon::TextSize,
            Row::SubtitleTiming => Icon::Clock,
            Row::SubtitleColour => Icon::Sparkles,
            Row::ControlsSize => Icon::TextSize,
            Row::DebugLog => Icon::Info,
            Row::FirstRow => Icon::Rows,
            Row::Interface => Icon::Sparkles,
            Row::Clock => Icon::Clock,
            Row::Resolution => Icon::Tv,
            Row::TabShown(Tab::Simulcast) => Icon::Tv,
            Row::TabShown(Tab::Music) => Icon::Note,
            Row::TabShown(Tab::MyList) => Icon::Heart,
            Row::TabShown(_) => Icon::Film,
            Row::UiLanguage => Icon::Tv,
            Row::ContentLanguage => Icon::TextSize,
            Row::AudioLanguage => Icon::Speaker,
            Row::OpenLastProfile => Icon::User,
            Row::SignOut => Icon::Logout,
        }
    }
}

/// Subtitle timing's steps, in milliseconds: earlier (negative) or later.
const SUBTITLE_DELAYS: [i32; 13] = [-1000, -750, -500, -300, -200, -100, 0, 100, 200, 300, 500, 750, 1000];

/// "0.25 s later", with the interface's decimal separator.
fn delay_label(ms: i32) -> String {
    if ms == 0 {
        return t("In sync").into();
    }
    let seconds = format!("{:.2}", ms.unsigned_abs() as f32 / 1000.0);
    let seconds = seconds.trim_end_matches('0').trim_end_matches('.').to_string();
    let seconds = if i18n::lang() == Lang::En { seconds } else { seconds.replace('.', ",") };
    if ms < 0 { tr!("{} s earlier", seconds) } else { tr!("{} s later", seconds) }
}

impl Settings {
    /// How much bigger than normal drawn subtitles are.
    pub fn subtitle_scale(&self) -> f32 {
        subtitle_scale_of(&self.subtitle_size)
    }
}

/// How much bigger than normal a subtitle size is.
pub fn subtitle_scale_of(size: &str) -> f32 {
    match size {
        "small" => 0.8,
        "large" => 1.25,
        "huge" => 1.5,
        _ => 1.0,
    }
}

/// Subtitle size's choices (as stored, as named), here and in the player's menu.
pub fn subtitle_sizes() -> Vec<(String, String)> {
    [("small", t("Small")), ("normal", t("Normal")), ("large", t("Large")), ("huge", t("Extra large"))]
        .iter()
        .map(|(value, label)| (value.to_string(), label.to_string()))
        .collect()
}

/// Subtitle colour's choices.
pub fn subtitle_colours() -> Vec<(String, String)> {
    [("white", t("White")), ("yellow", t("Yellow")), ("cyan", t("Cyan")), ("green", t("Green")), ("pink", t("Pink"))]
        .iter()
        .map(|(value, label)| (value.to_string(), label.to_string()))
        .collect()
}

/// The colour drawn subtitles are filled with (white for anything unknown).
pub fn subtitle_colour_of(colour: &str) -> Color {
    match colour {
        "yellow" => Color(1.0, 0.92, 0.23, 1.0),
        "cyan" => Color(0.35, 0.9, 1.0, 1.0),
        "green" => Color(0.5, 1.0, 0.45, 1.0),
        "pink" => Color(1.0, 0.6, 0.82, 1.0),
        _ => Color(1.0, 1.0, 1.0, 1.0),
    }
}

/// Subtitle timing's choices, here and in the player's menu.
pub fn subtitle_delays() -> Vec<(String, String)> {
    SUBTITLE_DELAYS.iter().map(|ms| (ms.to_string(), delay_label(*ms))).collect()
}

const CONTENT_LANGUAGES: [&str; 11] =
    ["ar-SA", "de-DE", "en-US", "es-419", "es-ES", "fr-FR", "it-IT", "pt-BR", "pt-PT", "ru-RU", "hi-IN"];

fn sections() -> Vec<(&'static str, Vec<Row>)> {
    vec![
        (
            t("PLAYBACK"),
            vec![Row::Quality, Row::Subtitles, Row::SubtitleSize, Row::SubtitleTiming, Row::SubtitleColour, Row::Previews, Row::SkipFor, Row::ControlsSize],
        ),
        (t("HOME"), vec![Row::FirstRow, Row::Interface, Row::Clock]),
        (t("DISPLAY"), vec![Row::Resolution]),
        (
            t("TOP BAR"),
            vec![Tab::Simulcast, Tab::Series, Tab::Movies, Tab::Music, Tab::MyList].into_iter().map(Row::TabShown).collect(),
        ),
        (t("LANGUAGE"), vec![Row::UiLanguage, Row::ContentLanguage, Row::AudioLanguage, Row::SubtitleLanguage]),
        (t("ADVANCED"), vec![Row::DebugLog]),
        (t("ACCOUNT"), vec![Row::OpenLastProfile, Row::SignOut]),
    ]
}

/// The options of a row: (stored value, label).
fn options(row: Row, state: &State) -> Vec<(String, String)> {
    let pairs = |list: &[(&str, &str)]| list.iter().map(|(v, l)| (v.to_string(), l.to_string())).collect();
    match row {
        Row::Quality => pairs(&[
            ("adaptive", t("Automatic")),
            ("1080p", "Full HD (1080p)"),
            ("720p", "HD (720p)"),
            ("480p", "SD (480p)"),
            ("360p", "360p"),
            ("240p", "240p"),
        ]),
        Row::Subtitles => pairs(&[("hardsub", t("Burned into the video (Hardsub)")), ("softsub", t("Drawn by the app (Softsub)"))]),
        Row::Previews => pairs(&[("yes", t("Yes")), ("no", t("No"))]),
        Row::SkipFor => [5, 10, 15, 30].iter().map(|seconds| (seconds.to_string(), tr!("{} seconds", seconds))).collect(),
        Row::SubtitleSize => subtitle_sizes(),
        Row::SubtitleTiming => subtitle_delays(),
        Row::SubtitleColour => subtitle_colours(),
        Row::FirstRow => pairs(&[("suggestions", t("Suggestions")), ("continue", t("Continue watching"))]),
        Row::Interface => pairs(&[("full", t("Full")), ("lite", t("Lite"))]),
        Row::ControlsSize => pairs(&[("normal", t("Normal")), ("small", t("Small"))]),
        Row::DebugLog => pairs(&[("no", t("No")), ("yes", t("Yes"))]),
        Row::OpenLastProfile => pairs(&[("no", t("No")), ("yes", t("Yes"))]),
        Row::Clock => pairs(&[("24", t("24-hour")), ("12", t("12-hour (AM / PM)"))]),
        Row::Resolution => pairs(&[("1080p", t("1080p (recommended)")), ("1440p", "1440p"), ("2160p", "4K (2160p)")]),
        Row::TabShown(_) => pairs(&[("show", t("Show")), ("hide", t("Hide"))]),
        // the TV's language first, then each by its own name
        Row::UiLanguage => std::iter::once(("auto".to_string(), tr!("TV language ({})", i18n::tv_lang().endonym())))
            .chain(Lang::ALL.iter().map(|lang| (lang.code().to_string(), lang.endonym().to_string())))
            .collect(),
        Row::ContentLanguage => CONTENT_LANGUAGES.iter().map(|code| (code.to_string(), language_name(code))).collect(),
        Row::AudioLanguage => {
            let mut list = vec![("ja-JP".to_string(), language_name("ja-JP"))];
            if let Some((audio, _)) = &state.account.languages {
                list.extend(audio.iter().filter(|(code, _)| code != "ja-JP").map(|(code, _)| (code.clone(), language_name(code))));
            }
            list
        }
        Row::SubtitleLanguage => {
            let mut list = vec![("off".to_string(), t("None").to_string())];
            if let Some((_, subtitles)) = &state.account.languages {
                list.extend(subtitles.iter().map(|(code, _)| (code.clone(), language_name(code))));
            }
            list
        }
        Row::SignOut => Vec::new(),
    }
}

/// The row's current value, as stored.
fn value(row: Row, state: &State) -> Option<String> {
    let s = &state.settings;
    let profile = state.account.profile();
    Some(match row {
        Row::Quality => s.video_quality.clone(),
        Row::Subtitles => s.subtitles.clone(),
        Row::Previews => if s.previews { "yes" } else { "no" }.into(),
        Row::SkipFor => s.skip_for.to_string(),
        Row::SubtitleSize => s.subtitle_size.clone(),
        Row::SubtitleTiming => s.subtitle_delay_ms.to_string(),
        Row::SubtitleColour => s.subtitle_colour.clone(),
        Row::ControlsSize => if s.small_controls { "small" } else { "normal" }.into(),
        Row::DebugLog => if s.debug_log { "yes" } else { "no" }.into(),
        Row::OpenLastProfile => if s.open_last_profile { "yes" } else { "no" }.into(),
        Row::FirstRow => if s.continue_first { "continue" } else { "suggestions" }.into(),
        Row::Interface => if s.lite { "lite" } else { "full" }.into(),
        Row::Clock => if s.clock_24h { "24" } else { "12" }.into(),
        Row::Resolution => s.ui_resolution.clone(),
        Row::TabShown(tab) => if s.tab_hidden(tab) { "hide" } else { "show" }.into(),
        Row::UiLanguage => Lang::from_code(&s.ui_language).map_or("auto", Lang::code).into(),
        Row::ContentLanguage => profile?.content_language.clone(),
        Row::AudioLanguage => profile?.audio_language.clone(),
        Row::SubtitleLanguage => profile?.subtitle_language.clone(),
        Row::SignOut => return None,
    })
}

fn value_label(row: Row, state: &State) -> Option<String> {
    let value = value(row, state)?;
    match row {
        Row::ContentLanguage | Row::AudioLanguage => Some(language_name(&value)),
        Row::SubtitleLanguage => Some(language_name(&value)),
        _ => options(row, state).into_iter().find(|(v, _)| *v == value).map(|(_, label)| label),
    }
}

pub struct SettingsPage {
    /// shown on its own (from the profile picker), not under the top bar
    standalone: bool,
    focus: usize,
    scroll: f32,
    /// the row whose options are open, the option focused, and the list's scroll
    open: Option<(Row, usize, f32)>,
}

const ROW_H: f32 = 76.0;
const ROW_GAP: f32 = 8.0;
const SECTION_GAP: f32 = 26.0;
const SECTION_TITLE: f32 = 38.0;
const LIST_X: f32 = 864.0;
const LIST_W: f32 = 1020.0;

impl SettingsPage {
    pub fn new(standalone: bool) -> SettingsPage {
        SettingsPage { standalone, focus: 0, scroll: 0.0, open: None }
    }

    fn rows() -> Vec<Row> {
        sections().into_iter().flat_map(|(_, rows)| rows).collect()
    }

    fn apply(&mut self, row: Row, chosen: &str, env: &mut Env) -> Nav {
        let s = &mut env.state.settings;
        match row {
            Row::Quality => s.video_quality = chosen.into(),
            Row::Subtitles => s.subtitles = chosen.into(),
            Row::Previews => s.previews = chosen == "yes",
            Row::SkipFor => s.skip_for = chosen.parse().unwrap_or(10),
            Row::SubtitleSize => s.subtitle_size = chosen.into(),
            Row::SubtitleTiming => s.subtitle_delay_ms = chosen.parse().unwrap_or(0),
            Row::SubtitleColour => s.subtitle_colour = chosen.into(),
            Row::ControlsSize => s.small_controls = chosen == "small",
            Row::DebugLog => s.debug_log = chosen == "yes",
            Row::OpenLastProfile => s.open_last_profile = chosen == "yes",
            Row::FirstRow => s.continue_first = chosen == "continue",
            Row::Interface => s.lite = chosen == "lite",
            Row::Clock => s.clock_24h = chosen == "24",
            Row::Resolution => s.ui_resolution = chosen.into(),
            Row::TabShown(tab) => {
                s.hidden_tabs.retain(|key| key != tab.key());
                if chosen == "hide" {
                    s.hidden_tabs.push(tab.key().to_string());
                }
            }
            // at once: everything, this page too, draws in it from the next frame
            Row::UiLanguage => {
                s.ui_language = chosen.into();
                i18n::apply(chosen);
            }
            Row::ContentLanguage | Row::AudioLanguage | Row::SubtitleLanguage => {
                let Some(profile) = env.state.account.profile().cloned() else { return Nav::Stay };
                let field = match row {
                    Row::ContentLanguage => "preferred_communication_language",
                    Row::AudioLanguage => "preferred_content_audio_language",
                    _ => "preferred_content_subtitle_language",
                };
                let value = if chosen == "off" { serde_json::Value::Null } else { json!(chosen) };
                env.worker.send(Command::UpdateProfile { id: profile.id.clone(), fields: json!({ field: value }) });
                // shown at once; the profile list that comes back confirms it
                if let Some(p) = env.state.account.profiles.list.iter_mut().find(|p| p.id == profile.id) {
                    match row {
                        Row::ContentLanguage => p.content_language = chosen.into(),
                        Row::AudioLanguage => p.audio_language = chosen.into(),
                        _ => p.subtitle_language = chosen.into(),
                    }
                }
                return Nav::Stay;
            }
            Row::SignOut => return Nav::Stay,
        }
        Nav::SettingsChanged
    }
}

impl Page for SettingsPage {
    fn shown(&mut self, env: &mut Env) {
        if env.state.account.languages.is_none() {
            env.worker.send(Command::Languages);
        }
    }

    fn event(&mut self, _event: &Event, _env: &mut Env) {}

    /// The pointer: a setting (area 0) or one of the open setting's options (area 1).
    fn hover(&mut self, spot: Spot) {
        match (&mut self.open, spot.area) {
            (Some((_, focus, _)), 1) => *focus = spot.index,
            (None, 0) => self.focus = spot.index,
            _ => {}
        }
    }

    fn click(&mut self, spot: Spot, _at: (f32, f32), env: &mut Env) -> Option<Nav> {
        // a click beside the open options closes them
        (self.open.is_some() && spot.area != 1).then(|| self.key(Key::Back, env))
    }

    fn key(&mut self, key: Key, env: &mut Env) -> Nav {
        if let Some((row, focus, _)) = self.open.as_mut() {
            let count = options(*row, env.state).len();
            match key {
                Key::Up => *focus = focus.saturating_sub(1),
                Key::Down => *focus = (*focus + 1).min(count.saturating_sub(1)),
                Key::Back => self.open = None,
                Key::Ok => {
                    let row = *row;
                    let chosen = options(row, env.state).get(*focus).map(|(v, _)| v.clone());
                    self.open = None;
                    if let Some(chosen) = chosen {
                        return self.apply(row, &chosen, env);
                    }
                }
                _ => {}
            }
            return Nav::Stay;
        }
        let rows = Self::rows();
        match key {
            Key::Up => {
                if self.focus == 0 {
                    return if self.standalone { Nav::Stay } else { Nav::Bar };
                }
                self.focus -= 1;
            }
            Key::Down => self.focus = (self.focus + 1).min(rows.len() - 1),
            Key::Back => return Nav::Back,
            Key::Ok => match rows[self.focus] {
                Row::SignOut => {
                    return Nav::Alert(Alert::new(
                        Text::Key("Sign Out"),
                        Some(Text::Key("Are you sure you want to sign out?")),
                        AlertAction::SignOut,
                    ));
                }
                row => {
                    let list = options(row, env.state);
                    let current = value(row, env.state);
                    let focus = list.iter().position(|(v, _)| Some(v) == current.as_ref()).unwrap_or(0);
                    self.open = Some((row, focus, 0.0));
                }
            },
            _ => {}
        }
        Nav::Stay
    }

    fn draw(&mut self, ui: &mut Ui, state: &State, focused: bool) {
        let (top, bottom) = if self.standalone { (0.0, 1080.0) } else { (136.0, 1056.0) };
        // side column, centred in the page's height
        let column_h = 300.0 + 40.0 + 68.0 + 10.0 + 28.0;
        let y0 = top + (bottom - top - column_h) / 2.0;
        let tile = Rect::new(48.0 + (620.0 - 300.0) / 2.0, y0, 300.0, 300.0);
        ui.gfx.gradient_rounded(tile, 66.0, Color::rgb(0x3a3a42), Color::rgb(0x1c1c21), true);
        ui.gfx.icon_centered(Icon::Gear, tile.x + 150.0, tile.y + 150.0, 190.0, Color::rgb(0xd1d1d6));
        ui.text_centered(Font::Bold, 56.0, 358.0, y0 + 340.0, t("Settings"), TEXT);
        let version = concat!("Crunchy ", env!("CARGO_PKG_VERSION"));
        ui.text_centered(Font::Regular, 22.0, 358.0, y0 + 418.0, version, DIM);

        let list_top = if self.standalone { 110.0 } else { 146.0 };
        let list_bottom = if self.standalone { 1020.0 } else { 1056.0 };
        ui.gfx.clip(Some(Rect::new(LIST_X - 20.0, list_top, LIST_W + 40.0, list_bottom - list_top)));
        if let Some((row, focus, scroll)) = self.open.as_mut() {
            let list = options(*row, state);
            let current = value(*row, state);
            let target = (*focus as f32 * (ROW_H + ROW_GAP) + SECTION_TITLE - (list_bottom - list_top) / 2.0).max(0.0);
            *scroll = approach(*scroll, pointer::follow(*scroll, target), ui.dt, 14.0);
            let mut y = list_top - *scroll;
            section_title(ui, &row.label().to_uppercase(), y);
            y += SECTION_TITLE;
            for (index, (v, label)) in list.iter().enumerate() {
                let look = focused && index == *focus;
                let r = row_rect(y, look);
                ui.hit(row_rect(y, false), Spot::new(1, 0, index));
                draw_row_box(ui, r, look);
                let ink = if look { BG } else { TEXT };
                ui.gfx.text(Font::Regular, 25.0, r.x + 26.0, r.y + 23.0, label, ink, Some(r.w - 100.0));
                if Some(v) == current.as_ref() {
                    ui.gfx.icon(Icon::Check, r.x + r.w - 26.0 - 26.0, r.y + 25.0, 26.0, ink);
                }
                y += ROW_H + ROW_GAP;
            }
        } else {
            let mut y = list_top;
            let mut index = 0;
            let mut focus_y = 0.0;
            // where the focused row sits, to scroll to it
            for (_, rows) in sections() {
                y += SECTION_TITLE;
                for _ in rows {
                    if index == self.focus {
                        focus_y = y - list_top;
                    }
                    y += ROW_H + ROW_GAP;
                    index += 1;
                }
                y += SECTION_GAP;
            }
            let target = (focus_y - (list_bottom - list_top) / 2.0 + ROW_H).clamp(0.0, (y - list_bottom).max(0.0));
            self.scroll = approach(self.scroll, pointer::follow(self.scroll, target), ui.dt, 14.0);
            let mut y = list_top - self.scroll;
            let mut index = 0;
            for (title, rows) in sections() {
                section_title(ui, title, y);
                y += SECTION_TITLE;
                for row in rows {
                    let look = focused && index == self.focus;
                    let r = row_rect(y, look);
                    ui.hit(row_rect(y, false), Spot::new(0, 0, index));
                    draw_row_box(ui, r, look);
                    let ink = if look { BG } else { TEXT };
                    let soft = if look { Color(0.043, 0.043, 0.055, 0.62) } else { MUTED };
                    ui.gfx.icon(row.icon(), r.x + 26.0, r.y + 24.0, 28.0, ink);
                    ui.gfx.text(Font::Regular, 25.0, r.x + 72.0, r.y + 23.0, row.label(), ink, Some(r.w - 600.0));
                    let has_options = row != Row::SignOut;
                    let mut right = r.x + r.w - 26.0;
                    if has_options {
                        ui.gfx.icon(Icon::ChevronRight, right - 22.0, r.y + 27.0, 22.0, if look { soft } else { DIM });
                        right -= 22.0 + 14.0;
                    }
                    let shown = value_label(row, state);
                    match shown {
                        Some(text) => {
                            let w = ui.gfx.measure(Font::Regular, 25.0, &text).min(520.0);
                            ui.gfx.text(Font::Regular, 25.0, right - w, r.y + 23.0, &text, soft, Some(520.0));
                        }
                        None if has_options => ui.skeleton(Rect::new(right - 140.0, r.y + 27.0, 140.0, 22.0), 6.0),
                        None => {}
                    }
                    y += ROW_H + ROW_GAP;
                    index += 1;
                }
                y += SECTION_GAP;
            }
        }
        ui.gfx.clip(None);
    }
}

fn section_title(ui: &mut Ui, title: &str, y: f32) {
    let mut x = LIST_X + 12.0 + 24.0;
    for ch in title.chars() {
        x += ui.gfx.text(Font::Bold, 20.0, x, y, &ch.to_string(), DIM, None) + 1.2;
    }
}

fn row_rect(y: f32, focused: bool) -> Rect {
    let r = Rect::new(LIST_X + 12.0, y, LIST_W - 24.0, ROW_H);
    if focused { r.scaled(1.02) } else { r }
}

fn draw_row_box(ui: &mut Ui, r: Rect, focused: bool) {
    ui.gfx.rect(r, 14.0, if focused { TEXT } else { Color(1.0, 1.0, 1.0, 0.07) });
}

#[cfg(test)]
mod tests {
    #[test]
    fn subtitle_size_and_timing_have_sensible_choices() {
        let mut settings = Settings::default();
        assert_eq!(settings.subtitle_scale(), 1.0);
        settings.subtitle_size = "huge".into();
        assert_eq!(settings.subtitle_scale(), 1.5);
        settings.subtitle_size = "nonsense".into();
        assert_eq!(settings.subtitle_scale(), 1.0, "an unknown size is normal");
        assert!(super::SUBTITLE_DELAYS.contains(&0));
        assert_eq!(super::delay_label(0), crate::app::i18n::t("In sync"));
        let later = super::delay_label(250);
        assert!(later.contains("25"), "{later}");
    }

    #[test]
    fn old_settings_get_drawn_subtitles_and_lose_4k_once() {
        let dir = std::env::temp_dir().join(format!("crunchy-settings-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("settings.json"), r#"{"video_quality":"2160p","subtitles":"hardsub"}"#).unwrap();
        let mut settings = Settings::load(&dir);
        assert_eq!(settings.subtitles, "softsub", "the dead setting starts on the new default");
        assert_eq!(settings.video_quality, "1080p");
        assert_eq!(settings.version, super::VERSION);
        // chosen afterwards, it stays
        settings.subtitles = "hardsub".into();
        settings.save();
        assert_eq!(Settings::load(&dir).subtitles, "hardsub");
        let _ = std::fs::remove_dir_all(&dir);
    }

    use super::Settings;

    #[test]
    fn settings_saved_before_the_language_was_one_still_load() {
        let saved = r#"{"video_quality":"720p","subtitles":"softsub","previews":false,"continue_first":true,"lite":false,
            "clock_24h":false,"hidden_tabs":["musics"],"ui_resolution":"1080p","last_profile":null}"#;
        let settings: Settings = serde_json::from_str(saved).unwrap();
        assert_eq!(settings.ui_language, "auto");
        assert_eq!((settings.video_quality.as_str(), settings.clock_24h), ("720p", false));
    }
}
