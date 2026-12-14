//! The toast window: a stack of shadcn-styled toasts with hover-to-expand,
//! auto-dismiss, a close button and action buttons.
//!
//! The toasts are drawn with gpuicn: its toast surface, buttons, progress bar, spinner,
//! Lucide icons and image frame. The stack around them (its layout, animation, swiping,
//! countdowns and the window's input region) is the daemon's own: gpuicn's toaster lives
//! inside an application window and knows none of that.

use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_channel::Sender;
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::base::{Progress as BaseProgress, ProgressIndicator, ProgressTrack};
use gpui_kit::{
    AnyElement, Context, DispatchPhase, FontStyle, FontWeight, HighlightStyle, ImageSource,
    InteractiveText, MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent, MouseUpEvent,
    ObjectFit, Pixels, Point, RenderImage, Rgba, SharedString, Size, StyledText, TextRun,
    UnderlineStyle, Window, canvas, div, font, prelude::*, px, relative, size,
};
use gpuicn::button::{Button, ButtonSize, ButtonVariant, style_button};
use gpuicn::progress::Progress;
use gpuicn::spinner::Spinner;
use gpuicn::theme::UiTheme;
use gpuicn::theme::primitives::{clipped_image, press, surface, text};

use smallvec::{SmallVec, smallvec};

use crate::corner::Corner;
use crate::daemon::{CloseReason, Command, ToastEvent};
use crate::desktop;
use crate::input_region::InputRegion;
use crate::markup::{Link, Style, StyleRun};
use crate::notification::{Image, Kind, Notification};
use crate::rules::Colors;
use crate::stack::{self, Geo, WIDTH};

const ANIMATION: Duration = Duration::from_millis(500);
// Sizes the stack is laid out with before anything is drawn. They are gpuicn's, at its
// default spacing and text scale, which the daemon keeps.
const PADDING: f32 = 16.;
const CONTENT_GAP: f32 = 12.;
/// gpuicn's small text step (`text-sm`), used for the title and description.
const LINE_HEIGHT: f32 = 20.;
const TEXT_SIZE: f32 = 14.;
/// gpuicn's small button (`ButtonSize::Sm`, and `IconSm` for the close button).
const BUTTON_SIZE: ButtonSize = ButtonSize::Sm;
const BUTTON_TEXT_SIZE: f32 = 12.8;
const BUTTON_HEIGHT: f32 = 28.;
const BUTTON_PADDING_X: f32 = 10.;
/// Widest the action buttons may be, gaps included, and still sit beside the text. Wider
/// sets (Discord sends three) go on rows of their own under the text.
const INLINE_ACTIONS_MAX: f32 = 150.;
/// Gap between action buttons on their own rows, and above the first row.
const ACTION_GAP: f32 = 8.;
/// Rows of action buttons shown at most; buttons past them are cut off.
const ACTION_MAX_ROWS: usize = 2;
const DESCRIPTION_MAX_LINES: usize = 4;
/// Vertical gap between title, description and progress bar (`gap_1`).
const TEXT_GAP: f32 = 4.;
const PROGRESS_HEIGHT: f32 = 4.;
const PROGRESS_MARGIN: f32 = 4.;
const ICON_SIZE: f32 = 16.;
const IMAGE_SIZE: f32 = 40.;

struct ToastAction {
    /// Identifier reported back when the action is invoked.
    key: SharedString,
    label: SharedString,
}

/// What a toast shows, prepared for rendering.
struct ToastSpec {
    title: SharedString,
    description: Option<SharedString>,
    /// Bold, italic and underlined ranges of the description.
    styles: Vec<StyleRun>,
    /// Clickable ranges of the description.
    links: Vec<Link>,
    actions: Vec<ToastAction>,
    /// Whether clicking the toast invokes the notification's `default` action.
    default_action: bool,
    kind: Option<Kind>,
    image: Option<ImageSource>,
    /// Percentage shown as a progress bar under the text.
    progress: Option<u8>,
    /// Sending application and tag; a new toast with the same pair replaces this one.
    stack_tag: Option<(String, String)>,
    /// `None` keeps the toast until it is closed.
    timeout: Option<Duration>,
    /// Colors a rule set for this toast, in place of the theme's.
    colors: Colors,
    /// Transient notifications expire even while the user is away, as in dunst.
    expires_while_away: bool,
}

impl From<Notification> for ToastSpec {
    fn from(notification: Notification) -> Self {
        let image = notification.image.and_then(|image| match image {
            Image::File(path) => Some(ImageSource::from(path)),
            Image::Pixels { width, height, bgra } => {
                let buffer = image::RgbaImage::from_raw(width, height, bgra.to_vec())?;
                let frames: SmallVec<[image::Frame; 1]> = smallvec![image::Frame::new(buffer)];
                Some(ImageSource::Render(Arc::new(RenderImage::new(frames))))
            }
        });
        Self {
            title: notification.summary.into(),
            description: notification.body.map(Into::into),
            styles: notification.styles,
            links: notification.links,
            actions: notification
                .actions
                .into_iter()
                .map(|action| ToastAction { key: action.key.into(), label: action.label.into() })
                .collect(),
            default_action: notification.default_action,
            kind: notification.kind,
            image,
            progress: notification.progress,
            stack_tag: notification.stack_tag,
            timeout: notification.timeout,
            colors: notification.colors,
            expires_while_away: notification.transient,
        }
    }
}

