//! Filtro de segmentos en otro idioma cuando Ajustes fija un idioma distinto
//! de inglés (p. ej. español). Parakeet TDT v3 solo usa `language` para el
//! alfabeto (español ≈ inglés), así que las ventanas cortas del vivo a veces
//! salen en inglés («Yeah.», «Okay», «That's a bit.»).
//!
//! Lógica PURA y conservadora: no borra frases largas; solo marca muletillas
//! cortas o tramos con mayoría clara de funcionales inglesas y ninguna española.

use super::energy::{Envelope, SILENCE_DB};
use acta_core::recording::Track;
use acta_core::settings::language;
use acta_core::transcription::AsrSegment;

/// Por debajo de esto (dBFS de potencia media) una muletilla en el mic se tira.
pub const FILLER_LOW_ENERGY_DB: f32 = -40.0;

/// Muletillas cortas típicas del ASR cuando oye ruido o bleed.
const SHORT_FILLERS: &[&str] = &["yeah", "yes", "yep", "yup", "uh", "um", "mm", "hmm", "mhm", "okay", "ok"];

/// Las que en una reunión que no es en inglés son casi siempre un «ya» o un «eh» mal
/// oído: en vivo no se muestran, tengan el volumen que tengan.
const NEVER_LIVE: &[&str] = &["yeah", "yep", "yup", "uh", "um", "mm", "hmm", "mhm"];

/// Palabras funcionales casi solo del inglés (no aparecen en castellano normal).
const EN_FUNCTION: &[&str] = &[
    "the", "is", "are", "was", "were", "this", "that", "these", "those", "with", "from", "have", "has", "had", "will",
    "would", "could", "should", "about", "into", "what", "when", "where", "who", "how", "why", "dont", "doesnt",
    "didnt", "its", "im", "youre", "theyre", "thats", "theres", "ive", "youve", "weve", "theyve",
    "cant", "wont", "isnt", "arent", "wasnt", "werent", "because", "before", "after", "been", "being", "just",
    "really", "something", "anything", "everything", "nothing", "there", "their", "them", "then", "than", "very",
    "yeah", "yes", "yep", "okay", "ok", "uh", "um", "well", "bit", "guys", "gonna", "wanna", "gotta", "kinda",
];

/// Palabras funcionales casi solo del español (anclan el segmento como castellano).
const ES_FUNCTION: &[&str] = &[
    "el", "la", "los", "las", "un", "una", "unos", "unas", "del", "al", "que", "en", "con", "por", "para", "es",
    "son", "esta", "estan", "está", "están", "hay", "se", "lo", "le", "les", "nos", "os", "mi", "tu", "su", "mis",
    "tus", "sus", "pero", "porque", "como", "más", "mas", "muy", "tambien", "también", "ahora", "entonces", "pues",
    "bueno", "vale", "esto", "este", "eso", "ese", "esa", "aqui", "aquí", "ahi", "ahí", "alli", "allí", "si", "sí",
    "vamos", "hacemos", "tenemos", "quiero", "puede", "hoy", "despues", "después", "antes", "donde", "dónde",
    "cuando", "cuándo", "quien", "quién", "cual", "cuál", "entre", "sobre", "hasta", "desde", "durante", "mediante",
    "segun", "según", "aunque", "mientras", "siempre", "nunca",
];

/// ¿Hay que aplicar redecodificación / filtro? Idioma fijo distinto de inglés.
pub fn applies(setting: &str) -> bool {
    language::asr_hint(setting).is_some_and(|c| c != "en")
}

/// Igual que [`applies`], pero a partir de la pista ASR ya resuelta (`None` = auto).
pub fn applies_to_hint(hint: Option<&str>) -> bool {
    hint.is_some_and(|c| c != "en")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Se deja tal cual.
    Keep,
    /// Muletilla corta inglesa (yeah, uh, okay suelto…).
    ShortFiller,
    /// ≥3 palabras con mayoría clara de funcionales EN y ninguna ES.
    ForeignLooking,
}

