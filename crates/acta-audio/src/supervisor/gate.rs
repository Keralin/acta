//! Filtro de capturas automáticas. El sidecar manda una `slide_change` por
//! cada cambio estable de la ventana y una candidata cada N s, aunque nadie
//! comparta pantalla (vídeo de Teams, pantalla entera en grabación manual):
//! decenas de imágenes sin valor. Aquí solo pasa lo que aporta algo.
//!
//! - Las automáticas (cambio de diapositiva, candidata) exigen que alguien
//!   esté compartiendo.
//! - Se comparan con **todas** las firmas conservadas de la reunión (memoria
//!   acotada), no solo con la última: volver a una diapositiva ya guardada
//!   no genera otra captura.
//! - Con compartición confirmada (AX): basta que dHash **o** firma 64×36
//!   difieran, con intervalo mínimo de 8 s entre cambios de diapositiva.
//! - Sin confirmación (solo frames): intervalo 30 s, hace falta diferencia
//!   en dHash **y** en firma, y que el cambio de firma sea grande.
//! - Tope de automáticas por reunión (1/min de media con ráfaga).
//! - Keyword / llmPick: si ya hay una casi igual, no se guarda otra imagen
//!   (el modelo no enlaza la marca a una captura existente sin mutarla).
//! - Manual (y portapapeles) pasan siempre.

use acta_core::screen::CaptureReason;
use acta_core::time::UnixMs;
use std::collections::VecDeque;

/// Separación mínima entre dos cambios de diapositiva (compartición AX).
pub const MIN_SLIDE_GAP_MS: i64 = 8_000;
/// Sin AX (source `frame`): más estricto para no grabar la cuadrícula de caras.
pub const MIN_SLIDE_GAP_UNCONFIRMED_MS: i64 = 30_000;
/// Firmas que se recuerdan por reunión (las más recientes).
pub const MAX_KEPT_SIGNATURES: usize = 200;
/// Ritmo medio de automáticas: una por este intervalo, más la ráfaga.
pub const AUTO_RATE_MS: i64 = 60_000;
/// Automáticas de golpe al empezar (antes de que cuente el ritmo).
pub const AUTO_BURST: u32 = 5;
/// Con la compartición confirmada puede ser una presentación rápida: más margen.
pub const AUTO_RATE_CONFIRMED_MS: i64 = 20_000;
pub const AUTO_BURST_CONFIRMED: u32 = 20;

pub use thumb::Thumb;

/// ¿Hay alguien compartiendo y con qué certeza?
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sharing {
    No,
    /// Accesibilidad confirmó la compartición.
    Confirmed,
    /// Solo heurística de frames (puede ser vídeo de caras).
    Unconfirmed,
}

/// Firma de contenido 64×36 (gris) que manda el sidecar: el dHash de 64 bits
/// no distingue dos diapositivas con la misma plantilla y poco texto (1-3
/// bits, igual que el ruido). Se compara DÓNDE cambia la imagen: un cambio de
/// diapositiva toca muchas celdas repartidas; el ruido (cursor, reloj,
/// miniatura de vídeo) solo unas pocas, juntas y rellenas. Mismo algoritmo y
/// constantes que `SlideThumb` en `ScreenShareCapture.swift`.
mod thumb {
    pub const COLS: usize = 64;
    pub const ROWS: usize = 36;
    /// Salto de gris de una celda que cuenta como "cambió".
    const CELL_DELTA: i32 = 10;
    /// Un grupo de celdas contiguas que cabe en una esquina (≤ 25 % del ancho
    /// y del alto) y está casi relleno es una superposición (puntero, vídeo).
    const OVERLAY_MAX_COLS: usize = 16;
    const OVERLAY_MAX_ROWS: usize = 9;
    const OVERLAY_FILL: f64 = 0.5;
    /// Celdas cambiadas (sin superposiciones) y columnas distintas mínimas.
    const MIN_CELLS: usize = 6;
    const MIN_COLUMNS: u32 = 5;
    /// Cambio global de luminosidad media que basta solo (fondo, plantilla).
    const MEAN_DELTA: f64 = 12.0;
    /// Umbrales más altos: compartición no confirmada (evitar caras/vídeo).
    const MAJOR_MIN_CELLS: usize = 24;
    const MAJOR_MIN_COLUMNS: u32 = 12;
    const MAJOR_MEAN_DELTA: f64 = 20.0;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Thumb(Vec<u8>);

