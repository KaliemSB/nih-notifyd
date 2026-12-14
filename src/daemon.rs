//! The daemon's state: what is shown, what is waiting, what is remembered, and whether
//! notifications are paused. Everything that happens arrives here as a [`Command`].

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use async_channel::{Receiver, Sender};
use gpui_kit::{AsyncApp, WindowHandle};

use crate::config::Config;
use crate::notification::{Fullscreen, Incoming, Notification};
use crate::script;
use crate::toaster::{ToastCommand, Toaster};
use crate::window;

/// The pause level `set-paused true` sets: nothing gets through.
pub const PAUSED: u32 = 100;

/// Why a notification went away, as reported by `NotificationClosed`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CloseReason {
    Expired = 1,
    Dismissed = 2,
    /// Closed by a `CloseNotification` call.
    Closed = 3,
}

pub enum Command {
    /// A notification arrived.
    Notify(Incoming),
    /// Its sender asked for a notification to be closed.
    Close(u32),
    Control(Control),
    Toast(ToastEvent),
    /// The focused window became fullscreen, or stopped being.
    Fullscreen(bool),
}

/// What the user asks for, through `nih-notifyctl`, D-Bus or a signal.
pub enum Control {
    CloseLast,
    CloseAll,
    /// Invoke an action; `id` 0 means the newest notification shown.
    Action { id: u32, key: String },
    /// Show a notification from history again: the given one, or the most recent.
    HistoryPop(Option<u32>),
    HistoryRemove(u32),
    HistoryClear,
    HistoryList(Sender<Vec<HistoryEntry>>),
    SetPauseLevel(u32),
    /// Enable, disable or toggle a rule; replies with its new state, if it exists.
    RuleEnable { name: String, enabled: Option<bool>, reply: Sender<Option<bool>> },
    RuleList(Sender<Vec<(String, bool)>>),
    /// Read the configuration file again; replies with what went wrong, if anything.
    Reload(Option<Sender<Result<(), String>>>),
}

/// What happened to a toast on screen.
pub enum ToastEvent {
    Closed { id: u32, reason: CloseReason },
    ActionInvoked { id: u32, key: String },
}

/// What the D-Bus side has to tell the outside world.
pub enum Signal {
    Closed { id: u32, reason: CloseReason },
    ActionInvoked { id: u32, key: String },
    HistoryRemoved(u32),
    HistoryCleared,
    ConfigReloaded,
    /// [`State`] changed: the pause level, the counts, or both.
    StateChanged { pause: bool, counts: bool },
}

/// Id, application, summary, body, urgency and arrival time (seconds since 1970).
pub type HistoryEntry = (u32, String, String, String, String, i64);

/// Figures other programs can read at any time, such as a status bar.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct State {
    pub pause_level: u32,
    pub displayed: u32,
    pub waiting: u32,
    pub history: u32,
}

pub type SharedState = Arc<Mutex<State>>;

pub struct Daemon {
    config: Config,
    config_path: PathBuf,
    /// Exists only while toasts are shown.
    window: Option<WindowHandle<Toaster>>,
    /// Notifications on screen, oldest first.
    displayed: Vec<Notification>,
    /// Held back while paused or behind a fullscreen window, oldest first.
    waiting: VecDeque<Notification>,
    /// Closed notifications, oldest first.
    history: VecDeque<Notification>,
    /// A notification is shown while its own `override_pause_level` is at least this.
    pause_level: u32,
    /// Whether the focused window is fullscreen.
    fullscreen: bool,
    state: SharedState,
    signals: Sender<Signal>,
    /// Handed to the toast window, so its events come back as commands.
    commands: Sender<Command>,
}

impl Daemon {
    pub fn new(
        config: Config,
        config_path: PathBuf,
        state: SharedState,
        signals: Sender<Signal>,
        commands: Sender<Command>,
    ) -> Self {
        Self {
            config,
            config_path,
            window: None,
            displayed: Vec::new(),
            waiting: VecDeque::new(),
            history: VecDeque::new(),
            pause_level: 0,
            fullscreen: false,
            state,
            signals,
            commands,
        }
    }

    pub async fn run(mut self, commands: Receiver<Command>, cx: &mut AsyncApp) {
        while let Ok(command) = commands.recv().await {
            match command {
                Command::Notify(incoming) => self.notify(incoming, cx).await,
                Command::Close(id) => self.close(id, cx).await,
                Command::Control(control) => self.control(control, cx).await,
                Command::Toast(event) => self.toast_event(event),
                Command::Fullscreen(fullscreen) => {
                    self.fullscreen = fullscreen;
                    self.rebalance(cx).await;
                }
            }
            self.publish_state();
        }
    }

    async fn notify(&mut self, incoming: Incoming, cx: &mut AsyncApp) {
        let notification = incoming.present(&self.config);
        if let Some(script) = &notification.script
            && (self.config.always_run_script || !notification.skip_display)
        {
            script::run(script, &notification);
        }

        if notification.skip_display {
            self.remember(notification);
        } else if !self.gate().may_appear(&notification) {
            // Paused or fullscreen: keep it for later, in place of an older version of itself.
            match self.waiting.iter().position(|held| replaces(&notification, held)) {
                Some(index) => self.waiting[index] = notification,
                None => self.waiting.push_back(notification),
            }
        } else {
            self.show(notification, cx).await;
        }
    }

