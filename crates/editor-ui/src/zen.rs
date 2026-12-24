//! Pure, GUI-free layout math for Distraction-Free (Zen) mode.
//!
//! In Zen mode the chrome (tab bar, status bar, sidebar, minimap)
//! is hidden and the focused pane is centred in a column at most
//! [`ZEN_MAX_COL_LOGICAL`] logical points wide. `app.rs` asks this
//! module for the column geometry so the same offset is used when
//! drawing and when mapping mouse points back to buffer positions
//! (the `LineInfo.origin_x` values already include the offset, so
//! hit-testing needs no zen-specific code beyond drawing the pane
//! at the centred rect; see `App::pane_infos_at`).

/// Maximum width of the centred Zen text column, in logical points.
pub const ZEN_MAX_COL_LOGICAL: f32 = 760.0;

/// The Zen text column within a window `window_w` physical pixels
/// wide at `scale`: returns `(x, width)` in physical pixels. The
/// column is centred and capped at [`ZEN_MAX_COL_LOGICAL`]; a
/// window narrower than the cap uses the whole width (offset 0).
/// Degenerate inputs (non-positive width/scale) yield a zero-width
/// column at 0 rather than NaN geometry.
pub fn zen_column(window_w: f32, scale: f32) -> (f32, f32) {
    if window_w <= 0.0 || scale <= 0.0 || !window_w.is_finite() || !scale.is_finite() {
        return (0.0, window_w.max(0.0));
    }
    let cap = ZEN_MAX_COL_LOGICAL * scale;
    let width = window_w.min(cap);
    ((window_w - width) * 0.5, width)
}

/// Left offset of the Zen column (see [`zen_column`]).
pub fn zen_offset(window_w: f32, scale: f32) -> f32 {
    zen_column(window_w, scale).0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_window_centres_capped_column() {
        // 2000pt window at scale 1: 760 wide, (2000-760)/2 = 620 off.
        assert_eq!(zen_column(2000.0, 1.0), (620.0, 760.0));
        assert_eq!(zen_offset(2000.0, 1.0), 620.0);
    }

    #[test]
    fn narrow_window_uses_full_width() {
        assert_eq!(zen_column(500.0, 1.0), (0.0, 500.0));
        assert_eq!(
            zen_column(ZEN_MAX_COL_LOGICAL, 1.0),
            (0.0, ZEN_MAX_COL_LOGICAL)
        );
    }

    #[test]
    fn retina_scale_multiplies_cap_and_offset() {
        // 3000 physical px at scale 2 = 1500pt window: cap 1520px,
        // offset (3000-1520)/2 = 740px.
        assert_eq!(zen_column(3000.0, 2.0), (740.0, 1520.0));
    }

    #[test]
    fn degenerate_inputs_are_safe() {
        assert_eq!(zen_column(0.0, 1.0), (0.0, 0.0));
        assert_eq!(zen_column(800.0, 0.0), (0.0, 800.0));
        assert_eq!(zen_column(-5.0, 1.0), (0.0, 0.0));
    }
}