    impl Thumb {
        /// Hex de 4608 caracteres; cualquier otra cosa es `None`.
        pub fn parse(hex: &str) -> Option<Self> {
            if hex.len() != COLS * ROWS * 2 || !hex.is_ascii() {
                return None;
            }
            hex.as_bytes()
                .chunks(2)
                .map(|p| u8::from_str_radix(std::str::from_utf8(p).ok()?, 16).ok())
                .collect::<Option<Vec<_>>>()
                .map(Self)
        }

        /// ¿Es `other` otra diapositiva respecto a `self`?
        pub fn is_slide_change(&self, other: &Thumb) -> bool {
            self.differs(other, MIN_CELLS, MIN_COLUMNS, MEAN_DELTA)
        }

        /// Cambio grande (compartición solo por frames).
        pub fn is_major_slide_change(&self, other: &Thumb) -> bool {
            self.differs(other, MAJOR_MIN_CELLS, MAJOR_MIN_COLUMNS, MAJOR_MEAN_DELTA)
        }

        fn differs(&self, other: &Thumb, min_cells: usize, min_columns: u32, mean_delta: f64) -> bool {
            let (a, b) = (&self.0, &other.0);
            let n = a.len();
            let mut changed = vec![false; n];
            let (mut sum_a, mut sum_b) = (0i64, 0i64);
            for i in 0..n {
                sum_a += i64::from(a[i]);
                sum_b += i64::from(b[i]);
                changed[i] = (i32::from(a[i]) - i32::from(b[i])).abs() >= CELL_DELTA;
            }
            if ((sum_a - sum_b).abs() as f64) / n as f64 >= mean_delta {
                return true;
            }
            let mut seen = vec![false; n];
            let (mut kept, mut col_set) = (0usize, 0u64);
            for start in 0..n {
                if !changed[start] || seen[start] {
                    continue;
                }
                seen[start] = true;
                let mut stack = vec![start];
                let mut members = Vec::new();
                let (mut min_x, mut max_x, mut min_y, mut max_y) = (COLS, 0, ROWS, 0);
                while let Some(i) = stack.pop() {
                    members.push(i);
                    let (x, y) = (i % COLS, i / COLS);
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                    for ny in y.saturating_sub(1)..=(y + 1).min(ROWS - 1) {
                        for nx in x.saturating_sub(1)..=(x + 1).min(COLS - 1) {
                            let j = ny * COLS + nx;
                            if changed[j] && !seen[j] {
                                seen[j] = true;
                                stack.push(j);
                            }
                        }
                    }
                }
                let (w, h) = (max_x - min_x + 1, max_y - min_y + 1);
                let fill = members.len() as f64 / (w * h) as f64;
                if w <= OVERLAY_MAX_COLS && h <= OVERLAY_MAX_ROWS && fill >= OVERLAY_FILL {
                    continue;
                }
                kept += members.len();
                for i in members {
                    col_set |= 1 << (i % COLS);
                }
            }
            kept >= min_cells && col_set.count_ones() >= min_columns
        }
    }
}

#[derive(Debug, Clone)]
pub struct CaptureGate {
    threshold: u32,
    kept: VecDeque<Kept>,
    auto_count: u32,
    first_auto_at: Option<UnixMs>,
}

#[derive(Debug, Clone)]
struct Kept {
    hash: Option<u64>,
    thumb: Option<Thumb>,
    at: UnixMs,
    /// Las candidatas se podan al acabar: no pueden impedir que se guarde la
    /// diapositiva de verdad ni contar como «la última».
    candidate: bool,
}

impl CaptureGate {
    pub fn new(phash_threshold: u32) -> Self {
        Self {
            threshold: phash_threshold.max(1),
            kept: VecDeque::new(),
            auto_count: 0,
            first_auto_at: None,
        }
    }

    /// Olvida las firmas (solo tests). En vivo la memoria es de toda la reunión.
    #[cfg(test)]
    pub fn reset(&mut self) {
        self.kept.clear();
        self.auto_count = 0;
        self.first_auto_at = None;
    }