impl ToastSpec {
    /// The theme as this toast is drawn with it: the configured one, with any colors a
    /// rule set laid over it.
    fn theme(&self, theme: &UiTheme) -> UiTheme {
        let color = |rgba: [u8; 4]| -> Rgba {
            let [r, g, b, a] = rgba.map(|channel| f32::from(channel) / 255.);
            Rgba { r, g, b, a }
        };
        let mut theme = theme.clone();
        let colors = &mut theme.colors;
        if let Some(background) = self.colors.background {
            colors.popover = color(background);
        }
        if let Some(foreground) = self.colors.foreground {
            colors.popover_foreground = color(foreground);
            // Buttons write in `--foreground`.
            colors.foreground = color(foreground);
            // Secondary text keeps its distance from the foreground it is derived from.
            colors.muted_foreground = color(foreground).opacity(0.65);
        }
        if let Some(frame) = self.colors.frame {
            colors.border = color(frame);
        }
        if let Some(highlight) = self.colors.highlight {
            colors.primary = color(highlight);
        }
        theme
    }

    /// Whether a rule recolored this toast, so its components cannot take their colors
    /// from the app's theme.
    fn recolored(&self) -> bool {
        self.colors != Colors::default()
    }

    /// Width taken by the image or status icon before the text, including the gap after it.
    fn leading_width(&self) -> f32 {
        if self.image.is_some() {
            IMAGE_SIZE + CONTENT_GAP
        } else if self.kind.is_some() {
            ICON_SIZE + CONTENT_GAP
        } else {
            0.
        }
    }
}

/// Distance from the stack to the window's edges at its corner and on its sides: room for
/// the drop shadow. Placing the window accounts for it.
pub const EDGE_MARGIN: f32 = 16.;
/// Room past the far end of the stack, where the drop shadow falls.
const FAR_MARGIN: f32 = 28.;
/// Tallest a toast gets: a title, a full description, a progress bar and rows of actions.
const MAX_TOAST_HEIGHT: f32 = 2. * PADDING
    + LINE_HEIGHT
    + TEXT_GAP
    + DESCRIPTION_MAX_LINES as f32 * LINE_HEIGHT
    + TEXT_GAP
    + PROGRESS_MARGIN
    + PROGRESS_HEIGHT
    + ACTION_GAP
    + ACTION_MAX_ROWS as f32 * BUTTON_HEIGHT
    + (ACTION_MAX_ROWS - 1) as f32 * ACTION_GAP;
/// Tallest the expanded stack gets.
const MAX_STACK_HEIGHT: f32 =
    stack::LIMIT as f32 * MAX_TOAST_HEIGHT + (stack::LIMIT - 1) as f32 * stack::GAP;
const WINDOW_WIDTH: f32 = WIDTH + 2. * EDGE_MARGIN;
const WINDOW_HEIGHT: f32 = EDGE_MARGIN + MAX_STACK_HEIGHT + FAR_MARGIN;

/// The window is as large as the stack can ever get and stays put in its screen corner,
/// so it never has to move or resize. Only the part showing toasts takes pointer input.
pub fn window_size() -> Size<Pixels> {
    size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT))
}

/// How far a toast must be dragged before releasing it dismisses it.
const SWIPE_THRESHOLD: f32 = 40.;
/// Pointer travel before a press turns into a swipe and its axis is locked.
const SWIPE_SLOP: f32 = 4.;

/// Directions a toast leaves in: toward one of the two screen edges of the stack's corner.
#[derive(Clone, Copy, PartialEq)]
enum Exit {
    /// The top or bottom edge the stack is anchored to.
    Edge,
    /// The left or right edge next to the stack.
    Side,
}

/// A toast being dragged with the pointer.
///
/// Offsets are relative to the corner, like the stack's layout: positive `dx` is toward
/// the side edge and negative `dy` toward the anchored edge, whichever corner that is.
struct Swipe {
    id: u32,
    start: Point<Pixels>,
    /// Locked once the pointer has moved past `SWIPE_SLOP`.
    horizontal: Option<bool>,
    dx: f32,
    dy: f32,
}

impl Swipe {
    /// The direction this swipe dismisses in, once dragged far enough.
    fn exit(&self) -> Option<Exit> {
        if self.dx >= SWIPE_THRESHOLD {
            Some(Exit::Side)
        } else if self.dy <= -SWIPE_THRESHOLD {
            Some(Exit::Edge)
        } else {
            None
        }
    }
}

struct Toast {
    id: u32,
    spec: ToastSpec,
    /// Natural height, with all content visible.
    height: f32,
    /// Width of each action button, measured once.
    action_widths: Vec<f32>,
    from: Geo,
    to: Geo,
    started: Instant,
    closing: bool,
    /// Time left before auto-dismiss while the countdown is paused.
    remaining: Option<Duration>,
    /// Set while the countdown is running.
    deadline: Option<Instant>,
    /// Invalidates countdown tasks started before a pause.
    timer_generation: u64,
}

impl Toast {
    fn progress(&self, now: Instant) -> f32 {
        now.duration_since(self.started).as_secs_f32() / ANIMATION.as_secs_f32()
    }

    fn animating(&self, now: Instant) -> bool {
        self.from != self.to && self.progress(now) < 1.
    }

    fn current(&self, now: Instant) -> Geo {
        self.from.lerp(self.to, stack::ease(self.progress(now)))
    }

