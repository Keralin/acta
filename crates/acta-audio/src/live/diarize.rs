//! Diarización EN VIVO de la pista system (sin depender de Teams).
//!
//! Una tarea aparte, cada ~15 s, diariza los últimos N minutos del system
//! (anillo propio: el `LiveTap` tira lo confirmado). Casa etiquetas con
//! hablantes de la sesión por coseno de embedding y solape temporal; nombra
//! con huellas o, con prioridad, con Active/Roster de Teams. Nunca bloquea
//! el audio ni el ASR: si va lenta dobla el intervalo; 3 fallos → se apaga.

use crate::live::{LiveSession, LiveUpdate, dbfs, write_temp_wav};
use crate::vectors_math::{cosine, normalize};
use acta_core::api::{LIVE_SPEAKER_OTHERS, LiveSegment, LiveTranscript};
use acta_core::detection::SpeakerSignal;
use acta_core::layout::DataLayout;
use acta_core::library::VoiceprintStore;
use acta_core::transcription::{DiarizationResult, DiarizeOptions, Diarizer, Voiceprint};
use acta_core::PortResult;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Solape mínimo (ms) con un turno previo o con Teams para casar / nombrar.
const MIN_OVERLAP_MS: u64 = 1_000;

/// Voz mínima para dar de alta a alguien nuevo: por debajo suele ser ruido o un cruce
/// de voces, y llenaría la pantalla de «Hablante 7». Sale como «otros».
const MIN_NEW_SPEAKER_MS: u64 = 3_000;

/// El WAV temporal y su resultado (lleva datos de voz) no se quedan en disco, ni
/// siquiera si se corta la pasada a la mitad.
pub fn remove_temp(wav: &std::path::Path) {
    let _ = std::fs::remove_file(wav);
    let _ = std::fs::remove_file(wav.with_extension("diarization.json"));
}

struct TempFiles(std::path::PathBuf);

impl Drop for TempFiles {
    fn drop(&mut self) {
        remove_temp(&self.0);
    }
}

/// Ajustes del worker de diarización en vivo.
#[derive(Debug, Clone)]
pub struct LiveDiarizeConfig {
    pub rate: u32,
    /// Cada cuánto se intenta una pasada.
    pub every: Duration,
    /// Tope del intervalo tras ralentizar (carga).
    pub max_every: Duration,
    /// Ventana deslizante (últimos N ms de system).
    pub window_ms: u64,
    /// Por debajo, la ventana es silencio y no se diariza.
    pub silence_dbfs: f32,
    /// Umbral coseno (mismo que huellas del procesado final).
    pub min_similarity: f32,
}

impl Default for LiveDiarizeConfig {
    fn default() -> Self {
        Self {
            rate: 16_000,
            every: Duration::from_secs(15),
            max_every: Duration::from_secs(60),
            window_ms: 5 * 60 * 1_000,
            silence_dbfs: -50.0,
            min_similarity: 0.75,
        }
    }
}

/// Anillo acotado de la pista system (independiente del `LiveTap`).
#[derive(Debug, Default)]
pub struct SystemRing {
    /// Sample de `buf[0]` en la línea media.
    start: u64,
    buf: Vec<i16>,
    max_samples: u64,
}

impl SystemRing {
    pub fn new(max_samples: u64) -> Self {
        Self { start: 0, buf: Vec::new(), max_samples: max_samples.max(1) }
    }

    pub fn append(&mut self, position: u64, data: &[i16]) {
        if self.buf.is_empty() && self.start == 0 {
            self.start = position;
        }
        let end = self.start + self.buf.len() as u64;
        if position > end {
            self.buf.resize(self.buf.len() + (position - end) as usize, 0);
        } else if position < end {
            let skip = ((end - position) as usize).min(data.len());
            self.buf.extend_from_slice(&data[skip..]);
            self.trim();
            return;
        }
        self.buf.extend_from_slice(data);
        self.trim();
    }