    /// ¿Se conserva esta captura? `thumb` es la firma 64×36 (hex) del sidecar;
    /// sin ella (sidecar viejo, ilegible) solo decide el dHash.
    pub fn admit(
        &mut self,
        reason: CaptureReason,
        at: UnixMs,
        phash: &str,
        thumb: Option<&str>,
        sharing: Sharing,
    ) -> bool {
        let hash = u64::from_str_radix(phash, 16).ok();
        let thumb = thumb.and_then(Thumb::parse);
        let automatic = matches!(reason, CaptureReason::SlideChange | CaptureReason::Candidate);
        let triggered = matches!(reason, CaptureReason::Keyword | CaptureReason::LlmPick);

        if automatic {
            if sharing == Sharing::No {
                return false;
            }
            let confirmed = sharing == Sharing::Confirmed;
            let candidate = reason == CaptureReason::Candidate;
            if !candidate && !self.under_auto_cap(at, confirmed) {
                return false;
            }
            if self.is_near_any(hash, thumb.as_ref(), candidate) {
                return false;
            }
            if reason == CaptureReason::SlideChange {
                let gap = if confirmed {
                    MIN_SLIDE_GAP_MS
                } else {
                    MIN_SLIDE_GAP_UNCONFIRMED_MS
                };
                if let Some(last) = self.last_kept()
                    && at.0 - last.at.0 < gap
                {
                    return false;
                }
            }
            if !confirmed && !self.is_strong_unconfirmed_change(hash, thumb.as_ref()) {
                return false;
            }
        } else if triggered && self.is_near_any(hash, thumb.as_ref(), false) {
            // Casi igual a una ya guardada: no otra imagen. Manual sí pasa.
            return false;
        }

        if hash.is_some() || thumb.is_some() {
            self.push_kept(Kept { hash, thumb, at, candidate: reason == CaptureReason::Candidate });
        }
        if reason == CaptureReason::SlideChange {
            if self.first_auto_at.is_none() {
                self.first_auto_at = Some(at);
            }
            self.auto_count = self.auto_count.saturating_add(1);
        }
        true
    }

    /// Última que se queda de verdad (sin candidatas).
    fn last_kept(&self) -> Option<&Kept> {
        self.kept.iter().rev().find(|k| !k.candidate)
    }

    fn under_auto_cap(&self, at: UnixMs, confirmed: bool) -> bool {
        let Some(start) = self.first_auto_at else {
            return true;
        };
        let (burst, rate) = if confirmed { (AUTO_BURST_CONFIRMED, AUTO_RATE_CONFIRMED_MS) } else { (AUTO_BURST, AUTO_RATE_MS) };
        let allowed = burst.saturating_add(((at.0 - start.0).max(0) / rate) as u32);
        self.auto_count < allowed
    }

    /// Casi duplicada de alguna conservada (ni dHash ni firma bastan para
    /// distinguirla): misma regla OR que antes, pero contra toda la memoria.
    /// Las candidatas solo se comparan con otras candidatas y con lo guardado; lo
    /// demás, nunca contra candidatas.
    fn is_near_any(&self, hash: Option<u64>, thumb: Option<&Thumb>, with_candidates: bool) -> bool {
        self.kept.iter().filter(|k| with_candidates || !k.candidate).any(|k| {
            let comparable = hash.zip(k.hash).is_some() || thumb.zip(k.thumb.as_ref()).is_some();
            if !comparable {
                return false;
            }
            let hash_differs =
                hash.zip(k.hash).is_some_and(|(h, l)| (h ^ l).count_ones() >= self.threshold);
            let thumb_differs =
                thumb.zip(k.thumb.as_ref()).is_some_and(|(t, l)| l.is_slide_change(t));
            !hash_differs && !thumb_differs
        })
    }

    /// Sin AX: hace falta dHash Y firma (cambio grande) respecto a la última.
    fn is_strong_unconfirmed_change(&self, hash: Option<u64>, thumb: Option<&Thumb>) -> bool {
        let Some(last) = self.last_kept() else {
            return true;
        };
        match (hash.zip(last.hash), thumb.zip(last.thumb.as_ref())) {
            (Some((h, l)), Some((t, lt))) => {
                (h ^ l).count_ones() >= self.threshold && lt.is_major_slide_change(t)
            }
            // Sidecar viejo sin firma: solo dHash, umbral doble.
            (Some((h, l)), None) => (h ^ l).count_ones() >= self.threshold.saturating_mul(2),
            (None, Some((t, lt))) => lt.is_major_slide_change(t),
            (None, None) => true,
        }
    }

