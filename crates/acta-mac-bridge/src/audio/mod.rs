//! `AudioSource` sobre el sidecar: `capture.*` + eventos `audio.*`.
//!
//! - Los frames llegan en base64 s16le y se entregan como `Vec<i16>`.
//! - Si el sidecar muere y el cliente lo relanza, se repite `capture.start`
//!   (con los PIDs vigentes) y, si estaba en pausa, `capture.pause`; después se
//!   emite `AudioEvent::Restarted` con el nuevo origen de `pts_us`.
//! - `rearm()`: el mismo `recapture` pero con el sidecar vivo (para y arranca
//!   otra vez); lo pide el supervisor cuando una pista lleva parada unos segundos.
//! - Si el cliente se rinde: `TrackState{Failed}` en ambas pistas y fin.

use crate::client::{SidecarClient, SidecarMessage};
use crate::protocol::{
    AudioFrameEvent, CaptureRetargetArgs, CaptureStartArgs, CaptureStartResult, Command, Event, MicArgs, SystemArgs,
    TrackName, TrackStateName,
};
use crate::task::{Slot, spawn_stream};
use acta_core::recording::{AudioEvent, AudioFrame, AudioSource, CaptureRequest, CaptureStarted, SystemTarget, Track, TrackState};
use acta_core::time::UnixMs;
use acta_core::{EventStream, PortError, PortResult};
use async_trait::async_trait;
use base64::Engine;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::broadcast::error::{RecvError, TryRecvError};
use tokio::sync::{broadcast, mpsc, oneshot};

const START_TIMEOUT: Duration = Duration::from_secs(20);
/// Tope de la parada previa al rearmar (si el sidecar no contesta, se sigue).
const REARM_STOP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Default)]
struct State {
    args: Option<CaptureStartArgs>,
    paused: bool,
    /// Pide a la tarea que drene lo ya publicado y termine.
    drain: Option<oneshot::Sender<()>>,
    /// Pide a la tarea que rearme la captura (`AudioSource::rearm`). Lo hace
    /// la propia tarea del stream para que `Restarted` quede en el stream
    /// ANTES de los frames de la captura nueva (sus `pts_us` empiezan en 0).
    rearm: Option<mpsc::Sender<oneshot::Sender<PortResult<UnixMs>>>>,
}

pub struct MacAudioSource {
    client: SidecarClient,
    state: Arc<Mutex<State>>,
    task: Slot,
}

impl MacAudioSource {
    pub fn new(client: SidecarClient) -> Self {
        Self {
            client,
            state: Arc::default(),
            task: Slot::default(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        lock(&self.state)
    }
}

fn lock(s: &Mutex<State>) -> std::sync::MutexGuard<'_, State> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn track(t: TrackName) -> Track {
    match t {
        TrackName::Mic => Track::Mic,
        TrackName::System => Track::System,
    }
}

fn track_state(s: TrackStateName) -> TrackState {
    match s {
        TrackStateName::Running => TrackState::Running,
        TrackStateName::Stalled => TrackState::Stalled,
        TrackStateName::Restarting => TrackState::Restarting,
        TrackStateName::Stopped => TrackState::Stopped,
        TrackStateName::Failed => TrackState::Failed,
    }
}

/// Decodifica un frame PCM s16le base64.
pub fn decode_frame(f: &AudioFrameEvent) -> PortResult<AudioFrame> {
    if f.format != "s16le" || f.channels != 1 {
        return Err(PortError::InvalidResponse(format!(
            "unsupported frame format {} x{}",
            f.format, f.channels
        )));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&f.data)
        .map_err(|e| PortError::InvalidResponse(format!("frame base64: {e}")))?;
    if bytes.len() % 2 != 0 {
        return Err(PortError::InvalidResponse("odd PCM byte count".into()));
    }
    let samples = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b))
        .collect();
    Ok(AudioFrame {
        track: track(f.track),
        seq: f.seq,
        pts_us: f.pts_us,
        sample_rate: f.sample_rate,
        samples,
    })
}

fn map_event(event: Event) -> Option<AudioEvent> {
    Some(match event {
        Event::AudioFrame(f) => match decode_frame(&f) {
            Ok(frame) => AudioEvent::Frame(frame),
            Err(e) => {
                tracing::warn!("dropping bad audio frame: {e}");
                return None;
            }
        },
        Event::AudioDeviceChanged(d) => AudioEvent::DeviceChanged {
            track: track(d.track),
            device_name: d.device_name,
            reason: d.reason,
        },
        Event::AudioTrackState(s) => AudioEvent::TrackState {
            track: track(s.track),
            state: track_state(s.state),
            message: s.message,
        },
        Event::AudioOverrun(o) => AudioEvent::Overrun {
            track: track(o.track),
            dropped_frames: o.dropped_frames,
        },
        _ => return None,
    })
}

