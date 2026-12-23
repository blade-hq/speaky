//! Explicitly selected speaker references. Decode into bounded memory, using
//! the same mono mix and 16 kHz resampling as a live microphone. No temp files.
use super::recorder::AreaResampler;
use std::{fs::File, path::Path};
use symphonia::core::{
    formats::{probe::Hint, TrackType},
    io::{MediaSource, MediaSourceStream},
};

const MAX_SAMPLES: usize = 180 * 16_000;
const UNSUPPORTED: &str = "无法读取这段录音。请选择 M4A、WAV、MP3 或 FLAC 文件。";
const INVALID: &str = "音频数据异常，声纹未更改。";

pub(crate) fn read(path: &Path) -> Result<Vec<i16>, String> {
    if !path.is_file() {
        return Err(UNSUPPORTED.into());
    }
    let file = File::open(path).map_err(|_| "无法打开录音，请确认有读取权限。")?;
    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(|s| s.to_str()) {
        hint.with_extension(extension);
    }
    decode(Box::new(file), hint, MAX_SAMPLES)
}

fn decode(source: Box<dyn MediaSource>, hint: Hint, limit: usize) -> Result<Vec<i16>, String> {
    let stream = MediaSourceStream::new(source, Default::default());
    let mut format = symphonia::default::get_probe()
        .probe(&hint, stream, Default::default(), Default::default())
        .map_err(|_| UNSUPPORTED)?;
    let track = format.default_track(TrackType::Audio).ok_or(UNSUPPORTED)?;
    let id = track.id;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or(UNSUPPORTED)?;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &Default::default())
        .map_err(|_| UNSUPPORTED)?;
    let mut output = Vec::new();
    let mut samples = Vec::<i16>::new();
    let mut spec = None;
    let mut converter = None;
    while let Some(packet) = format.next_packet().map_err(|_| INVALID)? {
        if packet.track_id != id {
            continue;
        }
        let audio = decoder.decode(&packet).map_err(|_| INVALID)?;
        let rate = audio.spec().rate();
        let channels = audio.spec().channels().count();
        if !(8_000..=192_000).contains(&rate)
            || !(1..=8).contains(&channels)
            || spec.is_some_and(|s| s != (rate, channels))
            || audio.samples_interleaved() > 8 * 192_000
        {
            return Err(INVALID.into());
        }
        spec = Some((rate, channels));
        let resampler = converter.get_or_insert_with(|| AreaResampler::new(rate));
        samples.resize(audio.samples_interleaved(), 0);
        audio.copy_to_slice_interleaved(&mut samples);
        for frame in samples.chunks_exact(channels) {
            let sum: i64 = frame.iter().map(|&x| i64::from(x)).sum();
            resampler.push(sum as f64 / channels as f64, &mut output, 1.);
            if output.len() >= limit {
                output.truncate(limit);
                return Ok(output);
            }
        }
    }
    if output.is_empty() {
        return Err(INVALID.into());
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn stereo_wav(rate: u32) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend(b"RIFF");
        b.extend((36 + 4 * rate).to_le_bytes());
        b.extend(b"WAVEfmt ");
        b.extend(16_u32.to_le_bytes());
        b.extend(1_u16.to_le_bytes());
        b.extend(2_u16.to_le_bytes());
        b.extend(rate.to_le_bytes());
        b.extend((4 * rate).to_le_bytes());
        b.extend(4_u16.to_le_bytes());
        b.extend(16_u16.to_le_bytes());
        b.extend(b"data");
        b.extend((4 * rate).to_le_bytes());
        for _ in 0..rate {
            b.extend((-1000_i16).to_le_bytes());
            b.extend(3000_i16.to_le_bytes());
        }
        b
    }

    #[test]
    fn stereo_rates_and_bound_match_microphone_input() {
        for rate in [8_000, 16_000, 44_100, 48_000] {
            let input = Cursor::new(stereo_wav(rate));
            let pcm = decode(Box::new(input.clone()), Hint::new(), MAX_SAMPLES).unwrap();
            assert_eq!(pcm, vec![1000; 16_000]);
            let limited = decode(Box::new(input), Hint::new(), 1031).unwrap();
            assert_eq!(limited, pcm[..1031]);
        }
    }

    #[test]
    fn invalid_or_empty_audio_does_not_produce_samples() {
        for bad in [Vec::new(), vec![0; 4096], stereo_wav(48_000)[..44].to_vec()] {
            assert!(decode(Box::new(Cursor::new(bad)), Hint::new(), MAX_SAMPLES).is_err());
        }
    }
}
