//! Ensamblado, entrega y cierre de una pista, sin depender de WASAPI.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::assemble::{FrameAssembler, OUTPUT_SAMPLE_RATE, PcmFrame};
use crate::protocol::{
    self, AudioFrameEvent, AudioOverrunEvent, AudioTrackStateEvent, EventOut, Outgoing, TrackName,
    TrackStateName,
};

/// Ensamblador y salida de una pista, compartidos con el control de parada.
pub(crate) struct TrackIo {
    out: Mutex<Option<SyncSender<Outgoing>>>,
    pub(crate) track: TrackName,
    assembler: Mutex<FrameAssembler>,
    /// Frames de `audio.frame` perdidos porque el escritor se atrasó; se
    /// reportan juntos en el próximo `audio.overrun` que consiga pasar.
    dropped: AtomicU64,
    failed: AtomicBool,
    closed: AtomicBool,
}

#[derive(Debug, Clone, Copy)]
enum Delivery {
    Sent,
    Full,
    Closed,
}

/// Retraso a partir del cual se rellena, y el que se deja para no pisar un
/// paquete que esté a punto de llegar.
const FILL_AFTER_MS: u128 = 250;
const FILL_LEAVE_MS: u128 = 50;

/// El loopback de WASAPI no entrega paquetes si no suena nada. Sin rellenar ese
/// hueco, la pista del sistema quedaría más corta que la del micrófono y los
/// minutos dejarían de coincidir.
pub(crate) struct SilenceClock {
    origin: Instant,
    emitted: u64,
}

impl SilenceClock {
    pub(crate) fn new(now: Instant) -> Self {
        Self { origin: now, emitted: 0 }
    }

    /// Cuenta desde ahora (al empezar o al volver de una pausa).
    pub(crate) fn restart(&mut self, now: Instant) {
        *self = Self::new(now);
    }

    pub(crate) fn sent(&mut self, samples: usize) {
        self.emitted += samples as u64;
    }

    /// Muestras de silencio que faltan para ir a la par que el reloj.
    pub(crate) fn missing(&self, now: Instant) -> usize {
        let rate = u128::from(OUTPUT_SAMPLE_RATE);
        let expected = now.saturating_duration_since(self.origin).as_millis() * rate / 1_000;
        let lag = expected.saturating_sub(u128::from(self.emitted));
        if lag <= FILL_AFTER_MS * rate / 1_000 {
            return 0;
        }
        usize::try_from(lag - FILL_LEAVE_MS * rate / 1_000).unwrap_or(0)
    }
}

/// Etiqueta de la pista para los mensajes de stderr.
pub(crate) fn track_label(track: TrackName) -> &'static str {
    match track {
        TrackName::Mic => "mic",
        TrackName::System => "system",
    }
}

impl TrackIo {
    pub(crate) fn new(out: SyncSender<Outgoing>, track: TrackName, frame_ms: u32) -> Arc<Self> {
        Arc::new(Self {
            out: Mutex::new(Some(out)),
            track,
            assembler: Mutex::new(FrameAssembler::new(OUTPUT_SAMPLE_RATE, frame_ms)),
            dropped: AtomicU64::new(0),
            failed: AtomicBool::new(false),
            closed: AtomicBool::new(false),
        })
    }

    fn try_send(&self, event: EventOut) -> Delivery {
        let out = self.out.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(out) = out.as_ref() else { return Delivery::Closed };
        match out.try_send(protocol::event(event)) {
            Ok(()) => Delivery::Sent,
            Err(TrySendError::Full(_)) => Delivery::Full,
            Err(TrySendError::Disconnected(_)) => Delivery::Closed,
        }
    }

    /// Encola muestras emitidas como frames. Devuelve `false` si el cliente ya
    /// no lee (canal cerrado): el hilo de captura debe parar.
    pub(crate) fn push(&self, samples: &[i16]) -> bool {
        let mut assembler = self
            .assembler
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.closed.load(Ordering::Relaxed) {
            return false;
        }
        for frame in assembler.push(samples) {
            if !self.send_frame(frame) {
                return false;
            }
        }
        true
    }