/// Tokens alfabéticos en minúsculas, sin signos (that's → thats).
pub fn tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let flush = |cur: &mut String, out: &mut Vec<String>| {
        if !cur.is_empty() {
            out.push(std::mem::take(cur));
        }
    };
    for c in text.chars() {
        if c.is_alphabetic() {
            cur.extend(c.to_lowercase());
        } else if c == '\'' || c == '’' {
            // Contracciones: no parten la palabra; se ignoran (don't → dont).
        } else {
            flush(&mut cur, &mut out);
        }
    }
    flush(&mut cur, &mut out);
    out
}

fn is_en(tok: &str) -> bool {
    EN_FUNCTION.contains(&tok)
}

fn fold_accents(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'á' | 'à' | 'ä' | 'â' => 'a',
            'é' | 'è' | 'ë' | 'ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' => 'o',
            'ú' | 'ù' | 'ü' | 'û' => 'u',
            'ñ' => 'n',
            c => c,
        })
        .collect()
}

fn has_es(toks: &[String]) -> bool {
    toks.iter().any(|t| {
        let f = fold_accents(t);
        ES_FUNCTION.iter().any(|e| *e == t.as_str() || fold_accents(e) == f)
    })
}

/// Cuántas marcas inglesas hay (para comparar dos versiones del mismo tramo).
pub fn english_markers(text: &str) -> usize {
    tokens(text).into_iter().filter(|t| is_en(t) || SHORT_FILLERS.contains(&t.as_str())).count()
}

/// Clasifica un texto de segmento.
pub fn classify(text: &str) -> Verdict {
    let toks = tokens(text);
    if toks.is_empty() {
        return Verdict::Keep;
    }
    if toks.len() <= 2 && toks.iter().all(|t| SHORT_FILLERS.contains(&t.as_str())) {
        return Verdict::ShortFiller;
    }
    if toks.len() < 3 || has_es(&toks) {
        return Verdict::Keep;
    }
    let en = toks.iter().filter(|t| is_en(t)).count();
    // Mayoría clara: más de la mitad de las palabras son funcionales EN.
    if en * 2 > toks.len() {
        Verdict::ForeignLooking
    } else {
        Verdict::Keep
    }
}

/// Acción sobre un segmento tras clasificarlo (pista + energía).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Keep,
    /// Tirar (solo muletillas cortas de baja energía en mic).
    Drop,
    /// Volver a decodificar con más contexto; no se borra.
    Redecode,
}

/// Energía media del mic en el tramo, o `None` si no hay envolvente.
pub fn mic_db(envelope: Option<&Envelope>, start_ms: u64, end_ms: u64) -> Option<f32> {
    envelope.and_then(|e| e.mean_db(start_ms, end_ms))
}

pub fn is_low_energy(db: Option<f32>) -> bool {
    match db {
        Some(db) if db > SILENCE_DB => db < FILLER_LOW_ENERGY_DB,
        // Sin medida: no tiramos (conservador). Silencio digital sí cuenta como baja.
        Some(_) => true,
        None => false,
    }
}

/// Plan por segmento. `mic_envelope` solo hace falta para tirar muletillas en mic.
/// En system, las muletillas cortas se redecodifican con vecinos (nunca se tiran).
pub fn plan(segments: &[AsrSegment], track: Track, mic_envelope: Option<&Envelope>) -> Vec<Action> {
    segments
        .iter()
        .map(|s| match classify(&s.text) {
            Verdict::Keep => Action::Keep,
            Verdict::ShortFiller if track == Track::Mic && is_low_energy(mic_db(mic_envelope, s.start_ms, s.end_ms)) => {
                Action::Drop
            }
            Verdict::ShortFiller if track == Track::System => Action::Redecode,
            Verdict::ShortFiller => Action::Keep,
            Verdict::ForeignLooking => Action::Redecode,
        })
        .collect()
}

