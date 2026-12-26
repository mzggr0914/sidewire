use super::*;
use sidewire_protocol::{VERSION, capabilities};
use tokio::{
    io::DuplexStream,
    time::{Duration, timeout},
};

async fn fixture(id: u8) -> (DeviceSession, TcpStream) {
    with_capabilities(id, capabilities::CORE | capabilities::STREAM_CANCEL).await
}

async fn with_capabilities(id: u8, capabilities: u64) -> (DeviceSession, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local = listener.local_addr().unwrap();
    let (client, peer) = tokio::join!(TcpStream::connect(local), listener.accept());
    peer.as_ref().unwrap().0.set_nodelay(true).unwrap();
    client.as_ref().unwrap().set_nodelay(true).unwrap();
    let session = DeviceSession {
        id: DeviceId([id; 16]),
        name: format!("device-{id}"),
        peer: local.to_string(),
        mode: ConnectionMode::Inbound,
        device_ip: local.ip(),
        local_ip: local.ip(),
        transport: DeviceTransport::new(client.unwrap(), None, VERSION, capabilities),
        security: SecurityMode::Secure,
        shared_secret: Some([id; 32]),
        capabilities,
        protocol: VERSION,
    };
    (session, peer.unwrap().0)
}

async fn response(stream: &mut BufReader<DuplexStream>) -> ControlResponse {
    let mut line = String::new();
    stream.read_line(&mut line).await.unwrap();
    serde_json::from_str(&line).unwrap()
}

async fn request(session: &DeviceSession, req: ControlRequest) -> BufReader<DuplexStream> {
    let (mut cli, server) = tokio::io::duplex(8192);
    let devices = Arc::new(RwLock::new(HashMap::from([(session.id, session.clone())])));
    tokio::spawn(handle_control(server, devices));
    let mut line = serde_json::to_vec(&req).unwrap();
    line.push(b'\n');
    cli.write_all(&line).await.unwrap();
    BufReader::new(cli)
}

