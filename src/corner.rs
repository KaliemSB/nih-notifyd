//! The screen corner toasts are shown in.

/// The stack is anchored to this corner: new toasts appear at its horizontal edge,
/// and a toast can only be swiped away toward the two screen edges that meet there.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    #[default]
    BottomRight,
}

impl Corner {
    pub const NAMES: [&str; 4] = ["top-left", "top-right", "bottom-left", "bottom-right"];

    pub fn parse(name: &str) -> Option<Self> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "top-left" => Self::TopLeft,
            "top-right" => Self::TopRight,
            "bottom-left" => Self::BottomLeft,
            "bottom-right" => Self::BottomRight,
            _ => return None,
        })
    }

    pub fn is_left(self) -> bool {
        matches!(self, Self::TopLeft | Self::BottomLeft)
    }

    pub fn is_bottom(self) -> bool {
        matches!(self, Self::BottomLeft | Self::BottomRight)
    }
}

#[cfg(test)]
mod tests {
    use super::Corner;

    #[test]
    fn every_listed_name_parses_to_a_distinct_corner() {
        let corners: Vec<Corner> = Corner::NAMES.iter().map(|name| Corner::parse(name).unwrap()).collect();
        for (index, corner) in corners.iter().enumerate() {
            assert!(!corners[..index].contains(corner));
        }
        assert_eq!(Corner::parse(" Bottom-Left "), Some(Corner::BottomLeft));
        assert_eq!(Corner::parse("middle"), None);
        assert_eq!(Corner::default(), Corner::BottomRight);
    }
}
