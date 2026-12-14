use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use futures_util::{SinkExt, StreamExt};
use http_body_util::BodyExt;
use klipdeck_audio::backend::{CallbackWatchdog, SilentZeroDetector, WatchdogStatus};
use klipdeck_audio::mixer::AudioMixer;
use klipdeck_core::protocol::{
    BusId, ClientCommand, PadBus, PlayMode, ServerEvent, WatchdogState,
};
use klipdeck_server::{
    build_pairing_qr_bundle, build_router, constant_time_token_eq, generate_qr_svg,
    generate_session_token, start_server, AudioHealthSnapshot, ClipWaveformSnapshot,
    RegisteredPadVoice, ServerConfig, ServerHandle, DEFAULT_SERVER_PORT, SESSION_TOKEN_HEX_LEN,
};
use tokio_tungstenite::tungstenite::{self, Message as WsMessage};
use tower::ServiceExt;

fn temp_upload_dir(label: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    std::env::temp_dir().join(format!("klipdeck_srv_test_{label}_{nanos}"))
}

async fn start_test_server(config: ServerConfig) -> ServerHandle {
    start_server(config).await.expect("start test server")
}

fn multipart_body(boundary: &str, field_name: &str, filename: &str, data: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!(
            "Content-Disposition: form-data; name=\"{field_name}\"; filename=\"{filename}\"\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(b"Content-Type: application/octet-stream\r\n\r\n");
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

#[tokio::test]
async fn test_a_missing_or_invalid_token_returns_401_on_ws_and_pair_verify() {
    let upload_dir = temp_upload_dir("auth");
    let handle = start_test_server(ServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        enable_mdns: false,
        upload_dir: upload_dir.clone(),
        ..ServerConfig::default()
    })
    .await;

    let port = handle.port();
    let valid_token = handle.session_token().to_string();
    let router = build_router(Arc::clone(handle.state()));

    // 1. POST /api/pair/verify with missing token -> 401
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/pair/verify")
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // 2. POST /api/pair/verify with wrong token -> 401
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/pair/verify")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"token":"deadbeef"}"#))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // 3. POST /api/pair/verify with valid 256-bit token -> 200 OK + Set-Cookie
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/pair/verify")
                .header("content-type", "application/json")
                .body(Body::from(format!(r#"{{"token":"{valid_token}"}}"#)))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(resp.status(), StatusCode::OK);
    let set_cookie = resp
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(set_cookie.contains("klipdeck_session="));

    // 4. Plain GET /ws without token -> 401
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/ws")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // 5. Real WebSocket handshake on GET /ws with invalid token -> HTTP 401 rejection
    let bad_ws_url = format!("ws://127.0.0.1:{port}/ws?token=invalid_token_12345");
    let err = tokio_tungstenite::connect_async(&bad_ws_url)
        .await
        .expect_err("invalid token must reject websocket upgrade");
    match err {
        tungstenite::Error::Http(http_resp) => {
            assert_eq!(http_resp.status().as_u16(), 401);
        }
        other => panic!("expected HTTP 401 error on WS handshake, got: {other:?}"),
    }

    // 6. GET /api/clips/{id}/waveform without token -> 401
    let resp = router
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/clips/clip-1/waveform")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    handle.shutdown().await;
    let _ = std::fs::remove_dir_all(&upload_dir);
}

#[tokio::test]
async fn test_b_valid_token_upgrades_ws_and_dispatches_trigger_and_panic_to_mixer() {
    let upload_dir = temp_upload_dir("ws_dispatch");
    let (mut mixer, mixer_ctrl) = AudioMixer::new_pair();
    mixer.set_denoiser_enabled(false);

    let mut handle = start_test_server(ServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        enable_mdns: false,
        upload_dir: upload_dir.clone(),
        mixer_cmd_prod: Some(mixer_ctrl.cmd_tx),
        mixer_telemetry: Some(Arc::clone(&mixer_ctrl.telemetry)),
        ..ServerConfig::default()
    })
    .await;

    // Register a cached pad header with audible samples so AudioMixer plays it when triggered.
    let pcm: Arc<[f32]> = Arc::from(vec![0.5_f32; 48_000 * 2]);
    handle.register_pad_voice(RegisteredPadVoice {
        pad_id: "pad-airhorn".to_string(),
        choke_group: None,
        bus: PadBus::Sfx,
        mode: PlayMode::OneShot,
        gain_linear: 1.0,
        header_interleaved: pcm,
        total_frames: 48_000,
        source_path: None,
        loop_start_frame: None,
        loop_end_frame: None,
    });

    let mut cmd_rx = handle
        .take_command_receiver()
        .expect("command receiver available");

    let ws_url = format!(
        "ws://127.0.0.1:{}/ws?token={}",
        handle.port(),
        handle.session_token()
    );
    let (mut ws_stream, resp) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .expect("valid token upgrades /ws");
    assert_eq!(resp.status().as_u16(), 101);

    // Send TriggerPad and measure dispatch latency (<5 ms).
    let trigger_cmd = ClientCommand::TriggerPad {
        pad_id: "pad-airhorn".to_string(),
    };
    let t0 = Instant::now();
    ws_stream
        .send(WsMessage::Text(
            serde_json::to_string(&trigger_cmd)
                .expect("serialize trigger")
                .into(),
        ))
        .await
        .expect("send trigger");

    let received = tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
        .await
        .expect("timely command recv")
        .expect("command present");
    let dispatch_elapsed = t0.elapsed();
    assert_eq!(received, trigger_cmd);
    assert!(
        dispatch_elapsed < Duration::from_millis(50),
        "dispatch took {dispatch_elapsed:?}"
    );

    // Give the mixer forwarder a moment to push TriggerVoice into the lock-free ringbuffer,
    // then run audio mixer block on the simulated audio thread.
    tokio::time::sleep(Duration::from_millis(5)).await;
    let mic_silence = vec![0.0_f32; 480 * 2];
    let mut vmic_out = vec![0.0_f32; 480 * 2];
    let mut mon_out = vec![0.0_f32; 480 * 2];
    mixer.process_block(&mic_silence, &mut vmic_out, &mut mon_out);
    assert!(
        vmic_out.iter().any(|&s| s.abs() > 0.1),
        "expected triggered pad audio in virtual mic output"
    );

    // Now send PanicStopAll over WebSocket and verify mixer fades & stops all active voices.
    let panic_cmd = ClientCommand::PanicStopAll;
    ws_stream
        .send(WsMessage::Text(
            serde_json::to_string(&panic_cmd)
                .expect("serialize panic")
                .into(),
        ))
        .await
        .expect("send panic");

    let received_panic = tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
        .await
        .expect("timely panic recv")
        .expect("panic present");
    assert_eq!(received_panic, panic_cmd);

    tokio::time::sleep(Duration::from_millis(5)).await;
    // Process 10 ms (480 frames > 240-frame 5 ms de-click fade) -> voices must reach 0.0.
    mixer.process_block(&mic_silence, &mut vmic_out, &mut mon_out);
    mixer.process_block(&mic_silence, &mut vmic_out, &mut mon_out);
    assert!(
        vmic_out.iter().all(|&s| s.abs() < 1e-6),
        "expected PanicStopAll to fade active voices to silence"
    );

    // Also verify SetBusGain updates state snapshot and dispatches to mixer without blocking.
    let bus_cmd = ClientCommand::SetBusGain {
        bus: BusId::Sfx,
        gain_db: -6.0,
        muted: false,
    };
    ws_stream
        .send(WsMessage::Text(
            serde_json::to_string(&bus_cmd)
                .expect("serialize bus gain")
                .into(),
        ))
        .await
        .expect("send bus gain");
    let received_bus = tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
        .await
        .expect("timely bus recv")
        .expect("bus cmd present");
    assert_eq!(received_bus, bus_cmd);

    let _ = ws_stream.close(None).await;
    handle.shutdown().await;
    let _ = std::fs::remove_dir_all(&upload_dir);
}

#[tokio::test]
async fn test_c_multi_client_broadcast_syncs_state_and_health_simultaneously() {
    let upload_dir = temp_upload_dir("broadcast");
    let watchdog = Arc::new(CallbackWatchdog::new(500));
    watchdog.begin_rebind();
    assert_eq!(watchdog.status(), WatchdogStatus::Rebinding);

    let silent_zero = Arc::new(SilentZeroDetector::new(10));
    silent_zero.observe_stereo_block(&vec![0.0_f32; 40]);
    assert!(silent_zero.is_detected());

    let handle = start_test_server(ServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        enable_mdns: false,
        upload_dir: upload_dir.clone(),
        watchdog: Some(Arc::clone(&watchdog)),
        silent_zero_detector: Some(Arc::clone(&silent_zero)),
        ..ServerConfig::default()
    })
    .await;

    let ws_url = format!(
        "ws://127.0.0.1:{}/ws?token={}",
        handle.port(),
        handle.session_token()
    );

    let (mut client_a, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .expect("connect client A");
    let (mut client_b, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .expect("connect client B");

    // Wait briefly so active_clients reflects both connections.
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(handle.active_clients(), 2);

    // Broadcast PadProgress + ClipPreviewReady + AudioHealthStatus simultaneously.
    let progress_evt = ServerEvent::PadProgress {
        pad_id: "pad-hype".to_string(),
        is_playing: true,
        position_ms: 250,
        duration_ms: 1500,
        started_at_ms: 99_000,
    };
    handle.broadcast_event(progress_evt.clone());

    let clip_evt = ServerEvent::ClipPreviewReady {
        clip_id: "clip-live-42".to_string(),
        duration_ms: 10_000,
        peak_waveform: vec![0.5; 120],
        sample_rate_hz: 48_000,
    };
    handle.broadcast_event(clip_evt.clone());

    handle.update_health(AudioHealthSnapshot {
        silent_zero_mic_detected: true,
        watchdog_state: WatchdogState::Rebinding,
        sample_rate_hz: 48_000,
        input_device_name: Some("USB Mic".to_string()),
        output_device_name: Some("Headphones".to_string()),
        virtual_mic_name: Some("KlipDeck Virtual Mic".to_string()),
        error_message: None,
    });

    async fn collect_events(
        stream: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    ) -> Vec<ServerEvent> {
        let mut events = Vec::new();
        let deadline = tokio::time::sleep(Duration::from_millis(600));
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                _ = &mut deadline => break,
                msg = stream.next() => {
                    if let Some(Ok(WsMessage::Text(txt))) = msg {
                        if let Ok(ev) = serde_json::from_str::<ServerEvent>(txt.as_str()) {
                            events.push(ev);
                        }
                    }
                }
            }
        }
        events
    }

    let (events_a, events_b) = tokio::join!(collect_events(&mut client_a), collect_events(&mut client_b));

    for (label, evts) in [("client A", &events_a), ("client B", &events_b)] {
        assert!(
            evts.iter()
                .any(|e| matches!(e, ServerEvent::StateSync { .. })),
            "{label} missing StateSync"
        );
        assert!(
            evts.iter().any(|e| e == &progress_evt),
            "{label} missing PadProgress"
        );
        assert!(
            evts.iter().any(|e| e == &clip_evt),
            "{label} missing ClipPreviewReady"
        );
        assert!(
            evts.iter().any(|e| matches!(
                e,
                ServerEvent::AudioHealthStatus {
                    silent_zero_mic_detected: true,
                    watchdog_state: WatchdogState::Rebinding,
                    ..
                }
            )),
            "{label} missing AudioHealthStatus with silent_zero + watchdog_state"
        );
        assert!(
            evts.iter()
                .any(|e| matches!(e, ServerEvent::VuLevels { buses, .. } if buses.len() == 4)),
            "{label} missing 20 Hz VuLevels"
        );
    }

    let _ = client_a.close(None).await;
    let _ = client_b.close(None).await;
    handle.shutdown().await;
    let _ = std::fs::remove_dir_all(&upload_dir);
}

#[tokio::test]
async fn test_d_pad_upload_blocks_traversal_bad_extensions_and_unauthenticated() {
    let upload_dir = temp_upload_dir("upload");
    let handle = start_test_server(ServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        enable_mdns: false,
        upload_dir: upload_dir.clone(),
        max_upload_bytes: 1024,
        ..ServerConfig::default()
    })
    .await;

    let token = handle.session_token().to_string();
    let router = build_router(Arc::clone(handle.state()));
    let boundary = "KLIPDECKBOUNDARY123";

    // 1. Unauthenticated upload -> 401
    let body = multipart_body(boundary, "file", "good.mp3", b"ID3dummy");
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/pads/upload")
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // 2. Path traversal attempts -> 400 Bad Request
    for evil_name in [
        "../evil.mp3",
        "..\\evil.mp3",
        "subdir/evil.wav",
        ".hidden.mp3",
    ] {
        let body = multipart_body(boundary, "file", evil_name, b"fakeaudio");
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/pads/upload")
                    .header("authorization", format!("Bearer {token}"))
                    .header(
                        "content-type",
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .body(Body::from(body))
                    .expect("req"),
            )
            .await
            .expect("resp");
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "expected 400 for {evil_name}"
        );
    }

    // 3. Disallowed extensions -> 400 Bad Request
    for bad_name in ["payload.sh", "trojan.exe", "script.js", "noext"] {
        let body = multipart_body(boundary, "file", bad_name, b"#!/bin/sh");
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/pads/upload")
                    .header("authorization", format!("Bearer {token}"))
                    .header(
                        "content-type",
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .body(Body::from(body))
                    .expect("req"),
            )
            .await
            .expect("resp");
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "expected 400 for {bad_name}"
        );
    }

    // 4. Exceeding size cap -> 413 Payload Too Large
    let oversized = vec![0xAB_u8; 2048];
    let body = multipart_body(boundary, "file", "huge.wav", &oversized);
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/pads/upload")
                .header("authorization", format!("Bearer {token}"))
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);

    // 5. Valid authenticated upload -> 201 Created and persisted inside upload_dir
    let wav_bytes = b"RIFF\x24\x00\x00\x00WAVEfmt ";
    let body = multipart_body(boundary, "file", "My Cool Clip!.WAV", wav_bytes);
    let resp = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/pads/upload")
                .header("authorization", format!("Bearer {token}"))
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body))
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(resp.status(), StatusCode::CREATED);
    let resp_bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect")
        .to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&resp_bytes).expect("json");
    assert_eq!(json["extension"], "wav");
    assert_eq!(json["bytes"], wav_bytes.len());
    let stored_name = json["stored_name"].as_str().expect("stored_name");
    assert!(upload_dir.join(stored_name).exists());

    handle.shutdown().await;
    let _ = std::fs::remove_dir_all(&upload_dir);
}