    fn retarget(&mut self, to: Geo, now: Instant) {
        if self.to != to {
            self.animate(self.current(now), to, now);
        }
    }

    fn animate(&mut self, from: Geo, to: Geo, now: Instant) {
        self.from = from;
        self.to = to;
        self.started = now;
    }
}

pub struct Toaster {
    /// Newest first.
    toasts: Vec<Toast>,
    expanded: bool,
    swipe: Option<Swipe>,
    /// Toast whose description has a link under the pointer.
    hovered_link: Option<u32>,
    corner: Corner,
    /// Set up on the first frame, once the window exists.
    input_region: Option<InputRegion>,
    /// Closures and invoked actions, reported back to the notification's sender.
    events: Sender<Command>,
    /// No toast expires while the user has been away from mouse and keyboard this long.
    idle_threshold: Option<Duration>,
}

/// What the daemon asks of the toast window.
pub enum ToastCommand {
    /// Show a notification, or update the toast already showing it.
    Add(Notification),
    /// Close a toast; without a reason, nothing is reported back.
    Dismiss { id: u32, reason: Option<CloseReason> },
    /// Close the newest toast.
    DismissFront,
    DismissAll,
    /// Invoke an action of a toast, the newest one unless an id is given.
    Invoke { id: Option<u32>, key: String },
    /// Take toasts off the screen without closing their notifications.
    Withdraw(Vec<u32>),
}

impl Toaster {
    /// A toast window drawn with the app's gpuicn theme, whose body font is also the one
    /// toasts are measured in.
    pub fn new(corner: Corner, idle_threshold: Option<Duration>, events: Sender<Command>) -> Self {
        Self {
            toasts: Vec::new(),
            expanded: false,
            swipe: None,
            hovered_link: None,
            corner,
            input_region: None,
            events,
            idle_threshold,
        }
    }

    pub fn handle(&mut self, command: ToastCommand, window: &mut Window, cx: &mut Context<Self>) {
        let user = Some(CloseReason::Dismissed);
        match command {
            ToastCommand::Add(notification) => self.add(notification, window, cx),
            ToastCommand::Dismiss { id, reason } => self.dismiss(id, Exit::Edge, (0., 0.), reason, cx),
            ToastCommand::DismissFront => {
                if let Some(id) = self.front() {
                    self.dismiss(id, Exit::Edge, (0., 0.), user, cx);
                }
            }
            ToastCommand::DismissAll => {
                for id in self.open_ids() {
                    self.dismiss(id, Exit::Edge, (0., 0.), user, cx);
                }
            }
            ToastCommand::Invoke { id, key } => {
                if let Some(id) = id.or_else(|| self.front()) {
                    self.invoke(id, &key, cx);
                }
            }
            ToastCommand::Withdraw(ids) => {
                for id in ids {
                    self.dismiss(id, Exit::Edge, (0., 0.), None, cx);
                }
            }
        }
    }

    /// The newest toast that is not on its way out.
    fn front(&self) -> Option<u32> {
        self.toasts.iter().find(|toast| !toast.closing).map(|toast| toast.id)
    }

    fn open_ids(&self) -> Vec<u32> {
        self.toasts.iter().filter(|toast| !toast.closing).map(|toast| toast.id).collect()
    }

    fn report(&self, event: ToastEvent) {
        self.events.try_send(Command::Toast(event)).ok();
    }

    /// Show a notification, or update the toast already showing one with the same id.
    pub fn add(&mut self, notification: Notification, window: &mut Window, cx: &mut Context<Self>) {
        let id = notification.id;
        let spec = ToastSpec::from(notification);
        let font_family = UiTheme::read(cx).fonts.body.clone();
        let action_widths: Vec<f32> = spec
            .actions
            .iter()
            .map(|action| {
                let text = Measured {
                    text: &action.label,
                    font_family: &font_family,
                    font_size: BUTTON_TEXT_SIZE,
                    weight: FontWeight::MEDIUM,
                    styles: &[],
                };
                let (_, width) = text.measure(window, None, None);
                // Padding and a one-pixel border on each side.
                width.ceil() + 2. * BUTTON_PADDING_X + 2.
            })
            .collect();
        let height = natural_height(&spec, &action_widths, &font_family, window);

        // A notification replaces the toast with its id, or else the one with its stack tag.
        let replaced = self
            .toasts
            .iter()
            .position(|t| t.id == id && !t.closing)
            .or_else(|| {
                let tag = spec.stack_tag.as_ref()?;
                self.toasts.iter().position(|t| !t.closing && t.spec.stack_tag.as_ref() == Some(tag))
            });

        if let Some(index) = replaced {
            let toast = &mut self.toasts[index];
            if toast.id != id {
                // Replaced through its stack tag: the old notification is over, the toast
                // carries on under the new id. dunst reports these as expired too.
                let replaced = ToastEvent::Closed { id: toast.id, reason: CloseReason::Expired };
                self.events.try_send(Command::Toast(replaced)).ok();
                if let Some(swipe) = self.swipe.as_mut().filter(|swipe| swipe.id == toast.id) {
                    swipe.id = id;
                }
                toast.id = id;
            }
            // Replacing keeps the toast's place in the stack and restarts its countdown.
            toast.remaining = spec.timeout;
            toast.deadline = None;
            toast.timer_generation += 1;
            toast.spec = spec;
            toast.height = height;
            toast.action_widths = action_widths;
        } else {
            // Slide in from above the stack.
            let entering =
                Geo { x: 0., y: -height, w: WIDTH, h: height, opacity: 0., content_opacity: 1. };
            self.toasts.insert(
                0,
                Toast {
                    id,
                    remaining: spec.timeout,
                    spec,
                    height,
                    action_widths,
                    from: entering,
                    to: entering,
                    started: Instant::now(),
                    closing: false,
                    deadline: None,
                    timer_generation: 0,
                },
            );
        }
        self.relayout();
        if !self.expanded {
            self.start_countdown(id, cx);
        }
        cx.notify();
    }

