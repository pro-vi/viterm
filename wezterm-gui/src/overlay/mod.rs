use crate::termwindow::TermWindow;
use mux::pane::{Pane, PaneId};
use mux::tab::{Tab, TabId};
use mux::termwiztermtab::{allocate, TermWizTerminal};
use std::pin::Pin;
use std::sync::Arc;
use wezterm_term::{TerminalConfiguration, TerminalSize};

pub mod confirm;
pub mod confirm_close_pane;
pub mod copy;
pub mod debug;
pub mod launcher;
pub mod prompt;
pub mod quickselect;
pub mod selector;

pub(crate) use confirm_close_pane::Close;
pub use copy::{CopyModeParams, CopyOverlay};
pub use debug::show_debug_overlay;
pub(crate) use launcher::launcher;
pub use launcher::{LauncherArgs, LauncherFlags};
pub use quickselect::QuickSelectOverlay;

/// A copy or quick-select overlay shares the underlying pane number. An
/// asynchronous reply must identify both its opening and the particular
/// request, even if a later request uses the same pattern and row range.
#[derive(Clone, Default)]
struct Search {
    owner: Arc<()>,
    request: Arc<()>,
}

impl Search {
    fn renew(&mut self) {
        self.request = Arc::new(());
    }

    fn same_overlay(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.owner, &other.owner)
    }

    fn accepts(&self, other: &Self) -> bool {
        self.same_overlay(other) && Arc::ptr_eq(&self.request, &other.request)
    }

    fn installed(term: &TermWindow, pane_id: PaneId) -> Option<Self> {
        let state = term.pane_state(pane_id);
        let pane = &state.overlay.as_ref()?.pane;
        if let Some(copy) = pane.downcast_ref::<CopyOverlay>() {
            return Some(copy.search());
        }
        pane.downcast_ref::<QuickSelectOverlay>()
            .map(QuickSelectOverlay::search)
    }

    fn notify(
        &self,
        window: &::window::Window,
        pane_id: PaneId,
        apply: impl FnOnce(&mut TermWindow) + Send + Sync + 'static,
    ) {
        use window::WindowOps;
        let origin = self.clone();
        window.notify(crate::termwindow::TermWindowNotif::Apply(Box::new(
            move |term| {
                if Self::installed(term, pane_id).is_some_and(|current| current.accepts(&origin)) {
                    apply(term)
                }
            },
        )));
    }

    fn close(&self, window: &::window::Window, pane_id: PaneId) {
        use window::WindowOps;
        let origin = self.clone();
        window.notify(crate::termwindow::TermWindowNotif::Apply(Box::new(
            move |term| {
                if Self::installed(term, pane_id)
                    .is_some_and(|current| current.same_overlay(&origin))
                {
                    term.cancel_overlay_for_pane(pane_id);
                }
            },
        )));
    }
}

// A search assigns match_id while visiting unique strings. A new chunk
// or another search may assign a different number to the same occurrence.
fn occurrence(
    results: &[mux::pane::SearchResult],
    target: &mux::pane::SearchResult,
) -> Option<usize> {
    results.iter().position(|item| {
        item.start_x == target.start_x
            && item.start_y == target.start_y
            && item.end_x == target.end_x
            && item.end_y == target.end_y
    })
}

#[cfg(test)]
mod search_tests {
    use super::*;
    use mux::pane::SearchResult;

    #[test]
    fn late_results_cannot_replace_a_new_search_on_the_same_pane() {
        let mut current = Search::default();
        let pending = current.clone();
        assert!(current.accepts(&pending));
        current.renew();
        assert!(current.same_overlay(&pending));
        assert!(!current.accepts(&pending));
        let reopened = Search::default();
        assert!(!reopened.accepts(&current));
        assert!(!reopened.same_overlay(&pending));
    }

    #[test]
    fn match_zero_follows_its_text_range_across_chunk_renumbering() {
        let item = SearchResult {
            start_y: 70,
            start_x: 7,
            end_y: 70,
            end_x: 10,
            match_id: 9,
        };
        let other = SearchResult {
            start_y: 84,
            end_y: 84,
            ..item
        };
        let same = SearchResult {
            match_id: 0,
            ..item
        };
        assert_eq!(occurrence(&[same, other], &item), Some(0));
        assert_eq!(occurrence(&[other, same], &item), Some(1));
        assert_eq!(occurrence(&[other], &item), None);
        assert_eq!(occurrence(&[], &item), None);
    }
}

pub(crate) fn allocate_for_tab(
    term_window: &TermWindow,
    tab: &Arc<Tab>,
) -> (TermWizTerminal, Arc<dyn Pane>) {
    let term_config: Arc<dyn TerminalConfiguration + Send + Sync> =
        Arc::new(config::TermConfig::with_config(term_window.config.clone()));
    allocate(tab.get_size(), term_config)
}

pub fn start_overlay<T, F>(
    term_window: &TermWindow,
    tab: &Arc<Tab>,
    func: F,
) -> (
    Arc<dyn Pane>,
    Pin<Box<dyn std::future::Future<Output = anyhow::Result<T>>>>,
)
where
    T: Send + 'static,
    F: Send + 'static + FnOnce(TabId, TermWizTerminal) -> anyhow::Result<T>,
{
    let tab_id = tab.tab_id();
    let (tw_term, tw_tab) = allocate_for_tab(term_window, tab);

    let window = term_window.window.clone().unwrap();

    let overlay_pane_id = tw_tab.pane_id();

    let future = promise::spawn::spawn_into_new_thread(move || {
        let res = func(tab_id, tw_term);
        TermWindow::schedule_cancel_overlay(window, tab_id, Some(overlay_pane_id));
        res
    });

    (tw_tab, Box::pin(future))
}

pub fn start_overlay_pane<T, F>(
    term_window: &TermWindow,
    pane: &Arc<dyn Pane>,
    func: F,
) -> (
    Arc<dyn Pane>,
    Pin<Box<dyn std::future::Future<Output = anyhow::Result<T>>>>,
)
where
    T: Send + 'static,
    F: Send + 'static + FnOnce(PaneId, TermWizTerminal) -> anyhow::Result<T>,
{
    let pane_id = pane.pane_id();
    let dims = pane.get_dimensions();
    let size = TerminalSize {
        cols: dims.cols,
        rows: dims.viewport_rows,
        pixel_width: term_window.render_metrics.cell_size.width as usize * dims.cols,
        pixel_height: term_window.render_metrics.cell_size.height as usize * dims.viewport_rows,
        dpi: dims.dpi,
    };
    let term_config: Arc<dyn TerminalConfiguration + Send + Sync> =
        Arc::new(config::TermConfig::with_config(term_window.config.clone()));
    let (tw_term, tw_tab) = allocate(size, term_config);

    let future = promise::spawn::spawn_into_new_thread(move || func(pane_id, tw_term));

    (tw_tab, Box::pin(future))
}