    async fn show(&mut self, notification: Notification, cx: &mut AsyncApp) {
        match self.displayed.iter().position(|shown| replaces(&notification, shown)) {
            Some(index) => self.displayed[index] = notification.clone(),
            None => self.displayed.push(notification.clone()),
        }
        self.to_toaster(ToastCommand::Add(notification), cx).await;
    }

    async fn close(&mut self, id: u32, cx: &mut AsyncApp) {
        if self.displayed.iter().any(|shown| shown.id == id) {
            // The window reports back once the toast is gone.
            let dismiss = ToastCommand::Dismiss { id, reason: Some(CloseReason::Closed) };
            self.to_toaster(dismiss, cx).await;
        } else if let Some(index) = self.waiting.iter().position(|held| held.id == id)
            && let Some(notification) = self.waiting.remove(index)
        {
            self.remember(notification);
            self.signal(Signal::Closed { id, reason: CloseReason::Closed });
        }
    }

    fn toast_event(&mut self, event: ToastEvent) {
        match event {
            ToastEvent::Closed { id, reason } => {
                // A toast replaced through its stack tag reports the old id, which is no
                // longer tracked: the replacement took its place.
                if let Some(index) = self.displayed.iter().position(|shown| shown.id == id) {
                    let notification = self.displayed.remove(index);
                    self.remember(notification);
                }
                self.signal(Signal::Closed { id, reason });
            }
            ToastEvent::ActionInvoked { id, key } => self.signal(Signal::ActionInvoked { id, key }),
        }
    }

    async fn control(&mut self, control: Control, cx: &mut AsyncApp) {
        match control {
            Control::CloseLast => self.to_toaster(ToastCommand::DismissFront, cx).await,
            Control::CloseAll => self.to_toaster(ToastCommand::DismissAll, cx).await,
            Control::Action { id, key } => {
                let id = (id != 0).then_some(id);
                self.to_toaster(ToastCommand::Invoke { id, key }, cx).await;
            }
            Control::HistoryPop(id) => {
                let index = match id {
                    Some(id) => self.history.iter().position(|past| past.id == id),
                    None => self.history.len().checked_sub(1),
                };
                if let Some(mut notification) = index.and_then(|index| self.history.remove(index)) {
                    if self.config.sticky_history {
                        notification.timeout = None;
                    }
                    self.show(notification, cx).await;
                }
            }
            Control::HistoryRemove(id) => {
                if let Some(index) = self.history.iter().position(|past| past.id == id) {
                    self.history.remove(index);
                    self.signal(Signal::HistoryRemoved(id));
                }
            }
            Control::HistoryClear => {
                self.history.clear();
                self.signal(Signal::HistoryCleared);
            }
            Control::HistoryList(reply) => {
                // Most recent first.
                let entries = self.history.iter().rev().map(history_entry).collect();
                reply.try_send(entries).ok();
            }
            Control::SetPauseLevel(level) => self.set_pause_level(level.min(PAUSED), cx).await,
            Control::RuleEnable { name, enabled, reply } => {
                reply.try_send(self.config.set_rule_enabled(&name, enabled)).ok();
            }
            Control::RuleList(reply) => {
                let rules = self.config.rules.iter().map(|rule| (rule.name.clone(), rule.enabled));
                reply.try_send(rules.collect()).ok();
            }
            Control::Reload(reply) => {
                let result = Config::load(&self.config_path);
                let outcome = match result {
                    Ok(config) => {
                        self.config = config;
                        self.trim_history();
                        self.signal(Signal::ConfigReloaded);
                        Ok(())
                    }
                    Err(error) => {
                        eprintln!("nih-notifyd: configuration not reloaded: {error}");
                        Err(error)
                    }
                };
                if let Some(reply) = reply {
                    reply.try_send(outcome).ok();
                }
            }
        }
    }

    async fn set_pause_level(&mut self, level: u32, cx: &mut AsyncApp) {
        self.pause_level = level;
        self.rebalance(cx).await;
    }

    fn gate(&self) -> Gate {
        Gate { pause_level: self.pause_level, fullscreen: self.fullscreen }
    }

    /// After the pause level or fullscreen changed: take off the screen what may no longer
    /// stay there, and show what was held back and may now appear.
    async fn rebalance(&mut self, cx: &mut AsyncApp) {
        let gate = self.gate();
        let (stay, hide): (Vec<_>, Vec<_>) =
            self.displayed.drain(..).partition(|shown| gate.may_stay(shown));
        self.displayed = stay;
        if !hide.is_empty() {
            let ids = hide.iter().map(|hidden| hidden.id).collect();
            for notification in hide.into_iter().rev() {
                self.waiting.push_front(notification);
            }
            self.to_toaster(ToastCommand::Withdraw(ids), cx).await;
        }

        let (ready, held): (Vec<_>, Vec<_>) =
            self.waiting.drain(..).partition(|held| gate.may_appear(held));
        self.waiting = held.into();
        for notification in ready {
            self.show(notification, cx).await;
        }
    }

