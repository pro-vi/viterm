//! A drawable can be prepared off the main thread. Only the original view may
//! present it and the owner must still be alive when the set is submitted.
use super::Image;
use anyhow::{bail, ensure, Context};
use std::{ffi::c_void, ptr::NonNull};
use window::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use window::Window;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub(super) struct Properties {
    window: usize,
    responder: usize,
    display: usize,
    number: usize,
    x: f64,
    y: f64,
    scale: f64,
    key: bool,
    pub visible: bool,
    miniaturized: bool,
}

extern "C" {
    fn gui_view_properties(view: *mut c_void, out: *mut Properties) -> bool;
    fn gui_layer_matches(view: *mut c_void, layer: *mut c_void) -> bool;
    fn gui_use_embedded_renderer(view: *mut c_void);
    fn gui_prepare_layer(view: *mut c_void) -> *mut c_void;
    fn gui_prepare_image(
        layer: *mut c_void,
        surface: *mut c_void,
        gpu_nanos: *mut u64,
    ) -> *mut c_void;
    fn gui_present_images(
        views: *const *mut c_void,
        frames: *const *mut c_void,
        count: usize,
        generation: u64,
        complete: extern "C" fn(u64),
    ) -> bool;
    fn gui_drop_ref(reference: *mut c_void);
}

fn view_pointer(window: &Window) -> anyhow::Result<*mut c_void> {
    match window.window_handle()?.as_raw() {
        RawWindowHandle::AppKit(h) => Ok(h.ns_view.as_ptr()),
        _ => bail!("missing AppKit view"),
    }
}

pub(super) fn properties(window: &Window) -> anyhow::Result<Properties> {
    let mut value = Properties::default();
    ensure!(
        unsafe { gui_view_properties(view_pointer(window)?, &mut value) },
        "view unavailable"
    );
    Ok(value)
}

pub(super) fn use_embedded_renderer(window: &Window) {
    if let Ok(view) = view_pointer(window) {
        unsafe {
            gui_use_embedded_renderer(view);
        }
    }
}

pub(super) struct Layer(NonNull<c_void>);
// Retained Metal queue and CAMetalLayer, accessed through their thread-safe
// drawable APIs only. NSView and transaction access stay on the main loop.
unsafe impl Send for Layer {}
unsafe impl Sync for Layer {}
impl Layer {
    pub fn new(window: &Window) -> anyhow::Result<Self> {
        let ptr = unsafe { gui_prepare_layer(view_pointer(window)?) };
        Ok(Self(
            NonNull::new(ptr).context("Metal layer not configured")?,
        ))
    }
    pub fn matches(&self, window: &Window) -> bool {
        view_pointer(window).is_ok_and(|v| unsafe { gui_layer_matches(v, self.0.as_ptr()) })
    }
    pub fn stage(&self, image: &Image, gpu_nanos: &mut u64) -> anyhow::Result<Drawable> {
        let raw = unsafe { gui_prepare_image(self.0.as_ptr(), image.raw(), gpu_nanos) };
        Ok(Drawable(
            NonNull::new(raw).context("drawable unavailable or resized")?,
        ))
    }
}
impl Drop for Layer {
    fn drop(&mut self) {
        unsafe { gui_drop_ref(self.0.as_ptr()) }
    }
}

pub(super) struct Drawable(NonNull<c_void>);
// The private reference is handed back to the owner exactly once.
unsafe impl Send for Drawable {}
impl Drop for Drawable {
    fn drop(&mut self) {
        unsafe { gui_drop_ref(self.0.as_ptr()) }
    }
}

extern "C" fn completed(generation: u64) {
    promise::spawn::spawn_into_main_thread(async move {
        super::operate(|host| host.presented(generation));
    })
    .detach();
}

pub(super) fn present<'a>(
    generation: u64,
    images: impl Iterator<Item = (&'a Window, Option<&'a Drawable>)>,
) -> anyhow::Result<()> {
    let mut views = Vec::new();
    let mut frames = Vec::new();
    for (win, draw) in images {
        views.push(view_pointer(win)?);
        frames.push(draw.map_or(std::ptr::null_mut(), |d| d.0.as_ptr()));
    }
    ensure!(
        unsafe {
            gui_present_images(
                views.as_ptr(),
                frames.as_ptr(),
                views.len(),
                generation,
                completed,
            )
        },
        "window changed before presentation"
    );
    Ok(())
}
