#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Especificación del supervisor de sesión con fakes de todos los puertos.

mod support;

use acta_audio::supervisor::{SupervisorConfig, SupervisorEvent, SupervisorHandle, spawn_with};
use acta_audio::writer::{SegmentWriter, SegmentWriterConfig, read_manifest};
use acta_core::detection::{Confidence, DetectionEvent, Participant, SpeakerSignal};
use acta_core::library::{MeetingStatus, MeetingStore};
use acta_core::processing::ProcessingStep;
use acta_core::recording::*;
use acta_core::screen::{CaptureReason, ScreenEvent};
use acta_core::settings::Settings;
use acta_core::time::UnixMs;
use acta_core::transcription::LivePartial;
use std::sync::Arc;
use std::time::Duration;
use support::*;
use tokio::sync::Notify;

fn config() -> SupervisorConfig {
    SupervisorConfig {
        tick: Duration::from_millis(30),
        stop_drain: Duration::from_millis(500),
    }
}

async fn start(rig: &Rig, settings: Settings) -> SupervisorHandle {
    spawn_with(rig.ports(), settings, config()).await.unwrap()
}

async fn wait_elapsed(h: &SupervisorHandle, ms: u64) {
    for _ in 0..250 {
        if h.snapshot().await.unwrap().elapsed_ms >= ms {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no se grabaron {ms} ms");
}

fn recording_id(s: &SessionState) -> acta_core::ids::MeetingId {
    match s {
        SessionState::Recording(r) => r.meeting_id,
        SessionState::Paused { recording, .. } => recording.meeting_id,
        other => panic!("no graba: {other:?}"),
    }
}

async fn detect_and_accept(rig: &Rig, h: &SupervisorHandle, rx: &mut tokio::sync::broadcast::Receiver<SupervisorEvent>) -> acta_core::ids::MeetingId {
    rig.detector.push(DetectionEvent::MeetingStarted { app: teams_app(), confidence: Confidence::High, at: T0 });
    let snap = wait_state(rx, "detected").await;
    let SessionState::Detected { prompt, .. } = snap.state else { unreachable!() };
    let snap = h
        .send(SessionEvent::PromptAnswered { prompt_id: prompt.id, answer: PromptAnswer::Accept, at: T0 })
        .await
        .unwrap();
    recording_id(&snap.state)
}

#[tokio::test]
async fn manual_recording_writes_both_tracks_then_processes_in_background() {
    let rig = Rig::new();
    let h = start(&rig, Settings::default()).await;
    let mut rx = h.subscribe();

    let snap = h.send(SessionEvent::StartRequested { app: None, at: T0 }).await.unwrap();
    let id = recording_id(&snap.state);
    let m = rig.store.meeting(id).expect("reunión creada");
    assert_eq!(m.status, MeetingStatus::Recording);
    assert_eq!(m.title, "Grabación");
    let req = rig.audio.requests.lock().unwrap()[0].clone();
    assert!(req.system.pids.is_empty() && req.system.bundle_ids.is_empty(), "manual = tap global");

    rig.audio.frames(Track::Mic, 0, 20, 1000);
    rig.audio.frames(Track::System, 0, 20, 1000);
    wait_for(&mut rx, |e| matches!(e, SupervisorEvent::Levels(_))).await;
    wait_elapsed(&h, 2_000).await;

    let snap = h.send(SessionEvent::StopRequested { reason: StopReason::User, at: T0.plus_ms(2_000) }).await.unwrap();
    assert_eq!(snap.state.name(), "processing", "parar encola el procesado");
    let manifest = read_manifest(&rig.layout, id).unwrap();
    assert_eq!(manifest.status, ManifestStatus::Stopped);
    for t in &manifest.tracks {
        assert_eq!(t.segments.iter().map(|s| s.samples).sum::<u64>(), 32_000, "{:?}", t.track);
    }
    wait_for(&mut rx, |e| matches!(e, SupervisorEvent::MeetingUpdated(u) if u.status == MeetingStatus::Ready)).await;
    wait_state(&mut rx, "ready").await;
    let runs = rig.pipeline.runs.lock().unwrap().clone();
    assert_eq!(runs, vec![(id, ProcessingStep::ORDER.to_vec())]);
    let m = rig.store.meeting(id).unwrap();
    assert_eq!(m.status, MeetingStatus::Ready);
    assert_eq!(m.duration.0, 2_000);
    assert_eq!(rig.audio.calls(), vec!["start", "stop"]);
}

#[tokio::test]
async fn detection_asks_to_record_then_asks_to_stop_when_the_call_ends() {
    let rig = Rig::new();
    let h = start(&rig, Settings::default()).await;
    let mut rx = h.subscribe();
    let id = detect_and_accept(&rig, &h, &mut rx).await;

    let m = rig.store.meeting(id).unwrap();
    assert_eq!(m.title, "Daily");
    let req = rig.audio.requests.lock().unwrap()[0].clone();
    assert_eq!(req.system.pids, vec![42, 43]);
    assert_eq!(req.system.bundle_ids, vec!["com.microsoft.teams2".to_string()]);
    assert_eq!(rig.speakers.watched.lock().unwrap().clone(), vec!["com.microsoft.teams2".to_string()]);

    rig.detector.push(DetectionEvent::MeetingEnded { app: teams_app(), at: T0.plus_ms(5_000) });
    let snap = wait_for(&mut rx, |e| {
        matches!(e, SupervisorEvent::Snapshot(s) if matches!(&s.state, SessionState::Recording(r) if r.stop_prompt.is_some()))
    })
    .await;
    let SupervisorEvent::Snapshot(snap) = snap else { unreachable!() };
    let SessionState::Recording(rec) = snap.state else { unreachable!() };
    let prompt = rec.stop_prompt.unwrap();
    let snap = h
        .send(SessionEvent::PromptAnswered { prompt_id: prompt.id, answer: PromptAnswer::Accept, at: T0.plus_ms(6_000) })
        .await
        .unwrap();
    assert_eq!(snap.state.name(), "processing");
    assert_eq!(read_manifest(&rig.layout, id).unwrap().stop_reason, Some(StopReason::MeetingEndedConfirmed));
}

#[tokio::test]
async fn denylisted_apps_never_trigger() {
    let rig = Rig::new();
    let mut settings = Settings::default();
    settings.detection.denylist = vec!["com.microsoft.teams2".into()];
    let h = start(&rig, settings).await;
    let cfg = rig.detector.configs.lock().unwrap()[0].clone();
    assert!(cfg.rules.iter().all(|r| r.bundle_id != "com.microsoft.teams2"));
    rig.detector.push(DetectionEvent::MeetingStarted { app: teams_app(), confidence: Confidence::High, at: T0 });
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(h.snapshot().await.unwrap().state, SessionState::Idle);
}

#[tokio::test]
async fn unanswered_start_prompt_expires() {
    let rig = Rig::new();
    let mut settings = Settings::default();
    settings.detection.start_prompt_timeout_s = 1;
    let h = start(&rig, settings).await;
    let mut rx = h.subscribe();
    rig.detector.push(DetectionEvent::MeetingStarted { app: teams_app(), confidence: Confidence::High, at: T0 });
    wait_state(&mut rx, "detected").await;
    rig.clock.advance_ms(1_500);
    wait_state(&mut rx, "idle").await;
}

#[tokio::test]
async fn crash_during_recording_is_recovered_and_processed_on_startup() {
    let rig = Rig::new();
    let id = acta_core::ids::MeetingId::from_u128(77);
    {
        let cfg = SegmentWriterConfig {
            layout: rig.layout.clone(),
            meeting_id: id,
            format: AudioFormat::WORKING,
            segment_seconds: 1,
            flush_every_ms: 100,
        };
        let mut w = SegmentWriter::create(cfg, T0).unwrap();
        for n in 0..15 {
            w.push(&AudioFrame { track: Track::Mic, seq: n, pts_us: n * 100_000, sample_rate: 16_000, samples: vec![7; 1600] })
                .unwrap();
        }
        // Sin finish(): la app "muere" aquí.
    }
    let h = start(&rig, Settings::default()).await;
    let mut rx = h.subscribe();
    eventually(|| rig.pipeline.runs.lock().unwrap().iter().any(|(m, _)| *m == id)).await;
    let m = rig.store.meeting(id).expect("reunión recreada");
    assert!(m.recovered);
    assert!(m.title.contains("recuperada"));
    assert!(m.duration.0 >= 1_000);
    assert_eq!(read_manifest(&rig.layout, id).unwrap().status, ManifestStatus::Stopped);
    let snap = h.snapshot().await.unwrap();
    if snap.state.name() != "ready" {
        wait_state(&mut rx, "ready").await;
    }
}

#[tokio::test]
async fn screen_frames_are_renamed_to_media_time_and_linked() {
    let rig = Rig::new();
    let mut settings = Settings::default();
    settings.screen.enabled = true;
    let h = start(&rig, settings).await;
    let mut rx = h.subscribe();
    let id = detect_and_accept(&rig, &h, &mut rx).await;
    screen_ready(&rig, &h).await;
    assert_eq!(rig.screen.requests.lock().unwrap()[0].out_dir, rig.layout.captures_dir(id));

    rig.screen.push(ScreenEvent::ShareStarted {
        presenter: Some("Ana".into()),
        at: T0.plus_ms(1_000),
        source: acta_core::screen::ShareSource::Ax,
    });
    let frame = rig.screen.write_frame(id, T0.plus_ms(1_500), CaptureReason::SlideChange);
    rig.screen.push(ScreenEvent::FrameSaved { frame: frame.clone() });
    let mut cand = rig.screen.write_frame(id, T0.plus_ms(1_600), CaptureReason::Candidate);
    cand.phash = "fedcba9876543210".into();
    rig.screen.push(ScreenEvent::FrameSaved { frame: cand });
    let ev = wait_for(&mut rx, |e| matches!(e, SupervisorEvent::CaptureSaved(_))).await;
    let SupervisorEvent::CaptureSaved(c) = ev else { unreachable!() };
    assert_eq!(c.path, "captures/000001500-slide_change.jpg");
    assert_eq!(c.at.0, 1_500);
    assert!(rig.layout.meeting_dir(id).join(&c.path).exists());
    assert!(!frame.path.exists());
    eventually(|| rig.store.captures.lock().unwrap().len() == 2).await;
    let snap = h.snapshot().await.unwrap();
    assert_eq!(snap.capture_count, 1, "las candidatas no cuentan");
    assert!(snap.screen_sharing);
    let cands: Vec<_> = rig.store.captures.lock().unwrap().iter().filter(|c| c.reason == CaptureReason::Candidate).cloned().collect();
    assert_eq!(cands[0].path, "captures/candidates/1700000001600.jpg");
    let live = std::fs::read_to_string(rig.layout.live_screen_path(id)).unwrap();
    assert!(live.contains("shareStarted"));
}

/// Real (23-nov-2026): demasiadas capturas aunque nadie compartiera pantalla.
/// Sin compartición solo valen las que pide una persona; las casi iguales a
/// la última conservada se descartan (y su fichero se borra).
#[tokio::test]
async fn automatic_captures_are_dropped_unless_someone_shares_and_the_frame_changed() {
    let rig = Rig::new();
    let mut settings = Settings::default();
    settings.screen.enabled = true;
    let h = start(&rig, settings).await;
    let mut rx = h.subscribe();
    let id = detect_and_accept(&rig, &h, &mut rx).await;
    screen_ready(&rig, &h).await;

    let idle = rig.screen.write_frame(id, T0.plus_ms(1_000), CaptureReason::SlideChange);
    rig.screen.push(ScreenEvent::FrameSaved { frame: idle.clone() });
    let manual = rig.screen.write_frame(id, T0.plus_ms(2_000), CaptureReason::Manual);
    rig.screen.push(ScreenEvent::FrameSaved { frame: manual });
    wait_for(&mut rx, |e| matches!(e, SupervisorEvent::CaptureSaved(_))).await;
    assert!(!idle.path.exists(), "la descartada se borra");
    assert_eq!(rig.store.captures.lock().unwrap().len(), 1);

    rig.screen.push(ScreenEvent::ShareStarted {
        presenter: None,
        at: T0.plus_ms(3_000),
        source: acta_core::screen::ShareSource::Ax,
    });
    // Distinta de la manual (misma reunión: la puerta recuerda todas las firmas).
    let mut slide = rig.screen.write_frame(id, T0.plus_ms(20_000), CaptureReason::SlideChange);
    slide.phash = "ffffffffffffffff".into();
    rig.screen.push(ScreenEvent::FrameSaved { frame: slide });
    let mut same = rig.screen.write_frame(id, T0.plus_ms(40_000), CaptureReason::SlideChange);
    same.phash = "fffffffffffffffc".into(); // ≤6 bits de la anterior
    rig.screen.push(ScreenEvent::FrameSaved { frame: same.clone() });
    eventually(|| rig.store.captures.lock().unwrap().len() == 2).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(rig.store.captures.lock().unwrap().len(), 2, "casi duplicada");
    assert!(!same.path.exists());
}

/// Compartiendo: una diapositiva distinta pero a menos de 8 s de la anterior
/// se descarta (animaciones, transiciones); pasados los 8 s se conserva.
#[tokio::test]
async fn slide_changes_closer_than_eight_seconds_are_dropped_through_the_actor() {
    let rig = Rig::new();
    let mut settings = Settings::default();
    settings.screen.enabled = true;
    let h = start(&rig, settings).await;
    let mut rx = h.subscribe();
    let id = detect_and_accept(&rig, &h, &mut rx).await;
    screen_ready(&rig, &h).await;
    rig.screen.push(ScreenEvent::ShareStarted {
        presenter: None,
        at: T0.plus_ms(500),
        source: acta_core::screen::ShareSource::Ax,
    });

    let frame = |at: u64, hash: &str| {
        let mut f = rig.screen.write_frame(id, T0.plus_ms(at as i64), CaptureReason::SlideChange);
        f.phash = hash.into();
        f
    };
    let first = frame(10_000, "0000000000000000");
    rig.screen.push(ScreenEvent::FrameSaved { frame: first });
    eventually(|| rig.store.captures.lock().unwrap().len() == 1).await;
    let too_soon = frame(13_000, "ffffffffffffffff");
    rig.screen.push(ScreenEvent::FrameSaved { frame: too_soon.clone() });
    let later = frame(18_500, "ffffffffffffffff");
    rig.screen.push(ScreenEvent::FrameSaved { frame: later });
    eventually(|| rig.store.captures.lock().unwrap().len() == 2).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(rig.store.captures.lock().unwrap().len(), 2, "la de +3 s sobra, la de +8,5 s entra");
    assert!(!too_soon.path.exists());
}

/// Real (19-nov-2026): las grabaciones manuales (sin app detectada) no
/// intentaban capturar nada. Ahora se captura la pantalla principal.
#[tokio::test]
async fn manual_recording_without_an_app_captures_the_main_display() {
    let rig = Rig::new();
    let mut settings = Settings::default();
    settings.screen.enabled = true;
    let h = start(&rig, settings).await;
    let id = recording_id(&h.send(SessionEvent::StartRequested { app: None, at: T0 }).await.unwrap().state);
    screen_ready(&rig, &h).await;
    let req = rig.screen.requests.lock().unwrap()[0].clone();
    assert_eq!(req.app, None);
    assert_eq!(req.out_dir, rig.layout.captures_dir(id));
}

/// Real (19-nov-2026): sin permiso al empezar, la pastilla lo decía toda la
/// reunión y no se volvía a intentar; al arreglar el permiso seguía sin
/// capturar. Ahora se reintenta y el aviso se quita al funcionar.
#[tokio::test]
async fn denied_screen_capture_is_retried_and_the_warning_clears_when_it_works() {
    let rig = Rig::new();
    *rig.screen.deny.lock().unwrap() = 2;
    let mut settings = Settings::default();
    settings.screen.enabled = true;
    let h = start(&rig, settings).await;
    let mut rx = h.subscribe();
    let id = detect_and_accept(&rig, &h, &mut rx).await;
    let is_screen = |w: &HealthWarning| w.issue == HealthIssue::PermissionMissing { permission: acta_core::permissions::PermissionKind::ScreenRecording };
    wait_for(&mut rx, |e| matches!(e, SupervisorEvent::Health(w) if is_screen(w) && !w.cleared)).await;
    assert_eq!(*rig.screen.attempts.lock().unwrap(), 1);
    // Antes del plazo no se reintenta.
    rig.clock.advance_ms(2_000);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(*rig.screen.attempts.lock().unwrap(), 1);
    // Segundo intento: sigue sin permiso (el aviso no se repite ni se limpia).
    rig.clock.advance_ms(9_000);
    eventually(|| *rig.screen.attempts.lock().unwrap() == 2).await;
    // Tercero: funciona.
    rig.clock.advance_ms(11_000);
    wait_for(&mut rx, |e| matches!(e, SupervisorEvent::Health(w) if is_screen(w) && w.cleared)).await;
    assert_eq!(*rig.screen.attempts.lock().unwrap(), 3);
    assert!(h.health().await.unwrap().iter().all(|w| !is_screen(w)), "ya no sale en la pastilla");
    // Y las capturas llegan.
    rig.screen.push(ScreenEvent::ShareStarted {
        presenter: None,
        at: T0.plus_ms(22_000),
        source: acta_core::screen::ShareSource::Ax,
    });
    let frame = rig.screen.write_frame(id, T0.plus_ms(23_000), CaptureReason::SlideChange);
    rig.screen.push(ScreenEvent::FrameSaved { frame });
    wait_for(&mut rx, |e| matches!(e, SupervisorEvent::CaptureSaved(_))).await;
    // Ya no hay más reintentos.
    rig.clock.advance_ms(60_000);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(*rig.screen.attempts.lock().unwrap(), 3);
}

/// Recortes del usuario con su herramienta (al portapapeles) → capturas de
/// la reunión, como las automáticas. En pausa no se importa nada.
#[tokio::test]
async fn clipboard_snips_become_captures_of_the_meeting_except_while_paused() {
    let rig = Rig::new();
    let h = start(&rig, Settings::default()).await;
    let mut rx = h.subscribe();
    let id = recording_id(&h.send(SessionEvent::StartRequested { app: None, at: T0 }).await.unwrap().state);
    assert_eq!(rig.clipboard.out_dirs.lock().unwrap()[0], rig.layout.captures_dir(id));
    let f = rig.clipboard.copy(T0.plus_ms(2_000));
    let ev = wait_for(&mut rx, |e| matches!(e, SupervisorEvent::CaptureSaved(_))).await;
    let SupervisorEvent::CaptureSaved(c) = ev else { unreachable!() };
    assert_eq!(c.reason, CaptureReason::Manual);
    assert_eq!(c.path, "captures/000002000-manual.jpg");
    assert!(rig.layout.meeting_dir(id).join(&c.path).exists());
    assert!(!f.path.exists());
    assert_eq!(h.snapshot().await.unwrap().capture_count, 1);

    h.send(SessionEvent::PauseRequested { at: T0.plus_ms(3_000) }).await.unwrap();
    let paused = rig.clipboard.copy(T0.plus_ms(3_500));
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(rig.store.captures.lock().unwrap().len(), 1, "en pausa no se importa");
    assert!(!paused.path.exists(), "y no se deja el fichero suelto");

    h.send(SessionEvent::StopRequested { reason: StopReason::User, at: T0.plus_ms(4_000) }).await.unwrap();
    eventually(|| !rig.clipboard.running()).await;
}

#[tokio::test]
async fn keyword_in_live_preview_takes_a_snapshot() {
    let rig = Rig::new();
    let mut settings = Settings::default();
    settings.screen.enabled = true;
    settings.transcription.live_preview = true;
    let h = start(&rig, settings).await;
    let mut rx = h.subscribe();
    detect_and_accept(&rig, &h, &mut rx).await;
    screen_ready(&rig, &h).await;
    rig.live.push(LivePartial { track: Track::System, text: "esto es importante".into(), at: T0.plus_ms(900), is_final: true });
    let ev = wait_for(&mut rx, |e| matches!(e, SupervisorEvent::CaptureSaved(_))).await;
    let SupervisorEvent::CaptureSaved(c) = ev else { unreachable!() };
    assert_eq!(c.reason, CaptureReason::Keyword);
    assert_eq!(c.keyword.as_deref(), Some("importante"));
    assert_eq!(rig.screen.snapshots.lock().unwrap()[0].0, CaptureReason::Keyword);
    // Y la captura manual también pasa por el sidecar.
    let manual = h.capture_manual().await.unwrap().expect("captura");
    assert_eq!(manual.reason, CaptureReason::Manual);
}

#[tokio::test]
async fn processing_never_blocks_a_new_recording() {
    let gate = Arc::new(Notify::new());
    let rig = Rig::with_pipeline(FakePipeline { gate: Some(gate.clone()), ..FakePipeline::default() });
    let h = start(&rig, Settings::default()).await;
    let first = recording_id(&h.send(SessionEvent::StartRequested { app: None, at: T0 }).await.unwrap().state);
    let snap = h.send(SessionEvent::StopRequested { reason: StopReason::User, at: T0.plus_ms(10) }).await.unwrap();
    assert_eq!(snap.state.name(), "processing");
    eventually(|| !rig.pipeline.runs.lock().unwrap().is_empty()).await;
    let snap = h.send(SessionEvent::StartRequested { app: None, at: T0.plus_ms(20) }).await.unwrap();
    let second = recording_id(&snap.state);
    assert_ne!(first, second);
    gate.notify_one();
    // El fin del procesado de la primera no saca a la segunda de Recording.
    eventually(|| rig.store.meeting(first).unwrap().status == MeetingStatus::Ready).await;
    assert_eq!(h.snapshot().await.unwrap().state.name(), "recording");
}

#[tokio::test]
async fn audio_stream_dying_stops_and_keeps_what_was_recorded() {
    let rig = Rig::new();
    let h = start(&rig, Settings::default()).await;
    let mut rx = h.subscribe();
    let id = recording_id(&h.send(SessionEvent::StartRequested { app: None, at: T0 }).await.unwrap().state);
    rig.audio.frames(Track::Mic, 0, 5, 3);
    rig.audio.end_stream();
    wait_state(&mut rx, "processing").await;
    assert_eq!(read_manifest(&rig.layout, id).unwrap().stop_reason, Some(StopReason::Error));
}

#[tokio::test]
async fn pause_and_resume_drive_audio_and_writer() {
    let rig = Rig::new();
    let h = start(&rig, Settings::default()).await;
    let id = recording_id(&h.send(SessionEvent::StartRequested { app: None, at: T0 }).await.unwrap().state);
    rig.audio.frames(Track::Mic, 0, 10, 3);
    wait_elapsed(&h, 1_000).await;
    let s = h.send(SessionEvent::PauseRequested { at: T0.plus_ms(1_000) }).await.unwrap();
    assert_eq!(s.state.name(), "paused");
    assert_eq!(read_manifest(&rig.layout, id).unwrap().status, ManifestStatus::Paused);
    let s = h.send(SessionEvent::ResumeRequested { at: T0.plus_ms(60_000) }).await.unwrap();
    assert_eq!(s.state.name(), "recording");
    assert_eq!(rig.audio.calls(), vec!["start", "pause", "resume"]);
    let m = read_manifest(&rig.layout, id).unwrap();
    assert_eq!(m.spans.len(), 2);
    assert_eq!(m.spans[1].media_start.0, 1_000);
}

#[tokio::test]
async fn speaker_signals_are_logged_and_pid_changes_retarget_the_tap() {
    let rig = Rig::new();
    let h = start(&rig, Settings::default()).await;
    let mut rx = h.subscribe();
    let id = detect_and_accept(&rig, &h, &mut rx).await;
    rig.speakers.push(SpeakerSignal::Roster { participants: vec![Participant { name: "Ana".into(), is_self: false, muted: None }], at: T0 });
    rig.speakers.push(SpeakerSignal::Active { names: vec!["Ana".into()], at: T0.plus_ms(100) });
    let path = rig.layout.live_speakers_path(id);
    eventually(|| std::fs::read_to_string(&path).map(|s| s.lines().count() == 2).unwrap_or(false)).await;

    let mut app = teams_app();
    app.audio_pids = vec![42, 43, 99];
    rig.detector.push(DetectionEvent::AudioPidsChanged { app, at: T0.plus_ms(200) });
    eventually(|| rig.audio.retargets.lock().unwrap().iter().any(|t| t.pids == vec![42, 43, 99])).await;
    let _ = h;
}

#[tokio::test]
async fn cancelling_the_active_job_stops_it_and_continues_with_the_next() {
    let gate = Arc::new(Notify::new());
    let rig = Rig::with_pipeline(FakePipeline { gate: Some(gate.clone()), ..FakePipeline::default() });
    let h = start(&rig, Settings::default()).await;
    let first = recording_id(&h.send(SessionEvent::StartRequested { app: None, at: T0 }).await.unwrap().state);
    h.send(SessionEvent::StopRequested { reason: StopReason::User, at: T0.plus_ms(10) }).await.unwrap();
    eventually(|| !rig.pipeline.runs.lock().unwrap().is_empty()).await;

    let second = acta_core::ids::MeetingId::from_u128(77);
    rig.store
        .create_meeting(acta_core::library::NewMeeting {
            id: second,
            title: "Otra".into(),
            platform: acta_core::detection::Platform::Other,
            app_bundle_id: None,
            started_at: T0,
            language: "es".into(),
        })
        .await
        .unwrap();
    // La primera está en marcha y además otra vez en espera: se cancelan las dos.
    h.reprocess(first, Vec::new()).unwrap();
    h.reprocess(second, Vec::new()).unwrap();

    let mut rx = h.subscribe();
    h.cancel_processing(first).await.unwrap();
    wait_state(&mut rx, "idle").await;
    assert_eq!(
        rig.store.meeting(first).unwrap().status,
        MeetingStatus::Processing,
        "cancelar no es un fallo"
    );
    eventually(|| rig.pipeline.runs.lock().unwrap().len() == 2).await;
    gate.notify_one();
    eventually(|| rig.store.meeting(second).unwrap().status == MeetingStatus::Ready).await;
    assert_eq!(rig.pipeline.runs.lock().unwrap()[1].0, second);
}

#[tokio::test]
async fn cancelling_a_pending_job_removes_it_without_running_it() {
    let gate = Arc::new(Notify::new());
    let rig = Rig::with_pipeline(FakePipeline { gate: Some(gate.clone()), ..FakePipeline::default() });
    let h = start(&rig, Settings::default()).await;
    let first = recording_id(&h.send(SessionEvent::StartRequested { app: None, at: T0 }).await.unwrap().state);
    h.send(SessionEvent::StopRequested { reason: StopReason::User, at: T0.plus_ms(10) }).await.unwrap();
    eventually(|| !rig.pipeline.runs.lock().unwrap().is_empty()).await;

    let second = acta_core::ids::MeetingId::from_u128(78);
    rig.store
        .create_meeting(acta_core::library::NewMeeting {
            id: second,
            title: "Otra".into(),
            platform: acta_core::detection::Platform::Other,
            app_bundle_id: None,
            started_at: T0,
            language: "es".into(),
        })
        .await
        .unwrap();
    h.reprocess(second, Vec::new()).unwrap();
    h.cancel_processing(second).await.unwrap();

    gate.notify_one();
    eventually(|| rig.store.meeting(first).unwrap().status == MeetingStatus::Ready).await;
    assert_eq!(rig.pipeline.runs.lock().unwrap().len(), 1, "el pendiente no llega a correr");
}

#[tokio::test]
async fn teams_without_accessibility_raises_a_health_warning_once() {
    use acta_core::permissions::PermissionKind;
    use acta_core::recording::HealthIssue;
    let rig = Rig::new();
    let h = start(&rig, Settings::default()).await;
    let mut rx = h.subscribe();
    let id = detect_and_accept(&rig, &h, &mut rx).await;
    rig.speakers.push(SpeakerSignal::AccessibilityMissing { at: T0.plus_ms(30_000) });
    let ev = wait_for(&mut rx, |e| {
        matches!(e, SupervisorEvent::Health(w) if !w.cleared && w.issue == HealthIssue::PermissionMissing { permission: PermissionKind::Accessibility })
    })
    .await;
    let SupervisorEvent::Health(w) = ev else { panic!() };
    assert!(w.message.contains("acta no puede ver los nombres de Teams: falta Accesibilidad"), "{}", w.message);
    // No se escribe en speakers.jsonl.
    let path = rig.layout.live_speakers_path(id);
    assert!(!path.exists() || std::fs::read_to_string(&path).unwrap().is_empty());
    let _ = h;
}

#[tokio::test]
async fn invalid_actions_are_rejected_without_changing_state() {
    let rig = Rig::new();
    let h = start(&rig, Settings::default()).await;
    let e = h.send(SessionEvent::PauseRequested { at: UnixMs(1) }).await.unwrap_err();
    assert!(matches!(e, acta_core::PortError::InvalidInput(_)));
    assert_eq!(h.snapshot().await.unwrap().state, SessionState::Idle);
}

#[tokio::test]
async fn shutdown_stops_the_recording_cleanly() {
    let rig = Rig::new();
    let h = start(&rig, Settings::default()).await;
    let id = recording_id(&h.send(SessionEvent::StartRequested { app: None, at: T0 }).await.unwrap().state);
    rig.audio.frames(Track::Mic, 0, 3, 3);
    h.shutdown().await.unwrap();
    assert_eq!(read_manifest(&rig.layout, id).unwrap().stop_reason, Some(StopReason::AppQuit));
    h.shutdown().await.unwrap();
}

// ---------------------------------------------------------------------------
// Pista parada: rearme automático de la captura
// ---------------------------------------------------------------------------

fn stalled_system(w: &HealthWarning) -> bool {
    w.issue == HealthIssue::TrackStalled { track: Track::System }
}

/// Avanza el reloj de pared de 2 en 2 s (menos que `stall_ms`) y mantiene vivo
/// el micro: así solo se para la pista del sistema.
async fn run_with_live_mic(rig: &Rig, seconds: u32, mic_seq: &mut u64) {
    for _ in 0..seconds / 2 {
        rig.clock.advance_ms(2_000);
        rig.audio.frames(Track::Mic, *mic_seq, 20, 1_000);
        *mic_seq += 20;
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

fn rearms(rig: &Rig) -> u32 {
    *rig.audio.rearm_count.lock().unwrap()
}

/// Sigue avanzando (con el micro vivo) hasta que se cumpla `cond`, máx. `max_s`.
async fn run_until(rig: &Rig, mic_seq: &mut u64, max_s: u32, cond: impl Fn() -> bool) {
    for _ in 0..max_s / 2 {
        if cond() {
            return;
        }
        run_with_live_mic(rig, 2, mic_seq).await;
    }
    assert!(cond(), "no ocurrió en {max_s} s de reloj");
}

/// Empieza una grabación manual con 2 s de audio en las dos pistas y deja
/// parada la del sistema. Devuelve el aviso `TrackStalled` y el siguiente seq del micro.
async fn start_with_stalled_system(
    rig: &Rig,
    h: &SupervisorHandle,
    rx: &mut tokio::sync::broadcast::Receiver<SupervisorEvent>,
) -> (HealthWarning, u64) {
    h.send(SessionEvent::StartRequested { app: None, at: T0 }).await.unwrap();
    rig.audio.frames(Track::Mic, 0, 20, 1_000);
    rig.audio.frames(Track::System, 0, 20, 1_000);
    wait_elapsed(h, 2_000).await;
    let mut mic_seq = 20;
    run_with_live_mic(rig, 4, &mut mic_seq).await;
    let ev = wait_for(rx, |e| matches!(e, SupervisorEvent::Health(w) if stalled_system(w) && !w.cleared)).await;
    let SupervisorEvent::Health(w) = ev else { unreachable!() };
    (w, mic_seq)
}

/// Real (3-dic-2026): «La pista del sistema no está entregando audio», las dos
/// pistas a cero a los pocos segundos y solo se arreglaba parando y grabando
/// otra vez. Ahora el supervisor rearma la captura él solo, sin cerrar la
/// reunión, y el aviso se quita cuando vuelve el audio.
#[tokio::test]
async fn a_stalled_track_is_rearmed_once_then_recovers_and_the_warning_clears() {
    let rig = Rig::new();
    let h = start(&rig, Settings::default()).await;
    let mut rx = h.subscribe();
    let (warning, mut mic_seq) = start_with_stalled_system(&rig, &h, &mut rx).await;
    assert_eq!(warning.message, "La pista del sistema no está entregando audio.");
    let before = h.snapshot().await.unwrap().elapsed_ms;

    // Antes de 5 s desde el aviso no se toca nada.
    run_with_live_mic(&rig, 4, &mut mic_seq).await;
    assert_eq!(rearms(&rig), 0);
    run_until(&rig, &mut mic_seq, 10, || rearms(&rig) == 1).await;
    wait_for(&mut rx, |e| {
        matches!(e, SupervisorEvent::Health(w) if stalled_system(w) && !w.cleared && w.message == "La pista del sistema no entrega audio. Reintentando…")
    })
    .await;
    assert_eq!(h.snapshot().await.unwrap().state.name(), "recording", "la reunión sigue abierta");

    // El sidecar vuelve a dar audio (con el origen de pts reiniciado).
    rig.audio.frames(Track::System, 0, 20, 500);
    rig.audio.frames(Track::Mic, 0, 20, 500);
    wait_for(&mut rx, |e| matches!(e, SupervisorEvent::Health(w) if stalled_system(w) && w.cleared)).await;
    assert!(h.health().await.unwrap().iter().all(|w| !stalled_system(w)), "ya no sale en la pastilla");
    assert_eq!(rearms(&rig), 1);
    assert!(h.snapshot().await.unwrap().elapsed_ms >= before, "el tiempo no salta atrás");

    // Si vuelve a pararse, el contador empezó de cero: espera 5 s, no 15.
    let mut mic_seq = 20;
    run_with_live_mic(&rig, 4, &mut mic_seq).await;
    wait_for(&mut rx, |e| matches!(e, SupervisorEvent::Health(w) if stalled_system(w) && !w.cleared)).await;
    run_until(&rig, &mut mic_seq, 10, || rearms(&rig) == 2).await;

    // Y lo grabado antes del rearme se conserva.
    let snap = h.send(SessionEvent::StopRequested { reason: StopReason::User, at: T0.plus_ms(60_000) }).await.unwrap();
    assert_eq!(snap.state.name(), "processing");
    let id = match rig.store.meetings.lock().unwrap().keys().next() {
        Some(id) => *id,
        None => panic!("sin reunión"),
    };
    let manifest = read_manifest(&rig.layout, id).unwrap();
    assert_eq!(manifest.status, ManifestStatus::Stopped);
    let mic = manifest.tracks.iter().find(|t| t.track == Track::Mic).unwrap();
    let samples: u64 = mic.segments.iter().map(|s| s.samples).sum();
    assert!(samples >= before * 16, "se conserva lo anterior: {samples} < {}", before * 16);
}

#[tokio::test]
async fn it_gives_up_after_three_attempts_with_growing_waits_and_keeps_the_warning() {
    let rig = Rig::new();
    let h = start(&rig, Settings::default()).await;
    let mut rx = h.subscribe();
    let (_, mut mic_seq) = start_with_stalled_system(&rig, &h, &mut rx).await;

    run_until(&rig, &mut mic_seq, 10, || rearms(&rig) == 1).await;
    run_with_live_mic(&rig, 8, &mut mic_seq).await;
    assert_eq!(rearms(&rig), 1, "la segunda espera es de 15 s");
    run_until(&rig, &mut mic_seq, 20, || rearms(&rig) == 2).await;
    run_with_live_mic(&rig, 20, &mut mic_seq).await;
    assert_eq!(rearms(&rig), 2, "la tercera espera es de 30 s");
    run_until(&rig, &mut mic_seq, 30, || rearms(&rig) == 3).await;
    // Ya no hay cuarto intento, por mucho que pase.
    run_with_live_mic(&rig, 120, &mut mic_seq).await;
    assert_eq!(rearms(&rig), 3);
    let warnings = h.health().await.unwrap();
    let w = warnings.iter().find(|w| stalled_system(w)).expect("el aviso se queda");
    assert!(w.message.contains("no se ha podido recuperar"), "{}", w.message);
    assert_eq!(h.snapshot().await.unwrap().state.name(), "recording", "no se cierra la reunión");
}

#[tokio::test]
async fn a_rearm_that_fails_is_retried_on_the_next_wait() {
    let rig = Rig::new();
    let h = start(&rig, Settings::default()).await;
    let mut rx = h.subscribe();
    *rig.audio.rearm_fail.lock().unwrap() = Some(acta_core::PortError::Unavailable("sidecar".into()));
    let (_, mut mic_seq) = start_with_stalled_system(&rig, &h, &mut rx).await;
    run_until(&rig, &mut mic_seq, 10, || rearms(&rig) == 1).await;
    let fail_again = || *rig.audio.rearm_fail.lock().unwrap() = Some(acta_core::PortError::Unavailable("sidecar".into()));
    fail_again();
    run_until(&rig, &mut mic_seq, 20, || rearms(&rig) == 2).await;
    // Un rearme fallido puede haber parado también la pista buena: no se rinde a los 3.
    fail_again();
    run_until(&rig, &mut mic_seq, 40, || rearms(&rig) == 3).await;
    fail_again();
    run_until(&rig, &mut mic_seq, 40, || rearms(&rig) == 4).await;
}

#[tokio::test]
async fn a_rearm_refused_for_missing_permission_is_not_repeated() {
    let rig = Rig::new();
    let h = start(&rig, Settings::default()).await;
    let mut rx = h.subscribe();
    *rig.audio.rearm_fail.lock().unwrap() = Some(acta_core::PortError::PermissionDenied("system audio".into()));
    let (_, mut mic_seq) = start_with_stalled_system(&rig, &h, &mut rx).await;
    run_until(&rig, &mut mic_seq, 10, || rearms(&rig) == 1).await;
    run_with_live_mic(&rig, 120, &mut mic_seq).await;
    assert_eq!(rearms(&rig), 1);
}

#[tokio::test]
async fn nothing_is_rearmed_while_paused() {
    let rig = Rig::new();
    let h = start(&rig, Settings::default()).await;
    let mut rx = h.subscribe();
    let (_, _mic_seq) = start_with_stalled_system(&rig, &h, &mut rx).await;
    // Se pausa justo cuando sale el aviso, antes de que toque el primer rearme.
    h.send(SessionEvent::PauseRequested { at: T0.plus_ms(6_000) }).await.unwrap();
    for _ in 0..60 {
        rig.clock.advance_ms(2_000);
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert_eq!(rearms(&rig), 0);
    assert_eq!(h.snapshot().await.unwrap().state.name(), "paused");
}

/// El silencio de verdad llega como frames con ceros: no es una pista parada.
#[tokio::test]
async fn real_silence_frames_of_zeros_never_trigger_a_rearm() {
    let rig = Rig::new();
    let h = start(&rig, Settings::default()).await;
    let mut rx = h.subscribe();
    h.send(SessionEvent::StartRequested { app: None, at: T0 }).await.unwrap();
    let (mut mic_seq, mut sys_seq) = (0u64, 0u64);
    for _ in 0..8 {
        rig.clock.advance_ms(2_000);
        rig.audio.frames(Track::Mic, mic_seq, 20, 1_000);
        rig.audio.frames(Track::System, sys_seq, 20, 0);
        mic_seq += 20;
        sys_seq += 20;
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    wait_for(&mut rx, |e| {
        matches!(e, SupervisorEvent::Health(w) if w.issue == HealthIssue::TrackAllZeros { track: Track::System } && !w.cleared)
    })
    .await;
    for _ in 0..30 {
        rig.clock.advance_ms(2_000);
        rig.audio.frames(Track::Mic, mic_seq, 20, 1_000);
        rig.audio.frames(Track::System, sys_seq, 20, 0);
        mic_seq += 20;
        sys_seq += 20;
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert_eq!(rearms(&rig), 0);
    assert!(h.health().await.unwrap().iter().all(|w| !matches!(w.issue, HealthIssue::TrackStalled { .. })));
}

// ---------------------------------------------------------------------------
// El arranque de la captura de pantalla no frena nada
// ---------------------------------------------------------------------------

/// Real: `screen.start` (y su reintento cada 10 s) se esperaba dentro del
/// actor: mientras tardaba no corría el watchdog ni se atendía nada. Ahora va
/// en una tarea.
#[tokio::test]
async fn a_slow_screen_start_delays_neither_the_recording_nor_the_watchdog() {
    let rig = Rig::new();
    let gate = Arc::new(Notify::new());
    *rig.screen.gate.lock().unwrap() = Some(gate.clone());
    let mut settings = Settings::default();
    settings.screen.enabled = true;
    let h = start(&rig, settings).await;
    let mut rx = h.subscribe();

    let snap = tokio::time::timeout(Duration::from_secs(2), h.send(SessionEvent::StartRequested { app: None, at: T0 }))
        .await
        .expect("empezar a grabar no espera a la pantalla")
        .unwrap();
    assert_eq!(snap.state.name(), "recording");
    assert_eq!(rig.audio.calls(), vec!["start"], "el audio ya arrancó");
    rig.audio.frames(Track::Mic, 0, 20, 1_000);
    wait_elapsed(&h, 2_000).await;

    // El watchdog sigue corriendo con la pantalla aún arrancando: la pista del
    // sistema nunca entregó y sale el aviso.
    rig.clock.advance_ms(4_000);
    wait_for(&mut rx, |e| matches!(e, SupervisorEvent::Health(w) if stalled_system(w) && !w.cleared)).await;
    assert!(rig.screen.requests.lock().unwrap().is_empty(), "la pantalla sigue sin arrancar");

    gate.notify_one();
    screen_ready(&rig, &h).await;
    rig.screen.push(ScreenEvent::ShareStarted {
        presenter: None,
        at: T0.plus_ms(5_000),
        source: acta_core::screen::ShareSource::Ax,
    });
    eventually_async_sharing(&h).await;
}

async fn eventually_async_sharing(h: &SupervisorHandle) {
    for _ in 0..250 {
        if h.snapshot().await.unwrap().screen_sharing {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("la pantalla compartida no llegó");
}

/// Si la grabación acaba mientras la pantalla aún arrancaba, el arranque tardío
/// no se queda colgado: se para.
#[tokio::test]
async fn a_screen_start_that_finishes_after_the_recording_ended_is_stopped() {
    let rig = Rig::new();
    let gate = Arc::new(Notify::new());
    *rig.screen.gate.lock().unwrap() = Some(gate.clone());
    let mut settings = Settings::default();
    settings.screen.enabled = true;
    let h = start(&rig, settings).await;
    h.send(SessionEvent::StartRequested { app: None, at: T0 }).await.unwrap();
    h.send(SessionEvent::StopRequested { reason: StopReason::User, at: T0.plus_ms(100) }).await.unwrap();
    gate.notify_one();
    screen_ready(&rig, &h).await;
    eventually(|| rig.screen.tx.lock().unwrap().is_none()).await;
}
