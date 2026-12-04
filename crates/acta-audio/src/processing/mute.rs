//! Cuándo ha estado silenciado el micro del propio usuario según Teams (el
//! roster trae `muted` por participante). Lógica PURA, en tiempo media.
//!
//! Sirve para no atribuir a «Yo» lo que el micro recoge mientras el usuario
//! está silenciado en la llamada. Es una pista, no una prueba, así que solo
//! cuenta si cumple TODO esto:
//! - La señal es del propio usuario (`is_self`) y trae `muted` (no `None`).
//! - Es reciente: un estado «silenciado» sin señales posteriores vale como
//!   mucho [`MUTE_STALE_MS`] después de la última señal que llegó de Teams
//!   (cualquiera: mientras alguien habla siguen llegando, y eso prueba que la
//!   lectura de Teams sigue viva).
//! - El segmento cae ENTERO dentro del tramo, con [`MUTE_MARGIN_MS`] de margen
//!   en cada borde (la lectura de Teams va con retraso: se puede hablar justo
//!   antes de ver el cambio).
//!
//! Sin señal (Meet, Accesibilidad sin permiso) no hay tramos: solo actúa el
//! filtro de eco.

use acta_core::detection::SpeakerSignal;
use acta_core::recording::SessionManifest;

/// Margen en cada borde del tramo silenciado.
pub const MUTE_MARGIN_MS: u64 = 1_500;
/// Cuánto se fía de «silenciado» sin ninguna señal nueva de Teams.
pub const MUTE_STALE_MS: u64 = 5 * 60_000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MuteTimeline {
    /// Cambios de estado del micro propio (ms media, `muted`), en orden.
    states: Vec<(u64, Option<bool>)>,
    /// Última señal de Teams de cualquier tipo.
    last_signal_ms: u64,
}

impl MuteTimeline {
    /// Tramos a partir de las señales guardadas (`live/speakers.jsonl`). Las
    /// que caen fuera de lo grabado (pausas) no se usan.
    pub fn from_signals(signals: &[SpeakerSignal], manifest: &SessionManifest) -> Self {
        let mut t = Self::default();
        for s in signals {
            if let Some(at) = manifest.wall_to_media(s.at()) {
                t.on_signal(s, at.0);
            }
        }
        t
    }

    /// Incorpora una señal vista en `at_ms` (tiempo media).
    pub fn on_signal(&mut self, signal: &SpeakerSignal, at_ms: u64) {
        let at_ms = at_ms.max(self.states.last().map_or(0, |s| s.0));
        self.last_signal_ms = self.last_signal_ms.max(at_ms);
        let SpeakerSignal::Roster { participants, .. } = signal else { return };
        let Some(me) = participants.iter().find(|p| p.is_self) else { return };
        if self.states.last().map(|s| s.1) != Some(me.muted) {
            self.states.push((at_ms, me.muted));
        }
    }

