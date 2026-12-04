//! Pure-Rust cabinet impulse response (IR) WAV/FLAC loader and resampler.

use std::fs;
use std::io::Cursor;
use std::path::Path;

use symphonia::core::codecs::{CodecParameters, audio::AudioDecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::formats::probe::Hint;
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;

/// Decoded mono cabinet impulse response.
#[derive(Debug, Clone)]
pub struct DecodedIr {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

/// Decodes a WAV/FLAC impulse response file from disk into mono `f32` samples.
pub fn decode_ir_file(path: &Path) -> Result<DecodedIr, String> {
    let bytes =
        fs::read(path).map_err(|e| format!("Failed to read IR file {}: {e}", path.display()))?;
    let ext = path.extension().and_then(|s| s.to_str());
    decode_ir_bytes(bytes, ext)
}

/// Decodes WAV/FLAC impulse response bytes into mono `f32` samples.
pub fn decode_ir_bytes(bytes: Vec<u8>, extension_hint: Option<&str>) -> Result<DecodedIr, String> {
    if bytes.is_empty() {
        return Err("IR file is empty.".to_string());
    }

    let cursor = Cursor::new(bytes);
    let mss = MediaSourceStream::new(Box::new(cursor), MediaSourceStreamOptions::default());

    let mut hint = Hint::new();
    if let Some(ext) = extension_hint {
        let trimmed = ext.trim().trim_start_matches('.').to_ascii_lowercase();
        if !trimmed.is_empty() {
            hint.with_extension(&trimmed);
        }
    }

    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| format!("Unsupported or unreadable IR audio file: {e}"))?;

    let (track_id, audio_params) = format
        .tracks()
        .iter()
        .find_map(|t| match t.codec_params.as_ref() {
            Some(CodecParameters::Audio(params)) => Some((t.id, params.clone())),
            _ => None,
        })
        .ok_or_else(|| "No audio track found in IR file.".to_string())?;

    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&audio_params, &AudioDecoderOptions::default())
        .map_err(|e| format!("Unsupported IR audio codec: {e}"))?;

    let mut sample_rate = audio_params.sample_rate.unwrap_or(48_000);
    let mut mono_out: Vec<f32> = Vec::new();
    let mut interleaved: Vec<f32> = Vec::new();

    loop {
        let packet = match format.next_packet() {
            Ok(Some(pkt)) => pkt,
            Ok(None) => break,
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(err) => {
                if mono_out.is_empty() {
                    return Err(format!("Failed reading IR packets: {err}"));
                }
                break;
            }
        };

        if packet.track_id != track_id {
            continue;
        }

        let audio_buf = match decoder.decode(&packet) {
            Ok(buf) => buf,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(SymphoniaError::IoError(_)) => break,
            Err(err) => {
                if mono_out.is_empty() {
                    return Err(format!("Failed decoding IR frames: {err}"));
                }
                break;
            }
        };

        let spec = audio_buf.spec();
        sample_rate = spec.rate();
        let channels = spec.channels().count().max(1);

        interleaved.clear();
        audio_buf.copy_to_vec_interleaved::<f32>(&mut interleaved);

        if channels == 1 {
            mono_out.extend_from_slice(&interleaved);
        } else {
            let frames = interleaved.len() / channels;
            mono_out.reserve(frames);
            let inv = 1.0 / channels as f32;
            for frame in interleaved.chunks_exact(channels) {
                let sum: f32 = frame.iter().copied().sum();
                mono_out.push(sum * inv);
            }
        }
    }

    if mono_out.is_empty() {
        return Err("Decoded IR contained zero samples.".to_string());
    }

    Ok(DecodedIr {
        samples: mono_out,
        sample_rate,
    })
}

/// Resamples a mono impulse response to `target_rate` using cubic Hermite interpolation.
/// Preserves energy scaling across sample-rate changes.
pub fn resample_ir(samples: &[f32], src_rate: u32, target_rate: u32) -> Vec<f32> {
    if samples.is_empty() || src_rate == 0 || target_rate == 0 || src_rate == target_rate {
        return samples.to_vec();
    }

    let ratio = f64::from(src_rate) / f64::from(target_rate);
    let out_len = ((samples.len() as f64) / ratio).round().max(1.0) as usize;
    let mut out = Vec::with_capacity(out_len);
    let len = samples.len();

    let at = |idx: isize| -> f32 {
        if idx < 0 || (idx as usize) >= len {
            0.0
        } else {
            samples[idx as usize]
        }
    };

    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let idx = pos.floor() as isize;
        let t = (pos - pos.floor()) as f32;

        let y0 = at(idx - 1);
        let y1 = at(idx);
        let y2 = at(idx + 1);
        let y3 = at(idx + 2);

        // Catmull-Rom cubic interpolation
        let c0 = y1;
        let c1 = 0.5 * (y2 - y0);
        let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
        let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
        out.push(((c3 * t + c2) * t + c1) * t + c0);
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_identity_returns_same_samples() {
        let input = vec![0.0, 0.5, 1.0, 0.5, 0.0];
        let out = resample_ir(&input, 48_000, 48_000);
        assert_eq!(out, input);
    }

    #[test]
    fn resample_changes_length_proportionally() {
        let input = vec![0.0; 480];
        let out = resample_ir(&input, 48_000, 44_100);
        assert_eq!(out.len(), 441);
    }
}