    /// Recorta por tandas: hacerlo en cada frame movería toda la ventana (10 MB)
    /// diez veces por segundo en el camino del audio.
    fn trim(&mut self) {
        if self.buf.len() as u64 <= self.max_samples + self.max_samples / 10 {
            return;
        }
        let drop = self.buf.len() as u64 - self.max_samples;
        self.buf.drain(..drop as usize);
        self.start += drop;
    }

    pub fn end(&self) -> u64 {
        self.start + self.buf.len() as u64
    }

    /// Toda la ventana del anillo (ya acotada).
    pub fn samples(&self) -> (u64, Vec<i16>) {
        let extra = (self.buf.len() as u64).saturating_sub(self.max_samples);
        (self.start + extra, self.buf[extra as usize..].to_vec())
    }
}

/// Turno ya asignado a un hablante estable de la sesión.
#[derive(Debug, Clone)]
struct AssignedTurn {
    start_ms: u64,
    end_ms: u64,
    speaker_idx: usize,
}

/// Hablante estable de esta reunión en vivo.
#[derive(Debug, Clone)]
struct SessionSpeaker {
    /// Etiqueta genérica fija («Hablante 1») para color/orden.
    generic: String,
    embedding: Vec<f32>,
    /// Nombre puesto por Teams (manda sobre huella y genérico).
    teams_name: Option<String>,
    /// Nombre de huella (si no hay Teams).
    voiceprint_name: Option<String>,
}

impl SessionSpeaker {
    fn shown(&self) -> &str {
        self.teams_name
            .as_deref()
            .or(self.voiceprint_name.as_deref())
            .unwrap_or(&self.generic)
    }
}

/// Tramo Active de Teams en tiempo media.
#[derive(Debug, Clone)]
struct ActiveSpan {
    start_ms: u64,
    end_ms: Option<u64>,
    names: Vec<String>,
}

/// Libro de hablantes de la sesión en vivo (pista system).
#[derive(Debug, Default)]
pub struct LiveSpeakerBook {
    speakers: Vec<SessionSpeaker>,
    turns: Vec<AssignedTurn>,
    active: Vec<ActiveSpan>,
    /// Hasta dónde del anillo ya se diarizó con voz (evita pasadas vacías).
    last_end_sample: u64,
    embedding_model: String,
}

impl LiveSpeakerBook {
    pub fn on_signal(&mut self, signal: &SpeakerSignal, at_ms: u64) {
        match signal {
            SpeakerSignal::Active { names, .. } => {
                if let Some(last) = self.active.last_mut()
                    && last.end_ms.is_none()
                {
                    last.end_ms = Some(at_ms);
                }
                if !names.is_empty() {
                    self.active.push(ActiveSpan {
                        start_ms: at_ms,
                        end_ms: None,
                        names: names.iter().map(|n| n.trim().to_owned()).filter(|n| !n.is_empty()).collect(),
                    });
                }
            }
            SpeakerSignal::Roster { .. } | SpeakerSignal::AccessibilityMissing { .. } => {}
        }
    }

    /// Nombre para un segmento system; «otros» hasta que haya turno.
    pub fn speaker_for(&self, start_ms: u64, end_ms: u64) -> String {
        let mut best: Option<(u64, usize)> = None;
        for t in &self.turns {
            let ov = overlap(start_ms, end_ms, t.start_ms, t.end_ms);
            if ov == 0 {
                continue;
            }
            if best.is_none_or(|(b, _)| ov > b) {
                best = Some((ov, t.speaker_idx));
            }
        }
        match best {
            Some((_, i)) => self.speakers.get(i).map(|s| s.shown().to_owned()).unwrap_or_else(|| LIVE_SPEAKER_OTHERS.to_owned()),
            None => LIVE_SPEAKER_OTHERS.to_owned(),
        }
    }