    /// Keep a notification that is gone from the screen, or never got there.
    fn remember(&mut self, notification: Notification) {
        if notification.transient || notification.history_ignore {
            return;
        }
        self.history.push_back(notification);
        self.trim_history();
    }

    fn trim_history(&mut self) {
        while self.history.len() > self.config.history_length {
            self.history.pop_front();
        }
    }

    /// Hand a command to the toast window, opening it for a first notification.
    async fn to_toaster(&mut self, command: ToastCommand, cx: &mut AsyncApp) {
        let mut command = Some(command);
        if let Some(window) = self.window {
            let delivered = window.update(cx, |toaster, window, cx| {
                if let Some(command) = command.take() {
                    toaster.handle(command, window, cx);
                }
            });
            // The window closed itself after its last toast left.
            if delivered.is_err() {
                self.window = None;
            }
        }
        // Anything but a new notification has nothing to act on without a window.
        if let Some(ToastCommand::Add(notification)) = command {
            let id = notification.id;
            self.window = window::open(cx, notification, &self.config, self.commands.clone()).await;
            if self.window.is_none() {
                self.displayed.retain(|shown| shown.id != id);
            }
        }
    }

    fn signal(&self, signal: Signal) {
        self.signals.try_send(signal).ok();
    }

    /// Make the current figures readable from outside, and announce what changed.
    fn publish_state(&self) {
        let current = State {
            pause_level: self.pause_level,
            displayed: self.displayed.len() as u32,
            waiting: self.waiting.len() as u32,
            history: self.history.len() as u32,
        };
        let previous = {
            let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::replace(&mut *state, current)
        };
        if previous != current {
            let pause = previous.pause_level != current.pause_level;
            let counts = State { pause_level: 0, ..previous } != State { pause_level: 0, ..current };
            self.signal(Signal::StateChanged { pause, counts });
        }
    }
}

/// What decides whether notifications are let onto the screen.
#[derive(Clone, Copy)]
struct Gate {
    pause_level: u32,
    fullscreen: bool,
}

impl Gate {
    /// Whether a notification may be shown now, arriving or coming back.
    fn may_appear(self, notification: &Notification) -> bool {
        notification.override_pause_level >= self.pause_level
            && !(self.fullscreen && notification.fullscreen != Fullscreen::Show)
    }

    /// Whether a toast already on screen may stay there.
    fn may_stay(self, notification: &Notification) -> bool {
        notification.override_pause_level >= self.pause_level
            && !(self.fullscreen && notification.fullscreen == Fullscreen::Pushback)
    }
}

/// Whether `new` takes the place of `old`: the same id, or the same application and stack tag.
fn replaces(new: &Notification, old: &Notification) -> bool {
    new.id == old.id || (new.stack_tag.is_some() && new.stack_tag == old.stack_tag)
}

fn history_entry(notification: &Notification) -> HistoryEntry {
    let received = notification.received.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs());
    (
        notification.id,
        notification.app_name.clone(),
        notification.summary.clone(),
        notification.body.clone().unwrap_or_default(),
        notification.urgency.name().to_string(),
        received as i64,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notification::tests::incoming;
    use std::collections::HashMap;

    fn notification(fullscreen: Fullscreen, override_pause_level: u32) -> Notification {
        let mut n = incoming(&[], &HashMap::new(), -1).present(&Config::default());
        n.fullscreen = fullscreen;
        n.override_pause_level = override_pause_level;
        n
    }

    #[test]
    fn fullscreen_holds_delay_and_pushback_but_only_pushback_leaves() {
        let windowed = Gate { pause_level: 0, fullscreen: false };
        let fullscreen = Gate { pause_level: 0, fullscreen: true };
        for policy in [Fullscreen::Show, Fullscreen::Delay, Fullscreen::Pushback] {
            assert!(windowed.may_appear(&notification(policy, 0)));
            assert!(windowed.may_stay(&notification(policy, 0)));
        }
        assert!(fullscreen.may_appear(&notification(Fullscreen::Show, 0)));
        assert!(!fullscreen.may_appear(&notification(Fullscreen::Delay, 0)));
        assert!(!fullscreen.may_appear(&notification(Fullscreen::Pushback, 0)));
        assert!(fullscreen.may_stay(&notification(Fullscreen::Delay, 0)));
        assert!(!fullscreen.may_stay(&notification(Fullscreen::Pushback, 0)));
    }

    #[test]
    fn pausing_and_fullscreen_both_have_to_allow_it() {
        let paused = Gate { pause_level: 50, fullscreen: false };
        assert!(!paused.may_appear(&notification(Fullscreen::Show, 10)));
        assert!(!paused.may_stay(&notification(Fullscreen::Show, 10)));
        assert!(paused.may_appear(&notification(Fullscreen::Show, 60)));
        let both = Gate { pause_level: 50, fullscreen: true };
        assert!(!both.may_appear(&notification(Fullscreen::Delay, 60)));
        assert!(both.may_appear(&notification(Fullscreen::Show, 60)));
    }
}
