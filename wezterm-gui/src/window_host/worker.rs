//! One bounded queue per child. Each submit corresponds to an entire
//! attachment snapshot or to a coalesced set of dirty views.
use super::presentation::{Drawable, Layer};
use super::Stamp;
use super::{operate, Renderer};
use crate::engine_protocol::{FrameTicket, Identity, Image};
use crate::termwindow::scene::{FrameLayout, WindowScene};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

pub(super) const FRAME_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) struct Work {
    pub ticket: FrameTicket,
    pub scene: WindowScene,
    pub stamp: Stamp,
    pub layer: Arc<Layer>,
}

pub(super) struct PreparedFrame {
    pub ticket: FrameTicket,
    pub scene: WindowScene,
    pub stamp: Stamp,
    pub layout: FrameLayout,
    pub roundtrip: Duration,
    pub stage_time: Duration,
    pub gpu_nanos: u64,
    pub drawable: Option<Drawable>,
    pub image: Image,
}

pub(super) enum Event {
    Running { pid: u32, build: Identity },
    Complete(Vec<PreparedFrame>),
    Failed(&'static str),
    Incompatible,
}

pub(super) struct Worker {
    pub generation: u64,
    pub build: Option<Identity>,
    pub pid: Option<u32>,
    outstanding: Option<(Instant, Vec<FrameTicket>)>,
    commands: mpsc::SyncSender<(Vec<Work>, Vec<u64>)>,
    channel: Arc<Mutex<Option<UnixStream>>>,
}

impl Worker {
    pub fn start(
        generation: u64,
        exe: PathBuf,
        timeout: Duration,
        expected: Option<[u8; 32]>,
    ) -> anyhow::Result<Self> {
        let (tx, rx) = mpsc::sync_channel::<(Vec<Work>, Vec<u64>)>(1);
        let channel = Arc::new(Mutex::new(None));
        let socket = Arc::clone(&channel);
        std::thread::Builder::new()
            .name("window-frames".into())
            .spawn(move || {
                let post = move |event| {
                    promise::spawn::spawn_into_main_thread(async move {
                        operate(|h| h.receive(generation, event));
                    })
                    .detach();
                };
                let mut renderer = match Renderer::start(&exe, timeout, expected) {
                    Ok(v) => v,
                    Err(e) if e.is::<super::Incompatible>() => {
                        post(Event::Incompatible);
                        return;
                    }
                    Err(_) => {
                        post(Event::Failed("renderer handshake failed"));
                        return;
                    }
                };
                // The owner cancels an expired attempt by shutting down
                // the channel. The first request's deadline must not become
                // the timeout for all later frames.
                let bound = Some(FRAME_TIMEOUT);
                if renderer.io.set_read_timeout(bound).is_err()
                    || renderer.io.set_write_timeout(bound).is_err()
                {
                    post(Event::Failed("could not configure renderer channel"));
                    return;
                }
                *socket.lock().unwrap() = renderer.io.try_clone().ok();
                post(Event::Running {
                    pid: renderer.process.0.id(),
                    build: renderer.build.clone(),
                });
                loop {
                    let (batch, live) = match rx.recv_timeout(Duration::from_secs(1)) {
                        Ok(batch) => batch,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if matches!(renderer.process.0.try_wait(), Ok(None)) {
                                continue;
                            }
                            post(Event::Failed("renderer exited"));
                            return;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    };
                    if renderer.release_closed(&live).is_err() {
                        post(Event::Failed("could not release closed views"));
                        return;
                    }
                    let mut ready = Vec::with_capacity(batch.len());
                    for Work {
                        ticket,
                        scene,
                        stamp,
                        layer,
                    } in batch
                    {
                        let start = std::time::Instant::now();
                        let (image, layout) = match renderer.paint(ticket, &scene) {
                            Ok(pair) => pair,
                            Err(_) => {
                                post(Event::Failed("rendering failed"));
                                return;
                            }
                        };
                        // A minimized view may have no drawable. Its complete
                        // IOSurface remains valid independently of the layer.
                        let roundtrip = start.elapsed();
                        let prepare = std::time::Instant::now();
                        let mut gpu_nanos = 0;
                        let drawable = layer.stage(&image, &mut gpu_nanos).ok();
                        ready.push(PreparedFrame {
                            roundtrip,
                            stage_time: prepare.elapsed(),
                            gpu_nanos,
                            ticket,
                            scene,
                            stamp,
                            layout,
                            drawable,
                            image,
                        });
                    }
                    post(Event::Complete(ready));
                }
            })?;
        Ok(Self {
            generation,
            build: None,
            pid: None,
            outstanding: None,
            commands: tx,
            channel,
        })
    }

    pub fn busy(&self) -> bool {
        self.outstanding.is_some()
    }

    pub fn expired(&self) -> bool {
        self.outstanding
            .as_ref()
            .is_some_and(|(deadline, _)| Instant::now() >= *deadline)
    }

    pub fn accepts(&mut self, frames: &[PreparedFrame]) -> bool {
        self.outstanding.take().is_some_and(|(deadline, tickets)| {
            Instant::now() < deadline && tickets.into_iter().eq(frames.iter().map(|f| f.ticket))
        })
    }

    pub fn connected(&self) -> bool {
        use std::os::fd::AsRawFd;
        let Ok(channel) = self.channel.try_lock() else {
            return false;
        };
        let Some(stream) = channel.as_ref() else {
            return false;
        };
        // No reply is outstanding here. EOF (including an early child
        // exit) and unsolicited data both disqualify the stage.
        let mut byte = 0u8;
        let read = unsafe {
            libc::recv(
                stream.as_raw_fd(),
                (&mut byte as *mut u8).cast(),
                1,
                libc::MSG_PEEK | libc::MSG_DONTWAIT,
            )
        };
        read < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock
    }

    pub fn send(&mut self, batch: Vec<Work>, live: Vec<u64>) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.busy() && self.pid.is_some() && !batch.is_empty(),
            "renderer is not ready"
        );
        let tickets = batch.iter().map(|w| w.ticket).collect();
        self.commands
            .try_send((batch, live))
            .map_err(|_| anyhow::anyhow!("renderer unavailable"))?;
        self.outstanding = Some((Instant::now() + FRAME_TIMEOUT, tickets));
        Ok(())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Ok(socket) = self.channel.try_lock() {
            if let Some(io) = socket.as_ref() {
                let _ = io.shutdown(Shutdown::Both);
            }
        }
    }
}
