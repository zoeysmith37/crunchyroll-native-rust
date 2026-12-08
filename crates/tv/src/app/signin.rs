//! The screens before the profiles: the skeleton while the session starts, and the sign-in code.

use crate::gfx::{Font, Icon, Rect};

use super::i18n::t;
use super::theme::*;
use super::ui::Ui;

pub const AVATAR_PICTURE: u32 = 480;

/// The Crunchyroll logo where the top bar has it.
pub fn brand(ui: &mut Ui) {
    ui.gfx.icon(Icon::Logo, 48.0, 53.0, 38.0, ACCENT);
}

/// The skeleton while the session starts; `failed`: why it couldn't (it goes again by itself, or with OK).
pub fn draw_starting(ui: &mut Ui, failed: Option<&str>) {
    brand(ui);
    if let Some(message) = failed {
        ui.gfx.text(Font::SemiBold, 34.0, PAD, 200.0, t("Couldn’t reach Crunchyroll. Press OK to try again."), TEXT, Some(1920.0 - 2.0 * PAD));
        ui.gfx.text(Font::Regular, 24.0, PAD, 260.0, message, MUTED, Some(1920.0 - 2.0 * PAD));
        for index in 0..5 {
            ui.skeleton(Rect::new(PAD + index as f32 * CARD_STEP, 740.0, CARD_W, CARD_H), RADIUS);
        }
        return;
    }
    ui.skeleton(Rect::new(PAD, 200.0, 560.0, 110.0), 12.0);
    ui.skeleton(Rect::new(PAD, 340.0, 780.0, 30.0), 8.0);
    ui.skeleton(Rect::new(PAD, 390.0, 700.0, 30.0), 8.0);
    for index in 0..5 {
        ui.skeleton(Rect::new(PAD + index as f32 * CARD_STEP, 740.0, CARD_W, CARD_H), RADIUS);
    }
}

pub fn draw_sign_in(ui: &mut Ui, code: Option<&str>, expired: bool, failed: Option<&str>) {
    brand(ui);
    ui.gfx.text(Font::Bold, 64.0, PAD, 220.0, t("Sign in"), TEXT, None);
    ui.gfx.text(Font::Regular, 30.0, PAD, 330.0, t("1. On your phone or computer, go to"), MUTED, None);
    ui.gfx.text(Font::SemiBold, 40.0, PAD, 380.0, crunchy_core::auth::ACTIVATE_URL, TEXT, None);
    ui.gfx.text(Font::Regular, 30.0, PAD, 470.0, t("2. Enter this code:"), MUTED, None);
    if let Some(message) = failed {
        ui.gfx.text(Font::SemiBold, 30.0, PAD, 560.0, t("Couldn’t reach Crunchyroll. Press OK to try again."), TEXT, None);
        ui.gfx.text(Font::Regular, 24.0, PAD, 620.0, message, MUTED, Some(1920.0 - 2.0 * PAD));
        return;
    }
    match code {
        Some(code) if !expired => {
            let mut x = PAD;
            for ch in code.to_uppercase().chars() {
                let r = Rect::new(x, 530.0, 96.0, 120.0);
                ui.gfx.rect(r, 18.0, SURFACE);
                ui.text_centered(Font::Bold, 64.0, r.x + r.w / 2.0, r.y + 22.0, &ch.to_string(), TEXT);
                x += 112.0;
            }
            ui.gfx.text(Font::Regular, 24.0, PAD, 690.0, t("The screen will move on by itself once you enter it."), MUTED, None);
        }
        Some(_) => {
            ui.gfx.text(Font::SemiBold, 30.0, PAD, 560.0, t("The code expired. Press OK to get a new one."), TEXT, None);
        }
        None => {
            for index in 0..6 {
                ui.skeleton(Rect::new(PAD + index as f32 * 112.0, 530.0, 96.0, 120.0), 18.0);
            }
        }
    }
}
