//! Runs the program a rule names for a notification, the way dunst does: the
//! notification's fields are passed both as arguments and in the environment.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::notification::Notification;

/// Start `script` for a notification without waiting for it.
///
/// Arguments: application name, summary, body, icon, urgency.
/// Environment: `NIH_NOTIFYD_APP_NAME`, `_SUMMARY`, `_BODY`, `_ICON`, `_URGENCY`, `_ID`,
/// `_PROGRESS`, `_CATEGORY`, `_STACK_TAG`, `_DESKTOP_ENTRY` and `_TIMEOUT` (milliseconds,
/// 0 for none).
pub fn run(script: &str, notification: &Notification) {
    let body = notification.body.as_deref().unwrap_or_default();
    let urgency = notification.urgency.name();
    let optional = |value: &Option<String>| value.clone().unwrap_or_default();
    let stack_tag = notification.stack_tag.as_ref().map(|(_, tag)| tag.clone());

    let mut command = Command::new(expand_home(script));
    command
        .args([&notification.app_name, &notification.summary, body, &notification.icon, urgency])
        .env("NIH_NOTIFYD_APP_NAME", &notification.app_name)
        .env("NIH_NOTIFYD_SUMMARY", &notification.summary)
        .env("NIH_NOTIFYD_BODY", body)
        .env("NIH_NOTIFYD_ICON", &notification.icon)
        .env("NIH_NOTIFYD_URGENCY", urgency)
        .env("NIH_NOTIFYD_ID", notification.id.to_string())
        .env("NIH_NOTIFYD_PROGRESS", notification.progress.map(|p| p.to_string()).unwrap_or_default())
        .env("NIH_NOTIFYD_CATEGORY", optional(&notification.category))
        .env("NIH_NOTIFYD_STACK_TAG", optional(&stack_tag))
        .env("NIH_NOTIFYD_DESKTOP_ENTRY", optional(&notification.desktop_entry))
        .env("NIH_NOTIFYD_TIMEOUT", notification.timeout.map_or(0, |t| t.as_millis()).to_string())
        .stdin(Stdio::null());

    match command.spawn() {
        // Wait on another thread so the script does not linger as a zombie.
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
        }
        Err(error) => eprintln!("nih-notifyd: cannot run script {script:?}: {error}"),
    }
}

/// `~/bin/notify.sh` means a file in the home directory.
pub fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(path),
    }
}