    /// Incorpora un resultado de diarización (tiempos relativos a `offset_ms`).
    /// Devuelve `true` si cambió algún nombre o turno.
    pub fn absorb(
        &mut self,
        result: &DiarizationResult,
        offset_ms: u64,
        min_similarity: f32,
        voiceprints: &[(String, Vec<f32>, String)],
    ) -> bool {
        if result.turns.is_empty() {
            return false;
        }
        self.embedding_model = result.embedding_model.clone();
        let label_to_idx = match_labels(self, result, offset_ms, min_similarity);
        let mut changed = false;

        for (label, idx) in &label_to_idx {
            let Some(emb) = result.speakers.iter().find(|s| &s.label == label).map(|s| s.embedding.clone()) else {
                continue;
            };
            let emb = normalize(&emb);
            if let Some(sp) = self.speakers.get_mut(*idx)
                && !emb.is_empty()
            {
                // Refuerza el embedding medio de la sesión.
                if sp.embedding.is_empty() {
                    sp.embedding = emb.clone();
                } else {
                    sp.embedding = crate::vectors_math::merge_mean(&sp.embedding, 1, &emb);
                }
            }
            // Huella (solo si aún no hay nombre de Teams).
            if let Some(sp) = self.speakers.get_mut(*idx)
                && sp.teams_name.is_none()
                && sp.voiceprint_name.is_none()
                && let Some(name) = match_voiceprint(&emb, &self.embedding_model, min_similarity, voiceprints)
            {
                sp.voiceprint_name = Some(name);
                changed = true;
            }
        }

        // Turnos absolutos de esta pasada.
        let mut new_turns: Vec<AssignedTurn> = Vec::new();
        for t in &result.turns {
            let Some(&idx) = label_to_idx.get(&t.label) else { continue };
            new_turns.push(AssignedTurn {
                start_ms: offset_ms + t.start_ms,
                end_ms: offset_ms + t.end_ms,
                speaker_idx: idx,
            });
        }
        // Sustituye la zona de la ventana; conserva turnos anteriores a ella.
        let win_start = offset_ms;
        let win_end = result.turns.iter().map(|t| offset_ms + t.end_ms).max().unwrap_or(offset_ms);
        let before: Vec<AssignedTurn> = self.turns.iter().filter(|t| t.end_ms <= win_start).cloned().collect();
        let after: Vec<AssignedTurn> = self.turns.iter().filter(|t| t.start_ms >= win_end).cloned().collect();
        if before.len() + after.len() + new_turns.len() != self.turns.len()
            || new_turns.iter().zip(self.turns.iter().filter(|t| t.start_ms < win_end && t.end_ms > win_start)).any(|(a, b)| {
                a.speaker_idx != b.speaker_idx || a.start_ms != b.start_ms || a.end_ms != b.end_ms
            })
        {
            changed = true;
        }
        self.turns = before;
        self.turns.extend(new_turns);
        self.turns.extend(after);
        self.turns.sort_by_key(|t| (t.start_ms, t.end_ms));

        // Teams manda: nombre por solape con Active.
        if self.apply_teams_names() {
            changed = true;
        }
        changed
    }

    pub fn apply_teams_names(&mut self) -> bool {
        let mut changed = false;
        let open_end = self.turns.iter().map(|t| t.end_ms).max().unwrap_or(0).saturating_add(60_000);
        let mut scores: HashMap<(usize, String), u64> = HashMap::new();
        for t in &self.turns {
            for a in &self.active {
                let a_end = a.end_ms.unwrap_or(open_end);
                let ov = overlap(t.start_ms, t.end_ms, a.start_ms, a_end);
                if ov < MIN_OVERLAP_MS {
                    continue;
                }
                for n in &a.names {
                    *scores.entry((t.speaker_idx, n.clone())).or_default() += ov;
                }
            }
        }
        let mut ranked: Vec<((usize, String), u64)> = scores.into_iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let mut used_names: HashSet<String> = HashSet::new();
        let mut used_speakers: HashSet<usize> = HashSet::new();
        for ((idx, name), _) in ranked {
            if used_names.contains(&name) || used_speakers.contains(&idx) {
                continue;
            }
            used_names.insert(name.clone());
            used_speakers.insert(idx);
            if let Some(sp) = self.speakers.get_mut(idx)
                && sp.teams_name.as_deref() != Some(name.as_str())
            {
                sp.teams_name = Some(name);
                changed = true;
            }
        }
        changed
    }
}

fn overlap(a0: u64, a1: u64, b0: u64, b1: u64) -> u64 {
    a1.min(b1).saturating_sub(a0.max(b0))
}

