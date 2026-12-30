//! Private, local protocol between the AppKit process and its renderer.
//! A port carries an image right. Only the inherited stream carries scene data.
use anyhow::{ensure, Context};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::convert::TryFrom;
use std::ffi::{c_char, c_void, CStr, CString};
use std::io::{Read, Write};
use std::ptr::NonNull;

pub fn host_fingerprint() -> &'static str {
    static FINGERPRINT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    FINGERPRINT.get_or_init(|| {
        let digest = Sha256::new()
            .chain_update(env!("WINDOW_HOST_FINGERPRINT").as_bytes())
            .chain_update(window::EGL_BINDING_SOURCE)
            .finalize();
        format!("{digest:x}")
    })
}
pub const ENGINE_FINGERPRINT: &str = env!("GUI_ENGINE_FINGERPRINT");

/// Hash the launch location, never the path to the process after its
/// enclosing bundle has been moved into a backup directory.
pub fn installation(path: &std::path::Path) -> String {
    format!("{:x}", Sha256::digest(path.as_os_str().as_encoded_bytes()))
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub build: String,
    pub installation: String,
    pub host_fingerprint: String,
    pub engine_fingerprint: String,
}

impl Identity {
    pub fn running() -> anyhow::Result<Self> {
        let build = wezterm_version::wezterm_version();
        ensure!(!build.is_empty(), "missing build identity");
        Ok(Self {
            build: build.to_owned(),
            installation: installation(&std::env::current_exe()?.canonicalize()?),
            host_fingerprint: host_fingerprint().to_owned(),
            engine_fingerprint: ENGINE_FINGERPRINT.to_owned(),
        })
    }

    pub fn ticket(&self) -> [u8; 32] {
        Sha256::new()
            .chain_update(self.build.as_bytes())
            .chain_update([0])
            .chain_update(self.engine_fingerprint.as_bytes())
            .finalize()
            .into()
    }

    pub fn accepts(&self, path: &std::path::Path, expected: Option<[u8; 32]>) -> bool {
        self.host_fingerprint == host_fingerprint()
            && self.installation == installation(path)
            && !self.build.is_empty()
            && self.build.len() <= 128
            && self
                .build
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-+._".contains(&b))
            && self.engine_fingerprint.len() == 64
            && self
                .engine_fingerprint
                .bytes()
                .all(|b| b.is_ascii_hexdigit())
            && expected.is_none_or(|id| id == self.ticket())
    }
}

extern "C" {
    fn gui_listen(name: *mut c_char, capacity: usize) -> u32;
    fn gui_stop_listening(port: u32);
    fn gui_connect(name: *const c_char) -> u32;
    fn gui_disconnect(port: u32);
    fn gui_send_image(port: u32, image: *mut c_void, serial: u64) -> bool;
    fn gui_receive_image(port: u32, pid: i32, serial: u64, width: u32, height: u32) -> *mut c_void;
    fn gui_verify_worker(pid: i32) -> bool;
    fn gui_image_difference(a: *mut c_void, b: *mut c_void) -> usize;
    fn gui_new_image(width: u32, height: u32) -> *mut c_void;
    fn gui_release_image(image: *mut c_void);
    fn gui_sample_image(image: *mut c_void, bytes: *mut u8) -> bool;
}

#[derive(Copy, Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Extent {
    pub width: u32,
    pub height: u32,
}