/// Aplica solo los `Drop` (puro). Los `Redecode` los resuelve el llamador con ASR.
pub fn drop_fillers(segments: Vec<AsrSegment>, track: Track, mic_envelope: Option<&Envelope>) -> Vec<AsrSegment> {
    let actions = plan(&segments, track, mic_envelope);
    segments
        .into_iter()
        .zip(actions)
        .filter_map(|(s, a)| (a != Action::Drop).then_some(s))
        .collect()
}

/// Elige la versión con menos marcas inglesas; si empatan, la original.
pub fn prefer_less_english<'a>(original: &'a str, redecoded: &'a str) -> &'a str {
    if english_markers(redecoded) < english_markers(original) {
        redecoded
    } else {
        original
    }
}

/// Texto de lo redecodificado que cae en `[start_ms, end_ms)`, por el centro de cada
/// palabra. `None` si no hay o si un segmento sin tiempos por palabra se sale del
/// tramo: traería también el texto de los vecinos.
pub fn text_within(decoded: &[AsrSegment], start_ms: u64, end_ms: u64) -> Option<String> {
    let inside = |a: u64, b: u64| (start_ms..end_ms).contains(&(a.saturating_add(b) / 2));
    let mut out: Vec<&str> = Vec::new();
    for s in decoded.iter().filter(|s| s.end_ms > start_ms && s.start_ms < end_ms) {
        if !s.words.is_empty() {
            out.extend(s.words.iter().filter(|w| inside(w.start_ms, w.end_ms)).map(|w| w.text.trim()));
        } else if s.start_ms + 250 >= start_ms && s.end_ms <= end_ms + 250 {
            out.push(s.text.trim());
        } else {
            return None;
        }
    }
    out.retain(|t| !t.is_empty());
    (!out.is_empty()).then(|| out.join(" "))
}