    /// Animate a toast out toward `exit`, starting `offset` away from where it rests.
    fn dismiss(
        &mut self,
        id: u32,
        exit: Exit,
        offset: (f32, f32),
        reason: Option<CloseReason>,
        cx: &mut Context<Self>,
    ) {
        let now = Instant::now();
        let Some(toast) = self.toasts.iter_mut().find(|t| t.id == id && !t.closing) else {
            return;
        };
        let current = toast.current(now);
        let from = Geo { x: current.x + offset.0, y: current.y + offset.1, ..current };
        let to = match exit {
            Exit::Edge => Geo { y: from.y - from.h * 0.5, ..from },
            Exit::Side => Geo { x: from.x + from.w * 0.5, ..from },
        };
        toast.closing = true;
        toast.deadline = None;
        toast.remaining = None;
        toast.timer_generation += 1;
        toast.animate(from, Geo { opacity: 0., content_opacity: 0., ..to }, now);
        if let Some(reason) = reason {
            self.report(ToastEvent::Closed { id, reason });
        }
        self.relayout();
        cx.notify();
    }

    fn start_swipe(&mut self, id: u32, position: Point<Pixels>, cx: &mut Context<Self>) {
        if self.toasts.iter().any(|t| t.id == id && !t.closing) {
            self.swipe = Some(Swipe { id, start: position, horizontal: None, dx: 0., dy: 0. });
            cx.notify();
        }
    }

    fn move_swipe(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let corner = self.corner;
        let Some(swipe) = &mut self.swipe else {
            return;
        };
        // Pointer travel, turned to be relative to the corner.
        let dx = f32::from(position.x - swipe.start.x) * if corner.is_left() { -1. } else { 1. };
        let dy = f32::from(position.y - swipe.start.y) * if corner.is_bottom() { -1. } else { 1. };
        if swipe.horizontal.is_none() && dx.abs().max(dy.abs()) > SWIPE_SLOP {
            swipe.horizontal = Some(dx.abs() > dy.abs());
        }
        // A toast only follows the pointer toward the edges it can leave by. Moving it the
        // other way would slide it under the far side of the window, cutting it off.
        (swipe.dx, swipe.dy) = match swipe.horizontal {
            Some(true) => (dx.max(0.), 0.),
            Some(false) => (0., dy.min(0.)),
            None => (0., 0.),
        };
        cx.notify();
    }

    fn end_swipe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(swipe) = self.swipe.take() else {
            return;
        };
        let offset = (swipe.dx, swipe.dy);
        // A click on a link opens the link and nothing else.
        let clicked = swipe.horizontal.is_none() && self.hovered_link != Some(swipe.id);
        let has_default_action =
            self.toasts.iter().any(|t| t.id == swipe.id && !t.closing && t.spec.default_action);
        if let Some(exit) = swipe.exit() {
            self.dismiss(swipe.id, exit, offset, Some(CloseReason::Dismissed), cx);
        } else if clicked && has_default_action {
            // A press released without moving is a click on the toast itself.
            self.invoke(swipe.id, "default", cx);
        } else if let Some(toast) = self.toasts.iter_mut().find(|t| t.id == swipe.id) {
            // Not far enough: settle back into place.
            let now = Instant::now();
            let current = toast.current(now);
            let from = Geo { x: current.x + offset.0, y: current.y + offset.1, ..current };
            toast.animate(from, toast.to, now);
        }

