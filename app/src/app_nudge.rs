//! Nudges: the button lockout, the window shake (a buzz on Android) and the notes and sounds when a nudge
//! is sent or received.

#[cfg(not(target_os = "android"))]
use std::rc::Rc;

use lancer_core::{identity::UserId, model::ChatId};
#[cfg(not(target_os = "android"))]
use slint::ComponentHandle;

use crate::i18n::{tr, tr_args};
use crate::{
    chat_model::{self, format_time, Line},
    platform::NotifyChannel,
    sound, App,
};
#[cfg(not(target_os = "android"))]
use crate::shake;

/// Windows can be moved by the program, except on Wayland (no positioning there).
#[cfg(not(target_os = "android"))]
pub(crate) fn window_can_move() -> bool {
    !(cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some() && std::env::var("XDG_SESSION_TYPE").map_or(true, |t| t != "x11"))
}

impl App {
    /// Lock the nudge button of `chat` for the cooldown and update the button.
    pub(crate) fn lock_nudge(&mut self, chat: ChatId) {
        self.nudge_until.insert(chat, std::time::Instant::now() + lancer_core::notify::NUDGE_COOLDOWN);
        self.refresh_nudge_button();
    }

    /// Enable the button unless the open chat is locked (also called every tick, so it unlocks by itself).
    pub(crate) fn refresh_nudge_button(&mut self) {
        let now = std::time::Instant::now();
        self.nudge_until.retain(|_, until| *until > now);
        let locked = self.selected.as_ref().is_some_and(|c| self.nudge_until.contains_key(c));
        if let Some(ui) = self.ui.upgrade() {
            if ui.get_nudge_enabled() == locked {
                ui.set_nudge_enabled(!locked);
            }
        }
    }

    /// We nudged `chat`: say so in the chat, play the sound (not when Busy), start the lockout.
    pub(crate) fn on_nudge_sent(&mut self, chat: ChatId) {
        let line = Line::system_note(tr_args("You nudged {}", &[&self.chat_name(&chat)]), format_time(chrono::Local::now()));
        self.add_line(chat.clone(), line);
        self.cue(sound::Sound::Nudge);
        self.start_shake(); // the sender's window shakes too
        self.lock_nudge(chat);
    }

    /// Shake the window ~600 ms in random 2D directions with decaying offsets (nudge, for sender and
    /// receiver) if it is visible and we are not Busy; the position is restored at the end. Where windows
    /// cannot be moved (Wayland, or a maximized window) the content shakes instead (`shake-x` / `shake-y`).
    #[cfg(not(target_os = "android"))]
    pub(crate) fn start_shake(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        use slint::winit_030::WinitWindowAccessor;
        if self.me.status == lancer_core::model::Status::Busy || !ui.window().is_visible() || self.shake_timer.running() {
            return;
        }
        // moving a minimized or maximized window can break its restore
        let (minimized, maximized) = ui.window().with_winit_window(|w| (w.is_minimized() == Some(true), w.is_maximized())).unwrap_or_default();
        if minimized {
            return;
        }
        let origin = ui.window().position();
        let move_window = window_can_move() && !maximized;
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
        let start = std::time::Instant::now();
        let (weak, timer) = (self.ui.clone(), Rc::downgrade(&self.shake_timer));
        self.shake_timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(shake::STEP_MS), move || {
            let ms = start.elapsed().as_millis() as u64;
            let (dx, dy) = shake::offset(ms, seed); // (0, 0) once over: that restores the position
            if let Some(ui) = weak.upgrade() {
                if move_window {
                    ui.window().set_position(slint::PhysicalPosition::new(origin.x + dx, origin.y + dy));
                } else {
                    ui.set_shake_x(dx as f32);
                    ui.set_shake_y(dy as f32);
                }
            }
            if ms >= shake::DURATION_MS {
                if let Some(timer) = timer.upgrade() {
                    timer.stop();
                }
            }
        });
    }
    /// Android: a buzz instead of the window shake, but never while Busy.
    #[cfg(target_os = "android")]
    pub(crate) fn start_shake(&mut self) {
        if self.me.status != lancer_core::model::Status::Busy {
            crate::platform::vibrate();
        }
    }

    /// Someone nudged `chat` (the sound already came with the `NotifyEvent`).
    pub(crate) fn on_nudge_received(&mut self, chat: ChatId, from: &UserId) {
        let name = self.display_name(from);
        let text = chat_model::nudge_note(&name, &chat);
        self.add_line(chat.clone(), Line::system_note(text.clone(), format_time(chrono::Local::now())));
        // A nudge is news: it counts as unread like a message, and shows a toast.
        self.mark_unread(&chat);
        let group = match &chat {
            ChatId::GroupChat(g) => self.groups.iter().find(|x| x.id == *g).map(|x| x.name.as_str()),
            ChatId::Direct(_) => None,
        };
        // the whole note as the body: translations may put the name anywhere in it
        let title = group.map_or_else(|| tr("Nudge"), str::to_string);
        self.toast(NotifyChannel::Messages, Some(&chat), Some(&chat), &title, &text);
        self.start_shake();
        self.lock_nudge(chat);
    }
}
