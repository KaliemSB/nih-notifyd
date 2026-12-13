//! nih-notifyctl: control a running nih-notifyd from the command line or a key binding.

use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use zbus::blocking::{Connection, Proxy};

const USAGE: &str = "\
Usage: nih-notifyctl COMMAND

Notifications on screen:
  close                     Close the newest notification
  close-all                 Close every notification
  action [ID] [KEY]         Invoke an action: of the newest notification unless an ID
                            is given, the default action unless a KEY is given

History:
  history                   List closed notifications, most recent first
  history-pop [ID]          Show a notification again: the most recent, or the one given
  history-rm ID             Forget one notification
  history-clear             Forget all of them

Pausing:
  is-paused                 Print true or false
  set-paused true|false|toggle
  pause-level [LEVEL]       Print the pause level, or set it (0 to 100)

Rules and configuration:
  rules                     List the rules and whether each is enabled
  rule NAME enable|disable|toggle
  reload                    Read the configuration file again

Other:
  count [displayed|waiting|history]
                            Print how many notifications are in each state, or in one
  help                      Print this help";

/// Id, application, summary, body, urgency and arrival time (seconds since 1970).
type HistoryEntry = (u32, String, String, String, String, i64);

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match run(&arguments) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("nih-notifyctl: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(arguments: &[&str]) -> Result<(), String> {
    if matches!(arguments, [] | ["help" | "-h" | "--help"]) {
        println!("{USAGE}");
        return Ok(());
    }
    let connection = Connection::session().map_err(|error| format!("no session bus: {error}"))?;
    let proxy = Proxy::new(
        &connection,
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.nihnotifyd.Control1",
    )
    .map_err(explain)?;
    let id = |text: &str| text.parse::<u32>().map_err(|_| format!("{text:?} is not a notification id"));

    match arguments {
        ["close"] => proxy.call("CloseLast", &()).map_err(explain),
        ["close-all"] => proxy.call("CloseAll", &()).map_err(explain),
        ["action"] => proxy.call("Action", &(0u32, "")).map_err(explain),
        ["action", target] => proxy.call("Action", &(id(target)?, "")).map_err(explain),
        ["action", target, key] => proxy.call("Action", &(id(target)?, key)).map_err(explain),

        ["history"] => {
            let entries: Vec<HistoryEntry> = proxy.call("HistoryList", &()).map_err(explain)?;
            for (id, app_name, summary, body, urgency, received) in entries {
                let body = body.replace('\n', " ");
                println!("{id}\t{}\t{urgency}\t{app_name}\t{summary}\t{body}", age(received));
            }
            Ok(())
        }
        ["history-pop"] => proxy.call("HistoryPop", &(0u32,)).map_err(explain),
        ["history-pop", target] => proxy.call("HistoryPop", &(id(target)?,)).map_err(explain),
        ["history-rm", target] => proxy.call("HistoryRemove", &(id(target)?,)).map_err(explain),
        ["history-clear"] => proxy.call("HistoryClear", &()).map_err(explain),

        ["is-paused"] => {
            println!("{}", proxy.get_property::<bool>("Paused").map_err(explain)?);
            Ok(())
        }
        ["set-paused", value] => {
            let paused = match *value {
                "true" => true,
                "false" => false,
                "toggle" => !proxy.get_property::<bool>("Paused").map_err(explain)?,
                other => return Err(format!("expected true, false or toggle, not {other:?}")),
            };
            proxy.set_property("Paused", paused).map_err(|error| explain(error.into()))
        }
        ["pause-level"] => {
            println!("{}", proxy.get_property::<u32>("PauseLevel").map_err(explain)?);
            Ok(())
        }
        ["pause-level", level] => {
            let level = level
                .parse::<u32>()
                .ok()
                .filter(|level| *level <= 100)
                .ok_or_else(|| format!("expected a level from 0 to 100, not {level:?}"))?;
            proxy.set_property("PauseLevel", level).map_err(|error| explain(error.into()))
        }

        ["rules"] => {
            let rules: Vec<(String, bool)> = proxy.call("RuleList", &()).map_err(explain)?;
            for (name, enabled) in rules {
                println!("{}\t{name}", if enabled { "enabled" } else { "disabled" });
            }
            Ok(())
        }
        ["rule", name, change] => {
            let state: u32 = match *change {
                "disable" => 0,
                "enable" => 1,
                "toggle" => 2,
                other => return Err(format!("expected enable, disable or toggle, not {other:?}")),
            };
            let enabled: bool = proxy.call("RuleEnable", &(name, state)).map_err(explain)?;
            println!("{}", if enabled { "enabled" } else { "disabled" });
            Ok(())
        }
        ["reload"] => proxy.call("ConfigReload", &()).map_err(explain),

        ["count"] => {
            for (label, property) in COUNTS {
                println!("{label}\t{}", proxy.get_property::<u32>(property).map_err(explain)?);
            }
            Ok(())
        }
        ["count", which] => {
            let (_, property) = COUNTS
                .iter()
                .find(|(label, _)| label == which)
                .ok_or_else(|| format!("expected displayed, waiting or history, not {which:?}"))?;
            println!("{}", proxy.get_property::<u32>(property).map_err(explain)?);
            Ok(())
        }

        _ => Err(format!("unknown command: {}\n\n{USAGE}", arguments.join(" "))),
    }
}

const COUNTS: [(&str, &str); 3] =
    [("displayed", "DisplayedLength"), ("waiting", "WaitingLength"), ("history", "HistoryLength")];

/// Turn a D-Bus failure into something a person can act on.
fn explain(error: zbus::Error) -> String {
    match &error {
        zbus::Error::MethodError(name, message, _) => match name.as_str() {
            "org.freedesktop.DBus.Error.ServiceUnknown" | "org.freedesktop.DBus.Error.NameHasNoOwner" => {
                "no notification daemon is running".to_string()
            }
            "org.freedesktop.DBus.Error.UnknownInterface"
            | "org.freedesktop.DBus.Error.UnknownMethod"
            | "org.freedesktop.DBus.Error.UnknownProperty" => {
                "the notification daemon running is not nih-notifyd".to_string()
            }
            _ => message.clone().unwrap_or_else(|| error.to_string()),
        },
        _ => error.to_string(),
    }
}

/// How long ago a time was, in the largest unit that fits.
fn age(received: i64) -> String {
    let then = UNIX_EPOCH + Duration::from_secs(received.max(0) as u64);
    let seconds = SystemTime::now().duration_since(then).map_or(0, |elapsed| elapsed.as_secs());
    match seconds {
        0..60 => format!("{seconds}s ago"),
        60..3600 => format!("{}m ago", seconds / 60),
        3600..86400 => format!("{}h ago", seconds / 3600),
        _ => format!("{}d ago", seconds / 86400),
    }
}