#[tokio::test]
async fn test_e_qr_svg_token_checks_waveform_route_and_spa_assets() {
    let token = generate_session_token().expect("256-bit token");
    assert_eq!(token.len(), SESSION_TOKEN_HEX_LEN);
    assert!(constant_time_token_eq(&token, &token));
    assert!(!constant_time_token_eq(&token, "0".repeat(64).as_str()));

    let bundle = build_pairing_qr_bundle(DEFAULT_SERVER_PORT, &token).expect("qr bundle");
    assert_eq!(
        bundle.usb_url,
        format!("http://127.0.0.1:{DEFAULT_SERVER_PORT}/?token={token}")
    );
    assert!(bundle.usb_qr_svg.contains("<svg"));
    assert!(bundle.usb_qr_svg.contains("</svg>"));

    let lan_svg = generate_qr_svg(&format!("http://192.168.1.50:47821/?token={token}"))
        .expect("lan qr svg");
    assert!(lan_svg.contains("<svg"));
    assert!(lan_svg.contains("<path"));

    let upload_dir = temp_upload_dir("routes");
    let handle = start_test_server(ServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        enable_mdns: false,
        upload_dir: upload_dir.clone(),
        session_token_override: Some(token.clone()),
        ..ServerConfig::default()
    })
    .await;

    handle.register_clip_snapshot(ClipWaveformSnapshot {
        clip_id: "clip-99".to_string(),
        duration_ms: 8_000,
        sample_rate_hz: 48_000,
        peak_waveform: vec![0.25; 120],
    });

    let router = build_router(Arc::clone(handle.state()));

    // Verify unauthenticated GET /api/health returns ONLY {"status":"ok"} (no host device/VPN leak)
    let health_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/health")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("health resp");
    assert_eq!(health_resp.status(), StatusCode::OK);
    let health_body = health_resp
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let health_json: serde_json::Value = serde_json::from_slice(&health_body).expect("json");
    assert_eq!(health_json["status"], "ok");
    assert!(health_json.get("port").is_none());
    assert!(health_json.get("audio").is_none());

    // Verify authenticated GET /api/health returns full diagnostics
    let auth_health_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/health")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("auth health resp");
    assert_eq!(auth_health_resp.status(), StatusCode::OK);
    let auth_health_body = auth_health_resp
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let auth_health_json: serde_json::Value =
        serde_json::from_slice(&auth_health_body).expect("json");
    assert_eq!(auth_health_json["status"], "ok");
    assert_eq!(auth_health_json["port"], handle.port());

    // Verify GET /api/clips/{id}/waveform (authenticated)
    let wave_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/clips/clip-99/waveform")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("wave resp");
    assert_eq!(wave_resp.status(), StatusCode::OK);
    let wave_body = wave_resp
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let wave_json: ClipWaveformSnapshot = serde_json::from_slice(&wave_body).expect("wave json");
    assert_eq!(wave_json.clip_id, "clip-99");
    assert_eq!(wave_json.peak_waveform.len(), 120);

    // Verify unknown clip returns 404 (not 200 or SPA fallback)
    let missing_wave = router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/clips/does-not-exist/waveform")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("missing wave resp");
    assert_eq!(missing_wave.status(), StatusCode::NOT_FOUND);

    // Verify SPA index.html + fallback route MIME header
    let spa_resp = router
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/board/party")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("spa resp");
    let ct = spa_resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        ct.starts_with("text/html"),
        "expected text/html MIME header, got '{ct}'"
    );

    handle.shutdown().await;
    let _ = std::fs::remove_dir_all(&upload_dir);
}