#[tokio::test]
async fn progress_precedes_success_and_disconnect_discards_partial_pull() {
    timeout(Duration::from_secs(6), async {
        let (session, mut peer) = fixture(1).await;
        let dir = std::env::temp_dir().join(format!("sidewire-io-{}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("피아노 타일.apks");
        std::fs::write(&path, b"old").unwrap();
        for mode in ["cancel", "short", "oversize", "finish"] {
            let mut cli = request(
                &session,
                ControlRequest::Pull {
                    progress: true,
                    device: None,
                    remote: "r".into(),
                    local: path.to_string_lossy().into_owned(),
                    run_as: RunAs::Shell,
                },
            )
            .await;
            let frame_id = read_frame(&mut peer).await.unwrap().stream_id;
            write_frame(
                &mut peer,
                &frame(FrameKind::FileMeta, frame_id, &FileMeta { size: 6 }).unwrap(),
            )
            .await
            .unwrap();
            write_raw_frame(&mut peer, FrameKind::FileChunk, frame_id, b"new")
                .await
                .unwrap();
            while !matches!(
                response(&mut cli).await,
                ControlResponse::Progress { bytes: 3, total: 6 }
            ) {}
            assert_eq!(std::fs::read(&path).unwrap(), b"old");
            if mode == "oversize" {
                write_raw_frame(&mut peer, FrameKind::FileChunk, frame_id, b"1234")
                    .await
                    .unwrap();
                assert!(matches!(
                    response(&mut cli).await,
                    ControlResponse::Error { .. }
                ));
                assert_eq!(
                    read_frame(&mut peer).await.unwrap().kind,
                    FrameKind::StreamCancel
                );
            } else if mode == "cancel" {
                drop(cli);
                assert_eq!(
                    read_frame(&mut peer).await.unwrap().kind,
                    FrameKind::StreamCancel
                );
            } else {
                if mode == "finish" {
                    write_raw_frame(&mut peer, FrameKind::FileChunk, frame_id, b"123")
                        .await
                        .unwrap();
                }
                write_raw_frame(&mut peer, FrameKind::FileEnd, frame_id, &[])
                    .await
                    .unwrap();
                loop {
                    match response(&mut cli).await {
                        ControlResponse::Progress { .. } => continue,
                        ControlResponse::Ok { .. } => assert_eq!(mode, "finish"),
                        ControlResponse::Error { .. } => assert_eq!(mode, "short"),
                        other => panic!("{other:?}"),
                    }
                    break;
                }
            }
            let expected: &[u8] = if mode == "finish" { b"new123" } else { b"old" };
            assert_eq!(std::fs::read(&path).unwrap(), expected);
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        }
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn push_waits_for_file_end_after_reporting_bytes() {
    timeout(Duration::from_secs(5), async {
        let (session, mut peer) = fixture(2).await;
        let path = std::env::temp_dir().join(format!("sidewire-send-{}", rand::random::<u64>()));
        std::fs::write(&path, b"test").unwrap();
        let mut cli = request(
            &session,
            ControlRequest::Push {
                progress: true,
                device: None,
                remote: "r".into(),
                local: path.to_string_lossy().into_owned(),
                run_as: RunAs::Shell,
            },
        )
        .await;
        let id = read_frame(&mut peer).await.unwrap().stream_id;
        write_frame(
            &mut peer,
            &frame(FrameKind::FileMeta, id, &FileMeta { size: 0 }).unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(read_frame(&mut peer).await.unwrap().payload, b"test");
        assert_eq!(
            read_frame(&mut peer).await.unwrap().kind,
            FrameKind::FileEnd
        );
        while !matches!(
            response(&mut cli).await,
            ControlResponse::Progress { bytes: 4, total: 4 }
        ) {}
        write_raw_frame(&mut peer, FrameKind::FileEnd, id, &[])
            .await
            .unwrap();
        assert!(matches!(
            response(&mut cli).await,
            ControlResponse::Ok { .. }
        ));
        std::fs::remove_file(path).unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn unpair_closes_one_transport_and_live_reverse_tunnel() {
    timeout(Duration::from_secs(5), async {
        let (a, mut peer) = fixture(3).await;
        let (b, _other) = fixture(4).await;
        let sessions = Arc::new(RwLock::new(HashMap::from([
            (a.id, a.clone()),
            (b.id, b.clone()),
        ])));
        let host = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = host.local_addr().unwrap().port();
        let (started, endpoint) = tokio::join!(start_reverse(&a, 12345, port), async {
            let frame_in = read_frame(&mut peer).await.unwrap();
            let req: ProxyStartRequest = decode(&frame_in.payload).unwrap();
            let ack = ProxyStartAck {
                id: req.id,
                bound: req.bind,
            };
            write_frame(
                &mut peer,
                &frame(FrameKind::ProxyStartAck, frame_in.stream_id, &ack).unwrap(),
            )
            .await
            .unwrap();
            req.target
        });
        started.unwrap();
        let mut socket = TcpStream::connect(&endpoint).await.unwrap();
        let (mut target, _) = host.accept().await.unwrap();
        let closed = process_control(ControlRequest::Unpair { id: a.id }, &sessions, None).await;
        assert!(matches!(closed, ControlResponse::Ok { .. }));
        assert!(a.transport.is_closed());
        assert!(!b.transport.is_closed());
        assert_eq!(sessions.read().await.len(), 1);
        assert!(target.read_u8().await.is_err());
        assert!(socket.read_u8().await.is_err());
        assert!(TcpStream::connect(&endpoint).await.is_err());
    })
    .await
    .unwrap();
}

#[test]
fn legacy_clients_do_not_receive_progress() {
    let req: ControlRequest =
        serde_json::from_str(r#"{"op":"pull","local":"out","remote":"in","run_as":"shell"}"#)
            .unwrap();
    assert!(matches!(
        req,
        ControlRequest::Pull {
            progress: false,
            ..
        }
    ));
}

#[tokio::test]
#[ignore = "writes and reads a 1 GiB temporary file over loopback"]
async fn large_file_round_trip() -> Result<()> {
    const BLOCKS: usize = 4096;
    const SIZE: u64 = (BLOCKS * FILE_BUFFER_SIZE) as u64;
    let (session, mut peer) = with_capabilities(5, capabilities::ALL).await;
    let path = std::env::temp_dir().join(format!("sidewire-large-{:032x}", rand::random::<u128>()));
    let local = path.to_str().unwrap();
    let progress = FileProgress::default();
    let result = timeout(Duration::from_secs(180), async {
        let source = async {
            let id = read_frame(&mut peer).await?.stream_id;
            write_frame(
                &mut peer,
                &frame(FrameKind::FileMeta, id, &FileMeta { size: SIZE })?,
            )
            .await?;
            let mut digest = blake3::Hasher::new();
            let mut block = vec![7u8; FILE_BUFFER_SIZE];
            let mut credit = 0;
            for i in 0..BLOCKS {
                if credit < FILE_BUFFER_SIZE {
                    let (kind, bytes) =
                        FlowKind::decode_window_update(&read_frame(&mut peer).await?)?;
                    assert_eq!(kind, FlowKind::File);
                    credit += bytes as usize;
                }
                block[..8].copy_from_slice(&(i as u64).to_le_bytes());
                digest.update(&block);
                write_raw_frame(&mut peer, FrameKind::FileChunk, id, &block).await?;
                credit -= block.len();
            }
            write_raw_frame(&mut peer, FrameKind::FileEnd, id, &[]).await?;
            Ok::<_, anyhow::Error>(digest.finalize())
        };
        let (size, expected) = tokio::try_join!(
            remote_pull(
                &session,
                "source".into(),
                local,
                RunAs::Shell,
                Some(&progress)
            ),
            source
        )?;
        assert_eq!(size, SIZE);
        assert_eq!(progress.bytes.load(Ordering::Relaxed), SIZE);
        let sink = async {
            let request = loop {
                let frame = read_frame(&mut peer).await?;
                if frame.kind == FrameKind::PushRequest {
                    break frame;
                }
                assert_eq!(frame.kind, FrameKind::StreamWindowUpdate);
            };
            let id = request.stream_id;
            write_frame(
                &mut peer,
                &frame(FrameKind::FileMeta, id, &FileMeta { size: 0 })?,
            )
            .await?;
            let mut credit = 0;
            let mut digest = blake3::Hasher::new();
            loop {
                if credit == 0 {
                    credit = FILE_FLOW_WINDOW;
                    write_frame(&mut peer, &FlowKind::File.window_update(id, credit as u32)?)
                        .await?;
                }
                let input = read_frame(&mut peer).await?;
                if input.kind == FrameKind::FileEnd {
                    break;
                }
                assert_eq!(input.kind, FrameKind::FileChunk);
                digest.update(&input.payload);
                credit -= input.payload.len();
            }
            write_raw_frame(&mut peer, FrameKind::FileEnd, id, &[]).await?;
            Ok::<_, anyhow::Error>(digest.finalize())
        };
        let progress = FileProgress::default();
        let (sent, digest) = tokio::try_join!(
            remote_push(
                &session,
                local,
                "destination".into(),
                RunAs::Shell,
                Some(&progress)
            ),
            sink
        )?;
        assert_eq!(sent, SIZE);
        assert_eq!(progress.bytes.load(Ordering::Relaxed), SIZE);
        assert_eq!(digest, expected);
        Ok::<(), anyhow::Error>(())
    })
    .await;
    let _ = std::fs::remove_file(path);
    result?
}
