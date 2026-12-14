//! nih-notifyd: shadcn-styled desktop notifications for X11, rendered with GPUI.

mod config;
mod corner;
mod daemon;
mod dbus;
mod desktop;
mod format;
mod input_region;
mod markup;
mod notification;
mod rules;
mod script;
mod stack;
mod struts;
mod theme;
mod toaster;
mod window;

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_signal::{Signal as UnixSignal, Signals};
use futures_lite::StreamExt;
use gpui::{App, AssetSource, QuitMode, SharedString};
use gpui_platform::application;
use x11rb::protocol::xproto::ConnectionExt;
use zbus::zvariant::{OwnedValue, Value};

use config::Config;
use daemon::{Command, Control, Daemon, PAUSED, SharedState, Signal};
use notification::Incoming;

const USAGE: &str = "\
Usage: nih-notifyd [OPTIONS]

Options:
  -c, --config PATH  Read this configuration file instead of
                     $XDG_CONFIG_HOME/nih/notifyd/config.toml. The file
                     shared by the nih programs, $XDG_CONFIG_HOME/nih/config.toml,
                     is read either way
      --demo         Show sample notifications instead of serving D-Bus
  -h, --help         Print this help
  -V, --version      Print the version

Signals:
  SIGUSR1  pause notifications
  SIGUSR2  resume notifications
  SIGHUP   reload the configuration

Control a running daemon with nih-notifyctl.";

struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        macro_rules! icons {
            ($($name:literal),*) => {
                match path {
                    $(concat!("icons/", $name, ".svg") => {
                        Some(&include_bytes!(concat!("../assets/icons/", $name, ".svg"))[..])
                    })*
                    _ => None,
                }
            };
        }
        let bytes = icons!("x", "circle-check", "info", "triangle-alert", "octagon-x", "loader-circle");
        Ok(bytes.map(Cow::Borrowed))
    }

    fn list(&self, _: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

/// Whether a compositing manager (picom, ...) runs on the default X screen.
/// nih-notifyd needs one: rounded corners, the stack and the shadow rely on transparency.
fn compositor_running() -> bool {
    let check = || -> Result<bool, Box<dyn std::error::Error>> {
        let (connection, screen) = x11rb::connect(None)?;
        let atom = connection
            .intern_atom(false, format!("_NET_WM_CM_S{screen}").as_bytes())?
            .reply()?
            .atom;
        Ok(connection.get_selection_owner(atom)?.reply()?.owner != x11rb::NONE)
    };
    check().unwrap_or(false)
}

struct Arguments {
    config: Option<PathBuf>,
    demo: bool,
}

fn arguments() -> Arguments {
    let mut parsed = Arguments { config: None, demo: false };
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "-c" | "--config" => match arguments.next() {
                Some(path) => parsed.config = Some(PathBuf::from(path)),
                None => fail(&format!("{argument} needs a path\n\n{USAGE}")),
            },
            "--demo" => parsed.demo = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("nih-notifyd {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            other => fail(&format!("unknown argument {other:?}\n\n{USAGE}")),
        }
    }
    parsed
}

fn fail(message: &str) -> ! {
    eprintln!("nih-notifyd: {message}");
    std::process::exit(1);
}

/// Sample notifications for `--demo`, exercising each part of a toast.
fn demo_notifications() -> Vec<Incoming> {
    let hints = |entries: Vec<(&str, Value<'static>)>| -> HashMap<String, OwnedValue> {
        entries
            .into_iter()
            .filter_map(|(key, value)| Some((key.to_string(), OwnedValue::try_from(value).ok()?)))
            .collect()
    };
    let notify = |id, summary, body, actions: &[&str], entries| {
        let actions: Vec<String> = actions.iter().map(|text| text.to_string()).collect();
        Incoming::from_dbus(id, "demo", "", summary, body, &actions, &hints(entries), 0)
    };
    vec![
        notify(1, "Event created", "Sunday, December 3 at 9:00 AM", &["undo", "Undo"], vec![]),
        notify(
            2,
            "Build finished",
            "Compiled with <b>no warnings</b>. Longer descriptions wrap onto several lines and \
             the toast grows to fit them.",
            &[],
            vec![("category", Value::from("transfer.complete"))],
        ),
        notify(3, "Incoming call", "Ada Lovelace", &["decline", "Decline", "answer", "Answer"], vec![]),
        notify(
            4,
            "Uploading…",
            "",
            &[],
            vec![("category", Value::from("transfer")), ("value", Value::I32(62))],
        ),
        notify(5, "Battery low", "", &[], vec![("urgency", Value::U8(2))]),
    ]
}