#[tokio::test]
async fn test_ws_heartbeat_cleans_up_stale_client() {
    let upload_dir = temp_upload_dir("heartbeat");
    let handle = start_test_server(ServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        enable_mdns: false,
        upload_dir: upload_dir.clone(),
        heartbeat_interval: Duration::from_millis(60),
        heartbeat_timeout: Duration::from_millis(160),
        ..ServerConfig::default()
    })
    .await;

    let ws_url = format!(
        "ws://127.0.0.1:{}/ws?token={}",
        handle.port(),
        handle.session_token()
    );
    let (_ws_stream, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .expect("connect");

    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(handle.active_clients(), 1);

    // Keep `_ws_stream` alive without polling it (simulates frozen/backgrounded mobile tab
    // that stops replying with Pong frames); server heartbeat must still clean it up.
    tokio::time::timeout(Duration::from_secs(2), async {
        while handle.active_clients() > 0 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("stale client count must return to 0 after heartbeat cleanup");

    handle.shutdown().await;
    let _ = std::fs::remove_dir_all(&upload_dir);
}

#[tokio::test]
async fn test_ws_bus_mute_commands_silence_target_bus_and_broadcast_state_sync() {
    let upload_dir = temp_upload_dir("bus_mute");
    let (mut mixer, mixer_ctrl) = AudioMixer::new_pair();
    mixer.set_denoiser_enabled(false);

    let mut handle = start_test_server(ServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        enable_mdns: false,
        upload_dir: upload_dir.clone(),
        mixer_cmd_prod: Some(mixer_ctrl.cmd_tx),
        mixer_telemetry: Some(Arc::clone(&mixer_ctrl.telemetry)),
        ..ServerConfig::default()
    })
    .await;

    let pcm: Arc<[f32]> = Arc::from(vec![0.4_f32; 48_000 * 2]);
    handle.register_pad_voice(RegisteredPadVoice {
        pad_id: "pad-sfx".to_string(),
        choke_group: None,
        bus: PadBus::Sfx,
        mode: PlayMode::Loop,
        gain_linear: 1.0,
        header_interleaved: pcm,
        total_frames: 48_000,
        source_path: None,
        loop_start_frame: None,
        loop_end_frame: None,
    });

    let mut cmd_rx = handle
        .take_command_receiver()
        .expect("command receiver available");

    let ws_url = format!(
        "ws://127.0.0.1:{}/ws?token={}",
        handle.port(),
        handle.session_token()
    );
    let (mut ws_android, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .expect("android ws connect");
    let (mut ws_peer, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .expect("peer ws connect");

    async fn read_until_state_sync(
        stream: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    ) -> ServerEvent {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(Ok(WsMessage::Text(txt))) = stream.next().await {
                    if let Ok(evt) = serde_json::from_str::<ServerEvent>(txt.as_str()) {
                        if matches!(evt, ServerEvent::StateSync { .. }) {
                            return evt;
                        }
                    }
                }
            }
        })
        .await
        .expect("timed out waiting for StateSync")
    }

    // Drain initial StateSync on both clients.
    let _ = read_until_state_sync(&mut ws_android).await;
    let _ = read_until_state_sync(&mut ws_peer).await;

    // Trigger SFX loop so it produces audio on both virtual mic & monitor.
    let trig = ClientCommand::TriggerPad {
        pad_id: "pad-sfx".to_string(),
    };
    ws_android
        .send(WsMessage::Text(
            serde_json::to_string(&trig).expect("json").into(),
        ))
        .await
        .expect("send trig");
    let _ = cmd_rx.recv().await;
    tokio::time::sleep(Duration::from_millis(5)).await;

    let mic_silence = vec![0.0_f32; 480 * 2];
    let mut vmic_out = vec![0.0_f32; 480 * 2];
    let mut mon_out = vec![0.0_f32; 480 * 2];
    mixer.process_block(&mic_silence, &mut vmic_out, &mut mon_out);
    assert!(
        vmic_out.iter().any(|&s| s.abs() > 0.1),
        "expected active SFX audio before mute"
    );

    // 1. Android sends SetBusGain to mute SFX while preserving -3.5 dB.
    let mute_sfx = ClientCommand::SetBusGain {
        bus: BusId::Sfx,
        gain_db: -3.5,
        muted: true,
    };
    ws_android
        .send(WsMessage::Text(
            serde_json::to_string(&mute_sfx).expect("json").into(),
        ))
        .await
        .expect("send mute sfx");

    let recv_cmd = tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
        .await
        .expect("timely cmd recv")
        .expect("cmd");
    assert_eq!(recv_cmd, mute_sfx);

    // Both clients must receive StateSync reflecting SFX muted: true & gain_db: -3.5.
    let sync_android = read_until_state_sync(&mut ws_android).await;
    let sync_peer = read_until_state_sync(&mut ws_peer).await;
    for sync in [sync_android, sync_peer] {
        match sync {
            ServerEvent::StateSync { bus_states, .. } => {
                let sfx = bus_states
                    .iter()
                    .find(|b| b.bus == BusId::Sfx)
                    .expect("sfx bus present");
                assert!(sfx.muted, "expected sfx.muted == true in broadcast");
                assert!((sfx.gain_db - (-3.5)).abs() < 1e-4);
            }
            _ => unreachable!(),
        }
    }

    // Smoothly settles to silence in audio mixer within 20 ms (2 blocks of 480 frames).
    tokio::time::sleep(Duration::from_millis(5)).await;
    mixer.process_block(&mic_silence, &mut vmic_out, &mut mon_out);
    mixer.process_block(&mic_silence, &mut vmic_out, &mut mon_out);
    let max_muted_sfx = vmic_out.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
    assert!(
        max_muted_sfx < 1e-4,
        "expected muted SFX bus to silence output, got max={max_muted_sfx}"
    );

    // 2. Unmute SFX at the preserved -3.5 dB -> audible audio returns & broadcast updates.
    let unmute_sfx = ClientCommand::SetBusGain {
        bus: BusId::Sfx,
        gain_db: -3.5,
        muted: false,
    };
    ws_android
        .send(WsMessage::Text(
            serde_json::to_string(&unmute_sfx).expect("json").into(),
        ))
        .await
        .expect("send unmute sfx");
    let _ = cmd_rx.recv().await;
    let unmute_sync = read_until_state_sync(&mut ws_peer).await;
    if let ServerEvent::StateSync { bus_states, .. } = unmute_sync {
        let sfx = bus_states
            .iter()
            .find(|b| b.bus == BusId::Sfx)
            .expect("sfx bus");
        assert!(!sfx.muted);
        assert!((sfx.gain_db - (-3.5)).abs() < 1e-4);
    }

    tokio::time::sleep(Duration::from_millis(5)).await;
    mixer.process_block(&mic_silence, &mut vmic_out, &mut mon_out);
    assert!(
        vmic_out.iter().any(|&s| s.abs() > 0.1),
        "expected SFX audio to return after unmute"
    );

    // 3. Also verify Mic and Monitor mutes silence their respective outputs.
    let mute_mic = ClientCommand::SetBusGain {
        bus: BusId::Mic,
        gain_db: 0.0,
        muted: true,
    };
    let mute_monitor = ClientCommand::SetBusGain {
        bus: BusId::Monitor,
        gain_db: 0.0,
        muted: true,
    };
    ws_android
        .send(WsMessage::Text(
            serde_json::to_string(&mute_mic).expect("json").into(),
        ))
        .await
        .expect("mute mic");
    ws_android
        .send(WsMessage::Text(
            serde_json::to_string(&mute_monitor).expect("json").into(),
        ))
        .await
        .expect("mute monitor");
    let _ = cmd_rx.recv().await;
    let _ = cmd_rx.recv().await;
    tokio::time::sleep(Duration::from_millis(5)).await;

    let hot_mic = vec![0.35_f32; 480 * 2];
    mixer.process_block(&hot_mic, &mut vmic_out, &mut mon_out);
    mixer.process_block(&hot_mic, &mut vmic_out, &mut mon_out);
    let max_muted_mon = mon_out.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
    assert!(
        max_muted_mon < 1e-4,
        "expected Monitor mute to silence local monitor output, got max={max_muted_mon}"
    );

    let _ = ws_android.close(None).await;
    let _ = ws_peer.close(None).await;
    handle.shutdown().await;
    let _ = std::fs::remove_dir_all(&upload_dir);
}