fn match_voiceprint(
    emb: &[f32],
    model: &str,
    min_similarity: f32,
    voiceprints: &[(String, Vec<f32>, String)],
) -> Option<String> {
    let mut best: Option<(f32, &str)> = None;
    for (name, vemb, vmodel) in voiceprints {
        if vmodel != model || vemb.len() != emb.len() {
            continue;
        }
        let s = cosine(emb, vemb);
        if s >= min_similarity && best.is_none_or(|(b, _)| s > b) {
            best = Some((s, name.as_str()));
        }
    }
    best.map(|(_, n)| n.to_owned())
}

/// Casa etiquetas efímeras del diarizador con hablantes estables.
fn match_labels(
    book: &mut LiveSpeakerBook,
    result: &DiarizationResult,
    offset_ms: u64,
    min_similarity: f32,
) -> HashMap<String, usize> {
    let mut map = HashMap::new();
    let mut used: HashSet<usize> = HashSet::new();

    // 1) Coseno de embeddings.
    let mut scored: Vec<(String, usize, f32)> = Vec::new();
    for sp in &result.speakers {
        if sp.embedding.is_empty() {
            continue;
        }
        let emb = normalize(&sp.embedding);
        for (i, known) in book.speakers.iter().enumerate() {
            if known.embedding.is_empty() {
                continue;
            }
            let s = cosine(&emb, &known.embedding);
            if s >= min_similarity {
                scored.push((sp.label.clone(), i, s));
            }
        }
    }
    scored.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
    for (label, idx, _) in scored {
        if map.contains_key(&label) || used.contains(&idx) {
            continue;
        }
        map.insert(label, idx);
        used.insert(idx);
    }

    // 2) Solape temporal en la zona común (hablante que vuelve / etiqueta nueva).
    for sp in &result.speakers {
        if map.contains_key(&sp.label) {
            continue;
        }
        let mut best: Option<(u64, usize)> = None;
        for t in result.turns.iter().filter(|t| t.label == sp.label) {
            let a0 = offset_ms + t.start_ms;
            let a1 = offset_ms + t.end_ms;
            for known in &book.turns {
                if used.contains(&known.speaker_idx) {
                    continue;
                }
                let ov = overlap(a0, a1, known.start_ms, known.end_ms);
                if ov < MIN_OVERLAP_MS {
                    continue;
                }
                if best.is_none_or(|(b, _)| ov > b) {
                    best = Some((ov, known.speaker_idx));
                }
            }
        }
        if let Some((_, idx)) = best {
            map.insert(sp.label.clone(), idx);
            used.insert(idx);
        }
    }

    // 3) Nuevos hablantes en orden de aparición.
    let mut order: Vec<String> = Vec::new();
    for t in &result.turns {
        if !order.contains(&t.label) {
            order.push(t.label.clone());
        }
    }
    for label in order {
        if map.contains_key(&label) {
            continue;
        }
        let Some(found) = result.speakers.iter().find(|s| s.label == label && s.total_ms >= MIN_NEW_SPEAKER_MS) else {
            continue;
        };
        let emb = normalize(&found.embedding);
        let n = book.speakers.len() + 1;
        let generic = format!("Hablante {n}");
        book.speakers.push(SessionSpeaker {
            generic,
            embedding: emb,
            teams_name: None,
            voiceprint_name: None,
        });
        let idx = book.speakers.len() - 1;
        map.insert(label, idx);
    }
    map
}

/// Etiqueta los segmentos system con el libro actual.
pub fn tag_system_segments(book: &LiveSpeakerBook, segments: Vec<LiveSegment>) -> Vec<LiveSegment> {
    segments
        .into_iter()
        .map(|mut s| {
            if s.id.starts_with("system-") {
                s.speaker = book.speaker_for(s.start_ms, s.end_ms);
            }
            s
        })
        .collect()
}

