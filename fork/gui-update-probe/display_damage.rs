// Exercise the real window delegate on AppKit's main thread.
// Build as an example of the window crate and run in the isolated guest.
use cocoa::base::nil;
use config::Dimension;
use objc::{msg_send, runtime::Object, sel, sel_impl};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::RefCell;
use std::rc::Rc;
use wezterm_font::FontConfiguration;
use window::{Connection, ConnectionOps, RequestedWindowGeometry, Window, WindowEvent};

fn main() -> anyhow::Result<()> {
    anyhow::ensure!(
        std::env::var("CHECKS_VM").as_deref() == Ok("1"),
        "checks VM only"
    );
    let _conn = Connection::init()?;
    let log = Rc::new(RefCell::new(Vec::new()));
    let events = Rc::clone(&log);
    let fonts = Rc::new(FontConfiguration::new(
        None,
        window::default_dpi() as usize,
    )?);
    let window = async_io::block_on(Window::new_window(
        "repaint",
        "Repaint",
        RequestedWindowGeometry {
            width: Dimension::Pixels(640.),
            height: Dimension::Pixels(400.),
            ..Default::default()
        },
        None,
        fonts,
        move |event, _| match event {
            WindowEvent::Resized {
                dimensions,
                window_state,
                ..
            } => {
                events.borrow_mut().push(Some((dimensions, window_state)));
            }
            WindowEvent::NeedRepaint => events.borrow_mut().push(None),
            _ => (),
        },
    ))?;

    // The initial synthetic resize may differ from AppKit's description.
    // Compare two native callbacks with no size or screen change between them.
    let handle = window.window_handle().unwrap();
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        unreachable!()
    };
    let view = handle.ns_view.as_ptr() as *mut Object;
    unsafe {
        log.borrow_mut().clear();
        let (): () = msg_send![view, windowDidResize: nil];
        let initial = log.borrow_mut().pop().flatten().expect("native resize");
        let (): () = msg_send![view, windowDidChangeScreen: nil];
        let (): () = msg_send![view, displayLayer: nil];
        let events = log.borrow();
        assert_eq!(events.first(), Some(&Some(initial)));
        println!(
            "same dimensions, repaint count {}",
            events.iter().filter(|e| e.is_none()).count()
        );
        assert_eq!(
            events.as_slice(),
            [Some(initial), None],
            "pending redraw lost"
        );
    }
    Ok(())
}