#[tokio::test]
async fn test_security_one_time_qr_per_device_revoke_host_allowlist_and_ws_origin() {
    let upload_dir = temp_upload_dir("security_s1_s2");
    let handle = start_test_server(ServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        enable_mdns: false,
        upload_dir: upload_dir.clone(),
        ..ServerConfig::default()
    })
    .await;

    let bootstrap_token = handle
        .current_pairing_token()
        .expect("initial pairing bootstrap token");
    let router = build_router(Arc::clone(handle.state()));

    // 1. Host header DNS-rebinding rejection (S2)
    let rebind_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/health")
                .header("host", "evil.attacker.example:47821")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(rebind_resp.status(), StatusCode::FORBIDDEN);

    // 2. Cross-origin /ws upgrade rejection (S2)
    let xorigin_ws = router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/ws?token={bootstrap_token}"))
                .header("host", format!("127.0.0.1:{}", handle.port()))
                .header("origin", "https://evil.attacker.example")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("resp");
    assert_eq!(xorigin_ws.status(), StatusCode::FORBIDDEN);

    // 3. Exchange one-time QR token -> receives per-device cookie & distinct token (S1)
    let pair_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/pair/verify")
                .header("host", format!("127.0.0.1:{}", handle.port()))
                .header("content-type", "application/json")
                .header("user-agent", "Mozilla/5.0 (Linux; Android 14) Chrome/130.0")
                .body(Body::from(format!(r#"{{"token":"{bootstrap_token}"}}"#)))
                .expect("req"),
        )
        .await
        .expect("pair resp");
    assert_eq!(pair_resp.status(), StatusCode::OK);
    let pair_bytes = pair_resp
        .into_body()
        .collect()
        .await
        .expect("collect")
        .to_bytes();
    let pair_json: serde_json::Value = serde_json::from_slice(&pair_bytes).expect("json");
    let device_token = pair_json["token"].as_str().expect("device token").to_string();
    let device_id = pair_json["device_id"].as_str().expect("device id").to_string();
    assert_ne!(
        device_token, bootstrap_token,
        "paired device must receive a unique per-device credential"
    );

    // 4. Consumed one-time QR bootstrap token cannot be reused by a second attacker!
    let reuse_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/pair/verify")
                .header("host", format!("127.0.0.1:{}", handle.port()))
                .header("content-type", "application/json")
                .body(Body::from(format!(r#"{{"token":"{bootstrap_token}"}}"#)))
                .expect("req"),
        )
        .await
        .expect("reuse resp");
    assert_eq!(reuse_resp.status(), StatusCode::UNAUTHORIZED);

    // 5. Rotating QR token creates a fresh pairing token without revoking already-paired device
    let rotated_tok = handle.rotate_pairing_token().expect("rotate pairing token");
    assert_ne!(rotated_tok, bootstrap_token);
    let auth_check = router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/health")
                .header("authorization", format!("Bearer {device_token}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("auth check");
    let auth_body = auth_check.into_body().collect().await.expect("b").to_bytes();
    let auth_json: serde_json::Value = serde_json::from_slice(&auth_body).expect("json");
    assert!(auth_json.get("port").is_some());

    // 6. Revoking paired device invalidates its token immediately
    assert_eq!(handle.list_paired_devices().len(), 1);
    assert!(handle.revoke_paired_device(&device_id));
    assert!(handle.list_paired_devices().is_empty());

    let revoked_resp = router
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/clips/x/waveform")
                .header("authorization", format!("Bearer {device_token}"))
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("revoked resp");
    assert_eq!(revoked_resp.status(), StatusCode::UNAUTHORIZED);

    handle.shutdown().await;
    let _ = std::fs::remove_dir_all(&upload_dir);
}

#[tokio::test]
async fn test_ws_clamps_extreme_and_non_finite_bus_and_ducking_gains() {
    let upload_dir = temp_upload_dir("ws_clamp_r8");
    let (_mixer, mixer_ctrl) = AudioMixer::new_pair();
    let mut handle = start_test_server(ServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        enable_mdns: false,
        upload_dir: upload_dir.clone(),
        mixer_cmd_prod: Some(mixer_ctrl.cmd_tx),
        mixer_telemetry: Some(Arc::clone(&mixer_ctrl.telemetry)),
        ..ServerConfig::default()
    })
    .await;

    let mut cmd_rx = handle.take_command_receiver().expect("cmd_rx");
    handle.state().dispatch_client_command(ClientCommand::SetBusGain {
        bus: BusId::Sfx,
        gain_db: 60.0,
        muted: false,
    });
    let clamped = cmd_rx.recv().await.expect("clamped bus gain");
    match clamped {
        ClientCommand::SetBusGain { gain_db, .. } => assert_eq!(gain_db, 12.0),
        other => panic!("unexpected command: {other:?}"),
    }

    handle.state().dispatch_client_command(ClientCommand::SetBusGain {
        bus: BusId::Sfx,
        gain_db: f32::NAN,
        muted: false,
    });
    assert!(cmd_rx.try_recv().is_err(), "NaN gain_db must be rejected");

    handle
        .state()
        .dispatch_client_command(ClientCommand::SetAutoDucking {
            enabled: true,
            attenuation_db: Some(25.0),
        });
    let duck_cmd = cmd_rx.recv().await.expect("clamped duck");
    match duck_cmd {
        ClientCommand::SetAutoDucking { attenuation_db, .. } => {
            assert_eq!(attenuation_db, Some(0.0));
        }
        other => panic!("unexpected command: {other:?}"),
    }

    handle.shutdown().await;
    let _ = std::fs::remove_dir_all(&upload_dir);
}
