#[path = "packing.rs"]
mod packing;
use crate::engine_protocol::*;
use anyhow::{bail, ensure, Context};
use foreign_types::ForeignType;
use std::ffi::c_void;
use std::os::unix::{io::FromRawFd, net::UnixStream};
use wgpu::hal;

extern "C" {
    fn gui_surface_texture(device: *mut c_void, image: *mut c_void, srgb: bool) -> *mut c_void;
}

pub(super) fn serve() -> anyhow::Result<()> {
    // The launcher passes one connected socket as stdin. Don't open a listener
    // or try to interpret terminal input if invoked by hand.
    ensure!(
        unsafe { libc::isatty(0) } == 0,
        "expected a private engine stream"
    );
    let mut io = unsafe { UnixStream::from_raw_fd(0) };
    io.peer_addr()?;
    config::designate_this_as_the_main_thread();
    let mut engine = GuiEngine::new()?;
    let mut targets = std::collections::HashMap::<
        u64,
        [Option<(Extent, Image, wgpu::Texture)>; SURFACE_COUNT],
    >::new();
    let mut displayed =
        std::collections::HashMap::<u64, (u64, crate::termwindow::scene::WindowScene)>::new();
    send(
        &mut io,
        &Reply::Hello {
            identity: Identity::running()?,
            bgra_srgb: engine
                .adapter
                .get_texture_format_features(wgpu::TextureFormat::Bgra8UnormSrgb)
                .allowed_usages
                .contains(wgpu::TextureUsages::RENDER_ATTACHMENT),
            texture_limit: engine.device.limits().max_texture_dimension_2d,
        },
    )?;
    let outbox = match receive::<Request>(&mut io)? {
        Request::Open { mailbox } => Outbox::connect(mailbox)?,
        _ => bail!("missing renderer handshake"),
    };
    send(&mut io, &Reply::Ready)?;
    loop {
        match receive::<Request>(&mut io)? {
            Request::Open { .. } => bail!("repeated handshake"),
            Request::Shutdown => return send(&mut io, &Reply::Closed),
            Request::Release { view } => {
                targets.remove(&view);
                engine.views.remove(&view);
                displayed.remove(&view);
                send(&mut io, &Reply::Released { view })?;
            }
            Request::Render { ticket, surface } => {
                ensure!(
                    displayed
                        .get(&ticket.view)
                        .is_none_or(|(last, _)| *last < ticket.serial),
                    "duplicate or reordered frame"
                );
                let update: crate::termwindow::scene::SceneUpdate = read_body(&mut io)?;
                let scene = update.apply(displayed.get(&ticket.view).map(|(n, s)| (*n, s)))?;
                ensure!(scene.extent == ticket.extent, "scene extent mismatch");
                let mut temporary = None;
                let slot = match surface {
                    Some(n) => targets
                        .entry(ticket.view)
                        .or_default()
                        .get_mut(n)
                        .context("invalid target slot")?,
                    None => &mut temporary,
                };
                let reused = slot.as_ref().is_some_and(|(e, _, _)| *e == ticket.extent);
                if !reused {
                    let (image, texture) = engine.target(ticket.extent, true)?;
                    *slot = Some((ticket.extent, image, texture));
                }
                let (_, image, target) = slot.as_ref().context("missing render target")?;
                if !engine
                    .views
                    .get(&ticket.view)
                    .is_some_and(|v| v.matches(&scene))
                {
                    let painter = crate::termwindow::scene::ScenePainter::new(
                        &scene,
                        &engine.adapter,
                        engine.device.clone(),
                        engine.queue.clone(),
                        packing::place,
                    )?;
                    engine.views.insert(ticket.view, painter);
                }
                let layout = engine
                    .views
                    .get_mut(&ticket.view)
                    .unwrap()
                    .paint(scene.clone(), target)?;
                engine.device.poll(wgpu::PollType::Wait)?;
                outbox.submit(image, ticket.serial)?;
                send(&mut io, &Reply::Frame { ticket, reused })?;
                write_body(&mut io, &layout)?;
                displayed.insert(ticket.view, (ticket.serial, scene));
            }
            Request::Swatch { ticket, rgb } => {
                let image = engine.swatch(ticket.extent, rgb)?;
                outbox.submit(&image, ticket.serial)?;
                send(&mut io, &Reply::Image(ticket))?;
            }
        }
    }
}

struct GuiEngine {
    views: std::collections::HashMap<u64, crate::termwindow::scene::ScenePainter>,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
}

impl GuiEngine {
    fn new() -> anyhow::Result<Self> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::METAL,
            ..Default::default()
        });
        let adapter =
            smol::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))?;
        let (device, queue) = smol::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
            ..Default::default()
        }))?;
        Ok(Self {
            adapter,
            device,
            queue,
            views: Default::default(),
        })
    }

    fn target(&self, extent: Extent, srgb: bool) -> anyhow::Result<(Image, wgpu::Texture)> {
        let image = Image::allocate(extent, self.device.limits().max_texture_dimension_2d)?;
        let format = if srgb {
            wgpu::TextureFormat::Bgra8UnormSrgb
        } else {
            wgpu::TextureFormat::Bgra8Unorm
        };
        let Extent { width, height } = extent;
        // Use the actual device backing the queue. The native constructor
        // returns a retained texture, consumed exactly once by from_ptr.
        let raw = unsafe {
            self.device
                .as_hal::<hal::api::Metal, _, _>(|gpu| -> anyhow::Result<_> {
                    let guard = gpu.context("missing Metal device")?.raw_device().lock();
                    let ptr = gui_surface_texture(guard.as_ptr().cast(), image.raw(), srgb);
                    ensure!(!ptr.is_null(), "shared target unavailable");
                    let tex = metal::Texture::from_ptr(ptr.cast());
                    Ok(hal::metal::Device::texture_from_raw(
                        tex,
                        format,
                        metal::MTLTextureType::D2,
                        1,
                        1,
                        hal::CopyExtent {
                            width,
                            height,
                            depth: 1,
                        },
                    ))
                })?
        };
        let desc = wgpu::TextureDescriptor {
            label: Some("Shared window image"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        };
        // The descriptor agrees with the Metal allocation. Every first pass
        // initializes the whole target with a clear before sampling or sharing.
        let tex = unsafe {
            self.device
                .create_texture_from_hal::<hal::api::Metal>(raw, &desc)
        };
        Ok((image, tex))
    }

    fn swatch(&self, extent: Extent, rgb: [u8; 3]) -> anyhow::Result<Image> {
        let (image, texture) = self.target(extent, false)?;
        let view = texture.create_view(&Default::default());
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let [r, g, b] = rgb.map(|v| v as f64 / 255.);
        {
            let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Check shared surface"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r, g, b, a: 1.0 }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
        }
        self.queue.submit(Some(encoder.finish()));
        self.device.poll(wgpu::PollType::Wait)?;
        Ok(image)
    }
}
