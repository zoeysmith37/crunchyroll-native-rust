//! The Magic Remote's pointer. Screens are drawn from scratch each frame and only remember what has the focus, so
//! while one draws, everything it could be clicked on says where it is ([`Hits`]): the next frame looks the pointer
//! up in that list. Hovering a thing moves the focus to it (each screen's `hover` turns its [`Spot`] into its own
//! focus), and a click is OK on it: everything OK does stays the one way in.
//!
//! A list that follows the focus would slide away from under a pointer that just focused something in it, which
//! would focus the next thing along, and so on. So while the pointer is what moved the focus ([`led`]), lists stay
//! where they are; the wheel, the arrows at a row's ends and the remote's keys move them, and a click lets them
//! catch up.

use std::cell::Cell;

use crate::gfx::Rect;
use crate::platform::Key;

/// Something on a screen the pointer can land on, in that screen's own terms (which list, which row, which item):
/// the screen draws it with one and gets it back in `hover`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Spot {
    pub area: u8,
    pub row: usize,
    pub index: usize,
}

impl Spot {
    pub const fn new(area: u8, row: usize, index: usize) -> Spot {
        Spot { area, row, index }
    }
}

/// Who drew a thing: they're asked about it, and a dialog leaves only its own buttons to click.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Layer {
    #[default]
    Page,
    Bar,
    Alert,
}

/// What a thing under the pointer does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// hovering focuses it, a click is OK on it
    Focus,
    /// an arrow at a row's end: a click focuses the spot and lets the row scroll to it (hovering does nothing)
    Scroll,
    /// a click is this key (hovering does nothing)
    Press(Key),
    /// a panel's background: takes the click so it doesn't reach what's under the panel
    Nothing,
}

#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub rect: Rect,
    pub layer: Layer,
    pub spot: Spot,
    pub act: Act,
}

/// What the frame being drawn can be clicked on, and where the pointer is.
#[derive(Default)]
pub struct Hits {
    list: Vec<Hit>,
    /// who's drawing now
    pub layer: Layer,
    /// the pointer, in UI coordinates, while it's on screen
    pub at: Option<(f32, f32)>,
}

impl Hits {
    /// A new frame: the last one's list is handed back to look the pointer up in.
    pub fn take(&mut self) -> Vec<Hit> {
        self.layer = Layer::Page;
        std::mem::take(&mut self.list)
    }

    pub fn add(&mut self, rect: Rect, clip: Option<Rect>, spot: Spot, act: Act) {
        let rect = match clip {
            Some(clip) => match rect.intersect(clip) {
                Some(rect) => rect,
                None => return,
            },
            None => rect,
        };
        self.list.push(Hit { rect, layer: self.layer, spot, act });
    }

    /// Whether the pointer is over `rect` (for a thing that lights up under it).
    pub fn over(&self, rect: Rect) -> bool {
        self.at.is_some_and(|(x, y)| rect.contains(x, y))
    }

    pub fn pointing(&self) -> bool {
        self.at.is_some()
    }
}

/// The top thing under `(x, y)`: the last drawn, a dialog's only when one is open.
pub fn under(list: &[Hit], x: f32, y: f32, dialog: bool) -> Option<Hit> {
    list.iter().rev().filter(|hit| !dialog || hit.layer == Layer::Alert).find(|hit| hit.rect.contains(x, y)).copied()
}

thread_local! {
    // the UI's thread's (each test has its own)
    static LED: Cell<bool> = const { Cell::new(false) };
}

/// The pointer moved the focus last: lists hold still rather than follow it.
pub fn led() -> bool {
    LED.with(Cell::get)
}

pub fn set_led(led: bool) {
    LED.with(|cell| cell.set(led));
}

/// How far a list moves toward where the focus wants it: not at all while the pointer leads.
pub fn follow(current: f32, target: f32) -> f32 {
    if led() { current } else { target }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_top_thing_under_the_pointer_wins_and_a_dialog_keeps_the_rest_out() {
        let mut hits = Hits::default();
        hits.add(Rect::new(0.0, 0.0, 100.0, 100.0), None, Spot::new(0, 0, 1), Act::Focus);
        hits.layer = Layer::Bar;
        hits.add(Rect::new(50.0, 50.0, 100.0, 100.0), None, Spot::new(0, 0, 2), Act::Focus);
        let list = hits.take();
        assert_eq!(under(&list, 75.0, 75.0, false).unwrap().spot.index, 2, "drawn later, on top");
        assert_eq!(under(&list, 10.0, 10.0, false).unwrap().spot.index, 1);
        assert!(under(&list, 300.0, 300.0, false).is_none());
        assert!(under(&list, 10.0, 10.0, true).is_none(), "under a dialog nothing else is clickable");
        assert!(hits.take().is_empty(), "a new list each frame");
        assert_eq!(hits.layer, Layer::Page);
    }

    #[test]
    fn a_row_holds_still_while_the_pointer_leads_and_follows_the_keys() {
        use crate::app::ui::row_scroll;
        set_led(true);
        assert_eq!(row_scroll(0.0, 6, 3, 100.0, 1.0), 0.0, "the pointer focused something along it: it stays");
        set_led(false);
        assert!(row_scroll(0.0, 6, 3, 100.0, 1.0) > 250.0, "the arrows: it slides to the focus");
    }

    #[test]
    fn a_rows_arrows_page_along_it() {
        use crate::app::ui::row_arrow_spots;
        assert_eq!(row_arrow_spots(10, 0.0, 100.0, 4, 3), (None, Some(7)), "at the start only the right one");
        // focusing 7 with the focus kept 3 in from the left shows 4.. : a page on
        assert_eq!(row_arrow_spots(10, 400.0, 100.0, 4, 3), (Some(3), Some(9)));
        assert_eq!(row_arrow_spots(10, 600.0, 100.0, 4, 3), (Some(5), None), "the end in view: no right one");
        assert_eq!(row_arrow_spots(3, 0.0, 100.0, 4, 3), (None, None), "all of it in view");
    }

    #[test]
    fn what_a_clip_hides_cant_be_clicked() {
        let mut hits = Hits::default();
        let clip = Some(Rect::new(0.0, 100.0, 1920.0, 400.0));
        hits.add(Rect::new(0.0, 50.0, 100.0, 100.0), clip, Spot::new(0, 0, 1), Act::Focus);
        hits.add(Rect::new(0.0, 600.0, 100.0, 100.0), clip, Spot::new(0, 0, 2), Act::Focus);
        let list = hits.take();
        assert!(under(&list, 10.0, 60.0, false).is_none(), "the part outside the clip");
        assert_eq!(under(&list, 10.0, 120.0, false).unwrap().spot.index, 1);
        assert_eq!(list.len(), 1, "wholly hidden: not there at all");
    }
}
