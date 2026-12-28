//! D-pad input handling.
//!
//! The games read a controller's direction from its stick but not from its POV hat, which is how gamepads report the D-pad.
//! We fold the hat into the stick axes to make the D-pad work as movement input.

/// The position that a hat direction sets a stick axis to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AxisFold {
    /// The axis's minimum; i.e. left or up.
    Low,
    /// The axis's center.
    Center,
    /// The axis's maximum; i.e. right or down.
    High,
}

impl AxisFold {
    /// The value among an axis's `low`, `center`, and `high` for this position.
    #[must_use]
    pub fn select<T>(self, low: T, center: T, high: T) -> T {
        match self {
            Self::Low => low,
            Self::Center => center,
            Self::High => high,
        }
    }
}

/// A full turn in hundredths of a degree.
const FULL_TURN: u32 = 36000;

/// The `(x, y)` positions for the hat reading `pov`, in hundredths of a degree clockwise from up.
/// Returns `None` if the hat is centered, which drivers report as various values outside a full turn.
///
/// Only exact diagonals (e.g. `4500`) set both axes. Any other angle sets the nearest cardinal direction.
#[must_use]
pub fn fold_pov(pov: u32) -> Option<(AxisFold, AxisFold)> {
    if pov >= FULL_TURN {
        return None;
    }
    let up = pov <= 4500 || pov >= 31500;
    let right = (4500..=13500).contains(&pov);
    let down = (13500..=22500).contains(&pov);
    let left = (22500..=31500).contains(&pov);
    let axis = |low, high| {
        if low {
            AxisFold::Low
        } else if high {
            AxisFold::High
        } else {
            // This prevents stick drift from turning a cardinal direction into a diagonal.
            AxisFold::Center
        }
    };
    Some((axis(left, right), axis(up, down)))
}

#[cfg(test)]
mod tests {
    use super::{AxisFold, fold_pov};

    #[test]
    fn cardinals_and_diagonals() {
        for (pov, expected) in [
            (0, (AxisFold::Center, AxisFold::Low)),
            (4500, (AxisFold::High, AxisFold::Low)),
            (9000, (AxisFold::High, AxisFold::Center)),
            (13500, (AxisFold::High, AxisFold::High)),
            (18000, (AxisFold::Center, AxisFold::High)),
            (22500, (AxisFold::Low, AxisFold::High)),
            (27000, (AxisFold::Low, AxisFold::Center)),
            (31500, (AxisFold::Low, AxisFold::Low)),
        ] {
            assert_eq!(fold_pov(pov), Some(expected), "pov={pov}");
        }
    }

    #[test]
    fn near_diagonals() {
        assert_eq!(fold_pov(4499), Some((AxisFold::Center, AxisFold::Low)));
        assert_eq!(fold_pov(4501), Some((AxisFold::High, AxisFold::Center)));
        assert_eq!(fold_pov(35999), Some((AxisFold::Center, AxisFold::Low)));
    }

    #[test]
    fn centered_hat() {
        // DirectInput reports a centered hat as `0xffff_ffff` and winmm as `0xffff`.
        for pov in [0xffff_ffff, 0xffff, 36000, 99999] {
            assert_eq!(fold_pov(pov), None, "pov={pov:#x}");
        }
    }
}
