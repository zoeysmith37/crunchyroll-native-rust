//! Inicio: Crunchyroll's home feed as a [`Feed`], "continue watching" first or second as the settings say.

use std::collections::HashMap;

use crunchy_core::catalog::RowSpec;
use crunchy_core::content::Hero;

use crate::platform::Key;

use super::feed::{Feed, FeedNav, FeedRow};
use super::theme::row_title;
use super::ui::Ui;
use super::worker::{Command, Event};
use super::{Env, Nav, Page, State};

pub struct HomePage {
    feed: Option<Feed>,
    specs: Vec<RowSpec>,
    heroes: HashMap<String, Hero>,
    requested: bool,
    /// the key of the home asked for last: answers with another (an older order, an earlier load) are dropped
    key: u64,
    /// the interface's locale the rows were asked in (Crunchyroll's curated row titles come in it)
    locale: &'static str,
    /// the rows' list couldn't be had: how many times in a row, and when it's asked again
    failures: u32,
    retry_at: Option<std::time::Instant>,
    /// the order the rows were asked in, to reload when the setting changes
    continue_first: bool,
    /// the focus comes down from the bar once the first row arrives
    grab: bool,
    /// the player closes seen: "continue watching" reloads when another one closes
    watched: u64,
}

impl HomePage {
    pub fn new() -> HomePage {
        HomePage {
            feed: None,
            specs: Vec::new(),
            heroes: HashMap::new(),
            requested: false,
            key: 0,
            locale: "",
            failures: 0,
            retry_at: None,
            continue_first: false,
            grab: true,
            watched: 0,
        }
    }
}

impl HomePage {
    /// Asks for the rows' list (again), under a new key: whatever was on its way for the last one is dropped.
    fn load(&mut self, worker: &super::worker::Worker) {
        self.requested = true;
        self.retry_at = None;
        self.feed = None;
        self.specs.clear();
        self.key = super::worker::next_key();
        self.locale = super::i18n::lang().locale();
        worker.send(Command::LoadHome { key: self.key, continue_first: self.continue_first, locale: self.locale.into() });
    }
}

impl Page for HomePage {
    fn shown(&mut self, env: &mut Env) {
        let continue_first = env.state.settings.continue_first;
        if !self.requested || continue_first != self.continue_first {
            self.continue_first = continue_first;
            self.load(env.worker);
        }
        self.grab = true;
    }

    /// The interface's language changed: Crunchyroll's row titles come again in it.
    fn settings_changed(&mut self, env: &mut Env) {
        if self.requested && self.locale != super::i18n::lang().locale() {
            self.load(env.worker);
        }
    }

    fn take_focus(&mut self) -> bool {
        let ready = self.feed.as_ref().is_some_and(|feed| feed.rows.first().is_some_and(|row| row.cards.is_some()));
        if self.grab && ready {
            self.grab = false;
            return true;
        }
        false
    }

    fn event(&mut self, event: &Event, _env: &mut Env) {
        match event {
            Event::Home { key, specs } if *key == self.key => {
                self.specs = specs.clone();
                self.failures = 0;
                let rows = specs.iter().map(|spec| FeedRow::new(row_title(spec))).collect();
                self.feed = Some(Feed::new(rows, 170.0));
            }
            Event::HomeFailed(key) if *key == self.key => {
                self.failures += 1;
                self.retry_at = Some(std::time::Instant::now() + super::feed::retry_delay(self.failures));
            }
            Event::Row { key, index, cards } if *key == self.key => {
                if let Some(feed) = self.feed.as_mut() {
                    feed.loaded(*index, cards.clone());
                }
            }
            Event::RowFailed { key, index } if *key == self.key => {
                if let Some(feed) = self.feed.as_mut() {
                    feed.load_failed(*index);
                }
            }
            Event::Heroes(heroes) => self.heroes.extend(heroes.iter().map(|(id, hero)| (id.clone(), hero.clone()))),
            _ => {}
        }
    }

    fn hover(&mut self, spot: super::pointer::Spot) {
        if let Some(feed) = self.feed.as_mut() {
            feed.hover(spot);
        }
    }

    fn key(&mut self, key: Key, _env: &mut Env) -> Nav {
        self.grab = false;
        let Some(feed) = self.feed.as_mut() else {
            return match key {
                Key::Up => Nav::Bar,
                Key::Back => Nav::Back,
                _ => Nav::Stay,
            };
        };
        match feed.key(key) {
            FeedNav::Stay => Nav::Stay,
            FeedNav::Up => Nav::Bar,
            FeedNav::Back => Nav::Back,
            FeedNav::Open(card) => Nav::Open(card),
        }
    }