async fn fail_both(tx: &mpsc::Sender<AudioEvent>, message: &str) {
    for track in Track::ALL {
        let _ = tx
            .send(AudioEvent::TrackState {
                track,
                state: TrackState::Failed,
                message: Some(message.to_owned()),
            })
            .await;
    }
}

/// Tras un reinicio del sidecar: repite el arranque y la pausa si procede.
async fn recapture(client: &SidecarClient, state: &Mutex<State>) -> PortResult<Option<UnixMs>> {
    let (args, paused) = {
        let s = lock(state);
        (s.args.clone(), s.paused)
    };
    let Some(args) = args else { return Ok(None) };
    let res: CaptureStartResult = client
        .call_typed(Command::CaptureStart(args), Some(START_TIMEOUT))
        .await?;
    if paused {
        client.call(Command::CapturePause, None).await?;
    }
    Ok(Some(UnixMs(res.started_at_unix_ms)))
}

/// Rearma con el sidecar vivo: para lo que quedara a medias y repite el
/// arranque (y la pausa). Si la parada falla o tarda se sigue igual. Deja en
/// `pending` lo que el sidecar publicó mientras tanto, ya en orden (ver
/// [`order_rearm`]), con el `Restarted` en su sitio.
async fn rearm_capture(
    client: &SidecarClient,
    state: &Mutex<State>,
    rx: &mut broadcast::Receiver<SidecarMessage>,
    pending: &mut VecDeque<Pending>,
) -> PortResult<UnixMs> {
    let stopped = client.call(Command::CaptureStop, Some(REARM_STOP_TIMEOUT)).await;
    if let Err(e) = &stopped {
        tracing::debug!("rearm: capture.stop previo: {e}");
    }
    // Lo publicado antes de la respuesta a capture.stop es de la captura vieja.
    let old = published(rx);
    let restarted = recapture(client, state).await;
    let after = published(rx);
    if lock(state).args.is_none() {
        // Se paró la grabación mientras se rearmaba: el micro no puede quedarse abierto.
        pending.extend(old.into_iter().chain(after).map(Pending::Sidecar));
        let _ = client.call(Command::CaptureStop, Some(REARM_STOP_TIMEOUT)).await;
        return Err(PortError::Unavailable("la grabación se paró mientras se rearmaba".into()));
    }
    match restarted {
        Ok(Some(restarted_at)) => {
            pending.extend(order_rearm(old, after, stopped.is_ok(), restarted_at));
            Ok(restarted_at)
        }
        other => {
            pending.extend(old.into_iter().chain(after).map(Pending::Sidecar));
            match other {
                Err(e) => Err(e),
                _ => Err(PortError::Unavailable("no hay una captura en curso que rearmar".into())),
            }
        }
    }
}

/// Lo que espera turno para salir por el stream, por delante del sidecar.
#[derive(Debug)]
pub enum Pending {
    Sidecar(SidecarMessage),
    Audio(AudioEvent),
}

/// Todo lo ya publicado por el sidecar y sin leer.
pub fn published(rx: &mut broadcast::Receiver<SidecarMessage>) -> Vec<SidecarMessage> {
    let mut out = Vec::new();
    loop {
        match rx.try_recv() {
            Ok(m) => out.push(m),
            Err(TryRecvError::Lagged(n)) => tracing::warn!("audio consumer lagged {n} sidecar messages"),
            Err(TryRecvError::Empty | TryRecvError::Closed) => return out,
        }
    }
}

/// Orden de salida de un rearme: el audio atrasado de la captura vieja va ANTES
/// de `Restarted` (sus `pts_us` son del origen viejo: detrás caería en otro
/// minuto y taparía el audio nuevo) y el de la nueva, DESPUÉS. Si la parada no
/// llegó a contestar, en `after` puede quedar audio viejo: el nuevo empieza en
/// el primer frame con `seq` 0.
pub fn order_rearm(old: Vec<SidecarMessage>, after: Vec<SidecarMessage>, stopped: bool, restarted_at: UnixMs) -> Vec<Pending> {
    let is_first = |m: &SidecarMessage| matches!(m, SidecarMessage::Event(e) if matches!(&e.event, Event::AudioFrame(f) if f.seq == 0));
    let split = if stopped { 0 } else { after.iter().position(is_first).unwrap_or(after.len()) };
    let mut out: Vec<Pending> = old.into_iter().map(Pending::Sidecar).collect();
    for (i, m) in after.into_iter().enumerate() {
        if i == split {
            out.push(Pending::Audio(AudioEvent::Restarted { restarted_at }));
        }
        out.push(Pending::Sidecar(m));
    }
    if !out.iter().any(|p| matches!(p, Pending::Audio(_))) {
        out.push(Pending::Audio(AudioEvent::Restarted { restarted_at }));
    }
    out
}

