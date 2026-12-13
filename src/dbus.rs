//! The `org.freedesktop.Notifications` service.
//!
//! Runs off the UI thread. Incoming calls become [`Request`]s for the UI;
//! [`Event`]s coming back from the UI become D-Bus signals.

use std::collections::HashMap;

use async_channel::{Receiver, Sender};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::OwnedValue;

use crate::notification::Notification;

const NAME: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

pub enum Request {
    Notify(Notification),
    Close(u32),
}

/// Why a notification went away, as reported by `NotificationClosed`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CloseReason {
    Expired = 1,
    Dismissed = 2,
    /// Closed by a `CloseNotification` call.
    Closed = 3,
}

pub enum Event {
    Closed { id: u32, reason: CloseReason },
    ActionInvoked { id: u32, key: String },
}

struct Server {
    next_id: u32,
    requests: Sender<Request>,
}

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Server {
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
        let notification = Notification::from_dbus(
            id,
            app_name,
            app_icon,
            summary,
            body,
            &actions,
            &hints,
            expire_timeout,
        );
        self.requests.send(Request::Notify(notification)).await.ok();
        id
    }

    async fn close_notification(&self, id: u32) {
        self.requests.send(Request::Close(id)).await.ok();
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

/// Own the notification service on the session bus and relay until the UI goes away.
pub async fn serve(requests: Sender<Request>, events: Receiver<Event>) -> zbus::Result<()> {
    // By default zbus lets another process take the name over, and takes it from whoever has
    // it. Either way a running notification daemon would silently stop receiving anything.
    let connection = zbus::connection::Builder::session()?
        .allow_name_replacements(false)
        .replace_existing_names(false)
        .name(NAME)?
        .serve_at(PATH, Server { next_id: 0, requests })?
        .build()
        .await?;
    let interface = connection.object_server().interface::<_, Server>(PATH).await?;
    let emitter = interface.signal_emitter();

    while let Ok(event) = events.recv().await {
        let sent = match event {
            Event::Closed { id, reason } => Server::notification_closed(emitter, id, reason as u32).await,
            Event::ActionInvoked { id, key } => Server::action_invoked(emitter, id, &key).await,
        };
        if let Err(error) = sent {
            eprintln!("nih-notifyd: failed to emit signal: {error}");
        }
    }
    Ok(())
}
