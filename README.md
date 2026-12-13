# nih-notifyd

A notification daemon for X11 that looks like a [shadcn/ui](https://ui.shadcn.com) toast.
Written in Rust with [GPUI](https://github.com/zed-industries/gpui), the UI framework
behind the Zed editor. Inspired by [dunst](https://github.com/dunst-project/dunst).

> [!WARNING]
> **This is personal slop.**
>
> I wanted dunst with the shadcn toast look, for my own i3 setup, and had an AI write
> all of it over a few sessions. "NIH" stands for Not Invented Here, and it is meant.
>
> - The code was generated, not designed. Nobody has reviewed it properly.
> - It has only ever run on Arch Linux under WSL2, inside a nested Xephyr session.
>   It has not been tried on a real i3 session yet, let alone anything else.
> - There is no support, no roadmap and no promise that anything keeps working.
> - It uses 10 to 30 times the memory of dunst.
>
> If you want a notification daemon you can rely on, use
> [dunst](https://github.com/dunst-project/dunst). If you want to poke at this one,
> fork it, break it, do what you like: it is MIT licensed.

## What it does

It implements the
[Desktop Notifications Specification](https://specifications.freedesktop.org/notification-spec/latest/)
(`org.freedesktop.Notifications`), so `notify-send` and ordinary applications work.

- Toasts styled after the shadcn/ui toast: a collapsed stack that expands on hover,
  with enter, exit and reorder animations.
- Action buttons in the toast, clickable links, swipe to dismiss.
- Images: avatars and album art from `image-data` and `image-path`, application icons,
  and `<img>` in the body.
- Body markup: `<b>`, `<i>`, `<u>`, `<a href>`, `<img>`.
- Status icons (success, info, warning, error, loading) from a rule, the
  `x-nih-notifyd-type` hint, or guessed from category and urgency.
- Progress bars from the `value` hint, and stack tags (`x-dunst-stack-tag` and friends),
  so volume and brightness scripts written for dunst update one toast in place.
- Any screen corner, a CSS-style margin, and automatic avoidance of bars such as i3bar
  and polybar.
- History, pausing with levels, and rules that filter and modify notifications,
  run scripts, or hide them.
- `nih-notifyctl` to control it from the command line or key bindings, and a D-Bus
  interface a status bar can watch.

## Requirements

- **X11.** There is no Wayland support.
- **A compositor**, for example [picom](https://github.com/yshui/picom). Rounded corners,
  the stack and the shadow rely on transparency; without one they are drawn black.
  See [picom shadows](#picom-shadows) if a faint box shows around the toasts.
- **A GPU with Vulkan.** GPUI renders on the GPU.
- **A font with real bold and italic faces.** GPUI treats a variable font as a single
  weight. [Geist](https://github.com/vercel/geist-font) (static files, not the variable
  one) is what shadcn/ui uses and what this was built with, and is picked first when
  installed. GeistMono Nerd Font also works; Inter and others work too.

### picom shadows

The toast window is larger than the toasts, to leave room for the stack to expand and
animate, and the toasts draw their own shadow. picom does not know that most of the window
is transparent: if it shadows the window, the shadow shows as a faint box around the stack.

The daemon asks picom not to, by setting `_COMPTON_SHADOW = 0` on its window, which is
enough for a config without a `rules` block. A config with `rules` ignores that property,
so add this line inside the block and restart picom:

```
rules = (
  { match = "class_g = 'nih-notifyd'"; shadow = false; },
  # ...your other rules
);
```

A rule on `_COMPTON_SHADOW = 0` instead does not work reliably: the property is set just
after the window appears, and picom only evaluates rules once it does.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/KaliemSB/nih-notifyd/main/install.sh | bash
```

This downloads the latest [release](https://github.com/KaliemSB/nih-notifyd/releases),
checks its checksum and puts `nih-notifyd` and `nih-notifyctl` in `~/.local/bin`, with
a commented `config.example.toml` in `~/.config/nih-notifyd`. It warns about a missing
Vulkan loader, compositor or `PATH` entry, and about another notification daemon already
running. Set `NIH_NOTIFYD_VERSION=v0.1.0` to pin a release or `NIH_NOTIFYD_INSTALL_DIR`
to install elsewhere; pass `--uninstall` (`... | bash -s -- --uninstall`) to remove it.

The prebuilt binary is x86_64 only and built on Arch Linux, so it needs glibc 2.44 or
newer: Arch and other rolling distributions. Elsewhere, build from source.

Start it before other applications, for example from your i3 config. Some, such as
Discord, check what the notification daemon supports only once, when they start, and
never send action buttons if it was not running yet.

Emoji need an emoji font, such as `noto-fonts-emoji`; without one they draw as boxes.

## Build

Needs the Rust toolchain pinned in `rust-toolchain.toml` (rustup installs it for you)
and GPUI's Linux build dependencies: at least the development files for xcb,
xkbcommon, fontconfig, freetype and Vulkan.

```sh
cargo build --release
```

This produces `target/release/nih-notifyd` and `target/release/nih-notifyctl`.

## Run

Stop any other notification daemon first; only one can own the D-Bus name, and
nih-notifyd refuses to start if another does.

```sh
nih-notifyd
```

In an i3 config:

```
exec --no-startup-id picom
exec --no-startup-id nih-notifyd
```

Try it:

```sh
notify-send "Hello" "This is a <b>toast</b>, see https://ui.shadcn.com"
notify-send -u critical "Disk failing" -A open=Open
notify-send -h int:value:70 -h string:x-dunst-stack-tag:volume Volume
notify-send -h string:x-nih-notifyd-type:success "Deploy finished"
```

`nih-notifyd --demo` shows sample notifications without touching D-Bus.

## Configure

Copy [`config.example.toml`](config.example.toml) to
`~/.config/nih-notifyd/config.toml`. It documents every option. A short example:

```toml
corner = "top-right"
margin = [16, 24]
theme = "dark"

[urgency.critical]
background = "#450a0a"
frame_color = "#7f1d1d"

[[rule]]
name = "mute spotify"
appname = "Spotify"
skip_display = true

[[rule]]
name = "builds"
appname = "cargo"
type = "success"
title_format = "%a: %s"
```

Apply changes with `nih-notifyctl reload` or `SIGHUP`. A file with a mistake is
refused, with a message saying where the mistake is.

## Control

```
nih-notifyctl close                 close the newest notification
nih-notifyctl close-all
nih-notifyctl action [ID] [KEY]     invoke an action
nih-notifyctl history               list closed notifications
nih-notifyctl history-pop [ID]      show one again
nih-notifyctl set-paused true|false|toggle
nih-notifyctl rule NAME enable|disable|toggle
nih-notifyctl reload
nih-notifyctl help                  everything else
```

Key bindings for i3:

```
bindsym $mod+n exec nih-notifyctl close
bindsym $mod+Shift+n exec nih-notifyctl close-all
bindsym $mod+grave exec nih-notifyctl history-pop
bindsym $mod+period exec nih-notifyctl action
bindsym $mod+p exec nih-notifyctl set-paused toggle
```

Signals work too: `SIGUSR1` pauses, `SIGUSR2` resumes, `SIGHUP` reloads.

## Resource use

Measured once, release build, on an NVIDIA GPU through WSL2. Treat as a rough idea.

| State | Memory (RSS) | CPU |
|---|---|---|
| Started, no toast shown yet | 17 MB | 0% |
| Three toasts on screen | 170 MB | 0.6% |
| Idle again after the first toast | 170 MB | 0.4% |

The jump happens once, when the first toast loads the GPU driver stack, and that
memory is not given back. dunst uses a few megabytes. This is the price of drawing
notifications with a GPU UI toolkit.

## Known gaps

Compared to dunst, and in general:

- No Wayland, and nothing without a compositor.
- Multiple monitors are treated as one big screen.
- Notifications show over fullscreen windows and expire while you are away.
- No context menu, no configurable mouse buttons, no duplicate stacking.
- The configuration file is not watched; reloading is manual.
- Rule wildcards support `*` and `?` only.
- A small amount of CPU is used while idle after the first toast.

## Credits

- [dunst](https://github.com/dunst-project/dunst), the inspiration. The feature set,
  the rule and format-string ideas, the stack tag hints and the control commands all
  follow its lead. No dunst code is used.
- [GPUI](https://github.com/zed-industries/gpui) by Zed Industries, which draws
  everything.
- [shadcn/ui](https://ui.shadcn.com), whose toast component the look and the stacking
  behavior are ported from.
- [Lucide](https://lucide.dev) for the icons (ISC license, see `assets/icons/LICENSE`).
- [Geist](https://github.com/vercel/geist-font) by Vercel, the typeface it is meant to
  be seen in.

## License

[MIT](LICENSE). Use it, change it, distribute it.
