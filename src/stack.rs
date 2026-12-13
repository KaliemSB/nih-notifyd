//! Toast stack geometry, ported from the shadcn/ui (Base UI) toast.
//!
//! Collapsed, only the newest toast shows its content; older ones sit behind it,
//! each 10% smaller and peeking out by `PEEK`. Expanded (on hover), every toast
//! gets its own height and they are laid out in a column separated by `GAP`.
//!
//! The web component is anchored to the bottom of the viewport and peeks upward.
//! This one is anchored to the top and peeks downward, so the window only ever
//! grows and shrinks at its bottom edge.

pub const WIDTH: f32 = 384.;
pub const GAP: f32 = 12.;
pub const PEEK: f32 = 12.;
/// Toasts past this index are kept but hidden.
pub const LIMIT: usize = 3;

/// Position of one toast relative to the top-left of the stack.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geo {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub opacity: f32,
    pub content_opacity: f32,
}

impl Geo {
    pub fn lerp(self, to: Geo, t: f32) -> Geo {
        let mix = |a: f32, b: f32| a + (b - a) * t;
        Geo {
            x: mix(self.x, to.x),
            y: mix(self.y, to.y),
            w: mix(self.w, to.w),
            h: mix(self.h, to.h),
            opacity: mix(self.opacity, to.opacity),
            content_opacity: mix(self.content_opacity, to.content_opacity),
        }
    }

    pub fn bottom(self) -> f32 {
        self.y + self.h
    }
}

/// Lay out toasts given their natural heights, newest first.
pub fn layout(heights: &[f32], expanded: bool) -> Vec<Geo> {
    let front = heights.first().copied().unwrap_or(0.);
    let mut offset = 0.;
    heights
        .iter()
        .enumerate()
        .map(|(index, &height)| {
            let opacity = if index < LIMIT { 1. } else { 0. };
            if expanded {
                let y = offset;
                if index < LIMIT {
                    offset += height + GAP;
                }
                Geo { x: 0., y, w: WIDTH, h: height, opacity, content_opacity: 1. }
            } else {
                let scale = (1. - 0.1 * index as f32).max(0.);
                let (w, h) = (WIDTH * scale, front * scale);
                Geo {
                    x: (WIDTH - w) / 2.,
                    y: front + index as f32 * PEEK - h,
                    w,
                    h,
                    opacity,
                    content_opacity: if index == 0 { 1. } else { 0. },
                }
            }
        })
        .collect()
}

/// `cubic-bezier(0.22, 1, 0.36, 1)` in the web component is an ease-out-quint.
pub fn ease(t: f32) -> f32 {
    1. - (1. - t.clamp(0., 1.)).powi(5)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapsed_stack_peeks_below_front_toast() {
        let geos = layout(&[80., 120., 60.], false);
        assert_eq!(geos[0], Geo { x: 0., y: 0., w: WIDTH, h: 80., opacity: 1., content_opacity: 1. });
        // Every older toast takes the front toast's height, scaled, and peeks out below it.
        assert!((geos[1].bottom() - (80. + PEEK)).abs() < 1e-3);
        assert!((geos[2].bottom() - (80. + 2. * PEEK)).abs() < 1e-3);
        assert!((geos[1].w - WIDTH * 0.9).abs() < 1e-3);
        assert!((geos[1].x - WIDTH * 0.05).abs() < 1e-3);
        assert_eq!(geos[1].content_opacity, 0.);
    }

    #[test]
    fn expanded_stack_is_a_column_of_natural_heights() {
        let geos = layout(&[80., 120., 60.], true);
        assert_eq!(geos[1].y, 80. + GAP);
        assert_eq!(geos[2].y, 80. + GAP + 120. + GAP);
        assert!(geos.iter().all(|g| g.w == WIDTH && g.content_opacity == 1.));
        assert_eq!(geos[1].h, 120.);
    }

    #[test]
    fn toasts_past_the_limit_are_hidden_and_take_no_room() {
        let geos = layout(&[50.; 5], true);
        assert_eq!(geos[2].opacity, 1.);
        assert_eq!(geos[3].opacity, 0.);
        assert_eq!(geos[3].y, geos[4].y);
    }
}