#[async_trait]
impl AudioSource for MacAudioSource {
    async fn start(&self, request: CaptureRequest) -> PortResult<(CaptureStarted, EventStream<AudioEvent>)> {
        self.task.cancel();
        let args = CaptureStartArgs {
            session_id: request.meeting_id.to_string(),
            sample_rate: request.format.sample_rate,
            frame_ms: request.frame_ms,
            mic: MicArgs {
                enabled: request.mic.enabled,
                device_uid: request.mic.device_uid,
            },
            system: SystemArgs {
                enabled: request.system.enabled,
                pids: request.system.pids,
                bundle_ids: request.system.bundle_ids,
            },
        };
        // Suscribirse ANTES de arrancar para no perder los primeros frames.
        let mut rx = self.client.subscribe();
        let res: CaptureStartResult = self
            .client
            .call_typed(Command::CaptureStart(args.clone()), Some(START_TIMEOUT))
            .await?;
        let (drain_tx, mut drain_rx) = oneshot::channel();
        let (rearm_tx, mut rearm_rx) = mpsc::channel::<oneshot::Sender<PortResult<UnixMs>>>(1);
        *self.lock() = State {
            args: Some(args),
            paused: false,
            drain: Some(drain_tx),
            rearm: Some(rearm_tx),
        };
        let client = self.client.clone();
        let state = self.state.clone();
        let (stream, handle) = spawn_stream(move |tx| async move {
            let mut pending: VecDeque<Pending> = VecDeque::new();
            loop {
                let msg = tokio::select! {
                    biased;
                    _ = &mut drain_rx => {
                        // Todo lo publicado antes de la respuesta a capture.stop
                        // ya está en el broadcast: se entrega y se termina.
                        for p in pending {
                            let ev = match p {
                                Pending::Audio(ev) => Some(ev),
                                Pending::Sidecar(SidecarMessage::Event(env)) => map_event(env.event),
                                Pending::Sidecar(_) => None,
                            };
                            if let Some(ev) = ev
                                && tx.send(ev).await.is_err() {
                                    return;
                                }
                        }
                        while let Ok(SidecarMessage::Event(env)) = rx.try_recv() {
                            if let Some(ev) = map_event(env.event)
                                && tx.send(ev).await.is_err() {
                                    return;
                                }
                        }
                        return;
                    }
                    Some(reply) = rearm_rx.recv() => {
                        let restarted = rearm_capture(&client, &state, &mut rx, &mut pending).await;
                        let _ = reply.send(restarted);
                        continue;
                    }
                    () = std::future::ready(()), if !pending.is_empty() => match pending.pop_front() {
                        Some(Pending::Sidecar(m)) => Ok(m),
                        Some(Pending::Audio(ev)) => {
                            if tx.send(ev).await.is_err() {
                                return;
                            }
                            continue;
                        }
                        None => continue,
                    },
                    msg = rx.recv() => msg,
                };
                let ev = match msg {
                    Ok(SidecarMessage::Event(env)) => match map_event(env.event) {
                        Some(ev) => ev,
                        None => continue,
                    },
                    Ok(SidecarMessage::Restarted { .. }) => match recapture(&client, &state).await {
                        Ok(Some(restarted_at)) => AudioEvent::Restarted { restarted_at },
                        Ok(None) => return,
                        Err(e) => {
                            fail_both(&tx, &format!("capture restart failed: {e}")).await;
                            return;
                        }
                    },
                    Ok(SidecarMessage::GaveUp { message }) => {
                        fail_both(&tx, &message).await;
                        return;
                    }
                    Err(RecvError::Lagged(n)) => {
                        tracing::warn!("audio consumer lagged {n} sidecar messages");
                        for track in Track::ALL {
                            let _ = tx.send(AudioEvent::Overrun { track, dropped_frames: n }).await;
                        }
                        continue;
                    }
                    Err(RecvError::Closed) => return,
                };
                if tx.send(ev).await.is_err() {
                    return;
                }
            }
        });
        self.task.set(handle);
        Ok((
            CaptureStarted {
                started_at: UnixMs(res.started_at_unix_ms),
                mic_device: res.mic_device,
                system_pids: res.system_pids,
            },
            stream,
        ))
    }