impl Extent {
    pub fn check(self, limit: u32) -> anyhow::Result<Self> {
        ensure!(
            self.width > 0 && self.height > 0 && self.width <= limit && self.height <= limit,
            "unsupported image extent"
        );
        self.width
            .checked_mul(self.height)
            .and_then(|n| n.checked_mul(4))
            .context("invalid image byte count")?;
        Ok(self)
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FrameTicket {
    pub generation: u64,
    pub view: u64,
    pub serial: u64,
    pub extent: Extent,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Request {
    Open {
        mailbox: String,
    },
    Render {
        ticket: FrameTicket,
        surface: Option<usize>,
    },
    Release {
        view: u64,
    },
    Swatch {
        ticket: FrameTicket,
        rgb: [u8; 3],
    },
    Shutdown,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Reply {
    Hello {
        identity: Identity,
        texture_limit: u32,
        bgra_srgb: bool,
    },
    Ready,
    Frame {
        ticket: FrameTicket,
        reused: bool,
    },
    Released {
        view: u64,
    },
    Image(FrameTicket),
    Closed,
}

// Keep the JSON header bounded. Image and glyph data travel separately.
const CONTROL_BYTES: usize = 4096;

pub fn send(w: &mut impl Write, value: &impl Serialize) -> anyhow::Result<()> {
    let data = serde_json::to_vec(value)?;
    ensure!(data.len() <= CONTROL_BYTES, "oversized control message");
    w.write_all(&(data.len() as u32).to_be_bytes())?;
    w.write_all(&data)?;
    w.flush()?;
    Ok(())
}

pub fn receive<T: DeserializeOwned>(r: &mut impl Read) -> anyhow::Result<T> {
    let mut size = [0; 4];
    r.read_exact(&mut size)?;
    let n = u32::from_be_bytes(size) as usize;
    ensure!(n > 0 && n <= CONTROL_BYTES, "invalid control message size");
    let mut bytes = [0; CONTROL_BYTES];
    r.read_exact(&mut bytes[..n])?;
    serde_json::from_slice(&bytes[..n]).map_err(|_| anyhow::anyhow!("invalid control message"))
}

// A message and its decoded image payload each fit in one portable wgpu
// buffer. Bound writes as they happen and decode from the exact slice.
// CBOR reads string and byte-string contents in chunks without committing
// memory to a declared length before seeing the corresponding bytes.
pub(crate) const BODY_BYTES: usize = 256 * 1024 * 1024;
struct Packet<const LIMIT: usize>(Vec<u8>);

impl<const LIMIT: usize> Write for Packet<LIMIT> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > LIMIT - self.0.len() {
            return Err(std::io::Error::other("scene exceeds transfer budget"));
        }
        self.0
            .try_reserve(bytes.len())
            .map_err(|_| std::io::Error::other("scene allocation failed"))?;
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub fn write_body(w: &mut impl Write, item: &impl Serialize) -> anyhow::Result<()> {
    let mut body = Packet::<BODY_BYTES>(Vec::new());
    ciborium::into_writer(item, &mut body)
        .map_err(|_| anyhow::anyhow!("cannot encode renderer record"))?;
    w.write_all(&(body.0.len() as u32).to_be_bytes())?;
    w.write_all(&body.0)?;
    w.flush()?;
    Ok(())
}

pub fn read_body<T: DeserializeOwned>(r: &mut impl Read) -> anyhow::Result<T> {
    let mut bytes = [0; 4];
    r.read_exact(&mut bytes)?;
    let n = u32::from_be_bytes(bytes) as usize;
    ensure!(n > 0 && n <= BODY_BYTES, "invalid scene size");
    let mut data = Vec::new();
    data.try_reserve_exact(n)
        .context("scene allocation failed")?;
    data.resize(n, 0);
    r.read_exact(&mut data)?;
    let mut raw = &data[..];
    let value =
        ciborium::from_reader(&mut raw).map_err(|_| anyhow::anyhow!("invalid scene record"))?;
    ensure!(raw.is_empty(), "trailing scene data");
    Ok(value)
}

// One displayed image and one being prepared per live view. Holding
// both never grants the renderer permission to overwrite either.
pub const SURFACE_COUNT: usize = 2;

pub struct Image(NonNull<c_void>, std::sync::Arc<()>);

static RETAINED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

// IOSurface retains its backing store independently of the worker's port.
// Transfer ownership, never map writable memory from a second thread.
unsafe impl Send for Image {}

impl Image {
    fn from_retained(raw: NonNull<c_void>) -> Self {
        RETAINED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self(raw, std::sync::Arc::new(()))
    }

    pub fn retained() -> usize {
        RETAINED.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn allocate(extent: Extent, limit: u32) -> anyhow::Result<Self> {
        let e = extent.check(limit)?;
        Ok(Self::from_retained(
            NonNull::new(unsafe { gui_new_image(e.width, e.height) })
                .context("could not allocate IOSurface")?,
        ))
    }

    pub fn lease(&self) -> std::sync::Weak<()> {
        std::sync::Arc::downgrade(&self.1)
    }

    pub fn raw(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    pub fn different_pixels(&self, other: &Self) -> anyhow::Result<usize> {
        let count = unsafe { gui_image_difference(self.raw(), other.raw()) };
        ensure!(count != usize::MAX, "cannot compare surfaces");
        Ok(count)
    }
    pub fn sample(&self) -> anyhow::Result<[u8; 4]> {
        let mut pixel = [0; 4];
        ensure!(
            unsafe { gui_sample_image(self.raw(), pixel.as_mut_ptr()) },
            "image not readable"
        );
        Ok(pixel)
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        unsafe { gui_release_image(self.raw()) }
        RETAINED.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

pub struct Inbox {
    port: u32,
    child: i32,
    name: String,
}

impl Inbox {
    pub fn new(pid: u32) -> anyhow::Result<Self> {
        let child = i32::try_from(pid)?;
        ensure!(
            child > 0 && unsafe { gui_verify_worker(child) },
            "unexpected renderer signature"
        );
        let mut label = [0; 128];
        let port = unsafe { gui_listen(label.as_mut_ptr(), label.len()) };
        ensure!(port != 0, "failed to open surface inbox");
        let name = unsafe { CStr::from_ptr(label.as_ptr()) }
            .to_string_lossy()
            .to_string();
        Ok(Self { port, child, name })
    }

    pub fn open_request(&self) -> Request {
        Request::Open {
            mailbox: self.name.clone(),
        }
    }

    pub fn take(&self, ticket: FrameTicket) -> anyhow::Result<Image> {
        let e = ticket.extent;
        let ptr =
            unsafe { gui_receive_image(self.port, self.child, ticket.serial, e.width, e.height) };
        Ok(Image::from_retained(
            NonNull::new(ptr).context("missing or mismatched render surface")?,
        ))
    }
}

impl Drop for Inbox {
    fn drop(&mut self) {
        unsafe { gui_stop_listening(self.port) }
    }
}

pub struct Outbox(u32);

impl Outbox {
    pub fn connect(name: String) -> anyhow::Result<Self> {
        ensure!(
            name.starts_with("org.wezfurlong.gui.") && name.len() < 128,
            "invalid rendezvous"
        );
        let port = unsafe { gui_connect(CString::new(name)?.as_ptr()) };
        ensure!(port != 0, "surface inbox unavailable");
        Ok(Self(port))
    }
    pub fn submit(&self, image: &Image, serial: u64) -> anyhow::Result<()> {
        ensure!(
            unsafe { gui_send_image(self.0, image.raw(), serial) },
            "cannot send render surface"
        );
        Ok(())
    }
}

impl Drop for Outbox {
    fn drop(&mut self) {
        unsafe { gui_disconnect(self.0) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_renderer_must_match_the_host_installation_and_requested_image() {
        let path = std::env::current_exe().unwrap().canonicalize().unwrap();
        let mut image = Identity::running().unwrap();
        assert!(image.accepts(&path, Some(image.ticket())));
        assert!(!image.accepts(&path.with_extension("other"), None));
        let old = image.ticket();
        image.build = "replacement".into();
        image.engine_fingerprint = "aa".repeat(32);
        assert!(image.accepts(&path, Some(image.ticket())));
        assert!(!image.accepts(&path, Some(old)));
        image.host_fingerprint = "bb".repeat(32);
        assert!(!image.accepts(&path, Some(image.ticket())));
    }

    #[test]
    fn payload_limit_applies_before_extending_the_buffer() {
        let mut body = Packet::<4>(Vec::new());
        body.write_all(&[1, 2, 3, 4]).unwrap();
        assert!(body.write_all(&[5]).is_err());
        assert_eq!(body.0, [1, 2, 3, 4]);
    }

    #[test]
    fn scene_records_cannot_read_past_their_declared_body() {
        let mut both = Vec::new();
        write_body(&mut both, &"one").unwrap();
        write_body(&mut both, &"two").unwrap();
        let mut pair = both.as_slice();
        assert_eq!(read_body::<String>(&mut pair).unwrap(), "one");
        assert_eq!(read_body::<String>(&mut pair).unwrap(), "two");
        assert!(pair.is_empty());
        // A complete first value with extra bytes and a short text payload
        // with an unfulfilled length must both fail inside the same bound.
        for body in [&[0x61, b'a', 0][..], &[0x7a, 0x7f, 0xff, 0xff, 0xff][..]] {
            let mut data = (body.len() as u32).to_be_bytes().to_vec();
            data.extend_from_slice(body);
            assert!(read_body::<String>(&mut data.as_slice()).is_err());
        }
    }

    #[test]
    fn control_record_is_bounded_strict_and_complete() {
        let mut msg = Vec::new();
        send(&mut msg, &Request::Shutdown).unwrap();
        assert!(matches!(
            receive::<Request>(&mut &msg[..]).unwrap(),
            Request::Shutdown
        ));
        for end in 0..msg.len() {
            assert!(receive::<Request>(&mut &msg[..end]).is_err());
        }
        for bad in [
            r#""Different""#,
            r#"{"Open":{"mailbox":"a","origin":"x"}}"#,
            r#""Shutdown"true"#,
        ] {
            let mut data = (bad.len() as u32).to_be_bytes().to_vec();
            data.extend_from_slice(bad.as_bytes());
            assert!(receive::<Request>(&mut &data[..]).is_err());
        }
        assert!(receive::<Request>(&mut &u32::MAX.to_be_bytes()[..]).is_err());
    }

    #[test]
    fn image_belongs_to_one_sender_serial_and_extent() {
        let e = Extent {
            width: 64,
            height: 32,
        };
        let image = Image::allocate(e, 64).unwrap();
        let ticket = FrameTicket {
            generation: 7,
            view: 3,
            serial: 1,
            extent: e,
        };
        let mut inbox = Inbox::new(std::process::id()).unwrap();
        let sender = Outbox::connect(inbox.name.clone()).unwrap();
        sender.submit(&image, 1).unwrap();
        assert!(inbox.take(ticket).is_ok());
        assert!(
            inbox.take(ticket).is_err(),
            "the same right was consumed twice"
        );

        sender.submit(&image, 1).unwrap();
        assert!(inbox
            .take(FrameTicket {
                serial: 2,
                ..ticket
            })
            .is_err());
        sender.submit(&image, 1).unwrap();
        assert!(inbox
            .take(FrameTicket {
                extent: Extent { width: 63, ..e },
                ..ticket
            })
            .is_err());
        sender.submit(&image, 1).unwrap();
        inbox.child += 1;
        assert!(inbox.take(ticket).is_err());
        inbox.child -= 1;
        sender.submit(&image, 1).unwrap();
        assert!(inbox.take(ticket).is_ok());
        drop(inbox);
        assert!(sender.submit(&image, 2).is_err());
    }
    #[test]
    fn no_zero_oversized_or_overflowing_image() {
        let e = Extent {
            width: 100,
            height: 200,
        };
        assert!(e.check(200).is_ok());
        assert!(e.check(199).is_err());
        assert!(Extent { height: 0, ..e }.check(200).is_err());
        assert!(Extent {
            width: u32::MAX,
            ..e
        }
        .check(u32::MAX)
        .is_err());
    }
}
