//! The D-Bus side: the `org.freedesktop.Notifications` service applications talk to,
//! and the `org.nihnotifyd.Control1` interface `nih-notifyctl` and status bars use.
//!
//! Runs off the UI thread. Calls become [`Command`]s for the daemon; [`Signal`]s coming
//! back from it become D-Bus signals.

use std::collections::HashMap;

use async_channel::{Receiver, Sender};
use zbus::fdo;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::OwnedValue;

use crate::daemon::{Command, Control, HistoryEntry, PAUSED, SharedState, Signal, State};
use crate::notification::Incoming;

const NAME: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

struct Notifications {
    next_id: u32,
    commands: Sender<Command>,
}

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Notifications {
    #[allow(clippy::too_many_arguments)]
    async fn notify(
        &mut self,
        app_name: &str,
        replaces_id: u32,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        expire_timeout: i32,
    ) -> u32 {
        let id = if replaces_id != 0 {
            replaces_id
        } else {
            // Zero is not a valid id, so skip it when the counter wraps.
            self.next_id = self.next_id.checked_add(1).unwrap_or(1);
            self.next_id
        };
        let incoming = Incoming::from_dbus(
            id,
            app_name,
            app_icon,
            summary,
            body,
            &actions,
            &hints,
            expire_timeout,
        );
        self.commands.send(Command::Notify(incoming)).await.ok();
        id
    }

    async fn close_notification(&self, id: u32) {
        self.commands.send(Command::Close(id)).await.ok();
    }

    fn get_capabilities(&self) -> Vec<&'static str> {
        vec!["actions", "body", "body-markup", "body-hyperlinks", "body-images", "icon-static"]
    }

    fn get_server_information(&self) -> (&'static str, &'static str, &'static str, &'static str) {
        ("nih-notifyd", "nih-notifyd", env!("CARGO_PKG_VERSION"), "1.2")
    }

    #[zbus(signal)]
    async fn notification_closed(emitter: &SignalEmitter<'_>, id: u32, reason: u32) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn action_invoked(emitter: &SignalEmitter<'_>, id: u32, action_key: &str) -> zbus::Result<()>;
}

struct ControlInterface {
    commands: Sender<Command>,
    state: SharedState,
}

impl ControlInterface {
    async fn send(&self, control: Control) {
        self.commands.send(Command::Control(control)).await.ok();
    }

    /// Send a request that carries a reply channel, and wait for the answer.
    async fn ask<T>(&self, request: impl FnOnce(Sender<T>) -> Control) -> fdo::Result<T> {
        let (reply, answer) = async_channel::bounded(1);
        self.send(request(reply)).await;
        answer.recv().await.map_err(|_| fdo::Error::Failed("the daemon is shutting down".into()))
    }