/// Reemite todos los segmentos system con el hablante actual (mismo id).
pub fn reemit_system(session: &LiveSession) -> Vec<LiveSegment> {
    let book = session.speakers.lock().unwrap_or_else(|e| e.into_inner());
    let tracks = session.tracks.lock().unwrap_or_else(|e| e.into_inner());
    let Some(sys) = tracks.iter().find(|t| t.track == acta_core::recording::Track::System) else {
        return Vec::new();
    };
    tag_system_segments(&book, sys.all())
}

/// Snapshot de huellas con embedding (tests).
pub fn voiceprints_from(vps: &[Voiceprint]) -> Vec<(String, Vec<f32>, String)> {
    vps.iter().map(|v| (v.display_name.clone(), normalize(&v.embedding), v.model.clone())).collect()
}

/// Una pasada: WAV del anillo → diariza → actualiza el libro.
pub async fn step_diarize(
    session: &LiveSession,
    diarizer: &dyn Diarizer,
    layout: &DataLayout,
    cfg: &LiveDiarizeConfig,
    voiceprints: &[(String, Vec<f32>, String)],
) -> PortResult<Option<Vec<LiveSegment>>> {
    step_diarize_inner(session, diarizer, layout, cfg, voiceprints, None).await
}

async fn step_diarize_inner(
    session: &LiveSession,
    diarizer: &dyn Diarizer,
    layout: &DataLayout,
    cfg: &LiveDiarizeConfig,
    voiceprints: &[(String, Vec<f32>, String)],
    store: Option<&dyn VoiceprintStore>,
) -> PortResult<Option<Vec<LiveSegment>>> {
    let (start_sample, samples) = {
        let ring = session.system_ring.lock().unwrap_or_else(|e| e.into_inner());
        ring.samples()
    };
    if samples.is_empty() {
        return Ok(None);
    }
    let rate = u64::from(cfg.rate);
    let end_sample = start_sample + samples.len() as u64;
    {
        let book = session.speakers.lock().unwrap_or_else(|e| e.into_inner());
        if end_sample <= book.last_end_sample {
            return Ok(None);
        }
    }
    if dbfs(&samples) < cfg.silence_dbfs {
        let mut book = session.speakers.lock().unwrap_or_else(|e| e.into_inner());
        book.last_end_sample = end_sample;
        return Ok(None);
    }
    let wav = layout.live_diarize_wav(session.meeting_id);
    let _temp = TempFiles(wav.clone());
    write_temp_wav(&wav, cfg.rate, samples).await?;
    let result = diarizer.diarize(&wav, DiarizeOptions::default(), None).await?;
    let offset_ms = start_sample * 1_000 / rate;

    let mut vps = voiceprints.to_vec();
    if let Some(store) = store {
        for sp in result.speakers.iter().filter(|s| !s.embedding.is_empty()) {
            match store.nearest_voiceprint(&sp.embedding, &result.embedding_model, cfg.min_similarity).await {
                Ok(Some((vp, _))) => {
                    if !vps.iter().any(|(n, _, m)| n == &vp.display_name && m == &vp.model) {
                        vps.push((vp.display_name, normalize(&vp.embedding), vp.model));
                    }
                }
                Ok(None) => {}
                Err(e) => tracing::debug!("huella en vivo: {e}"),
            }
        }
    }

    let changed = {
        let mut book = session.speakers.lock().unwrap_or_else(|e| e.into_inner());
        let c = book.absorb(&result, offset_ms, cfg.min_similarity, &vps);
        book.last_end_sample = end_sample;
        c
    };
    if !changed {
        return Ok(Some(Vec::new()));
    }
    Ok(Some(reemit_system(session)))
}