        // Collapsing was held off during the swipe; catch up if the pointer ended elsewhere.
        let pointer = window.mouse_position();
        let (left, top, width, height) = self.stack_rect();
        let over_stack = window.is_window_hovered()
            && (left..left + width).contains(&f32::from(pointer.x))
            && (top..top + height).contains(&f32::from(pointer.y));
        if !over_stack {
            self.set_expanded(false, cx);
        }
        cx.notify();
    }

    fn invoke(&mut self, id: u32, key: &str, cx: &mut Context<Self>) {
        if !self.toasts.iter().any(|toast| toast.id == id && !toast.closing) {
            return;
        }
        self.report(ToastEvent::ActionInvoked { id, key: key.to_string() });
        self.dismiss(id, Exit::Edge, (0., 0.), Some(CloseReason::Dismissed), cx);
    }

    fn set_expanded(&mut self, expanded: bool, cx: &mut Context<Self>) {
        // The pointer may leave the stack mid-swipe; `end_swipe` settles the state afterwards.
        if self.expanded == expanded || (!expanded && self.swipe.is_some()) {
            return;
        }
        self.expanded = expanded;
        self.relayout();

        // Hovering the stack pauses every countdown; leaving resumes them.
        let now = Instant::now();
        let ids: Vec<u32> = self.toasts.iter().map(|t| t.id).collect();
        for id in ids {
            if expanded {
                let toast = self.toasts.iter_mut().find(|t| t.id == id).unwrap();
                if let Some(deadline) = toast.deadline.take() {
                    toast.remaining = Some(deadline.saturating_duration_since(now));
                    toast.timer_generation += 1;
                }
            } else {
                self.start_countdown(id, cx);
            }
        }
    }

    fn start_countdown(&mut self, id: u32, cx: &mut Context<Self>) {
        let Some(toast) = self.toasts.iter_mut().find(|t| t.id == id && !t.closing) else {
            return;
        };
        let Some(remaining) = toast.remaining else {
            return;
        };
        toast.timer_generation += 1;
        toast.deadline = Some(Instant::now() + remaining);
        let generation = toast.timer_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(remaining).await;
            this.update(cx, |this, cx| {
                let due = this.toasts.iter().find(|t| t.id == id && t.timer_generation == generation);
                let Some(toast) = due else {
                    return;
                };
                if !toast.spec.expires_while_away && this.user_away() {
                    this.wait_for_user(id, cx);
                } else {
                    this.dismiss(id, Exit::Edge, (0., 0.), Some(CloseReason::Expired), cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Whether the user has been away from mouse and keyboard for the idle threshold.
    fn user_away(&self) -> bool {
        self.idle_threshold
            .is_some_and(|threshold| desktop::idle_time().is_some_and(|idle| idle >= threshold))
    }

    /// Keep a toast that would have expired while the user was away, and give it its whole
    /// timeout again once they are back, so it is seen.
    fn wait_for_user(&mut self, id: u32, cx: &mut Context<Self>) {
        let Some(toast) = self.toasts.iter_mut().find(|t| t.id == id && !t.closing) else {
            return;
        };
        toast.remaining = toast.spec.timeout;
        toast.deadline = None;
        toast.timer_generation += 1;
        let generation = toast.timer_generation;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let back = this.update(cx, |this, cx| {
                    let waiting =
                        this.toasts.iter().any(|t| t.id == id && t.timer_generation == generation);
                    if !waiting {
                        // Replaced, closed, or its countdown restarted some other way.
                        return true;
                    }
                    if this.user_away() {
                        return false;
                    }
                    // Hovering holds every countdown; leaving the stack starts them all.
                    if !this.expanded {
                        this.start_countdown(id, cx);
                    }
                    true
                });
                if back.unwrap_or(true) {
                    return;
                }
            }
        })
        .detach();
    }

    /// Recompute where every toast that is not on its way out should be.
    fn relayout(&mut self) {
        let now = Instant::now();
        let heights: Vec<f32> =
            self.toasts.iter().filter(|t| !t.closing).map(|t| t.height).collect();
        let targets = stack::layout(&heights, self.expanded);
        for (toast, target) in self.toasts.iter_mut().filter(|t| !t.closing).zip(targets) {
            toast.retarget(target, now);
        }
    }

    /// Extent of the resting stack, measured from the edge it is anchored to.
    fn stack_extent(&self) -> f32 {
        self.toasts
            .iter()
            .filter(|t| !t.closing && t.to.opacity > 0.)
            .map(|t| t.to.bottom())
            .fold(0., f32::max)
    }

    /// Where the resting stack is in the window: left, top, width, height. This is the area
    /// that counts as hovering the stack, and the only part of the window taking input.
    fn stack_rect(&self) -> (f32, f32, f32, f32) {
        let height = self.stack_extent();
        let top =
            if self.corner.is_bottom() { WINDOW_HEIGHT - EDGE_MARGIN - height } else { EDGE_MARGIN };
        (EDGE_MARGIN, top, WIDTH, height)
    }

    fn render_toast(&self, toast: &Toast, now: Instant, cx: &mut Context<Self>) -> AnyElement {
        let theme = &toast.spec.theme(UiTheme::read(cx));
        let recolored = toast.spec.recolored();
        let mut geo = toast.current(now);
        if let Some(swipe) = self.swipe.as_ref().filter(|swipe| swipe.id == toast.id) {
            geo.x += swipe.dx;
            geo.y += swipe.dy;
        }
        let scale = geo.w / WIDTH;
        let id = toast.id;
        // Toasts tucked behind the front one must not swallow clicks.
        let interactive = !toast.closing && geo.content_opacity > 0.5;

        let leading = match (&toast.spec.image, toast.spec.kind) {
            (Some(image), _) => Some(
                clipped_image(image.clone(), theme.radius.md, ObjectFit::Cover, theme)
                    // Application icons are mostly transparent: no placeholder fill behind them.
                    .bg(gpui_kit::transparent_black())
                    .flex_none()
                    .size(px(IMAGE_SIZE))
                    .into_any_element(),
            ),
            (None, Some(kind)) => Some(kind_icon(kind, id, theme)),
            (None, None) => None,
        };

        let text = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .truncate()
                    .child(toast.spec.title.clone()),
            )
            .children(toast.spec.description.clone().map(|description| {
                let paragraph =
                    text::muted(div(), theme).line_clamp(DESCRIPTION_MAX_LINES).text_ellipsis();
                let highlights = description_highlights(&toast.spec, theme);
                if highlights.is_empty() {
                    return paragraph.child(description);
                }
                let text = StyledText::new(description).with_highlights(highlights);
                if toast.spec.links.is_empty() || !interactive {
                    return paragraph.child(text);
                }

                let ranges: Vec<_> = toast.spec.links.iter().map(|link| link.range.clone()).collect();
                let urls: Vec<_> = toast.spec.links.iter().map(|link| link.url.clone()).collect();
                let this = cx.entity();
                paragraph.child(
                        InteractiveText::new(("description", id as u64), text)
                            .on_click(ranges.clone(), move |index, _, cx| cx.open_url(&urls[index]))
                            .on_hover(move |character, _, _, cx| {
                                // The listener reports the character under the pointer.
                                let on_link = character
                                    .is_some_and(|index| ranges.iter().any(|range| range.contains(&index)));
                                this.update(cx, |this, cx| {
                                    let hovered = on_link.then_some(id);
                                    // Only the toast that set the hover may clear it.
                                    let changed = match hovered {
                                        Some(_) => this.hovered_link != hovered,
                                        None => this.hovered_link == Some(id),
                                    };
                                    if changed {
                                        this.hovered_link = hovered;
                                        cx.notify();
                                    }
                                });
                            }),
                    )
            }))
            .children(toast.spec.progress.map(|percent| {
                div().mt(px(PROGRESS_MARGIN)).child(progress_bar(id, percent, recolored.then_some(theme)))
            }));

        let inline = actions_inline(&toast.action_widths);
        let column_width = text_width(&toast.spec, &toast.action_widths);
        let actions = toast.spec.actions.iter().zip(&toast.action_widths).map(|(action, &width)| {
            let key = action.key.clone();
            let button = Button::new(SharedString::from(format!("action-{id}-{key}")))
                .variant(ButtonVariant::Outline)
                .size(BUTTON_SIZE)
                .label(action.label.clone())
                .w(px(width.min(column_width)))
                .overflow_hidden();
            recolor(button, ButtonVariant::Outline, BUTTON_SIZE, recolored.then_some(theme)).when(
                interactive,
                |button| button.on_click(cx.listener(move |this, _, _, cx| this.invoke(id, &key, cx))),
            )
        });
        let (inline_actions, text) = if inline {
            (Some(actions), text)
        } else {
            let rows = action_rows(&toast.action_widths, action_row_width(column_width)) as f32;
            let row = div()
                .mt(px(ACTION_GAP - TEXT_GAP))
                .w(px(action_row_width(column_width)))
                .h(px(rows * BUTTON_HEIGHT + (rows - 1.) * ACTION_GAP))
                .overflow_hidden()
                .flex()
                .flex_wrap()
                .gap(px(ACTION_GAP))
                .children(actions);
            (None, text.child(row))
        };

        let close = Button::new(("close", id as u64))
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::IconSm)
            .aria_label("Close")
            .flex_none()
            // Centred on the title line when it sits beside the title.
            .when(!inline, |close| close.mt(px((LINE_HEIGHT - BUTTON_HEIGHT) / 2.)))
            .child(lucide(LucideIcon::X).size(px(ICON_SIZE)).text_color(theme.colors.muted_foreground));
        let close = recolor(close, ButtonVariant::Ghost, ButtonSize::IconSm, recolored.then_some(theme))
            .when(interactive, |button| {
                button.on_click(cx.listener(move |this, _, _, cx| {
                    this.dismiss(id, Exit::Edge, (0., 0.), Some(CloseReason::Dismissed), cx);
                }))
            });

        // shadcn's toast surface: popover colors, border, shadow and `rounded-2xl`, which
        // shrinks with the toast while it is tucked behind the front one.
        surface::toast(div(), theme)
            .absolute()
            // The layout is relative to the stack's corner: mirror it for the other corners.
            .map(|toast| if self.corner.is_left() { toast.right(px(geo.x)) } else { toast.left(px(geo.x)) })
            .map(|toast| if self.corner.is_bottom() { toast.bottom(px(geo.y)) } else { toast.top(px(geo.y)) })
            .w(px(geo.w))
            .h(px(geo.h))
            .rounded(theme.radius.two_xl * scale)
            .overflow_hidden()
            .opacity(geo.opacity)
            .when(interactive, |toast| {
                toast
                    // A press is the toast's unless one of its buttons claimed it.
                    .capture_any_mouse_down(|_, _, cx| press::reset(cx))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            if !press::claimed(cx) {
                                this.start_swipe(id, event.position, cx);
                            }
                        }),
                    )
            })
            .child(
                // Laid out at the natural size so text never reflows while the box animates.
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .w(px(WIDTH - 2.))
                    .h(px(toast.height - 2.))
                    .flex()
                    // With actions on rows of their own, image and close button sit by the title.
                    .map(|row| if inline { row.items_center() } else { row.items_start() })
                    .gap(px(CONTENT_GAP))
                    .p(px(PADDING - 1.))
                    .opacity(geo.content_opacity)
                    .children(leading)
                    .child(text)
                    .children(inline_actions.into_iter().flatten())
                    .child(close),
            )
            .into_any_element()
    }
}