    fn state(&self) -> State {
        *self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[zbus::interface(name = "org.nihnotifyd.Control1")]
impl ControlInterface {
    /// Close the newest notification shown.
    async fn close_last(&self) {
        self.send(Control::CloseLast).await;
    }

    async fn close_all(&self) {
        self.send(Control::CloseAll).await;
    }

    /// Invoke an action of a notification shown; id 0 means the newest one, and an empty
    /// key its default action.
    async fn action(&self, id: u32, key: &str) {
        let key = if key.is_empty() { "default" } else { key }.to_string();
        self.send(Control::Action { id, key }).await;
    }

    /// Show a notification from history again; id 0 means the most recent one.
    async fn history_pop(&self, id: u32) {
        self.send(Control::HistoryPop((id != 0).then_some(id))).await;
    }

    async fn history_remove(&self, id: u32) {
        self.send(Control::HistoryRemove(id)).await;
    }

    async fn history_clear(&self) {
        self.send(Control::HistoryClear).await;
    }

    /// Most recent first: id, application, summary, body, urgency, arrival time.
    async fn history_list(&self) -> fdo::Result<Vec<HistoryEntry>> {
        self.ask(Control::HistoryList).await
    }

    /// Change whether a rule applies: 0 disables, 1 enables, 2 toggles. Returns the new state.
    async fn rule_enable(&self, name: String, state: u32) -> fdo::Result<bool> {
        let enabled = match state {
            0 => Some(false),
            1 => Some(true),
            2 => None,
            _ => return Err(fdo::Error::InvalidArgs("state must be 0, 1 or 2".into())),
        };
        let missing = fdo::Error::Failed(format!("there is no rule named {name:?}"));
        self.ask(|reply| Control::RuleEnable { name, enabled, reply }).await?.ok_or(missing)
    }

    /// Every rule's name and whether it is enabled, in file order.
    async fn rule_list(&self) -> fdo::Result<Vec<(String, bool)>> {
        self.ask(Control::RuleList).await
    }

    /// Read the configuration file again. Fails, keeping the old configuration, if the
    /// file has a mistake.
    async fn config_reload(&self) -> fdo::Result<()> {
        self.ask(|reply| Control::Reload(Some(reply))).await?.map_err(fdo::Error::Failed)
    }

    fn ping(&self) {}

    #[zbus(property)]
    fn paused(&self) -> bool {
        self.state().pause_level > 0
    }

    #[zbus(property)]
    async fn set_paused(&self, paused: bool) {
        self.send(Control::SetPauseLevel(if paused { PAUSED } else { 0 })).await;
    }

    /// 0 shows everything; a notification is held back while this is above its own
    /// `override_pause_level`.
    #[zbus(property)]
    fn pause_level(&self) -> u32 {
        self.state().pause_level
    }

    #[zbus(property)]
    async fn set_pause_level(&self, level: u32) {
        self.send(Control::SetPauseLevel(level)).await;
    }

    #[zbus(property)]
    fn displayed_length(&self) -> u32 {
        self.state().displayed
    }

    #[zbus(property)]
    fn waiting_length(&self) -> u32 {
        self.state().waiting
    }

    #[zbus(property)]
    fn history_length(&self) -> u32 {
        self.state().history
    }

    #[zbus(signal)]
    async fn history_removed(emitter: &SignalEmitter<'_>, id: u32) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn history_cleared(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn config_reloaded(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

/// Own the notification service on the session bus and relay until the daemon goes away.
pub async fn serve(
    commands: Sender<Command>,
    state: SharedState,
    signals: Receiver<Signal>,
) -> zbus::Result<()> {
    // By default zbus lets another process take the name over, and takes it from whoever has
    // it. Either way a running notification daemon would silently stop receiving anything.
    let connection = zbus::connection::Builder::session()?
        .allow_name_replacements(false)
        .replace_existing_names(false)
        .name(NAME)?
        .serve_at(PATH, Notifications { next_id: 0, commands: commands.clone() })?
        .serve_at(PATH, ControlInterface { commands, state })?
        .build()
        .await?;
    let server = connection.object_server();
    let notifications = server.interface::<_, Notifications>(PATH).await?;
    let control = server.interface::<_, ControlInterface>(PATH).await?;
    let emitter = notifications.signal_emitter();

    while let Ok(signal) = signals.recv().await {
        let sent = match signal {
            Signal::Closed { id, reason } => {
                Notifications::notification_closed(emitter, id, reason as u32).await
            }
            Signal::ActionInvoked { id, key } => Notifications::action_invoked(emitter, id, &key).await,
            Signal::HistoryRemoved(id) => ControlInterface::history_removed(emitter, id).await,
            Signal::HistoryCleared => ControlInterface::history_cleared(emitter).await,
            Signal::ConfigReloaded => ControlInterface::config_reloaded(emitter).await,
            Signal::StateChanged { pause, counts } => {
                let control = control.get().await;
                let mut sent = Ok(());
                if pause {
                    sent = sent.and(control.paused_changed(emitter).await);
                    sent = sent.and(control.pause_level_changed(emitter).await);
                }
                if counts {
                    sent = sent.and(control.displayed_length_changed(emitter).await);
                    sent = sent.and(control.waiting_length_changed(emitter).await);
                    sent = sent.and(control.history_length_changed(emitter).await);
                }
                sent
            }
        };
        if let Err(error) = sent {
            eprintln!("nih-notifyd: failed to emit signal: {error}");
        }
    }
    Ok(())
}
