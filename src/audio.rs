//! Minimal WAV reader for offline transcription: PCM 16-bit and IEEE float 32-bit.

pub const TARGET_SAMPLE_RATE: u32 = 16_000;

#[derive(Debug)]
pub struct WavAudio {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    pub channels: u16,
}

pub fn read_wav(bytes: &[u8]) -> Result<WavAudio, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("wav: not a RIFF/WAVE file".to_string());
    }
    let mut pos = 12usize;
    let mut fmt: Option<(u16, u16, u32, u16)> = None; // format, channels, rate, bits
    let mut data: Option<&[u8]> = None;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let body_start = pos + 8;
        let body_end = body_start
            .checked_add(size)
            .ok_or("wav: chunk size overflow")?;
        if body_end > bytes.len() {
            return Err("wav: truncated chunk".to_string());
        }
        let body = &bytes[body_start..body_end];
        match id {
            b"fmt " => {
                if body.len() < 16 {
                    return Err("wav: fmt chunk too short".to_string());
                }
                let mut format = u16::from_le_bytes([body[0], body[1]]);
                let channels = u16::from_le_bytes([body[2], body[3]]);
                let rate = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
                let bits = u16::from_le_bytes([body[14], body[15]]);
                if format == 0xFFFE {
                    // WAVE_FORMAT_EXTENSIBLE: real format is the first 2 bytes of the subformat GUID.
                    if body.len() < 26 {
                        return Err("wav: extensible fmt chunk too short".to_string());
                    }
                    format = u16::from_le_bytes([body[24], body[25]]);
                }
                fmt = Some((format, channels, rate, bits));
            }
            b"data" => {
                data = Some(body);
            }
            _ => {}
        }
        // chunks are word-aligned
        pos = body_end + (size % 2);
    }
    let (format, channels, sample_rate, bits) =
        fmt.ok_or_else(|| "wav: missing fmt chunk".to_string())?;
    let data = data.ok_or_else(|| "wav: missing data chunk".to_string())?;
    if channels == 0 || sample_rate == 0 {
        return Err("wav: invalid channels or sample rate".to_string());
    }
    let samples = match (format, bits) {
        (1, 16) => data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
            .collect::<Vec<f32>>(),
        (3, 32) => data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect::<Vec<f32>>(),
        (f, b) => {
            return Err(format!(
                "wav: unsupported format {f} with {b} bits (need PCM 16-bit or float 32-bit)"
            ));
        }
    };
    Ok(WavAudio {
        samples,
        sample_rate,
        channels,
    })
}

/// Load a WAV for TinyASR: must be 16 kHz mono. Stereo is downmixed; other rates are rejected.
pub fn load_wav_16k_mono(path: &std::path::Path) -> Result<Vec<f32>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let wav = read_wav(&bytes)?;
    if wav.sample_rate != TARGET_SAMPLE_RATE {
        return Err(format!(
            "wav: sample rate is {} Hz, need {TARGET_SAMPLE_RATE} Hz (mono)",
            wav.sample_rate
        ));
    }
    match wav.channels {
        1 => Ok(wav.samples),
        2 => Ok(wav
            .samples
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| (c[0] + c[1]) / 2.0)
            .collect()),
        n => Err(format!(
            "wav: {n} channels not supported (need mono or stereo)"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav_bytes(format: u16, bits: u16, channels: u16, rate: u32, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&format.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        let byte_rate = rate * channels as u32 * bits as u32 / 8;
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&(channels * bits / 8).to_le_bytes());
        out.extend_from_slice(&bits.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
        out
    }

    #[test]
    fn parses_pcm16_mono_16k() {
        let samples: Vec<i16> = vec![0, 16384, -16384, 32767];
        let data: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let wav = read_wav(&wav_bytes(1, 16, 1, 16000, &data)).unwrap();
        assert_eq!(wav.sample_rate, 16000);
        assert_eq!(wav.channels, 1);
        assert_eq!(wav.samples, vec![0.0, 0.5, -0.5, 32767.0 / 32768.0]);
    }

    #[test]
    fn parses_float32_mono_16k() {
        let samples: [f32; 3] = [0.0, 0.25, -1.0];
        let data: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let wav = read_wav(&wav_bytes(3, 32, 1, 16000, &data)).unwrap();
        assert_eq!(wav.samples, samples.to_vec());
    }

    #[test]
    fn rejects_bad_files() {
        assert!(read_wav(b"not a wav").is_err());
        let data = [0u8; 8];
        let bad_fmt = read_wav(&wav_bytes(1, 24, 1, 16000, &data));
        assert!(bad_fmt.is_err());
        let wav48 = read_wav(&wav_bytes(1, 16, 1, 48000, &data)).unwrap();
        assert_eq!(wav48.sample_rate, 48000);
    }
}
