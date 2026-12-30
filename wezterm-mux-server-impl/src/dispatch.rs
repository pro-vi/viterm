use crate::sessionhandler::{Access, PduSender, SessionHandler};
use crate::RequestLog;
use anyhow::Context;
use async_ossl::AsyncSslStream;
use codec::{DecodedPdu, Pdu};
use futures::FutureExt;
use mux::{Mux, MuxNotification};
use smol::prelude::*;
use smol::Async;
use std::sync::atomic::{AtomicBool, Ordering};
use wezterm_uds::UnixStream;

#[cfg(unix)]
pub trait AsRawDesc: std::os::unix::io::AsRawFd + std::os::fd::AsFd {}
#[cfg(windows)]
pub trait AsRawDesc: std::os::windows::io::AsRawSocket + std::os::windows::io::AsSocket {}

impl AsRawDesc for UnixStream {}
impl AsRawDesc for AsyncSslStream {}

#[derive(Debug)]
enum Item {
    Notif(MuxNotification),
    WritePdu(DecodedPdu),
    Readable,
}

async fn next_item<T: async_io::IoSafe + std::io::Read>(
    stream: &mut smol::io::BufReader<Async<T>>,
    items: &smol::channel::Receiver<Item>,
) -> Result<Item, smol::channel::RecvError> {
    // Try an actual read before queued work, retaining bytes for PDU decoding.
    let wait_for_read = stream.fill_buf().map(|_| Ok(Item::Readable));
    smol::future::or(wait_for_read, items.recv()).await
}

fn enqueue_notification(
    tx: &smol::channel::Sender<Item>,
    render_subscribed: &AtomicBool,
    notification: MuxNotification,
) -> bool {
    if tx.is_closed() {
        return false;
    }
    if !render_subscribed.load(Ordering::Acquire)
        && matches!(
            notification,
            MuxNotification::PaneOutput(_) | MuxNotification::Alert { .. }
        )
    {
        return true;
    }
    tx.try_send(Item::Notif(notification)).is_ok()
}

pub async fn process<T>(stream: T, access: Access, log: Option<RequestLog>) -> anyhow::Result<()>
where
    T: 'static,
    T: std::io::Read,
    T: std::io::Write,
    T: AsRawDesc,
    T: std::fmt::Debug,
    T: async_io::IoSafe,
{
    let stream = smol::Async::new(stream)?;
    process_async(stream, access, log).await
}