fn main() {
    let arguments = arguments();
    let config_path = arguments.config.unwrap_or_else(Config::default_path);
    // Up to 0.3.0 the configuration was in ~/.config/nih-notifyd; it is no longer read.
    let old_path = Config::default_path().parent().and_then(Path::parent).map(|nih| nih.with_file_name("nih-notifyd"));
    if let Some(old) = old_path.filter(|old| old.join("config.toml").exists() && !config_path.exists()) {
        eprintln!(
            "nih-notifyd: {} is no longer read; move it to {}",
            old.join("config.toml").display(),
            config_path.display()
        );
    }
    // A configuration with a mistake is not half-applied: say what is wrong and stop.
    let config = Config::load(&config_path).unwrap_or_else(|error| fail(&error));
    if !compositor_running() {
        eprintln!(
            "nih-notifyd: no compositor found. Start one (for example picom); \
             without it the transparent parts of the toasts are drawn black."
        );
    }

    let (commands, inbox) = async_channel::unbounded::<Command>();
    let (signals, outbox) = async_channel::unbounded::<Signal>();
    let state = SharedState::default();
    let demo = arguments.demo;

    // Without windows most of the time, the app must not quit when the last one closes.
    application().with_assets(Assets).with_quit_mode(QuitMode::Explicit).run(move |cx: &mut App| {
        if demo {
            let commands = commands.clone();
            cx.spawn(async move |cx| {
                for notification in demo_notifications() {
                    commands.send(Command::Notify(notification)).await.ok();
                    cx.background_executor().timer(Duration::from_millis(1200)).await;
                }
                // Stand in for the D-Bus side: report what would have been sent as signals.
                while let Ok(signal) = outbox.recv().await {
                    match signal {
                        Signal::Closed { id, reason } => println!("closed: id={id} reason={reason:?}"),
                        Signal::ActionInvoked { id, key } => println!("action: id={id} key={key}"),
                        _ => {}
                    }
                }
            })
            .detach();
        } else {
            let (commands, state) = (commands.clone(), state.clone());
            cx.background_executor()
                .spawn(async move {
                    if let Err(error) = dbus::serve(commands, state, outbox).await {
                        fail(&format!("cannot serve notifications on the session bus: {error}"));
                    }
                })
                .detach();
        }

        let from_signals = commands.clone();
        cx.background_executor()
            .spawn(async move {
                let listened = Signals::new([UnixSignal::Usr1, UnixSignal::Usr2, UnixSignal::Hup]);
                let Ok(mut unix_signals) = listened else {
                    eprintln!("nih-notifyd: cannot listen for signals");
                    return;
                };
                while let Some(Ok(signal)) = unix_signals.next().await {
                    let control = match signal {
                        UnixSignal::Usr1 => Control::SetPauseLevel(PAUSED),
                        UnixSignal::Usr2 => Control::SetPauseLevel(0),
                        _ => Control::Reload(None),
                    };
                    from_signals.send(Command::Control(control)).await.ok();
                }
            })
            .detach();

        let to_daemon = commands.clone();
        desktop::watch_fullscreen(move |fullscreen| {
            to_daemon.send_blocking(Command::Fullscreen(fullscreen)).ok();
        });

        let daemon = Daemon::new(config, config_path, state, signals, commands);
        cx.spawn(async move |cx| daemon.run(inbox, cx).await).detach();
    });
}
