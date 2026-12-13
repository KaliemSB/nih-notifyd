//! Screen space reserved by bars and docks.
//!
//! A bar such as i3bar or polybar declares the strip of screen it occupies with
//! the `_NET_WM_STRUT_PARTIAL` property on its window. Reading those keeps toasts
//! from covering a bar without the user having to configure an offset. i3 does
//! not publish the ready-made `_NET_WORKAREA`, so the struts are read directly.

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, MapState, Window};
use x11rb::rust_connection::RustConnection;

/// Space to keep clear along each edge, in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Insets {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl Insets {
    pub fn uniform(value: f32) -> Self {
        Self { top: value, right: value, bottom: value, left: value }
    }

    /// Read one to four numbers the way CSS reads `margin`: all sides; vertical and
    /// horizontal; top, horizontal and bottom; or top, right, bottom and left.
    pub fn from_css(text: &str) -> Option<Self> {
        let values: Vec<f32> = text
            .split([' ', ','])
            .filter(|part| !part.is_empty())
            .map(|part| part.trim_end_matches("px").parse().ok().filter(|value: &f32| *value >= 0.))
            .collect::<Option<_>>()?;
        Some(match values[..] {
            [all] => Self::uniform(all),
            [vertical, horizontal] => {
                Self { top: vertical, right: horizontal, bottom: vertical, left: horizontal }
            }
            [top, horizontal, bottom] => Self { top, right: horizontal, bottom, left: horizontal },
            [top, right, bottom, left] => Self { top, right, bottom, left },
            _ => return None,
        })
    }
}

/// A rectangle in X screen coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub x: i64,
    pub y: i64,
    pub width: i64,
    pub height: i64,
}

/// One window's `_NET_WM_STRUT_PARTIAL`: how far it reaches in from each edge of the
/// whole X screen, and the span along that edge it covers.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Strut {
    pub left: i64,
    pub right: i64,
    pub top: i64,
    pub bottom: i64,
    pub left_span: (i64, i64),
    pub right_span: (i64, i64),
    pub top_span: (i64, i64),
    pub bottom_span: (i64, i64),
}

impl Strut {
    /// From the property's 12 values, or the 4 of the older `_NET_WM_STRUT`, whose
    /// struts span their whole edge.
    fn from_values(values: &[u32]) -> Option<Self> {
        let value = |index: usize| values.get(index).copied().map(i64::from);
        let span = |start: usize| match (value(start), value(start + 1)) {
            (Some(from), Some(to)) => (from, to),
            _ => (0, i64::MAX),
        };
        Some(Self {
            left: value(0)?,
            right: value(1)?,
            top: value(2)?,
            bottom: value(3)?,
            left_span: span(4),
            right_span: span(6),
            top_span: span(8),
            bottom_span: span(10),
        })
    }
}

/// How much of each edge of `area` is reserved by `struts`. `screen` is the size of the
/// whole X screen, which struts are measured from.
pub fn reserved(struts: &[Strut], screen: (i64, i64), area: Area) -> Insets {
    let overlaps = |span: (i64, i64), from: i64, length: i64| span.0 < from + length && span.1 >= from;
    let mut insets = Insets::default();
    for strut in struts {
        let reserve = |inset: &mut f32, depth: i64, applies: bool| {
            if applies && depth > 0 {
                *inset = inset.max(depth as f32);
            }
        };
        let across_x = |span| overlaps(span, area.x, area.width);
        let across_y = |span| overlaps(span, area.y, area.height);
        reserve(&mut insets.top, strut.top - area.y, strut.top > 0 && across_x(strut.top_span));
        reserve(&mut insets.left, strut.left - area.x, strut.left > 0 && across_y(strut.left_span));
        reserve(
            &mut insets.bottom,
            area.y + area.height - (screen.1 - strut.bottom),
            strut.bottom > 0 && across_x(strut.bottom_span),
        );
        reserve(
            &mut insets.right,
            area.x + area.width - (screen.0 - strut.right),
            strut.right > 0 && across_y(strut.right_span),
        );
    }
    insets
}

/// Space reserved along the edges of the X screen by the bars currently shown, in device
/// pixels. Empty when nothing reserves space or the X server cannot be asked.
pub fn reserved_on_screen() -> Insets {
    let read = || -> Result<Insets, Box<dyn std::error::Error>> {
        let (connection, screen_index) = x11rb::connect(None)?;
        let screen = &connection.setup().roots[screen_index];
        let size = (i64::from(screen.width_in_pixels), i64::from(screen.height_in_pixels));
        let partial = connection.intern_atom(false, b"_NET_WM_STRUT_PARTIAL")?.reply()?.atom;
        let simple = connection.intern_atom(false, b"_NET_WM_STRUT")?.reply()?.atom;

        let mut struts = Vec::new();
        // Window managers reparent docks, so they can be anywhere below the root.
        let mut pending = vec![screen.root];
        while let Some(window) = pending.pop() {
            if let Some(strut) = strut_of(&connection, window, partial, simple) {
                struts.push(strut);
            }
            if let Ok(tree) = connection.query_tree(window)?.reply() {
                pending.extend(tree.children);
            }
        }
        let whole_screen = Area { x: 0, y: 0, width: size.0, height: size.1 };
        Ok(reserved(&struts, size, whole_screen))
    };
    read().unwrap_or_default()
}

