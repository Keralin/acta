use crate::assemble::OUTPUT_SAMPLE_RATE as SAMPLE_RATE;

/// Mantiene la posición del siguiente sample de salida en unidades de 1/16 000
/// de un sample de origen. Se conserva la última muestra para interpolar
/// también entre el último sample de un paquete y el primero del siguiente.
#[derive(Default)]
pub(crate) struct Resampler {
    phase: u64,
    previous: Option<f32>,
}

impl Resampler {
    pub(crate) fn convert(
        &mut self,
        bytes: &[u8],
        src_rate: u32,
        channels: u16,
        float_data: bool,
        direct: bool,
    ) -> Vec<i16> {
        if direct {
            // El micrófono llega en s16 mono a 16 kHz. Conserva también -32768.
            return bytes.as_chunks::<2>().0.iter().map(|chunk| i16::from_le_bytes(*chunk)).collect();
        }
        let bytes_per_sample = if float_data { 4 } else { 2 };
        let frame_bytes = bytes_per_sample * usize::from(channels);
        let mut output = Vec::new();
        for frame in bytes.chunks_exact(frame_bytes) {
            let sum: f32 = frame.chunks_exact(bytes_per_sample).map(|sample| {
                if float_data {
                    f32::from_le_bytes([sample[0], sample[1], sample[2], sample[3]])
                } else {
                    f32::from(i16::from_le_bytes([sample[0], sample[1]])) / 32_768.0
                }
            }).sum();
            let current = sum / f32::from(channels);
            if let Some(previous) = self.previous {
                while self.phase <= u64::from(SAMPLE_RATE) {
                    let fraction = self.phase as f32 / SAMPLE_RATE as f32;
                    output.push(as_s16(previous + fraction * (current - previous)));
                    self.phase += u64::from(src_rate);
                }
                self.phase -= u64::from(SAMPLE_RATE);
            } else {
                output.push(as_s16(current));
                self.phase = u64::from(src_rate);
            }
            self.previous = Some(current);
        }
        output
    }
}

fn as_s16(value: f32) -> i16 {
    (value * 32_767.0).round().clamp(-32_768.0, 32_767.0) as i16
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod convert_tests {
    use super::*;

    fn samples_from_packet(bytes: &[u8], rate: u32, channels: u16, float: bool, direct: bool) -> Vec<i16> {
        Resampler::default().convert(bytes, rate, channels, float, direct)
    }

    fn convert_to_16k_mono_s16(bytes: &[u8], rate: u32, channels: u16, float: bool) -> Vec<i16> {
        samples_from_packet(bytes, rate, channels, float, false)
    }

    fn s16(samples: &[i16]) -> Vec<u8> {
        samples.iter().flat_map(|s| s.to_le_bytes()).collect()
    }

    fn f32(samples: &[f32]) -> Vec<u8> {
        samples.iter().flat_map(|s| s.to_le_bytes()).collect()
    }

    #[test]
    fn mono_s16_at_16k_passes_through() {
        let input = s16(&[0, 100, -100, 50]);
        let output = convert_to_16k_mono_s16(&input, 16_000, 1, false);
        assert_eq!(output, vec![0, 100, -100, 50]);
    }

    #[test]
    fn stereo_s16_downmixes_to_mono() {
        let input = s16(&[100, -100, 200, 0]);
        let output = convert_to_16k_mono_s16(&input, 16_000, 2, false);
        assert_eq!(output, vec![0, 100]);
    }

    #[test]
    fn f32_stereo_downmixes_to_mono_in_range() {
        let input = f32(&[0.5, -0.5, 1.0, 0.0]);
        let output = convert_to_16k_mono_s16(&input, 16_000, 2, true);
        // 0.5 × 32 767 = 16 383.5 → redondeo del conversor al entero más próximo.
        assert_eq!(output, vec![0, 16_384]);
    }

    #[test]
    fn interpolates_from_24k_to_16k() {
        // Tres frames a 24 kHz → dos a 16 kHz; el segundo cae en posición 1.5
        // (media entre 800/32768 y 1600/32768).
        let input = s16(&[0, 800, 1600]);
        let output = convert_to_16k_mono_s16(&input, 24_000, 1, false);
        assert_eq!(output.len(), 2);
        assert_eq!(output[0], 0);
        assert_eq!(output[1], 1_200);
    }

    #[test]
    fn empty_input_stays_empty() {
        let output = convert_to_16k_mono_s16(&[], 48_000, 2, true);
        assert!(output.is_empty());
    }

    #[test]
    fn truncated_frame_is_dropped() {
        let input = s16(&[100]).into_iter().take(1).collect::<Vec<u8>>(); // 1 de 2 bytes
        let output = convert_to_16k_mono_s16(&input, 16_000, 1, false);
        assert!(output.is_empty());
    }

    #[test]
    fn mic_bytes_go_directly_to_s16() {
        // La ruta `direct` del micrófono no pasa por el conversor: los bytes
        // s16le del motor salen sin recorrer el normalizado (preserva -32768).
        let stream_bytes = s16(&[0, -32_768, 32_767, 123]);
        assert_eq!(
            samples_from_packet(&stream_bytes, SAMPLE_RATE, 1, false, true),
            vec![0, -32_768, 32_767, 123]
        );
        // Y la del loopback sí pasa por el conversor (misma media que antes).
        assert_eq!(
            samples_from_packet(&s16(&[100, -100]), 16_000, 2, false, false),
            vec![0]
        );
    }
}

#[cfg(test)]
mod packet_tests {
    use super::*;

    #[test]
    fn resampling_does_not_depend_on_packet_boundaries() {
        let bytes: Vec<_> = (0..4410_i16).flat_map(i16::to_le_bytes).collect();
        let whole = Resampler::default().convert(&bytes, 44_100, 1, false, false);
        let mut resampler = Resampler::default();
        let split: Vec<_> = bytes.chunks(74)
            .flat_map(|packet| resampler.convert(packet, 44_100, 1, false, false))
            .collect();
        assert_eq!(split.len(), 1600);
        assert!(split == whole, "los cortes de paquete no deben cambiar las muestras");
    }
}