    async fn pause(&self) -> PortResult<()> {
        self.client.call(Command::CapturePause, None).await?;
        self.lock().paused = true;
        Ok(())
    }

    async fn resume(&self) -> PortResult<()> {
        self.client.call(Command::CaptureResume, None).await?;
        self.lock().paused = false;
        Ok(())
    }

    async fn stop(&self) -> PortResult<()> {
        self.lock().args = None;
        let res = self.client.call(Command::CaptureStop, None).await;
        let drain = self.lock().drain.take();
        if let Some(drain) = drain {
            let _ = drain.send(());
        }
        if let Some(mut handle) = self.task.take()
            && tokio::time::timeout(Duration::from_secs(2), &mut handle).await.is_err() {
                handle.abort();
            }
        match res {
            // Sidecar caído: no hay nada que parar.
            Ok(_) | Err(PortError::Unavailable(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }

    async fn rearm(&self) -> PortResult<UnixMs> {
        let sender = self.lock().rearm.clone();
        let gone = || PortError::Unavailable("no hay una captura en curso que rearmar".into());
        let sender = sender.ok_or_else(gone)?;
        let (reply_tx, reply_rx) = oneshot::channel();
        sender.send(reply_tx).await.map_err(|_| gone())?;
        reply_rx.await.map_err(|_| gone())?
    }

    async fn retarget(&self, system: SystemTarget) -> PortResult<()> {
        if let Some(args) = self.lock().args.as_mut() {
            args.system = SystemArgs {
                enabled: system.enabled,
                pids: system.pids.clone(),
                bundle_ids: system.bundle_ids.clone(),
            };
        }
        self.client
            .call(
                Command::CaptureRetarget(CaptureRetargetArgs {
                    pids: system.pids,
                    bundle_ids: system.bundle_ids,
                }),
                None,
            )
            .await
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(data: &str) -> AudioFrameEvent {
        AudioFrameEvent {
            track: TrackName::Mic,
            seq: 3,
            pts_us: 300_000,
            sample_rate: 16_000,
            channels: 1,
            format: "s16le".into(),
            data: data.into(),
        }
    }

    #[test]
    fn decodes_little_endian_samples() {
        let f = decode_frame(&frame("AQD+/wCAAAA=")).unwrap(); // 1, -2, i16::MIN, 0
        assert_eq!(f.samples, vec![1, -2, i16::MIN, 0]);
        assert_eq!((f.track, f.seq, f.pts_us), (Track::Mic, 3, 300_000));
    }

    #[test]
    fn rejects_bad_payloads() {
        assert!(decode_frame(&frame("@@@")).is_err());
        assert!(decode_frame(&frame("AQ==")).is_err(), "odd byte count");
        let mut f = frame("AQD+/w==");
        f.format = "f32le".into();
        assert!(decode_frame(&f).is_err());
    }

    fn sidecar_frame(seq: u64) -> SidecarMessage {
        let mut f = frame("AQD+/w==");
        f.seq = seq;
        SidecarMessage::Event(crate::protocol::EventEnvelope { ts: 0, event: Event::AudioFrame(f) })
    }

    /// `"r"` es `Restarted`; un número, el `seq` de un frame.
    fn shape(out: &[Pending]) -> Vec<String> {
        out.iter()
            .map(|p| match p {
                Pending::Audio(_) => "r".into(),
                Pending::Sidecar(SidecarMessage::Event(e)) => match &e.event {
                    Event::AudioFrame(f) => f.seq.to_string(),
                    _ => "?".into(),
                },
                Pending::Sidecar(_) => "?".into(),
            })
            .collect()
    }

    #[test]
    fn rearm_puts_restarted_between_the_old_and_the_new_audio() {
        let at = UnixMs(1);
        let f = sidecar_frame;
        assert_eq!(shape(&order_rearm(vec![f(8), f(9)], vec![f(0), f(1)], true, at)), ["8", "9", "r", "0", "1"]);
        assert_eq!(shape(&order_rearm(vec![f(8)], vec![], true, at)), ["8", "r"]);
        // La parada no contestó a tiempo: el audio viejo llega con el arranque.
        assert_eq!(shape(&order_rearm(vec![f(8)], vec![f(9), f(10), f(0), f(1)], false, at)), ["8", "9", "10", "r", "0", "1"]);
        assert_eq!(shape(&order_rearm(vec![], vec![f(9)], false, at)), ["9", "r"]);
    }
}
