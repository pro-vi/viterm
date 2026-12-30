use ::window::WindowState;
use wezterm_term::TerminalSize;

/// What has to change when a tab that already has a size is added to a window.
#[derive(Debug, PartialEq, Eq)]
pub enum AddedTabFit {
    Nothing,
    ResizeTab,
    /// Give all the tabs of the window its size. The tabs of a remote window
    /// are added together, and only the first of them is reported.
    ResizeAllTabs,
    /// Resize the window, and with it all of its tabs.
    ResizeWindow(TerminalSize),
}

/// If we attached to a remote domain and loaded in a tab async, we need to
/// fixup its size, either by resizing it or resizing ourselves.
/// The strategy here is to adjust both by taking the maximal size in both
/// horizontal and vertical dimensions and applying that. In practice that
/// means that a new local client will resize larger to adjust to the size of
/// an existing client.
/// A full screen or maximized window cannot do that, so there the tabs take
/// the size of the window.
pub fn fit_added_tab(window: TerminalSize, tab: TerminalSize, state: WindowState) -> AddedTabFit {
    if !state.can_resize() {
        return AddedTabFit::ResizeAllTabs;
    }

    let rows = window.rows.max(tab.rows);
    let cols = window.cols.max(tab.cols);
    if rows != window.rows || cols != window.cols {
        AddedTabFit::ResizeWindow(TerminalSize {
            rows,
            cols,
            ..window
        })
    } else if tab.dpi == 0 {
        AddedTabFit::ResizeTab
    } else {
        AddedTabFit::Nothing
    }
}

#[cfg(test)]
mod test {
    use super::*;

    fn size(rows: usize, cols: usize) -> TerminalSize {
        TerminalSize {
            rows,
            cols,
            pixel_width: cols * 10,
            pixel_height: rows * 20,
            dpi: 144,
        }
    }

    #[test]
    fn a_window_grows_to_the_larger_of_both_sizes() {
        let window = size(24, 80);
        for (tab, rows, cols) in [
            (size(45, 156), 45, 156),
            (size(45, 60), 45, 80),
            (size(10, 156), 24, 156),
        ] {
            assert_eq!(
                fit_added_tab(window, tab, WindowState::default()),
                AddedTabFit::ResizeWindow(TerminalSize {
                    rows,
                    cols,
                    ..window
                })
            );
        }
    }

    #[test]
    fn a_smaller_tab_changes_a_resizable_window_only_to_learn_its_dpi() {
        let window = size(24, 80);
        let mut tab = size(10, 60);
        assert_eq!(
            fit_added_tab(window, tab, WindowState::default()),
            AddedTabFit::Nothing
        );
        tab.dpi = 0;
        assert_eq!(
            fit_added_tab(window, tab, WindowState::default()),
            AddedTabFit::ResizeTab
        );
    }

    #[test]
    fn a_window_that_cannot_resize_keeps_its_size() {
        let window = size(41, 151);
        for state in [WindowState::FULL_SCREEN, WindowState::MAXIMIZED] {
            for tab in [size(45, 156), size(45, 60), size(10, 156), window] {
                assert_eq!(
                    fit_added_tab(window, tab, state),
                    AddedTabFit::ResizeAllTabs,
                    "{state:?} {tab:?}"
                );
            }
        }
    }
}
