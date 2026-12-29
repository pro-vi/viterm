use super::*;
use crate::sessionhandler::{Access, PduSender, SessionHandler};
use codec::*;
use config::keyassignment::{PaneDirection, ScrollbackEraseMode, SpawnTabDomain};
use mux::client::ClientId;
use portable_pty::CommandBuilder;
use serde_json::Value;
use std::fs;
use termwiz::input::{KeyCode, KeyEvent, Modifiers};
use wezterm_term::{MouseButton, MouseEvent, MouseEventKind};

const MARKER: &str = "private-canary";

fn output(capacity: usize) -> (RequestLog, Receiver<Entry>) {
    let (tx, rx) = sync_channel(capacity);
    let queue = Queue {
        tx,
        lost: Arc::new(AtomicUsize::new(0)),
    };
    (
        RequestLog::with_queue(Endpoint::Socket(LogPath("/mux".into())), vec![], queue),
        rx,
    )
}

fn read(path: &Path) -> Vec<Value> {
    let text = fs::read_to_string(path).unwrap();
    assert!(!text.contains(MARKER));
    assert!(text.ends_with('\n'));
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn paste(pane_id: PaneId) -> Pdu {
    Pdu::SendPaste(SendPaste {
        pane_id,
        data: MARKER.into(),
    })
}

fn close(pane_id: PaneId) -> Pdu {
    Pdu::KillPane(KillPane { pane_id })
}

#[test]
fn every_request_has_a_policy_and_only_ids_reach_the_file() {
    use RequestLogPolicy::*;
    let mut cmd = CommandBuilder::new(MARKER);
    cmd.env_clear();
    cmd.env(MARKER, MARKER);
    cmd.arg(MARKER);
    cmd.cwd(MARKER);
    let domain = SpawnTabDomain::DomainName(MARKER.into());
    let direction = PaneDirection::Left;
    let size = wezterm_term::TerminalSize::default();
    let client_id = ClientId {
        username: MARKER.into(),
        hostname: MARKER.into(),
        ssh_auth_sock: Some(MARKER.into()),
        pid: 9999,
        epoch: 0,
        id: 0,
    };

    // Generate the cases and an exhaustive match from the same list. A new
    // PDU needs either a sample request or a place among the non-requests.
    macro_rules! requests {
        ($($policy:ident $kind:ident($sample:expr),)*) => {{
            let cases = [ $((Pdu::$kind($sample), $policy),)* ];
            for (pdu, _) in &cases {
                match pdu {
                    $(Pdu::$kind(_) => {},)*
                    Pdu::Invalid { .. } | Pdu::Pong(_) | Pdu::UnitResponse(_)
                    | Pdu::ErrorResponse(_) | Pdu::SpawnResponse(_) | Pdu::SetClipboard(_)
                    | Pdu::NotifyAlert(_) | Pdu::WindowWorkspaceChanged(_) | Pdu::PaneRemoved(_)
                    | Pdu::PaneFocused(_) | Pdu::TabResized(_) | Pdu::TabAddedToWindow(_)
                    | Pdu::LivenessResponse(_) | Pdu::GetPaneDirectionResponse(_)
                    | Pdu::SearchScrollbackResponse(_) | Pdu::GetLinesResponse(_)
                    | Pdu::GetCodecVersionResponse(_) | Pdu::GetTlsCredsResponse(_)
                    | Pdu::GetClientListResponse(_) | Pdu::GetImageCellResponse(_)
                    | Pdu::ListPanesResponse(_) | Pdu::ListWindowNamesResponse(_)
                    | Pdu::GetPaneRenderChangesResponse(_) | Pdu::MovePaneToNewTabResponse(_)
                    | Pdu::GetPaneRenderableDimensionsResponse(_)
                    | Pdu::GetPanePasswordInputResponse(_) => unreachable!(),
                }
            }
            cases
        }};
    }
    let cases = requests! {
        Never Ping(Ping {}),
        Never GetCodecVersion(GetCodecVersion {}),
        Never SetClientId(SetClientId { client_id, is_proxy: false }),
        Never GetClientList(GetClientList),
        Never ListPanes(ListPanes {}),
        Never ListWindowNames(ListWindowNames {}),
        Never GetPaneDirection(GetPaneDirection { pane_id: 1, direction }),
        Never GetPaneRenderableDimensions(GetPaneRenderableDimensions { pane_id: 1 }),
        Never GetPaneRenderChanges(GetPaneRenderChanges { pane_id: 1 }),
        Never GetPanePasswordInput(GetPanePasswordInput { pane_id: 1 }),
        Never GetLines(GetLines { pane_id: 1, lines: vec![0..1] }),
        Never GetImageCell(GetImageCell { pane_id: 1, line_idx: 0, cell_idx: 0, data_hash: [0; 32] }),
        Never SearchScrollbackRequest(SearchScrollbackRequest {
            pane_id: 1, pattern: mux::pane::Pattern::Regex(MARKER.into()), range: 0..1, limit: None,
        }),
        Never Resize(Resize { pane_id: 1, containing_tab_id: 2, size }),
        Never SetFocusedPane(SetFocusedPane { pane_id: 1 }),
        Never SetPalette(SetPalette { pane_id: 1, palette: Default::default() }),
        FirstInput WriteToPane(WriteToPane { pane_id: 1, data: MARKER.as_bytes().to_vec() }),
        FirstInput SendPaste(SendPaste { pane_id: 2, data: MARKER.into() }),
        FirstInput SendKeyDown(SendKeyDown {
            pane_id: 3, event: KeyEvent { key: KeyCode::Char('私'), modifiers: Modifiers::NONE },
            input_serial: InputSerial::empty(),
        }),
        FirstInput SendMouseEvent(SendMouseEvent {
            pane_id: 4, event: MouseEvent {
                kind: MouseEventKind::Press, button: MouseButton::Left, modifiers: Modifiers::NONE,
                x: 1, y: 2, x_pixel_offset: 0, y_pixel_offset: 0,
            },
        }),
        Always GetTlsCreds(GetTlsCreds {}),
        Always KillPane(KillPane { pane_id: 1 }),
        Always SpawnV2(SpawnV2 {
            window_id: Some(3), size, command: Some(cmd.clone()), command_dir: Some(MARKER.into()),
            domain: domain.clone(), workspace: MARKER.into(),
        }),
        Always SplitPane(SplitPane {
            pane_id: 1, move_pane_id: Some(4), domain, split_request: Default::default(),
            command: Some(cmd), command_dir: Some(MARKER.into()),
        }),
        Always MovePaneToNewTab(MovePaneToNewTab {
            pane_id: 1, window_id: Some(3), workspace_for_new_window: Some(MARKER.into()),
        }),
        Always SetPaneZoomed(SetPaneZoomed { pane_id: 1, containing_tab_id: 2, zoomed: true }),
        Always ActivatePaneDirection(ActivatePaneDirection { pane_id: 1, direction }),
        Always AdjustPaneSize(AdjustPaneSize { pane_id: 1, direction, amount: 2 }),
        Always EraseScrollbackRequest(EraseScrollbackRequest {
            pane_id: 1, erase_mode: ScrollbackEraseMode::ScrollbackOnly,
        }),
        Always SetWindowWorkspace(SetWindowWorkspace { window_id: 3, workspace: MARKER.into() }),
        Always SetWindowName(SetWindowName { window_id: 3, name: MARKER.into() }),
        Always SetWindowTabOrder(SetWindowTabOrder { window_id: 3, tab_ids: vec![2] }),
        Always WindowTitleChanged(WindowTitleChanged { window_id: 3, title: MARKER.into() }),
        Always TabTitleChanged(TabTitleChanged { tab_id: 2, title: MARKER.into() }),
        Always RenameWorkspace(RenameWorkspace { old_workspace: MARKER.into(), new_workspace: MARKER.into() }),
    };

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("log.jsonl");
    let (mut log, rx) = output(3 * cases.len());
    let mut expected = vec![];
    for (pdu, policy) in &cases {
        let name = pdu.pdu_name();
        assert_eq!(pdu.request_log_policy(), *policy, "{}", name);
        let read = *policy == Never && !matches!(name, "Resize" | "SetFocusedPane" | "SetPalette");
        assert_eq!(pdu.only_reads(), read, "{}", name);
        let pending = log.begin(pdu, false);
        assert_eq!(pending.is_some(), *policy != Never, "{}", name);
        if let Some(pending) = pending {
            pending.finish(&Err(anyhow::anyhow!(MARKER)));
            expected.push((name, "taken"));
            expected.push((name, "failed"));
        }
        if !read {
            assert!(log.begin(pdu, true).is_none());
            expected.push((name, "refused"));
        }
    }
    let lost = Arc::clone(&log.queue.lost);
    drop(log);
    write_entries(rx, &lost, &path);
    let rows = read(&path);
    assert_eq!(rows.len(), expected.len());
    for (row, (name, status)) in rows.iter().zip(expected) {
        assert_eq!(row["request"], name);
        assert_eq!(row["status"], status);
        assert_eq!(row["socket"], "/mux");
        assert!(row["connection"].is_u64());
        let time = row["time"].as_str().unwrap();
        assert!(DateTime::parse_from_rfc3339(time).is_ok());
        assert_eq!(time.len(), "2020-01-01T00:00:00.000+00:00".len());
        for key in row.as_object().unwrap().keys() {
            match key.as_str() {
                "time" | "connection" | "request" | "socket" | "status" => {}
                "pane_id" | "move_pane_id" | "tab_id" | "window_id" => assert!(row[key].is_u64()),
                _ => panic!("unexpected field {}", key),
            }
        }
        let ids = ["pane_id", "tab_id", "window_id", "move_pane_id"].map(|key| row[key].as_u64());
        let expected_ids = match name {
            "GetTlsCreds" | "RenameWorkspace" => [None; 4],
            "SplitPane" => [Some(1), None, None, Some(4)],
            "Resize" | "SetPaneZoomed" => [Some(1), Some(2), None, None],
            "TabTitleChanged" => [None, Some(2), None, None],
            "MovePaneToNewTab" => [Some(1), None, Some(3), None],
            "SetWindowName" | "SetWindowTabOrder" | "SetWindowWorkspace" | "WindowTitleChanged"
            | "SpawnV2" => [None, None, Some(3), None],
            "SendPaste" => [Some(2), None, None, None],
            "SendKeyDown" => [Some(3), None, None, None],
            "SendMouseEvent" => [Some(4), None, None, None],
            _ => [Some(1), None, None, None],
        };
        assert_eq!(ids, expected_ids, "{}", name);
    }
    // A future or otherwise unrecognized request still leaves a record.
    assert_eq!(Pdu::Invalid { ident: 999 }.request_log_policy(), Always);
}

#[test]
fn input_is_once_per_connection_and_pane_but_each_refusal_is_logged() {
    let (mut log, rx) = output(16);
    let write = Pdu::WriteToPane(WriteToPane {
        pane_id: 1,
        data: vec![1, 2],
    });
    log.begin(&paste(1), false).unwrap();
    assert!(log.begin(&write, false).is_none());
    log.begin(&paste(2), false).unwrap();
    assert!(log.begin(&paste(1), false).is_none());

    let mut other = RequestLog::with_queue(
        Endpoint::Socket(LogPath("/mux".into())),
        vec![],
        log.queue.clone(),
    );
    other.begin(&write, false).unwrap();
    assert_ne!(log.source.connection, other.source.connection);
    let mut handler = SessionHandler::new(PduSender::new(|_| Ok(()))).with_access(Access::ReadOnly);
    handler.request_log = Some(log);
    for pdu in [
        paste(1),
        paste(1),
        Pdu::SetFocusedPane(SetFocusedPane { pane_id: 1 }),
        close(1),
        Pdu::Ping(Ping {}),
    ] {
        handler.process_one(DecodedPdu { pdu, serial: 1 });
    }

    let rows: Vec<_> = rx
        .try_iter()
        .map(|entry| {
            (
                entry.request.request,
                entry.request.pane_id,
                matches!(entry.status, Status::Refused),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("SendPaste", Some(1), false),
            ("SendPaste", Some(2), false),
            ("WriteToPane", Some(1), false),
            ("SendPaste", Some(1), true),
            ("SendPaste", Some(1), true),
            ("SetFocusedPane", Some(1), true),
            ("KillPane", Some(1), true),
        ]
    );
}

#[test]
fn a_reply_reports_a_new_pane_but_not_a_moved_one() {
    let (mut log, rx) = output(8);
    let opened = Ok(Pdu::SpawnResponse(SpawnResponse {
        pane_id: 8,
        tab_id: 9,
        window_id: 10,
        size: Default::default(),
    }));
    for move_pane_id in [None, Some(8)] {
        let split = Pdu::SplitPane(SplitPane {
            pane_id: 7,
            move_pane_id,
            domain: Default::default(),
            split_request: Default::default(),
            command: None,
            command_dir: None,
        });
        log.begin(&split, false).unwrap().finish(&opened);
    }
    let entries: Vec<_> = rx.try_iter().map(|entry| entry.status).collect();
    assert!(matches!(
        entries.as_slice(),
        [
            Status::Taken,
            Status::Opened { new_pane_id: 8 },
            Status::Taken
        ]
    ));
}

#[test]
fn a_full_queue_and_a_failed_write_are_counted_on_the_next_line() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("log.jsonl");
    let (mut log, rx) = output(1);
    let lost = Arc::clone(&log.queue.lost);
    for id in 0..4 {
        log.begin(&close(id), false).unwrap();
    }
    assert_eq!(lost.load(Ordering::Relaxed), 3);
    drop(log);
    // A directory cannot be opened for append, even by a privileged test.
    write_entries(rx, &lost, dir.path());
    assert_eq!(lost.load(Ordering::Relaxed), 4);
    let (tx, rx) = sync_channel(2);
    let queue = Queue {
        tx,
        lost: Arc::clone(&lost),
    };
    let mut log = RequestLog::with_queue(
        Endpoint::TlsPeer("127.0.0.1:1234".parse().unwrap()),
        vec![],
        queue,
    );
    log.begin(&close(4), false).unwrap();
    log.begin(&close(5), false).unwrap();
    drop(log);
    write_entries(rx, &lost, &path);
    let rows = read(&path);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["dropped"], 4);
    assert_eq!(rows[0]["tls_peer"], "127.0.0.1:1234");
    assert!(rows[0].get("processes").is_none());
    assert!(rows[1].get("dropped").is_none());
}