/// Bucle del worker hasta abort (parada de grabación).
pub async fn run(
    session: Arc<LiveSession>,
    diarizer: Arc<dyn Diarizer>,
    layout: DataLayout,
    mut cfg: LiveDiarizeConfig,
    voiceprints: Vec<(String, Vec<f32>, String)>,
    voiceprint_store: Option<Arc<dyn VoiceprintStore>>,
    on_update: impl Fn(LiveUpdate) + Send + Sync + 'static,
) {
    let mut interval = cfg.every;
    let mut failures = 0u32;
    loop {
        tokio::time::sleep(interval).await;
        let started = Instant::now();
        let result = step_diarize_inner(
            &session,
            diarizer.as_ref(),
            &layout,
            &cfg,
            &voiceprints,
            voiceprint_store.as_deref(),
        )
        .await;
        match result {
            Ok(Some(segments)) => {
                failures = 0;
                if !segments.is_empty() {
                    on_update(LiveUpdate {
                        transcript: LiveTranscript { session_id: session.meeting_id, segments },
                        partials: Vec::new(),
                    });
                }
            }
            Ok(None) => {
                failures = 0;
            }
            Err(e) => {
                failures += 1;
                tracing::warn!("diarización en vivo: {e}");
                if failures >= 3 {
                    tracing::warn!("diarización en vivo desactivada tras 3 fallos seguidos");
                    return;
                }
            }
        }
        let elapsed = started.elapsed();
        if elapsed > interval / 5 {
            interval = (interval * 2).min(cfg.max_every);
            cfg.every = interval;
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use acta_core::ids::MeetingId;
    use acta_core::recording::Track;
    use acta_core::time::UnixMs;
    use acta_core::transcription::{DiarizationTurn, DiarizedSpeaker};
    use acta_core::{PortError, PortResult};
    use async_trait::async_trait;
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn emb(x: f32, y: f32) -> Vec<f32> {
        normalize(&[x, y, 0.0])
    }

    fn result(model: &str, speakers: Vec<(&str, Vec<f32>)>, turns: Vec<(&str, u64, u64)>) -> DiarizationResult {
        DiarizationResult {
            embedding_model: model.into(),
            speakers: speakers
                .into_iter()
                .map(|(l, e)| DiarizedSpeaker { label: l.into(), embedding: e, total_ms: 10_000 })
                .collect(),
            turns: turns
                .into_iter()
                .map(|(l, a, b)| DiarizationTurn { label: l.into(), start_ms: a, end_ms: b })
                .collect(),
        }
    }

    #[test]
    fn ring_keeps_only_the_last_window_and_pads_gaps() {
        let mut r = SystemRing::new(8);
        r.append(0, &[1, 2, 3, 4]);
        r.append(6, &[7, 8, 9, 10]);
        assert_eq!(r.samples().1, vec![3, 4, 0, 0, 7, 8, 9, 10]);
        assert_eq!(r.samples().0, 2);
    }

    #[test]
    fn the_ring_does_not_move_the_whole_window_on_every_frame() {
        let mut r = SystemRing::new(100);
        for i in 0..1_000u64 {
            r.append(i, &[i as i16]);
            assert!(r.buf.len() <= 110);
        }
        let (start, samples) = r.samples();
        assert_eq!((start, samples.len()), (900, 100));
        assert_eq!((samples[0], samples[99]), (900, 999));
    }

    #[test]
    fn a_burst_too_short_to_be_a_person_stays_as_others() {
        let mut book = LiveSpeakerBook::default();
        let mut res = result("m", vec![("S0", emb(1.0, 0.0)), ("S1", emb(0.0, 1.0))], vec![("S0", 0, 8_000), ("S1", 9_000, 10_000)]);
        res.speakers[1].total_ms = 1_000;
        book.absorb(&res, 0, 0.75, &[]);
        assert_eq!(book.speaker_for(1_000, 2_000), "Hablante 1");
        assert_eq!(book.speaker_for(9_000, 10_000), LIVE_SPEAKER_OTHERS);
    }

    #[test]
    fn temporary_audio_and_voice_data_never_stay_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("diarize.wav");
        std::fs::write(&wav, b"x").unwrap();
        std::fs::write(dir.path().join("diarize.diarization.json"), b"x").unwrap();
        drop(TempFiles(wav));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn labels_that_swap_stay_the_same_speaker_by_embedding() {
        let mut book = LiveSpeakerBook::default();
        let a = emb(1.0, 0.0);
        let b = emb(0.0, 1.0);
        let r1 = result("m", vec![("S0", a.clone()), ("S1", b.clone())], vec![("S0", 0, 2_000), ("S1", 2_000, 4_000)]);
        assert!(book.absorb(&r1, 0, 0.75, &[]));
        assert_eq!(book.speaker_for(100, 1_500), "Hablante 1");
        assert_eq!(book.speaker_for(2_500, 3_500), "Hablante 2");
        // Segunda pasada: etiquetas al revés, mismos embeddings.
        let r2 = result("m", vec![("S0", b.clone()), ("S1", a.clone())], vec![("S0", 0, 2_000), ("S1", 2_000, 4_000)]);
        book.absorb(&r2, 10_000, 0.75, &[]);
        assert_eq!(book.speaker_for(10_100, 11_500), "Hablante 2");
        assert_eq!(book.speaker_for(12_100, 13_500), "Hablante 1");
        assert_eq!(book.speakers.len(), 2);
    }

    #[test]
    fn speaker_who_returns_after_minutes_keeps_the_same_slot() {
        let mut book = LiveSpeakerBook::default();
        let a = emb(1.0, 0.0);
        let b = emb(0.0, 1.0);
        book.absorb(
            &result("m", vec![("S0", a.clone()), ("S1", b.clone())], vec![("S0", 0, 2_000), ("S1", 3_000, 5_000)]),
            0,
            0.75,
            &[],
        );
        // Solo vuelve A, con otra etiqueta, minutos después.
        book.absorb(&result("m", vec![("S9", a.clone())], vec![("S9", 0, 2_000)]), 180_000, 0.75, &[]);
        assert_eq!(book.speaker_for(180_100, 181_500), "Hablante 1");
        assert_eq!(book.speakers.len(), 2);
    }

    #[test]
    fn voiceprint_names_a_speaker() {
        let mut book = LiveSpeakerBook::default();
        let a = emb(1.0, 0.0);
        let vps = vec![("Ana García".into(), a.clone(), "m".into())];
        book.absorb(&result("m", vec![("S0", a)], vec![("S0", 0, 2_000)]), 0, 0.75, &vps);
        assert_eq!(book.speaker_for(100, 1_500), "Ana García");
    }

    #[test]
    fn teams_active_signal_overrides_the_name() {
        let mut book = LiveSpeakerBook::default();
        let a = emb(1.0, 0.0);
        let vps = vec![("Huella".into(), a.clone(), "m".into())];
        book.absorb(&result("m", vec![("S0", a)], vec![("S0", 0, 3_000)]), 0, 0.75, &vps);
        assert_eq!(book.speaker_for(100, 2_000), "Huella");
        book.on_signal(&SpeakerSignal::Active { names: vec!["Luis".into()], at: UnixMs(0) }, 0);
        book.on_signal(&SpeakerSignal::Active { names: vec![], at: UnixMs(0) }, 5_000);
        assert!(book.apply_teams_names());
        assert_eq!(book.speaker_for(100, 2_000), "Luis");
    }

    #[test]
    fn segment_stays_otros_until_a_turn_covers_it() {
        let book = LiveSpeakerBook::default();
        assert_eq!(book.speaker_for(0, 1_000), LIVE_SPEAKER_OTHERS);
    }

    struct FakeDiarizer {
        calls: AtomicUsize,
        results: Mutex<Vec<DiarizationResult>>,
        delay: Duration,
        fail_times: AtomicUsize,
    }

    #[async_trait]
    impl Diarizer for FakeDiarizer {
        async fn diarize(
            &self,
            _wav: &Path,
            _opts: DiarizeOptions,
            _p: Option<acta_core::transcription::ProgressFn>,
        ) -> PortResult<DiarizationResult> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.delay > Duration::ZERO {
                tokio::time::sleep(self.delay).await;
            }
            if self.fail_times.load(Ordering::SeqCst) > 0 {
                self.fail_times.fetch_sub(1, Ordering::SeqCst);
                return Err(PortError::Internal("fallo de prueba".into()));
            }
            let mut q = self.results.lock().unwrap();
            if q.is_empty() {
                return Ok(DiarizationResult { turns: vec![], speakers: vec![], embedding_model: "m".into() });
            }
            Ok(q.remove(0))
        }
    }

    fn tone(ms: u64) -> Vec<i16> {
        (0..ms * 16).map(|i| if i % 2 == 0 { 8_000 } else { -8_000 }).collect()
    }

    #[tokio::test]
    async fn step_reemits_system_segments_with_same_id_and_new_speaker() {
        let dir = tempfile::tempdir().unwrap();
        let layout = DataLayout::new(dir.path());
        let id = MeetingId::from_u128(42);
        let session = LiveSession::new(id);
        session.tap.append(Track::System, 0, &tone(5_000));
        // Simula un segmento confirmado del ASR en vivo.
        {
            let mut tracks = session.tracks.lock().unwrap();
            let t = &mut tracks[1];
            t.state.segments.push(acta_core::transcription::AsrSegment {
                start_ms: 500,
                end_ms: 2_500,
                text: "hola a todos".into(),
                confidence: None,
                words: vec![],
            });
            t.state.covered_ms = 2_500;
        }
        assert_eq!(session.transcript().segments[0].speaker, LIVE_SPEAKER_OTHERS);
        let a = emb(1.0, 0.0);
        let fake = FakeDiarizer {
            calls: AtomicUsize::new(0),
            results: Mutex::new(vec![result("m", vec![("S0", a)], vec![("S0", 0, 4_000)])]),
            delay: Duration::ZERO,
            fail_times: AtomicUsize::new(0),
        };
        // El anillo se alimenta desde el tap en la integración; aquí a mano.
        session.system_ring.lock().unwrap().append(0, &tone(5_000));
        let cfg = LiveDiarizeConfig { every: Duration::from_millis(10), ..LiveDiarizeConfig::default() };
        let out = step_diarize(&session, &fake, &layout, &cfg, &[]).await.unwrap().unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, "system-0");
        assert_eq!(out[0].speaker, "Hablante 1");
        assert_eq!(session.transcript().segments[0].speaker, "Hablante 1");
    }

    #[tokio::test]
    async fn slow_or_failing_diarize_does_not_block_and_stops_after_three_failures() {
        let dir = tempfile::tempdir().unwrap();
        let layout = DataLayout::new(dir.path());
        let session = LiveSession::new(MeetingId::from_u128(7));
        session.system_ring.lock().unwrap().append(0, &tone(3_000));
        let fake = Arc::new(FakeDiarizer {
            calls: AtomicUsize::new(0),
            results: Mutex::new(vec![]),
            delay: Duration::from_millis(5),
            fail_times: AtomicUsize::new(3),
        });
        let cfg = LiveDiarizeConfig {
            every: Duration::from_millis(20),
            max_every: Duration::from_millis(80),
            ..LiveDiarizeConfig::default()
        };
        let updates = Arc::new(Mutex::new(0u32));
        let u = updates.clone();
        let handle = tokio::spawn(run(
            session.clone(),
            fake.clone(),
            layout,
            cfg,
            vec![],
            None,
            move |_| {
                *u.lock().unwrap() += 1;
            },
        ));
        // El ASR / otras tareas pueden seguir: aquí solo comprobamos que el
        // worker termina solo tras 3 fallos.
        tokio::time::timeout(Duration::from_secs(3), handle).await.expect("no terminó").unwrap();
        assert!(fake.calls.load(Ordering::SeqCst) >= 3);
        assert_eq!(*updates.lock().unwrap(), 0);
    }

    #[tokio::test]
    async fn disabled_setting_means_run_is_not_started_by_caller() {
        // El caller (actor) no lanza `run` si diarization=false; aquí el
        // propio step no se llama. Smoke: sin audio nuevo → None.
        let dir = tempfile::tempdir().unwrap();
        let layout = DataLayout::new(dir.path());
        let session = LiveSession::new(MeetingId::from_u128(1));
        let fake = FakeDiarizer {
            calls: AtomicUsize::new(0),
            results: Mutex::new(vec![]),
            delay: Duration::ZERO,
            fail_times: AtomicUsize::new(0),
        };
        assert!(step_diarize(&session, &fake, &layout, &LiveDiarizeConfig::default(), &[]).await.unwrap().is_none());
        assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    }
}