impl Render for Toaster {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        self.toasts.retain(|t| !(t.closing && !t.animating(now)));
        if self.toasts.is_empty() {
            // Nothing left to show. The next notification opens a new window.
            window.remove_window();
        }

        let (left, top, width, height) = self.stack_rect();
        if self.input_region.is_none() {
            self.input_region = InputRegion::for_window(window);
        }
        if let Some(input_region) = &mut self.input_region {
            let scale = window.scale_factor();
            input_region.set(left * scale, top * scale, width * scale, height * scale);
        }
        if self.toasts.iter().any(|t| t.animating(now)) {
            window.request_animation_frame();
        }

        // Oldest first, so the newest toast paints on top.
        let toasts: Vec<_> =
            self.toasts.iter().rev().map(|toast| self.render_toast(toast, now, cx)).collect();

        // Window-wide pointer tracking. A swipe has to keep following the pointer after it
        // leaves the toast, and the hover listener below misses the pointer leaving the window
        // whenever GPUI's own hover state for the stack is already stale.
        let this = cx.entity();
        let pointer_watcher = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                window.on_mouse_event({
                    let this = this.clone();
                    move |event: &MouseMoveEvent, phase, _, cx| {
                        if phase == DispatchPhase::Bubble {
                            this.update(cx, |this, cx| this.move_swipe(event.position, cx));
                        }
                    }
                });
                window.on_mouse_event({
                    let this = this.clone();
                    move |_: &MouseUpEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble {
                            this.update(cx, |this, cx| this.end_swipe(window, cx));
                        }
                    }
                });
                window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        this.update(cx, |this, cx| {
                            if this.expanded {
                                this.set_expanded(false, cx);
                                cx.notify();
                            }
                        });
                    }
                });
            },
        )
        .absolute()
        .size_0();

        let font_family = UiTheme::read(cx).fonts.body.clone();
        div().size_full().font_family(font_family).child(pointer_watcher).child(
            div()
                .id("stack")
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(width))
                .h(px(height))
                // Expand on pointer movement rather than on the hover listener: right after
                // the pointer leaves the window, GPUI still hit-tests against its last
                // position inside it and reports the stack as hovered again.
                .on_mouse_move(cx.listener(|this, _, _, cx| {
                    if !this.expanded {
                        this.set_expanded(true, cx);
                        cx.notify();
                    }
                }))
                .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    if !*hovered && this.expanded {
                        this.set_expanded(false, cx);
                        cx.notify();
                    }
                }))
                .children(toasts),
        )
    }
}