pub async fn process_async<T>(
    stream: Async<T>,
    access: Access,
    log: Option<RequestLog>,
) -> anyhow::Result<()>
where
    T: 'static,
    T: std::io::Read,
    T: std::io::Write,
    T: std::fmt::Debug,
    T: async_io::IoSafe,
{
    log::trace!("process_async called");

    let mut stream = smol::io::BufReader::new(stream);

    let (item_tx, item_rx) = smol::channel::unbounded::<Item>();

    let pdu_sender = PduSender::new({
        let item_tx = item_tx.clone();
        move |pdu| {
            item_tx
                .try_send(Item::WritePdu(pdu))
                .map_err(|e| anyhow::anyhow!("{:?}", e))
        }
    });
    let mut handler = SessionHandler::new(pdu_sender).with_access(access);
    handler.request_log = log;
    let render_subscribed = handler.render_subscription();

    {
        let mux = Mux::get();
        let tx = item_tx.clone();
        mux.subscribe(move |n| enqueue_notification(&tx, &render_subscribed, n));
    }

    loop {
        match next_item(&mut stream, &item_rx).await {
            Ok(Item::Readable) => {
                let decoded = match Pdu::decode_async(&mut stream, None).await {
                    Ok(data) => data,
                    Err(err) => {
                        if let Some(err) = err.root_cause().downcast_ref::<std::io::Error>() {
                            if err.kind() == std::io::ErrorKind::UnexpectedEof {
                                // Client disconnected: no need to make a noise
                                return Ok(());
                            }
                        }
                        return Err(err).context("reading Pdu from client");
                    }
                };
                handler.process_one(decoded);
            }
            Ok(Item::WritePdu(decoded)) => {
                match decoded.pdu.encode_async(&mut stream, decoded.serial).await {
                    Ok(()) => {}
                    Err(err) => {
                        if let Some(err) = err.root_cause().downcast_ref::<std::io::Error>() {
                            if err.kind() == std::io::ErrorKind::BrokenPipe {
                                // Client disconnected: no need to make a noise
                                return Ok(());
                            }
                        }
                        return Err(err).context("encoding PDU to client");
                    }
                };
                match stream.flush().await {
                    Ok(()) => {}
                    Err(err) => {
                        if err.kind() == std::io::ErrorKind::BrokenPipe {
                            // Client disconnected: no need to make a noise
                            return Ok(());
                        }
                        return Err(err).context("flushing PDU to client");
                    }
                }
            }
            Ok(Item::Notif(MuxNotification::PaneOutput(pane_id))) => {
                handler.schedule_pane_push(pane_id);
            }
            Ok(Item::Notif(MuxNotification::PaneAdded(_pane_id))) => {}
            Ok(Item::Notif(MuxNotification::PaneRemoved(pane_id))) => {
                Pdu::PaneRemoved(codec::PaneRemoved { pane_id })
                    .encode_async(&mut stream, 0)
                    .await?;
                stream.flush().await.context("flushing PDU to client")?;
            }
            Ok(Item::Notif(MuxNotification::Alert { pane_id, alert })) => {
                {
                    let per_pane = handler.per_pane(pane_id);
                    let mut per_pane = per_pane.lock().unwrap();
                    per_pane.notifications.push(alert);
                }
                handler.schedule_pane_push(pane_id);
            }
            Ok(Item::Notif(MuxNotification::SaveToDownloads { .. })) => {}
            Ok(Item::Notif(MuxNotification::AssignClipboard {
                pane_id,
                selection,
                clipboard,
            })) => {
                Pdu::SetClipboard(codec::SetClipboard {
                    pane_id,
                    clipboard,
                    selection,
                })
                .encode_async(&mut stream, 0)
                .await?;
                stream.flush().await.context("flushing PDU to client")?;
            }
            Ok(Item::Notif(MuxNotification::TabAddedToWindow { tab_id, window_id })) => {
                Pdu::TabAddedToWindow(codec::TabAddedToWindow { tab_id, window_id })
                    .encode_async(&mut stream, 0)
                    .await?;
                stream.flush().await.context("flushing PDU to client")?;
            }
            Ok(Item::Notif(MuxNotification::WindowRemoved(_window_id))) => {}
            Ok(Item::Notif(MuxNotification::WindowCreated(_window_id))) => {}
            Ok(Item::Notif(MuxNotification::WindowInvalidated(_window_id))) => {}
            Ok(Item::Notif(MuxNotification::WindowWorkspaceChanged(window_id))) => {
                let workspace = {
                    let mux = Mux::get();
                    mux.get_window(window_id)
                        .map(|w| w.get_workspace().to_string())
                };
                if let Some(workspace) = workspace {
                    Pdu::WindowWorkspaceChanged(codec::WindowWorkspaceChanged {
                        window_id,
                        workspace,
                    })
                    .encode_async(&mut stream, 0)
                    .await?;
                    stream.flush().await.context("flushing PDU to client")?;
                }
            }
            Ok(Item::Notif(MuxNotification::WindowTabOrderChanged(window_id))) => {
                // A client re-reads the pane list on TabAddedToWindow and
                // does not use its tab_id, so the first tab stands in. A PDU
                // of its own for the new order would make a client that
                // predates it drop the connection.
                let tab_id = {
                    let mux = Mux::get();
                    mux.get_window(window_id)
                        .and_then(|w| w.get_tab_at_idx(0).map(|tab| tab.tab_id()))
                };
                if let Some(tab_id) = tab_id {
                    Pdu::TabAddedToWindow(codec::TabAddedToWindow { tab_id, window_id })
                        .encode_async(&mut stream, 0)
                        .await?;
                    stream.flush().await.context("flushing PDU to client")?;
                }
            }
            Ok(Item::Notif(MuxNotification::PaneFocused(pane_id))) => {
                handler.follows_focus(pane_id);
                Pdu::PaneFocused(codec::PaneFocused { pane_id })
                    .encode_async(&mut stream, 0)
                    .await?;
                stream.flush().await.context("flushing PDU to client")?;
            }
            Ok(Item::Notif(MuxNotification::TabResized(tab_id))) => {
                Pdu::TabResized(codec::TabResized { tab_id })
                    .encode_async(&mut stream, 0)
                    .await?;
                stream.flush().await.context("flushing PDU to client")?;
            }
            Ok(Item::Notif(MuxNotification::TabTitleChanged { tab_id, title })) => {
                Pdu::TabTitleChanged(codec::TabTitleChanged { tab_id, title })
                    .encode_async(&mut stream, 0)
                    .await?;
                stream.flush().await.context("flushing PDU to client")?;
            }
            Ok(Item::Notif(MuxNotification::WindowTitleChanged { window_id, title })) => {
                Pdu::WindowTitleChanged(codec::WindowTitleChanged { window_id, title })
                    .encode_async(&mut stream, 0)
                    .await?;
                stream.flush().await.context("flushing PDU to client")?;
            }
            // Not pushed: a client that predates a pushed PDU drops the
            // connection. Clients ask for names with ListWindowNames.
            Ok(Item::Notif(MuxNotification::WindowNameChanged { .. })) => {}
            Ok(Item::Notif(MuxNotification::WorkspaceRenamed {
                old_workspace,
                new_workspace,
            })) => {
                Pdu::RenameWorkspace(codec::RenameWorkspace {
                    old_workspace,
                    new_workspace,
                })
                .encode_async(&mut stream, 0)
                .await?;
                stream.flush().await.context("flushing PDU to client")?;
            }
            Ok(Item::Notif(MuxNotification::ActiveWorkspaceChanged(_))) => {}
            Ok(Item::Notif(MuxNotification::Empty)) => {}
            Err(err) => {
                log::error!("process_async Err {}", err);
                return Ok(());
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn eof_precedes_ready_notifications_and_writes() {
        smol::block_on(async {
            for partial_frame in [false, true] {
                let (server, mut client) = std::os::unix::net::UnixStream::pair().unwrap();
                let mut server = smol::io::BufReader::new(Async::new(server).unwrap());
                if partial_frame {
                    client.write_all(&[0x80]).unwrap();
                }
                drop(client);
                let (tx, rx) = smol::channel::unbounded();
                for _ in 0..100 {
                    tx.try_send(Item::Notif(MuxNotification::PaneOutput(42)))
                        .unwrap();
                }
                tx.try_send(Item::WritePdu(DecodedPdu {
                    pdu: Pdu::Pong(codec::Pong {}),
                    serial: 1,
                }))
                .unwrap();
                assert!(matches!(
                    next_item(&mut server, &rx).await.unwrap(),
                    Item::Readable
                ));
                let error = Pdu::decode_async(&mut server, None).await.unwrap_err();
                assert_eq!(
                    error
                        .root_cause()
                        .downcast_ref::<std::io::Error>()
                        .unwrap()
                        .kind(),
                    std::io::ErrorKind::UnexpectedEof
                );
                assert_eq!(rx.len(), 101);
            }
        });
    }

    #[test]
    fn buffered_requests_preserve_pdu_bytes_and_queued_replies() {
        smol::block_on(async {
            let (server, mut client) = std::os::unix::net::UnixStream::pair().unwrap();
            let mut server = smol::io::BufReader::new(Async::new(server).unwrap());
            Pdu::Ping(codec::Ping {}).encode(&mut client, 7).unwrap();
            let (tx, rx) = smol::channel::unbounded();
            tx.try_send(Item::WritePdu(DecodedPdu {
                pdu: Pdu::Pong(codec::Pong {}),
                serial: 6,
            }))
            .unwrap();
            assert!(matches!(
                next_item(&mut server, &rx).await.unwrap(),
                Item::Readable
            ));
            assert_eq!(
                server.fill_buf().await.unwrap()[0],
                2,
                "PDU length byte was consumed"
            );
            let request = Pdu::decode_async(&mut server, None).await.unwrap();
            assert_eq!(request.serial, 7);
            assert!(matches!(request.pdu, Pdu::Ping(_)));
            assert!(matches!(
                next_item(&mut server, &rx).await.unwrap(),
                Item::WritePdu(DecodedPdu { serial: 6, .. })
            ));
        });
    }
}

#[cfg(test)]
mod subscription_tests {
    use super::*;

    #[test]
    fn silent_connections_do_not_queue_output_or_alerts() {
        let (tx, rx) = smol::channel::unbounded();
        let interest = AtomicBool::new(false);
        for pane in 0..100 {
            assert!(enqueue_notification(
                &tx,
                &interest,
                MuxNotification::PaneOutput(pane)
            ));
            assert!(enqueue_notification(
                &tx,
                &interest,
                MuxNotification::Alert {
                    pane_id: pane,
                    alert: wezterm_term::terminal::Alert::PaletteChanged,
                }
            ));
        }
        assert!(rx.is_empty());
        assert!(enqueue_notification(
            &tx,
            &interest,
            MuxNotification::PaneRemoved(42)
        ));
        assert_eq!(rx.len(), 1, "topology retains its existing contract");
        drop(rx);
        assert!(!enqueue_notification(
            &tx,
            &interest,
            MuxNotification::PaneOutput(42)
        ));
    }

    #[test]
    fn render_interest_includes_unpolled_background_panes() {
        let (tx, rx) = smol::channel::unbounded();
        let interest = AtomicBool::new(true);
        assert!(enqueue_notification(
            &tx,
            &interest,
            MuxNotification::PaneOutput(99)
        ));
        assert!(matches!(
            rx.try_recv().unwrap(),
            Item::Notif(MuxNotification::PaneOutput(99))
        ));
    }
}