/// The strut a window declares, if it is shown.
fn strut_of(connection: &RustConnection, window: Window, partial: u32, simple: u32) -> Option<Strut> {
    let values = [(partial, 12), (simple, 4)].into_iter().find_map(|(property, length)| {
        let reply = connection
            .get_property(false, window, property, AtomEnum::CARDINAL, 0, length)
            .ok()?
            .reply()
            .ok()?;
        let values: Vec<u32> = reply.value32()?.collect();
        (!values.is_empty()).then_some(values)
    })?;
    // A hidden bar keeps its property but takes no room.
    let attributes = connection.get_window_attributes(window).ok()?.reply().ok()?;
    (attributes.map_state == MapState::VIEWABLE).then(|| Strut::from_values(&values))?
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: (i64, i64) = (1920, 1080);
    const WHOLE: Area = Area { x: 0, y: 0, width: 1920, height: 1080 };

    fn partial(values: [u32; 12]) -> Strut {
        Strut::from_values(&values).unwrap()
    }

    #[test]
    fn margins_are_read_like_css() {
        let insets = |top, right, bottom, left| Some(Insets { top, right, bottom, left });
        assert_eq!(Insets::from_css("16"), insets(16., 16., 16., 16.));
        assert_eq!(Insets::from_css("16 24"), insets(16., 24., 16., 24.));
        assert_eq!(Insets::from_css("8 24 40"), insets(8., 24., 40., 24.));
        assert_eq!(Insets::from_css(" 8px, 12px 40px  4px "), insets(8., 12., 40., 4.));
        assert_eq!(Insets::from_css("0"), insets(0., 0., 0., 0.));
        for invalid in ["", "wide", "1 2 3 4 5", "-4", "8 auto"] {
            assert_eq!(Insets::from_css(invalid), None, "{invalid:?}");
        }
    }

    #[test]
    fn a_bar_reserves_its_edge() {
        let bottom_bar = partial([0, 0, 0, 24, 0, 0, 0, 0, 0, 0, 0, 1919]);
        let top_bar = partial([0, 0, 30, 0, 0, 0, 0, 0, 0, 1919, 0, 0]);
        assert_eq!(reserved(&[bottom_bar], SCREEN, WHOLE), Insets { bottom: 24., ..Default::default() });
        assert_eq!(
            reserved(&[bottom_bar, top_bar], SCREEN, WHOLE),
            Insets { top: 30., bottom: 24., ..Default::default() }
        );
    }

    #[test]
    fn the_deepest_strut_on_an_edge_wins() {
        let thin = partial([0, 0, 0, 20, 0, 0, 0, 0, 0, 0, 0, 1919]);
        let thick = partial([0, 0, 0, 48, 0, 0, 0, 0, 0, 0, 0, 1919]);
        assert_eq!(reserved(&[thick, thin], SCREEN, WHOLE).bottom, 48.);
    }

    #[test]
    fn a_strut_only_counts_where_it_spans() {
        // Two 1920x1080 monitors side by side; the bar is on the left one only.
        let screen = (3840, 1080);
        let bar = partial([0, 0, 0, 24, 0, 0, 0, 0, 0, 0, 0, 1919]);
        let left = Area { x: 0, y: 0, width: 1920, height: 1080 };
        let right = Area { x: 1920, y: 0, width: 1920, height: 1080 };
        assert_eq!(reserved(&[bar], screen, left).bottom, 24.);
        assert_eq!(reserved(&[bar], screen, right), Insets::default());
    }

    #[test]
    fn struts_are_measured_from_the_edges_of_the_whole_screen() {
        // A monitor that ends 200px above the bottom of the X screen: a 224px strut
        // from the screen's bottom edge covers only 24px of it.
        let screen = (1920, 1280);
        let monitor = Area { x: 0, y: 0, width: 1920, height: 1080 };
        let bar = partial([0, 0, 0, 224, 0, 0, 0, 0, 0, 0, 0, 1919]);
        assert_eq!(reserved(&[bar], screen, monitor).bottom, 24.);
        // And one that does not reach the monitor reserves nothing on it.
        let low_bar = partial([0, 0, 0, 100, 0, 0, 0, 0, 0, 0, 0, 1919]);
        assert_eq!(reserved(&[low_bar], screen, monitor), Insets::default());
    }

    #[test]
    fn the_older_four_value_strut_spans_its_whole_edge() {
        let strut = Strut::from_values(&[0, 60, 0, 0]).unwrap();
        assert_eq!(reserved(&[strut], SCREEN, WHOLE), Insets { right: 60., ..Default::default() });
        assert_eq!(Strut::from_values(&[0, 60]), None);
    }
}
