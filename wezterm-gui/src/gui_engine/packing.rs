//! Final row assignment for the renderer. Work in measured pixels, including
//! each row's individual status area. The host still chooses the number of rows.
use std::ops::Range;

pub(super) fn place(widths: &[f32], capacities: &[f32], rows: usize) -> Vec<Range<usize>> {
    crate::termwindow::render::fancy_tab_bar::place_tabs(widths, capacities, rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_placement_preserves_order_and_handles_different_row_limits() {
        assert_eq!(
            place(&[43., 24., 18., 20., 40.], &[70., 40., 39.], 3),
            vec![0..2, 2..4, 4..5]
        );
        assert_eq!(place(&[71., 30., 29.], &[70., 10.], 2), vec![0..1, 1..3]);
        assert_eq!(place(&[], &[80., 20.], 2), vec![0..0, 0..0]);
        assert_eq!(place(&[7.5, 2.5, 1.], &[10., 10.], 2), vec![0..2, 2..3]);
    }
}