    fn send_frame(&self, frame: PcmFrame) -> bool {
        let event = EventOut::AudioFrame(AudioFrameEvent {
            track: self.track,
            seq: frame.seq,
            pts_us: frame.pts_us,
            sample_rate: OUTPUT_SAMPLE_RATE,
            channels: 1,
            format: "s16le".into(),
            data: frame.base64(),
        });
        match self.try_send(event) {
            Delivery::Sent => {
                // Si antes se perdieron frames, se reportan en cuanto el canal
                // vuelve a tener sitio (mac: audio.overrun). Si el propio
                // overrun no cabe, se devuelve al recuento: no se pierde en
                // silencio y sale con la próxima entrega o en el cierre.
                let dropped = self.dropped.swap(0, Ordering::Relaxed);
                if dropped > 0 {
                    self.report_dropped(dropped);
                }
                true
            }
            Delivery::Full => {
                // No bloquea la captura: el frame se pierde y se cuenta.
                self.dropped.fetch_add(1, Ordering::Relaxed);
                true
            }
            Delivery::Closed => false,
        }
    }

    /// Emite `audio.overrun` con el recuento dado. Best effort: si el canal no
    /// admite el evento (lleno o cerrado al terminar el capture), el recuento
    /// vuelve al contador (si queda hilo vivo) y queda constancia por stderr:
    /// el cliente no debe perderlo sin rastro.
    fn report_dropped(&self, dropped: u64) {
        match self.try_send(EventOut::AudioOverrun(AudioOverrunEvent {
            track: self.track,
            dropped_frames: dropped,
        })) {
            Delivery::Sent => {}
            Delivery::Full => {
                self.dropped.fetch_add(dropped, Ordering::Relaxed);
                eprintln!(
                    "acta-win: pista {}: el canal esta lleno: {dropped} frames perdidos esperan al proximo audio.overrun",
                    track_label(self.track)
                );
            }
            Delivery::Closed => {
                eprintln!(
                    "acta-win: pista {}: capture cerrado sin poder reportar {dropped} frames perdidos",
                    track_label(self.track)
                );
            }
        }
    }

    /// Vacía el recuento de frames perdidos en los CAMINOS TERMINALES (parada
    /// y fallo de la pista): antes solo se vaciaba con la próxima entrega con
    /// éxito, que en la parada o el fallo puede no llegar jamás, y omitir el
    /// `audio.overrun` era mentirle al cliente. Se llama ANTES del estado
    /// final de la pista.
    fn flush_dropped(&self) {
        let dropped = self.dropped.swap(0, Ordering::Relaxed);
        if dropped > 0 {
            self.report_dropped(dropped);
        }
    }

    /// Pausa: olvida el parcial sin emitir. La línea temporal no avanza, así
    /// que reanudar sigue donde quedó el audio emitido (mac: `discard`).
    pub(crate) fn discard(&self) {
        self.assembler
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .discard();
    }

    /// Parada: cierra el parcial, emite `audio.track_state` stopped. mac
    /// emite el stopped desde `CaptureService.stop`, una vez paradas las
    /// pistas: aquí lo hace `controls` tras el join de los hilos.
    fn finish(&self) {
        let mut assembler = self
            .assembler
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.closed.store(true, Ordering::Relaxed);
        if let Some(frame) = assembler.flush() {
            let _ = self.send_frame(frame);
        }
        self.flush_dropped();
        if !self.failed.swap(true, Ordering::Relaxed) {
            let _ = self.try_send(EventOut::AudioTrackState(AudioTrackStateEvent {
                track: self.track,
                state: TrackStateName::Stopped,
                message: None,
            }));
        }
        // Al cerrar la salida aquí, un hilo abandonado no mantiene vivo al escritor.
        drop(self.out.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take());
    }

    /// Fallo de la pista: se reporta, la sesión sigue viva (mac: failed).
    pub(crate) fn fail(&self, message: String) {
        let _assembler = self.assembler.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.closed.load(Ordering::Relaxed) || self.failed.swap(true, Ordering::Relaxed) {
            return;
        }
        eprintln!("acta-win: pista {}: {message}", track_label(self.track));
        self.flush_dropped();
        let _ = self.try_send(EventOut::AudioTrackState(AudioTrackStateEvent {
            track: self.track,
            state: TrackStateName::Failed,
            message: Some(message),
        }));
    }
}