#[test]
fn the_first_write_creates_the_runtime_directory() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("share/wezterm");
    let path = runtime.join("log.jsonl");
    let (mut log, rx) = output(1);
    log.begin(&close(42), false).unwrap();
    assert!(!runtime.exists());
    append(&path, &rx.try_recv().unwrap()).unwrap();
    assert_eq!(read(&path)[0]["pane_id"], 42);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(runtime).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
}

#[test]
fn rotation_keeps_two_private_files_and_whole_lines() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("log.jsonl");
    let previous = dir.path().join("log.jsonl.1");
    let (mut log, rx) = output(1);
    log.begin(&close(42), false).unwrap();
    let entry = rx.try_recv().unwrap();
    let bytes = serde_json::to_vec(&entry).unwrap().len() as u64 + 1;
    fs::write(&previous, "older").unwrap();
    File::create(&path)
        .unwrap()
        .set_len(5_000_000 - bytes)
        .unwrap();
    append(&path, &entry).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().len(), 5_000_000);
    append(&path, &entry).unwrap();
    assert_eq!(fs::metadata(&previous).unwrap().len(), 5_000_000);
    assert_eq!(fs::metadata(&path).unwrap().len(), bytes);
    assert_eq!(read(&path)[0]["pane_id"], 42);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    #[cfg(unix)]
    for file in [path, previous] {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn the_socket_identifies_the_peer_and_stops_at_this_server() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sock");
    let listener = wezterm_uds::UnixListener::bind(&path).unwrap();
    let _client = UnixStream::connect(&path).unwrap();
    let (server, _) = listener.accept().unwrap();
    let chain = processes(&server);
    assert_eq!(chain.len(), 1);
    assert_eq!(chain[0].pid, std::process::id());
    assert!(chain[0].start.unwrap() > 0);
    assert_eq!(
        chain[0].executable.as_ref().unwrap().0,
        std::env::current_exe().unwrap()
    );
}

#[cfg(unix)]
#[test]
fn an_unusual_path_does_not_lose_a_line_or_redirect_the_log() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target");
    let link = dir.path().join("link");
    let hard = dir.path().join("hard");
    let (mut log, rx) = output(1);
    let path = OsStr::from_bytes(b"socket-\xff");
    Arc::get_mut(&mut log.source).unwrap().endpoint = Endpoint::Socket(LogPath(path.into()));
    log.begin(&close(1), false).unwrap();
    let entry = rx.try_recv().unwrap();
    append(&target, &entry).unwrap();
    assert_eq!(read(&target)[0]["socket"], path.to_string_lossy().as_ref());
    symlink(&target, &link).unwrap();
    assert!(append(&link, &entry).is_err());
    fs::hard_link(&target, &hard).unwrap();
    assert!(append(&hard, &entry).is_err());
    assert_eq!(read(&target).len(), 1);
}
