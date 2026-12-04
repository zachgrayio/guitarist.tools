//! Pure-Rust native audio decoder powered by `symphonia`.
//! Decodes MP3, M4A/MP4/AAC, FLAC, OGG/Vorbis, and WAV files into canonical 16-bit PCM WAV
//! so users never need to install external `ffmpeg` binaries for audio uploads.

use std::io::Cursor;

use symphonia::core::codecs::{CodecParameters, audio::AudioDecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::formats::probe::Hint;
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;

/// Encodes interleaved signed 16-bit PCM samples into a canonical RIFF WAV byte buffer.
pub fn encode_pcm16_wav(samples: &[i16], sample_rate: u32, channels: u16) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);
    let byte_rate = sample_rate * u32::from(channels) * 2;
    let block_align = channels * 2;

    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM format = 1
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

/// Decodes raw audio bytes (MP3, M4A/MP4/AAC, FLAC, OGG, WAV) into canonical 16-bit stereo/mono WAV.
pub fn decode_audio_bytes_to_wav(
    input_bytes: Vec<u8>,
    extension_hint: Option<&str>,
) -> Result<Vec<u8>, String> {
    if input_bytes.is_empty() {
        return Err("Cannot decode empty audio payload.".to_string());
    }

    let cursor = Cursor::new(input_bytes);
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
        .map_err(|e| format!("Unsupported or unreadable audio container: {e}"))?;

    let (track_id, audio_params) = format
        .tracks()
        .iter()
        .find_map(|t| match t.codec_params.as_ref() {
            Some(CodecParameters::Audio(params)) => Some((t.id, params.clone())),
            _ => None,
        })
        .ok_or_else(|| "No decodable audio track found in file.".to_string())?;

    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&audio_params, &AudioDecoderOptions::default())
        .map_err(|e| format!("Unsupported audio codec: {e}"))?;

    let mut sample_rate = audio_params.sample_rate.unwrap_or(44_100);
    let mut channels = audio_params
        .channels
        .as_ref()
        .map_or(2, |c| u16::try_from(c.count()).unwrap_or(2))
        .clamp(1, 2);

    let mut pcm_out: Vec<i16> = Vec::new();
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
                if pcm_out.is_empty() {
                    return Err(format!("Failed while reading audio packets: {err}"));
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
                if pcm_out.is_empty() {
                    return Err(format!("Failed while decoding audio frames: {err}"));
                }
                break;
            }
        };

        let spec = audio_buf.spec();
        sample_rate = spec.rate();
        let src_channels = spec.channels().count().max(1);
        channels = if src_channels == 1 { 1 } else { 2 };

        interleaved.clear();
        audio_buf.copy_to_vec_interleaved::<f32>(&mut interleaved);
        append_downmixed_pcm16(&interleaved, src_channels, &mut pcm_out);
    }

    if pcm_out.is_empty() {
        return Err("Decoded audio stream contained zero samples.".to_string());
    }

    Ok(encode_pcm16_wav(&pcm_out, sample_rate, channels))
}

fn append_downmixed_pcm16(interleaved: &[f32], src_channels: usize, out: &mut Vec<i16>) {
    if src_channels <= 2 {
        out.reserve(interleaved.len());
        for &s in interleaved {
            out.push(f32_to_i16(s));
        }
        return;
    }

    // Downmix multi-channel (e.g. 5.1) to stereo cleanly
    let frames = interleaved.len() / src_channels;
    out.reserve(frames * 2);
    for frame in 0..frames {
        let base = frame * src_channels;
        let mut left = 0.0f32;
        let mut right = 0.0f32;
        for ch in 0..src_channels {
            let v = interleaved[base + ch];
            if ch % 2 == 0 {
                left += v;
            } else {
                right += v;
            }
        }
        let norm = (src_channels as f32 * 0.5).max(1.0);
        out.push(f32_to_i16(left / norm));
        out.push(f32_to_i16(right / norm));
    }
}

fn f32_to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_wav_through_symphonia_decoder() {
        // Synthesize a 0.05s 440 Hz stereo sine wave WAV
        let sr = 44_100u32;
        let frames = 2205usize;
        let mut samples = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = i as f32 / sr as f32;
            let s = f32_to_i16((2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.5);
            samples.push(s);
            samples.push(s);
        }
        let wav_in = encode_pcm16_wav(&samples, sr, 2);
        let wav_out = decode_audio_bytes_to_wav(wav_in, Some("wav"))
            .expect("decodes valid WAV via symphonia");
        assert!(wav_out.starts_with(b"RIFF"));
        assert_eq!(&wav_out[8..12], b"WAVE");
        assert_eq!(wav_out.len(), 44 + frames * 2 * 2);
    }

    #[test]
    fn rejects_empty_input_cleanly() {
        let err = decode_audio_bytes_to_wav(Vec::new(), Some("mp3")).unwrap_err();
        assert!(err.contains("empty"));
    }
}