/// Filtra el vivo (mic o system), con dBFS del tramo: muletillas y frases
/// inglesas casi sin volumen no se muestran (el procesado final vuelve a
/// decodificar la pista entera; en system las muletillas van a Redecode).
pub fn filter_live_fillers(segments: Vec<AsrSegment>, segment_dbfs: impl Fn(&AsrSegment) -> Option<f32>) -> Vec<AsrSegment> {
    segments
        .into_iter()
        .filter(|s| {
            let toks = tokens(&s.text);
            if !toks.is_empty() && toks.len() <= 2 && toks.iter().all(|t| NEVER_LIVE.contains(&t.as_str())) {
                return false;
            }
            classify(&s.text) == Verdict::Keep || !is_low_energy(segment_dbfs(s))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::processing::energy::{FRAME_MS, TrackLevels};

    fn seg(start: u64, end: u64, text: &str) -> AsrSegment {
        AsrSegment { start_ms: start, end_ms: end, text: text.into(), confidence: None, words: vec![] }
    }

    #[test]
    fn applies_only_to_fixed_non_english_asr_languages() {
        assert!(applies("es"));
        assert!(applies("es-ES"));
        assert!(applies("fr"));
        assert!(!applies("en"));
        assert!(!applies("en-US"));
        assert!(!applies("auto"));
        assert!(!applies(""));
        assert!(!applies("ja"), "japonés no lo conoce el ASR → se trata como auto");
        assert!(applies_to_hint(Some("es")));
        assert!(!applies_to_hint(Some("en")));
        assert!(!applies_to_hint(None));
    }

    #[test]
    fn spanish_with_anglicisms_stays() {
        assert_eq!(classify("el deploy del backend"), Verdict::Keep);
        assert_eq!(classify("hacemos un sprint review"), Verdict::Keep);
        assert_eq!(classify("vamos a mirar el pull request"), Verdict::Keep);
        assert_eq!(classify("Buenas tardes a todos."), Verdict::Keep);
        assert_eq!(classify("Necesitamos cerrar el presupuesto antes del viernes."), Verdict::Keep);
    }

    #[test]
    fn short_english_fillers_are_marked() {
        assert_eq!(classify("Yeah."), Verdict::ShortFiller);
        assert_eq!(classify("yeah"), Verdict::ShortFiller);
        assert_eq!(classify("Okay"), Verdict::ShortFiller);
        assert_eq!(classify("ok"), Verdict::ShortFiller);
        assert_eq!(classify("Uh"), Verdict::ShortFiller);
        assert_eq!(classify("um"), Verdict::ShortFiller);
        assert_eq!(classify("mm"), Verdict::ShortFiller);
        assert_eq!(classify("Yeah, okay"), Verdict::ShortFiller);
    }

    #[test]
    fn clear_english_phrases_look_foreign() {
        assert_eq!(classify("Yeah, that's a bit."), Verdict::ForeignLooking);
        assert_eq!(classify("That's the thing with it"), Verdict::ForeignLooking);
        assert_eq!(classify("That is the best thing with them"), Verdict::ForeignLooking);
    }

    #[test]
    fn long_english_is_never_dropped_only_marked_for_redecode() {
        let segs = vec![seg(0, 2_000, "Yeah that is the problem with the thing")];
        assert_eq!(classify(&segs[0].text), Verdict::ForeignLooking);
        let actions = plan(&segs, Track::Mic, None);
        assert_eq!(actions, vec![Action::Redecode]);
        assert_eq!(drop_fillers(segs.clone(), Track::Mic, None), segs);
    }

    #[test]
    fn low_energy_yeah_on_mic_is_dropped_okay_with_normal_energy_stays() {
        let low = TrackLevels::constant(-50.0, -20.0, 2_000);
        let normal = TrackLevels::constant(-25.0, -40.0, 2_000);
        let yeah = vec![seg(0, 500, "Yeah.")];
        let okay = vec![seg(0, 500, "Okay")];
        assert_eq!(plan(&yeah, Track::Mic, Some(&low.mic)), vec![Action::Drop]);
        assert!(drop_fillers(yeah.clone(), Track::Mic, Some(&low.mic)).is_empty());
        assert_eq!(plan(&okay, Track::Mic, Some(&normal.mic)), vec![Action::Keep]);
        assert_eq!(drop_fillers(okay.clone(), Track::Mic, Some(&normal.mic)), okay);
        // En system: muletilla → Redecode (nunca Drop), aunque haya poca energía.
        assert_eq!(plan(&yeah, Track::System, Some(&low.system)), vec![Action::Redecode]);
        assert_eq!(drop_fillers(yeah.clone(), Track::System, Some(&low.system)), yeah);
        assert_eq!(plan(&okay, Track::System, Some(&normal.system)), vec![Action::Redecode]);
    }

    #[test]
    fn system_short_filler_is_redecode_never_drop() {
        let yeah = vec![seg(0, 400, "Uh")];
        assert_eq!(plan(&yeah, Track::System, None), vec![Action::Redecode]);
        assert_eq!(drop_fillers(yeah.clone(), Track::System, None), yeah);
    }

    #[test]
    fn without_energy_fillers_are_kept() {
        let yeah = vec![seg(0, 400, "Yeah.")];
        assert_eq!(plan(&yeah, Track::Mic, None), vec![Action::Keep]);
    }

    #[test]
    fn prefer_less_english_keeps_original_on_tie_or_worse() {
        assert_eq!(prefer_less_english("Yeah, that's a bit.", "Eso es un poco."), "Eso es un poco.");
        assert_eq!(prefer_less_english("hola", "Yeah that is the thing"), "hola");
        assert_eq!(prefer_less_english("Yeah okay", "Yeah ok"), "Yeah okay");
    }

    #[test]
    fn fixture_spanish_segments_are_not_foreign() {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/synthetic");
        for name in ["e", "g", "j1", "j2", "j3", "c", "f"] {
            for track in ["mic", "system"] {
                let path = dir.join(format!("{name}.{track}.asr.json"));
                if !path.exists() {
                    continue;
                }
                let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
                for s in v["segments"].as_array().unwrap() {
                    let text = s["text"].as_str().unwrap();
                    assert_ne!(classify(text), Verdict::ForeignLooking, "{name}.{track}: {text}");
                    assert_ne!(classify(text), Verdict::ShortFiller, "{name}.{track}: {text}");
                }
            }
        }
    }

    #[test]
    fn live_filter_drops_low_energy_fillers() {
        let segs = vec![seg(0, 300, "Yeah."), seg(400, 2_000, "vamos con el presupuesto")];
        let out = filter_live_fillers(segs, |s| if s.text.starts_with('Y') { Some(-48.0) } else { Some(-20.0) });
        assert_eq!(out.len(), 1);
        assert!(out[0].text.contains("presupuesto"));
    }

    #[test]
    fn live_filter_hides_quiet_english_phrases_but_not_loud_ones() {
        let segs = vec![seg(0, 900, "Yeah, that's a bit.")];
        assert!(filter_live_fillers(segs.clone(), |_| Some(-48.0)).is_empty());
        assert_eq!(filter_live_fillers(segs.clone(), |_| Some(-20.0)), segs);
        assert_eq!(filter_live_fillers(segs.clone(), |_| None), segs);
    }

    #[test]
    fn live_filter_hides_a_lone_yeah_even_when_loud_but_not_inside_a_sentence() {
        let segs = vec![seg(0, 400, "Yeah."), seg(500, 900, "Uh, um"), seg(1_000, 1_400, "Vale, yeah, seguimos")];
        let out = filter_live_fillers(segs, |_| Some(-15.0));
        assert_eq!(out.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), ["Vale, yeah, seguimos"]);
    }

    #[test]
    fn live_filter_keeps_okay_with_normal_energy() {
        let segs = vec![seg(0, 400, "Okay")];
        assert_eq!(filter_live_fillers(segs.clone(), |_| Some(-25.0)), segs);
        assert!(filter_live_fillers(segs, |_| Some(-48.0)).is_empty());
    }

    #[test]
    fn redecoded_text_never_brings_the_neighbours() {
        let word = |a: u64, b: u64, t: &str| acta_core::transcription::AsrWord { start_ms: a, end_ms: b, text: t.into() };
        let joined = AsrSegment {
            words: vec![word(0, 900, "hola"), word(1_000, 1_400, "eso"), word(1_450, 1_900, "es"), word(2_100, 2_800, "adiós")],
            ..seg(0, 2_800, "hola eso es adiós")
        };
        assert_eq!(text_within(&[joined], 1_000, 2_000).as_deref(), Some("eso es"));
        // Sin tiempos por palabra y más largo que el tramo: no se toca.
        assert_eq!(text_within(&[seg(0, 2_800, "hola eso es adiós")], 1_000, 2_000), None);
        assert_eq!(text_within(&[seg(1_000, 2_000, "eso es")], 1_000, 2_000).as_deref(), Some("eso es"));
        assert_eq!(text_within(&[], 0, 1_000), None);
    }

    #[test]
    fn spanish_interjections_are_not_fillers() {
        assert_eq!(classify("Ah."), Verdict::Keep);
        assert_eq!(classify("Oh"), Verdict::Keep);
    }

    #[test]
    fn filler_threshold_is_below_normal_speech() {
        let env = Envelope { frame_ms: FRAME_MS, power: vec![10f32.powf(-25.0 / 10.0); 10] };
        assert!(!is_low_energy(env.mean_db(0, 500)));
        let quiet = Envelope { frame_ms: FRAME_MS, power: vec![10f32.powf(-45.0 / 10.0); 10] };
        assert!(is_low_energy(quiet.mean_db(0, 500)));
    }
}