/// A button drawn in a recolored toast's theme rather than the app's, with gpuicn's own
/// styling for its variant and size.
fn recolor(button: Button, variant: ButtonVariant, size: ButtonSize, theme: Option<&UiTheme>) -> Button {
    match theme {
        Some(theme) => {
            let theme = theme.clone();
            button.style_with(move |base| style_button(base, false, variant, size, &theme))
        }
        None => button,
    }
}

/// gpuicn's progress bar, or in a recolored toast the same bar in the toast's colors.
fn progress_bar(id: u32, percent: u8, recolored: Option<&UiTheme>) -> AnyElement {
    let id = ("progress", id as u64);
    let Some(theme) = recolored else {
        return Progress::new(id).value(f64::from(percent)).into_any_element();
    };
    // gpuicn's Progress reads the app's theme; this is its track and indicator, built
    // from the same GPUI Kit parts.
    BaseProgress::new(id)
        .value(f32::from(percent))
        .w_full()
        .child(
            ProgressTrack::new()
                .relative()
                .flex()
                .w_full()
                .h(theme.space(1.))
                .rounded_full()
                .overflow_hidden()
                .bg(theme.colors.muted)
                .child(
                    ProgressIndicator::new()
                        .w(relative(f32::from(percent.min(100)) / 100.))
                        .h_full()
                        .rounded_full()
                        .bg(theme.colors.primary),
                ),
        )
        .into_any_element()
}

fn natural_height(
    spec: &ToastSpec,
    action_widths: &[f32],
    font_family: &SharedString,
    window: &Window,
) -> f32 {
    let text_width = text_width(spec, action_widths);
    let mut text_height = LINE_HEIGHT;
    if let Some(description) = &spec.description {
        let text = Measured {
            text: description,
            font_family,
            font_size: TEXT_SIZE,
            weight: FontWeight::NORMAL,
            styles: &spec.styles,
        };
        let (lines, _) = text.measure(window, Some(text_width), Some(DESCRIPTION_MAX_LINES));
        text_height += TEXT_GAP + lines as f32 * LINE_HEIGHT;
    }
    if spec.progress.is_some() {
        text_height += TEXT_GAP + PROGRESS_MARGIN + PROGRESS_HEIGHT;
    }
    if !actions_inline(action_widths) {
        let rows = action_rows(action_widths, action_row_width(text_width)) as f32;
        text_height += ACTION_GAP + rows * BUTTON_HEIGHT + (rows - 1.) * ACTION_GAP;
    }
    let leading_height = if spec.image.is_some() { IMAGE_SIZE } else { 0. };
    2. * PADDING + text_height.max(BUTTON_HEIGHT).max(leading_height)
}

/// Whether the action buttons fit beside the text, as in a shadcn toast, rather than on
/// rows of their own under it.
fn actions_inline(action_widths: &[f32]) -> bool {
    let total: f32 = action_widths.iter().sum::<f32>()
        + action_widths.len().saturating_sub(1) as f32 * CONTENT_GAP;
    total <= INLINE_ACTIONS_MAX
}

/// Width of the text column: what the leading image or icon, inline action buttons and the
/// close button leave.
fn text_width(spec: &ToastSpec, action_widths: &[f32]) -> f32 {
    let inline_buttons: f32 = if actions_inline(action_widths) {
        action_widths.iter().map(|width| width + CONTENT_GAP).sum()
    } else {
        0.
    };
    let close = BUTTON_HEIGHT + CONTENT_GAP;
    WIDTH - 2. * PADDING - spec.leading_width() - inline_buttons - close
}