    /// ¿El tramo `[start_ms, end_ms)` cae entero dentro de un tramo en el que
    /// el usuario estaba silenciado (y la señal es fiable)?
    pub fn covers(&self, start_ms: u64, end_ms: u64) -> bool {
        if end_ms <= start_ms {
            return false;
        }
        let Some(i) = self.states.iter().rposition(|(at, _)| *at <= start_ms) else { return false };
        let (from, state) = self.states[i];
        if state != Some(true) {
            return false;
        }
        let until = self
            .states
            .get(i + 1)
            .map_or(self.last_signal_ms.max(from) + MUTE_STALE_MS, |(at, _)| *at);
        start_ms >= from + MUTE_MARGIN_MS && end_ms + MUTE_MARGIN_MS <= until
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acta_core::detection::Participant;
    use acta_core::time::UnixMs;

    fn roster(me: Option<bool>, other: Option<bool>) -> SpeakerSignal {
        SpeakerSignal::Roster {
            participants: vec![
                Participant { name: "Ana".into(), is_self: false, muted: other },
                Participant { name: "Edu".into(), is_self: true, muted: me },
            ],
            at: UnixMs(0),
        }
    }

    fn active() -> SpeakerSignal {
        SpeakerSignal::Active { names: vec!["Ana".into()], at: UnixMs(0) }
    }

    #[test]
    fn a_segment_entirely_inside_my_muted_span_is_covered() {
        let mut t = MuteTimeline::default();
        t.on_signal(&roster(Some(false), None), 0);
        t.on_signal(&roster(Some(true), None), 10_000);
        t.on_signal(&roster(Some(false), None), 30_000);
        assert!(t.covers(12_000, 20_000));
        assert!(t.covers(11_500, 28_500), "justo en los márgenes");
    }

    #[test]
    fn a_segment_that_touches_the_edges_or_leaves_the_span_is_kept() {
        let mut t = MuteTimeline::default();
        t.on_signal(&roster(Some(true), None), 10_000);
        t.on_signal(&roster(Some(false), None), 30_000);
        assert!(!t.covers(9_000, 14_000), "empieza antes de silenciar");
        assert!(!t.covers(11_000, 14_000), "dentro del margen inicial");
        assert!(!t.covers(20_000, 29_000), "dentro del margen final");
        assert!(!t.covers(20_000, 35_000), "acaba ya desmuteado");
        assert!(!t.covers(31_000, 33_000), "después de desmutear");
        assert!(!t.covers(15_000, 15_000), "vacío");
    }

    #[test]
    fn only_my_own_known_state_counts() {
        let mut t = MuteTimeline::default();
        t.on_signal(&roster(None, Some(true)), 1_000);
        assert!(!t.covers(5_000, 8_000), "otro participante silenciado no dice nada de mí");
        t.on_signal(&roster(None, None), 2_000);
        assert!(!t.covers(5_000, 8_000), "desconocido (None) no es silenciado");
        let no_self = SpeakerSignal::Roster {
            participants: vec![Participant { name: "Ana".into(), is_self: false, muted: Some(true) }],
            at: UnixMs(0),
        };
        t.on_signal(&no_self, 3_000);
        assert!(!t.covers(5_000, 8_000));
    }

    #[test]
    fn without_any_signal_nothing_is_covered() {
        let t = MuteTimeline::default();
        assert!(!t.covers(0, 60_000), "Meet: solo actúa el filtro de eco");
    }

    #[test]
    fn an_unknown_state_ends_the_muted_span() {
        let mut t = MuteTimeline::default();
        t.on_signal(&roster(Some(true), None), 10_000);
        t.on_signal(&roster(None, None), 20_000);
        assert!(t.covers(12_000, 17_000));
        assert!(!t.covers(22_000, 25_000));
    }

    #[test]
    fn an_open_muted_span_is_trusted_only_while_teams_keeps_sending_signals() {
        let mut t = MuteTimeline::default();
        t.on_signal(&roster(Some(true), None), 10_000);
        // Sin más señales: vale hasta 5 min después de la última.
        assert!(t.covers(20_000, 100_000));
        assert!(!t.covers(20_000, 10_000 + MUTE_STALE_MS));
        // Teams sigue vivo (alguien habla): el tramo se extiende.
        t.on_signal(&active(), 400_000);
        assert!(t.covers(20_000, 500_000));
        assert!(!t.covers(20_000, 400_000 + MUTE_STALE_MS));
    }

    #[test]
    fn repeating_the_same_state_does_not_split_the_span() {
        let mut t = MuteTimeline::default();
        t.on_signal(&roster(Some(true), None), 10_000);
        t.on_signal(&roster(Some(true), Some(true)), 20_000);
        assert!(t.covers(12_000, 40_000));
    }

    #[test]
    fn from_signals_converts_wall_time_to_media_time_and_skips_pauses() {
        use acta_core::recording::{AudioFormat, ManifestStatus, RecordingSpan};
        use acta_core::time::MediaMs;
        let m = SessionManifest {
            version: SessionManifest::VERSION,
            meeting_id: acta_core::ids::MeetingId::from_u128(1),
            status: ManifestStatus::Stopped,
            created_at: UnixMs(1_000_000),
            updated_at: UnixMs(1_000_000),
            app: None,
            format: AudioFormat::WORKING,
            segment_seconds: 30,
            spans: vec![RecordingSpan { wall_start: UnixMs(1_000_000), wall_end: Some(UnixMs(1_060_000)), media_start: MediaMs(0) }],
            tracks: vec![],
            stop_reason: None,
        };
        let at = |ms: i64, sig: SpeakerSignal| match sig {
            SpeakerSignal::Roster { participants, .. } => SpeakerSignal::Roster { participants, at: UnixMs(1_000_000 + ms) },
            SpeakerSignal::Active { names, .. } => SpeakerSignal::Active { names, at: UnixMs(1_000_000 + ms) },
            SpeakerSignal::AccessibilityMissing { .. } => SpeakerSignal::AccessibilityMissing { at: UnixMs(1_000_000 + ms) },
        };
        let signals = vec![
            at(10_000, roster(Some(true), None)),
            at(90_000, roster(Some(false), None)), // fuera de lo grabado: se ignora
        ];
        let t = MuteTimeline::from_signals(&signals, &m);
        assert!(t.covers(12_000, 50_000));
    }
}