    fn draw(&mut self, ui: &mut Ui, state: &State, focused: bool) {
        if self.retry_at.is_some_and(|at| std::time::Instant::now() >= at) {
            self.load(ui.worker);
        }
        // something was watched: the rows with progress in them come again
        if state.watched != self.watched {
            self.watched = state.watched;
            for (index, spec) in self.specs.iter().enumerate() {
                if matches!(spec, RowSpec::ContinueWatching) && self.feed.as_ref().is_some_and(|f| f.rows.get(index).is_some_and(|r| r.requested)) {
                    ui.worker.send(Command::LoadRow { key: self.key, index, spec: spec.clone() });
                }
            }
        }
        let key = self.key;
        match self.feed.as_mut() {
            Some(feed) => {
                feed.warm_audio = state.account.audio();
                for index in feed.wanted() {
                    if let Some(spec) = self.specs.get(index) {
                        ui.worker.send(Command::LoadRow { key, index, spec: spec.clone() });
                    }
                }
                feed.draw(ui, &self.heroes, focused);
            }
            None => {
                let mut feed = Feed::new(Vec::new(), 170.0);
                feed.draw(ui, &self.heroes, false);
                for slot in 0..5 {
                    let x = 48.0 + slot as f32 * super::theme::CARD_STEP;
                    ui.skeleton(crate::gfx::Rect::new(48.0, 684.0, 260.0, 28.0), 8.0);
                    ui.skeleton(crate::gfx::Rect::new(x, 740.0, super::theme::CARD_W, super::theme::CARD_H), super::theme::RADIUS);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::{sent, state};
    use crate::app::worker::Worker;
    use crunchy_core::model::Card;

    fn key_of(commands: &[Command]) -> u64 {
        match commands {
            [Command::LoadHome { key, locale, .. }] => {
                assert_eq!(locale, crate::app::i18n::lang().locale(), "asked in the interface's language");
                *key
            }
            other => panic!("expected one LoadHome, got {}", other.len()),
        }
    }

    #[test]
    fn rows_from_an_earlier_load_dont_land_in_this_one() {
        let (worker, mut commands, _events) = Worker::detached();
        let mut state = state();
        let mut page = HomePage::new();
        page.shown(&mut Env { worker: &worker, state: &mut state });
        let first = key_of(&sent(&mut commands));
        // the order changes (the "continue watching first" setting): the rows are asked again, in the new order
        state.settings.continue_first = !state.settings.continue_first;
        page.shown(&mut Env { worker: &worker, state: &mut state });
        let second = key_of(&sent(&mut commands));
        assert_ne!(first, second);
        let mut env = Env { worker: &worker, state: &mut state };
        // the first load's answers arrive late
        page.event(&Event::Home { key: first, specs: vec![RowSpec::Watchlist] }, &mut env);
        assert!(page.feed.is_none(), "the old order's rows aren't taken");
        page.event(&Event::Home { key: second, specs: vec![RowSpec::ContinueWatching, RowSpec::Watchlist] }, &mut env);
        page.event(&Event::Row { key: first, index: 0, cards: vec![Card::default()] }, &mut env);
        assert!(page.feed.as_ref().unwrap().rows[0].cards.is_none(), "before: the old row 0 filled the new row 0");
        page.event(&Event::Row { key: second, index: 0, cards: vec![] }, &mut env);
        assert!(page.feed.as_ref().unwrap().rows[0].cards.is_some());
    }

    #[test]
    fn the_rows_come_again_when_the_interface_language_changes() {
        let (worker, mut commands, _events) = Worker::detached();
        let mut state = state();
        let mut page = HomePage::new();
        page.shown(&mut Env { worker: &worker, state: &mut state });
        key_of(&sent(&mut commands));
        page.settings_changed(&mut Env { worker: &worker, state: &mut state });
        assert!(sent(&mut commands).is_empty(), "the same language: nothing to reload");
        // loaded in another language (here: as if the interface was Spanish then)
        page.locale = "es-419";
        page.settings_changed(&mut Env { worker: &worker, state: &mut state });
        key_of(&sent(&mut commands));
    }

    #[test]
    fn a_home_that_failed_to_load_is_asked_for_again() {
        let (worker, mut commands, _events) = Worker::detached();
        let mut state = state();
        let mut page = HomePage::new();
        page.shown(&mut Env { worker: &worker, state: &mut state });
        let key = key_of(&sent(&mut commands));
        page.event(&Event::HomeFailed(key), &mut Env { worker: &worker, state: &mut state });
        assert!(page.retry_at.is_some(), "before: the skeleton stayed, and coming back to Home didn't ask again");
        page.event(&Event::HomeFailed(key + 999), &mut Env { worker: &worker, state: &mut state });
        assert_eq!(page.failures, 1, "another load's failure isn't this one's");
    }
}