/// Width of the rows of action buttons under the text. They also run under the close button,
/// which moves up beside the title.
fn action_row_width(text_width: f32) -> f32 {
    text_width + BUTTON_HEIGHT + CONTENT_GAP
}

/// Rows the action buttons wrap onto at `width`, at least one and at most `ACTION_MAX_ROWS`.
fn action_rows(action_widths: &[f32], width: f32) -> usize {
    let mut rows = 1;
    let mut used = 0.;
    for &button in action_widths {
        let button = button.min(width);
        if used > 0. && used + ACTION_GAP + button > width {
            rows += 1;
            used = button;
        } else {
            used += if used > 0. { ACTION_GAP + button } else { button };
        }
    }
    rows.min(ACTION_MAX_ROWS)
}

/// Status icon of the shadcn toast `type` option.
fn kind_icon(kind: Kind, id: u32, theme: &UiTheme) -> AnyElement {
    let foreground = theme.colors.popover_foreground;
    let (icon, color) = match kind {
        Kind::Success => (LucideIcon::CircleCheck, foreground),
        Kind::Info => (LucideIcon::Info, foreground),
        Kind::Warning => (LucideIcon::TriangleAlert, foreground),
        Kind::Error => (LucideIcon::OctagonX, theme.colors.destructive),
        Kind::Loading => {
            return Spinner::new(("spin", id as u64))
                .color(foreground)
                .flex_none()
                .size(px(ICON_SIZE))
                .into_any_element();
        }
    };
    lucide(icon).flex_none().size(px(ICON_SIZE)).text_color(color).into_any_element()
}

/// Split `0..length` at every start and end of `ranges`, so that each piece lies entirely
/// inside or outside of each range. Pieces are in order and cover the whole length.
fn pieces<'a>(length: usize, ranges: impl Iterator<Item = &'a Range<usize>>) -> Vec<Range<usize>> {
    let mut bounds: Vec<usize> = ranges.flat_map(|range| [range.start, range.end]).collect();
    bounds.extend([0, length]);
    bounds.retain(|&bound| bound <= length);
    bounds.sort_unstable();
    bounds.dedup();
    bounds.windows(2).map(|pair| pair[0]..pair[1]).collect()
}

fn style_at(styles: &[StyleRun], position: usize) -> Style {
    styles.iter().find(|run| run.range.contains(&position)).map(|run| run.style).unwrap_or_default()
}

/// How the description's bold, italic, underlined and linked ranges are drawn.
fn description_highlights(spec: &ToastSpec, theme: &UiTheme) -> Vec<(Range<usize>, HighlightStyle)> {
    let length = spec.description.as_ref().map_or(0, |description| description.len());
    let ranges = spec.styles.iter().map(|run| &run.range).chain(spec.links.iter().map(|link| &link.range));
    pieces(length, ranges)
        .into_iter()
        .filter_map(|piece| {
            let style = style_at(&spec.styles, piece.start);
            let linked = spec.links.iter().any(|link| link.range.contains(&piece.start));
            if style == Style::default() && !linked {
                return None;
            }
            // shadcn links: foreground color, underlined.
            let colors = &theme.colors;
            let color = if linked { colors.popover_foreground } else { colors.muted_foreground }.into();
            let highlight = HighlightStyle {
                color: linked.then_some(color),
                font_weight: style.bold.then_some(FontWeight::BOLD),
                font_style: style.italic.then_some(FontStyle::Italic),
                underline: (style.underline || linked).then_some(UnderlineStyle {
                    thickness: px(1.),
                    color: Some(color),
                    wavy: false,
                }),
                ..Default::default()
            };
            Some((piece, highlight))
        })
        .collect()
}

/// Text to be measured the way it will be drawn.
struct Measured<'a> {
    text: &'a SharedString,
    font_family: &'a SharedString,
    font_size: f32,
    weight: FontWeight,
    /// Bold and italic ranges are wider and can move where lines wrap.
    styles: &'a [StyleRun],
}

impl Measured<'_> {
    /// Number of lines and widest unwrapped line.
    fn measure(&self, window: &Window, wrap_width: Option<f32>, max_lines: Option<usize>) -> (usize, f32) {
        let runs: Vec<TextRun> = pieces(self.text.len(), self.styles.iter().map(|run| &run.range))
            .into_iter()
            .map(|piece| {
                let style = style_at(self.styles, piece.start);
                let mut font = font(self.font_family.clone());
                font.weight = if style.bold { FontWeight::BOLD } else { self.weight };
                if style.italic {
                    font.style = FontStyle::Italic;
                }
                TextRun {
                    len: piece.len(),
                    font,
                    color: Default::default(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                }
            })
            .collect();
        let Ok(lines) = window.text_system().shape_text(
            self.text.clone(),
            px(self.font_size),
            &runs,
            wrap_width.map(px),
            max_lines,
        ) else {
            return (1, 0.);
        };
        let count: usize = lines.iter().map(|line| line.wrap_boundaries.len() + 1).sum();
        let width =
            lines.iter().map(|line| f32::from(line.unwrapped_layout.width)).fold(0., f32::max);
        (max_lines.map_or(count, |max| count.min(max)).max(1), width)
    }
}