pub(crate) fn stop_tracks(tracks: Vec<(thread::JoinHandle<()>, Arc<TrackIo>)>, deadline: Instant) {
    for (worker, track) in tracks {
        while !worker.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        if worker.is_finished() {
            if worker.join().is_err() {
                track.fail("el hilo de captura terminó de forma inesperada".into());
            }
        } else {
            // El hilo posee sus interfaces COM. Puede terminar por su cuenta
            // sin enviar más audio tras cerrar la salida de la pista.
            track.fail("se deja de esperar al hilo de captura tras el plazo de parada".into());
        }
        track.finish();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn system_failure_leaves_the_microphone_running() {
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let system = TrackIo::new(tx.clone(), TrackName::System, 100);
        let mic = TrackIo::new(tx, TrackName::Mic, 100);
        system.fail("sin salida de audio".into());
        system.finish();
        assert!(mic.push(&[0; 800]));
        mic.discard();
        assert!(mic.push(&[0; 1_600]));
        assert!(matches!(next_event(&rx), EventOut::AudioTrackState(state)
            if state.track == TrackName::System && state.state == TrackStateName::Failed));
        assert!(matches!(next_event(&rx), EventOut::AudioFrame(frame)
            if frame.track == TrackName::Mic && frame.pts_us == 0));
        mic.finish();
        assert!(matches!(next_event(&rx), EventOut::AudioTrackState(state)
            if state.track == TrackName::Mic && state.state == TrackStateName::Stopped));
    }

    #[test]
    fn stop_does_not_wait_for_a_stuck_worker() {
        let (release, wait) = std::sync::mpsc::channel();
        let worker = thread::spawn(move || {
            let _ = wait.recv();
        });
        let (io, rx) = io();
        stop_tracks(vec![(worker, io)], Instant::now());
        assert!(matches!(next_event(&rx), EventOut::AudioTrackState(state)
            if state.state == TrackStateName::Failed));
        release.send(()).expect("el hilo sigue vivo tras detener la pista");
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_closed_track_ignores_late_samples_and_failures() {
        let (io, rx) = io();
        io.finish();
        assert!(matches!(next_event(&rx), EventOut::AudioTrackState(state)
            if state.state == TrackStateName::Stopped));
        assert!(!io.push(&[0; 1_600]));
        io.fail("fallo tardío".into());
        assert!(matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)));
    }

    /// Pista con canal acotado a 4 eventos y ensamblador de 100 ms.
    fn io() -> (Arc<TrackIo>, std::sync::mpsc::Receiver<Outgoing>) {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Outgoing>(4);
        let io = TrackIo::new(tx, TrackName::System, 100);
        (io, rx)
    }

    /// Hundir el canal para forzar entregas Full (cuentan como frames
    /// perdidos) y después vaciarlo, dejando sitio para los caminos terminales.
    fn fill_then_empty(io: &TrackIo, rx: &std::sync::mpsc::Receiver<Outgoing>) {
        // Cuatro fills (Sent, ocupan el canal) + uno más (Full → dropped = 1).
        for _ in 0..5 {
            io.push(&vec![0; 1_600]);
        }
        while rx.try_recv().is_ok() {}
    }

    fn event_data(outgoing: Outgoing) -> EventOut {
        match outgoing {
            Outgoing::Event(line) => line.event,
            Outgoing::Response(_) => panic!("respuesta inesperada"),
        }
    }

    /// Recibe el siguiente evento con plazo; un evento que no llega nunca es
    /// fallo del test, no un bloqueo.
    fn next_event(rx: &std::sync::mpsc::Receiver<Outgoing>) -> EventOut {
        event_data(rx.recv_timeout(std::time::Duration::from_secs(2)).expect("evento en plazo"))
    }

    /// Un fallo terminal no puede arrastrar el recuento de frames perdidos:
    /// el `audio.overrun` sale antes del estado `failed` de la pista.
    #[test]
    fn fail_reports_pending_dropped_frames_before_the_failed_state() {
        let (io, rx) = io();
        fill_then_empty(&io, &rx);
        io.fail("no data".into());
        let first = next_event(&rx);
        let second = next_event(&rx);
        match first {
            EventOut::AudioOverrun(o) => assert_eq!(o.dropped_frames, 1),
            other => panic!("primero debía ir el overrun, llegó {other:?}"),
        }
        match second {
            EventOut::AudioTrackState(s) => {
                assert_eq!(s.state, TrackStateName::Failed);
            }
            other => panic!("después debía ir el estado failed, llegó {other:?}"),
        }
        assert!(rx.try_recv().is_err(), "sobran eventos tras el fallo");
    }

    /// Y lo mismo en la parada cuando no hay parcial que enviar: sin frames
    /// nuevos que «traigan» el overrun, el contador igual se vacía antes del
    /// estado `stopped`.
    #[test]
    fn finish_reports_pending_dropped_frames_before_the_stopped_state() {
        let (io, rx) = io();
        fill_then_empty(&io, &rx);
        io.finish();
        let first = next_event(&rx);
        let second = next_event(&rx);
        match first {
            EventOut::AudioOverrun(o) => assert_eq!(o.dropped_frames, 1),
            other => panic!("primero debía ir el overrun, llegó {other:?}"),
        }
        match second {
            EventOut::AudioTrackState(s) => {
                assert_eq!(s.state, TrackStateName::Stopped);
            }
            other => panic!("después debía ir el estado stopped, llegó {other:?}"),
        }
        assert!(rx.try_recv().is_err(), "sobran eventos tras la parada");
    }

    /// Comportamiento ya fijado (se toca con `send_frame`, el mismo código que
    /// cambian los caminos terminales): el recuento de frames perdidos sale
    /// como `audio.overrun` en cuanto la entrega vuelve a tener sitio.
    #[test]
    fn dropped_frames_are_reported_when_delivery_recovers() {
        let (io, rx) = io();
        for _ in 0..4 {
            assert!(io.push(&vec![0; 1_600])); // Sent (ocupa el canal)
        }
        assert!(io.push(&vec![0; 1_600])); // Full → dropped = 1
        assert!(io.push(&vec![0; 1_600])); // Full → dropped = 2
        // Devolución con sitio: el frame entra y el recuento pendiente sale
        // detrás de él como overrun.
        for _ in 0..4 {
            assert!(
                rx.recv_timeout(std::time::Duration::from_secs(2)).is_ok(),
                "frames seq 0-3 en el canal"
            );
        }
        assert!(io.push(&vec![0; 1_600])); // Sent buf 0→1, luego overrun buf 2
        match next_event(&rx) {
            EventOut::AudioFrame(_) => {} // frame seq 6 (los perdidos, 4 y 5, no entran)
            other => panic!("se esperaba el frame seq 6, llegó {other:?}"),
        }
        let overrun = next_event(&rx);
        match overrun {
            EventOut::AudioOverrun(o) => assert_eq!(o.dropped_frames, 2),
            other => panic!("se esperaba el overrun diferido, llegó {other:?}"),
        }
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn silence_fills_only_what_the_clock_says_is_missing() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut c = SilenceClock::new(t0);
        assert_eq!(c.missing(at(200)), 0, "un paquete que tarda no es silencio");
        // 10 s sin que suene nada: se rellena casi todo y queda a la par.
        let n = c.missing(at(10_000));
        assert_eq!(n, 9_950 * 16);
        c.sent(n);
        assert_eq!(c.missing(at(10_000)), 0);
        // Con audio seguido no se mete nada.
        c.sent(1_000 * 16);
        assert_eq!(c.missing(at(11_000)), 0);
        // Ir por delante del reloj tampoco.
        c.sent(5_000 * 16);
        assert_eq!(c.missing(at(12_000)), 0);
        // La pausa no cuenta.
        c.restart(at(60_000));
        assert_eq!(c.missing(at(60_200)), 0);
    }
}