    fn push_kept(&mut self, entry: Kept) {
        if self.kept.len() >= MAX_KEPT_SIGNATURES {
            self.kept.pop_front();
        }
        self.kept.push_back(entry);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use CaptureReason::*;

    const A: &str = "0000000000000000";
    const FAR: &str = "ffffffffffffffff";
    const NEAR_A: &str = "0000000000000003";
    const B: &str = "0f0f0f0f0f0f0f0f";

    #[test]
    fn automatic_captures_need_someone_sharing() {
        let mut g = CaptureGate::new(10);
        assert!(!g.admit(SlideChange, UnixMs(1_000), A, None, Sharing::No));
        assert!(!g.admit(Candidate, UnixMs(2_000), FAR, None, Sharing::No));
        assert!(g.admit(SlideChange, UnixMs(3_000), A, None, Sharing::Confirmed));
    }

    #[test]
    fn manual_always_passes_even_without_sharing_or_near_duplicate() {
        let mut g = CaptureGate::new(10);
        assert!(g.admit(Manual, UnixMs(1_000), A, None, Sharing::No));
        assert!(g.admit(Manual, UnixMs(2_000), A, None, Sharing::No));
    }

    #[test]
    fn keyword_and_llm_pass_once_but_near_duplicates_are_dropped() {
        let mut g = CaptureGate::new(10);
        assert!(g.admit(Keyword, UnixMs(1_000), A, None, Sharing::No));
        assert!(!g.admit(Keyword, UnixMs(2_000), NEAR_A, None, Sharing::No));
        assert!(!g.admit(LlmPick, UnixMs(3_000), A, None, Sharing::Confirmed));
        assert!(g.admit(LlmPick, UnixMs(4_000), FAR, None, Sharing::No));
    }

    #[test]
    fn near_duplicates_of_any_kept_are_dropped() {
        let mut g = CaptureGate::new(10);
        assert!(g.admit(SlideChange, UnixMs(0), A, None, Sharing::Confirmed));
        assert!(!g.admit(SlideChange, UnixMs(60_000), NEAR_A, None, Sharing::Confirmed));
        assert!(!g.admit(Candidate, UnixMs(61_000), A, None, Sharing::Confirmed));
        assert!(g.admit(SlideChange, UnixMs(62_000), FAR, None, Sharing::Confirmed));
    }

    #[test]
    fn going_back_and_forth_between_two_slides_keeps_only_two() {
        let mut g = CaptureGate::new(10);
        assert!(g.admit(SlideChange, UnixMs(0), A, None, Sharing::Confirmed));
        assert!(g.admit(SlideChange, UnixMs(20_000), B, None, Sharing::Confirmed));
        assert!(!g.admit(SlideChange, UnixMs(40_000), A, None, Sharing::Confirmed));
        assert!(!g.admit(SlideChange, UnixMs(60_000), B, None, Sharing::Confirmed));
        assert_eq!(g.kept.len(), 2);
    }

    #[test]
    fn slides_closer_than_the_minimum_gap_are_dropped() {
        let mut g = CaptureGate::new(10);
        assert!(g.admit(SlideChange, UnixMs(0), A, None, Sharing::Confirmed));
        assert!(!g.admit(
            SlideChange,
            UnixMs(MIN_SLIDE_GAP_MS - 1),
            FAR,
            None,
            Sharing::Confirmed
        ));
        assert!(g.admit(SlideChange, UnixMs(MIN_SLIDE_GAP_MS), FAR, None, Sharing::Confirmed));
    }

    #[test]
    fn unconfirmed_sharing_needs_thirty_seconds_and_strong_change() {
        let mut g = CaptureGate::new(10);
        assert!(g.admit(SlideChange, UnixMs(0), A, None, Sharing::Unconfirmed));
        // Distinto pero dentro de 30 s.
        assert!(!g.admit(
            SlideChange,
            UnixMs(MIN_SLIDE_GAP_MS),
            FAR,
            None,
            Sharing::Unconfirmed
        ));
        // A 30 s: sin firma, umbral doble (20 bits); FAR está a 64 → pasa.
        assert!(g.admit(
            SlideChange,
            UnixMs(MIN_SLIDE_GAP_UNCONFIRMED_MS),
            FAR,
            None,
            Sharing::Unconfirmed
        ));
    }

    #[test]
    fn unconfirmed_faces_or_video_keep_at_most_a_few() {
        let mut g = CaptureGate::new(10);
        let t1 = thumb("video1");
        let t2 = thumb("video2");
        // Firmas de miniatura de presentador / caras: aunque el dHash se
        // mueva (A↔FAR), sin AX el cambio no es "grande" → casi ninguna.
        assert!(g.admit(
            SlideChange,
            UnixMs(0),
            A,
            Some(&t1),
            Sharing::Unconfirmed
        ));
        let mut kept = 1u32;
        for i in 1..20 {
            let (ph, th) = if i % 2 == 0 {
                (A, t1.as_str())
            } else {
                (FAR, t2.as_str())
            };
            if g.admit(
                SlideChange,
                UnixMs(i * MIN_SLIDE_GAP_UNCONFIRMED_MS),
                ph,
                Some(th),
                Sharing::Unconfirmed,
            ) {
                kept += 1;
            }
        }
        assert!(kept <= 3, "caras sin AX no deben llenar la reunión (kept={kept})");
    }

    #[test]
    fn a_manual_capture_counts_as_reference_and_reset_forgets_it() {
        let mut g = CaptureGate::new(10);
        assert!(g.admit(Manual, UnixMs(0), A, None, Sharing::Confirmed));
        assert!(!g.admit(SlideChange, UnixMs(20_000), A, None, Sharing::Confirmed));
        g.reset();
        assert!(g.admit(SlideChange, UnixMs(21_000), A, None, Sharing::Confirmed));
    }

    /// dHash artificiales a ≥16 bits entre sí (el umbral de tests es 10).
    fn distinct_hash(i: u64) -> String {
        format!("{:016x}", i.wrapping_mul(0x9E37_79B9_7F4A_7C15))
    }

    #[test]
    fn automatic_cap_is_wide_when_sharing_is_confirmed_and_tight_when_it_is_not() {
        // Presentación rápida de verdad: 20 diapositivas, una cada 8 s, pasan todas.
        let mut g = CaptureGate::new(10);
        for i in 0..AUTO_BURST_CONFIRMED {
            let h = distinct_hash(u64::from(i));
            assert!(g.admit(SlideChange, UnixMs(i64::from(i) * MIN_SLIDE_GAP_MS), &h, None, Sharing::Confirmed), "diapositiva {i}");
        }
        // Pero un vídeo que cambia sin parar no llena la reunión.
        let total = (0..450u64)
            .filter(|i| g.admit(SlideChange, UnixMs(200_000 + *i as i64 * MIN_SLIDE_GAP_MS), &distinct_hash(1_000 + i), None, Sharing::Confirmed))
            .count();
        assert!(total <= 200, "1 h de vídeo compartido: {total}");

        let mut g = CaptureGate::new(10);
        let total = (0..120u64)
            .filter(|i| g.admit(SlideChange, UnixMs(*i as i64 * MIN_SLIDE_GAP_UNCONFIRMED_MS), &distinct_hash(*i), None, Sharing::Unconfirmed))
            .count();
        assert!(total <= 66, "1 h sin confirmar: {total}");
        // Manual no cuenta para el tope.
        assert!(g.admit(Manual, UnixMs(1), A, None, Sharing::No));
    }

    #[test]
    fn a_candidate_never_blocks_the_real_slide() {
        let mut g = CaptureGate::new(10);
        assert!(g.admit(Candidate, UnixMs(0), A, None, Sharing::Confirmed));
        assert!(!g.admit(Candidate, UnixMs(30_000), NEAR_A, None, Sharing::Confirmed), "candidatas repetidas, no");
        assert!(g.admit(SlideChange, UnixMs(31_000), A, None, Sharing::Confirmed), "la diapositiva de verdad, sí");
        assert!(!g.admit(SlideChange, UnixMs(60_000), NEAR_A, None, Sharing::Confirmed));
        assert!(!g.admit(Candidate, UnixMs(61_000), A, None, Sharing::Confirmed), "ya está guardada");
    }

    #[test]
    fn memory_is_capped_and_oldest_can_return() {
        let mut g = CaptureGate::new(10);
        for i in 0..MAX_KEPT_SIGNATURES {
            let h = distinct_hash(i as u64);
            assert!(g.admit(
                SlideChange,
                UnixMs(i as i64 * AUTO_RATE_MS),
                &h,
                None,
                Sharing::Confirmed
            ));
        }
        assert_eq!(g.kept.len(), MAX_KEPT_SIGNATURES);
        assert!(!g.admit(
            SlideChange,
            UnixMs(MAX_KEPT_SIGNATURES as i64 * AUTO_RATE_MS),
            &distinct_hash(0),
            None,
            Sharing::Confirmed
        ));
        let extra = distinct_hash(MAX_KEPT_SIGNATURES as u64);
        assert!(g.admit(
            SlideChange,
            UnixMs((MAX_KEPT_SIGNATURES as i64 + 1) * AUTO_RATE_MS),
            &extra,
            None,
            Sharing::Confirmed
        ));
        assert!(g.admit(
            SlideChange,
            UnixMs((MAX_KEPT_SIGNATURES as i64 + 2) * AUTO_RATE_MS),
            &distinct_hash(0),
            None,
            Sharing::Confirmed
        ));
    }

    fn thumb(name: &str) -> String {
        include_str!("../../tests/fixtures/slide_thumbs.txt")
            .lines()
            .find_map(|l| l.strip_prefix(name).and_then(|r| r.strip_prefix(' ')))
            .unwrap_or_else(|| panic!("fixture {name}"))
            .to_string()
    }

    /// dHash de la base: los casos dispersos distan 0-3 bits de ella (se simula el mismo).
    const BASE_H: &str = "1f1f3f1f1f3f1f1f";

    /// ¿Se guarda `next` como cambio de diapositiva tras haber guardado `prev`?
    fn kept_after(prev: &str, next: &str, next_hash: &str) -> bool {
        let mut g = CaptureGate::new(10);
        assert!(g.admit(
            SlideChange,
            UnixMs(0),
            BASE_H,
            Some(&thumb(prev)),
            Sharing::Confirmed
        ));
        g.admit(
            SlideChange,
            UnixMs(20_000),
            next_hash,
            Some(&thumb(next)),
            Sharing::Confirmed,
        )
    }

    #[test]
    fn sparse_title_and_template_changes_pass_although_dhash_barely_moves() {
        // 1-3 bits de dHash: antes se perdían. Con AX confirmada siguen pasando.
        assert!(kept_after("base", "sparse_b", BASE_H));
        assert!(kept_after("base", "title_only", BASE_H));
        assert!(kept_after("base", "dark", BASE_H));
        assert!(kept_after("base", "template2", BASE_H));
        assert!(kept_after("dense_a", "dense_b", BASE_H));
    }

    #[test]
    fn noise_is_dropped_even_with_a_thumbnail() {
        assert!(!kept_after("base", "cursor_clock", BASE_H), "cursor + reloj");
        assert!(!kept_after("base", "jpeg", BASE_H), "recompresión JPEG");
        assert!(!kept_after("video1", "video2", BASE_H), "miniatura del presentador");
    }

    #[test]
    fn without_thumbnails_it_falls_back_to_dhash_only() {
        let mut g = CaptureGate::new(10);
        assert!(g.admit(SlideChange, UnixMs(0), A, None, Sharing::Confirmed));
        assert!(
            !g.admit(
                SlideChange,
                UnixMs(20_000),
                NEAR_A,
                Some(&thumb("sparse_b")),
                Sharing::Confirmed
            ),
            "sin firma previa no hay con qué comparar"
        );
        assert!(g.admit(SlideChange, UnixMs(40_000), FAR, None, Sharing::Confirmed));
    }

    #[test]
    fn an_unreadable_thumbnail_is_ignored() {
        let mut g = CaptureGate::new(10);
        assert!(g.admit(SlideChange, UnixMs(0), A, Some("zz"), Sharing::Confirmed));
        assert!(!g.admit(SlideChange, UnixMs(20_000), NEAR_A, Some("00"), Sharing::Confirmed));
    }

    #[test]
    fn an_unreadable_hash_is_kept() {
        let mut g = CaptureGate::new(10);
        assert!(g.admit(SlideChange, UnixMs(0), "zz", None, Sharing::Confirmed));
        assert!(g.admit(SlideChange, UnixMs(1), "zz", None, Sharing::Confirmed));
    }
}
