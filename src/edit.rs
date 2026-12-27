//! Waveform-editor core: pure functions over interleaved f32 samples.
//!
//! Idea adopted clean-room from ruAudacity's core/UI split (peaks,
//! selection editing, trim/normalize, export) — written from scratch for
//! RetroAmp's MIT tree; no ruAudacity (GPL-3.0) code is used. No GUI, no
//! decoding here: callers hand in samples, get ranges/peaks/rendered audio.

use std::fs::Permissions;
use std::io::{self, BufWriter, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// Min/max peak per bucket, merged across channels. `buckets` is clamped
/// to the frame count; empty input yields an empty vec.
pub fn compute_peaks(samples: &[f32], channels: usize, buckets: usize) -> Vec<(f32, f32)> {
    if channels == 0 || buckets == 0 {
        return Vec::new();
    }
    let frames = samples.len() / channels;
    if frames == 0 {
        return Vec::new();
    }
    let buckets = buckets.min(frames);
    (0..buckets)
        .map(|b| {
            let start = b * frames / buckets;
            let end = ((b + 1) * frames / buckets).max(start + 1).min(frames);
            let mut lo = f32::INFINITY;
            let mut hi = f32::NEG_INFINITY;
            for &s in &samples[start * channels..end * channels] {
                lo = lo.min(s);
                hi = hi.max(s);
            }
            (lo, hi)
        })
        .collect()
}

/// Frame range `[start, end)` with leading/trailing silence removed.
/// A frame is silent when every channel is below `threshold_db`.
/// `pad_frames` of context is kept on each side. `None` = all silence.
pub fn trim_silence_range(
    samples: &[f32],
    channels: usize,
    threshold_db: f32,
    pad_frames: usize,
) -> Option<(usize, usize)> {
    if channels == 0 {
        return None;
    }
    let frames = samples.len() / channels;
    let threshold = 10.0f32.powf(threshold_db / 20.0);
    let loud = |f: usize| {
        samples[f * channels..(f + 1) * channels]
            .iter()
            .any(|s| s.abs() >= threshold)
    };
    let first = (0..frames).find(|&f| loud(f))?;
    let last = (0..frames).rev().find(|&f| loud(f))?;
    Some((
        first.saturating_sub(pad_frames),
        (last + 1 + pad_frames).min(frames),
    ))
}

pub fn peak_db(samples: &[f32]) -> f32 {
    let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    if peak <= 0.0 {
        f32::NEG_INFINITY
    } else {
        20.0 * peak.log10()
    }
}

pub fn rms_db(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return f32::NEG_INFINITY;
    }
    let mean_sq = samples.iter().map(|s| (*s as f64) * (*s as f64)).sum::<f64>()
        / samples.len() as f64;
    if mean_sq <= 0.0 {
        f32::NEG_INFINITY
    } else {
        (10.0 * mean_sq.log10()) as f32
    }
}

/// Linear gain that brings the peak to `target_db`. Silence gains 1.0
/// (never amplify nothing into noise), and gain is capped at +24 dB.
pub fn normalize_gain(samples: &[f32], target_db: f32) -> f32 {
    let peak = peak_db(samples);
    // A non-finite target (NaN from a broken config/UI state) must not
    // turn into a NaN gain that silently zeroes the export.
    if !peak.is_finite() || !target_db.is_finite() {
        return 1.0;
    }
    10.0f32.powf(((target_db - peak).min(24.0)) / 20.0)
}

/// Copy `samples[start_frame..end_frame]` applying `gain` and equal
/// linear fade-in/out of `fade_frames` (clamped to half the selection).
pub fn render_selection(
    samples: &[f32],
    channels: usize,
    range: (usize, usize),
    gain: f32,
    fade_frames: usize,
) -> Vec<f32> {
    if channels == 0 {
        return Vec::new();
    }
    let frames = samples.len() / channels;
    let start = range.0.min(frames);
    let end = range.1.min(frames).max(start);
    // Multiplying NaN or infinity by zero would not render silence.
    if !gain.is_finite() {
        return vec![0.0; (end - start) * channels];
    }
    let fade = fade_frames.min((end - start) / 2);
    let mut out = Vec::with_capacity((end - start) * channels);
    for f in start..end {
        let pos = f - start;
        let len = end - start;
        let mut g = gain;
        if fade > 0 && pos < fade {
            g *= pos as f32 / fade as f32;
        }
        if fade > 0 && pos >= len - fade {
            g *= (len - 1 - pos) as f32 / fade as f32;
        }
        out.extend(samples[f * channels..(f + 1) * channels].iter().map(|s| s * g));
    }
    out
}

/// Write interleaved f32 as 16-bit PCM WAV (clamped, no dither — export
/// is a clip tool, not a mastering chain).
pub fn write_wav_pcm16(
    path: &Path,
    samples: &[f32],
    channels: u16,
    sample_rate: u32,
) -> Result<(), String> {
    if channels == 0 || sample_rate == 0 {
        return Err("Invalid WAV format parameters".into());
    }
    // A partial final frame would make the header lie about the layout.
    if samples.len() % usize::from(channels) != 0 {
        return Err("Sample count is not a whole number of frames".into());
    }
    // RIFF sizes are u32: reject instead of wrapping into a corrupt file.
    let data_len = u32::try_from(samples.len())
        .ok()
        .and_then(|n| n.checked_mul(2))
        .filter(|&n| n <= u32::MAX - 36)
        .ok_or("Selection too large for WAV (RIFF 4 GiB limit)")?;
    let byte_rate = sample_rate
        .checked_mul(u32::from(channels))
        .and_then(|n| n.checked_mul(2))
        .ok_or("Invalid WAV format parameters")?;
    let block_align = channels
        .checked_mul(2)
        .ok_or("Invalid WAV format parameters")?;
    write_new_file(path, |w| {
        w.write_all(b"RIFF")?;
        w.write_all(&(36 + data_len).to_le_bytes())?;
        w.write_all(b"WAVEfmt ")?;
        w.write_all(&16u32.to_le_bytes())?;
        w.write_all(&1u16.to_le_bytes())?; // PCM
        w.write_all(&channels.to_le_bytes())?;
        w.write_all(&sample_rate.to_le_bytes())?;
        w.write_all(&byte_rate.to_le_bytes())?;
        w.write_all(&block_align.to_le_bytes())?;
        w.write_all(&16u16.to_le_bytes())?;
        w.write_all(b"data")?;
        w.write_all(&data_len.to_le_bytes())?;
        for &s in samples {
            // NaN renders as silence; clamp alone would pass it through.
            let s = if s.is_nan() { 0.0 } else { s };
            let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            w.write_all(&v.to_le_bytes())?;
        }
        Ok(())
    })
}

fn write_new_file(
    path: &Path,
    write: impl FnOnce(&mut BufWriter<&mut std::fs::File>) -> io::Result<()>,
) -> Result<(), String> {
    // Refuse known collisions before encoding; persistence also checks atomically.
    if path.symlink_metadata().is_ok() {
        return Err(format!(
            "Refusing to overwrite {}: file already exists",
            path.display()
        ));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    // Stage beside the destination on the same filesystem, but keep partial
    // output private. On error, cleanup only touches the staging directory.
    let staging = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(parent)
        .map_err(|e| e.to_string())?;
    let mut file = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o666))
        .tempfile_in(staging.path())
        .map_err(|e| e.to_string())?;
    {
        let mut w = BufWriter::new(file.as_file_mut());
        write(&mut w)
            .and_then(|_| w.flush())
            .map_err(|e| e.to_string())?;
    }
    // Never replace a file at the destination, even if it appeared mid-export.
    file.persist_noclobber(path)
        .map(|_| ())
        .map_err(|e| format!("Refusing to overwrite {}: {}", path.display(), e.error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peaks_merge_channels_and_clamp_buckets() {
        let s = [0.5, -0.25, -1.0, 0.75, 0.1, 0.2, 0.0, 0.0];
        assert_eq!(compute_peaks(&s, 2, 2), vec![(-1.0, 0.75), (0.0, 0.2)]);
        assert_eq!(compute_peaks(&s, 2, 99).len(), 4);
        assert!(compute_peaks(&[], 2, 10).is_empty());
        assert!(compute_peaks(&s, 0, 10).is_empty());
    }

    #[test]
    fn trim_silence_keeps_pad_and_rejects_all_silence() {
        let mut s = vec![0.0f32; 20];
        s[10] = 0.5;
        s[11] = -0.5;
        assert_eq!(trim_silence_range(&s, 2, -50.0, 2), Some((3, 8)));
        assert_eq!(trim_silence_range(&[0.0; 8], 2, -50.0, 0), None);
    }

    #[test]
    fn normalize_targets_peak_and_caps_gain() {
        let s = [0.25f32, -0.25];
        let g = normalize_gain(&s, -1.0);
        assert!((peak_db(&[s[0] * g, s[1] * g]) + 1.0).abs() < 0.01);
        assert_eq!(normalize_gain(&[0.0, 0.0], -1.0), 1.0);
        assert!(normalize_gain(&[1e-6], 0.0) <= 10.0f32.powf(24.0 / 20.0) + 0.01);
        assert!(rms_db(&[0.5, -0.5]) > -6.1 && rms_db(&[0.5, -0.5]) < -6.0);
    }

    #[test]
    fn render_applies_gain_fades_and_clamps_range() {
        let s = vec![1.0f32; 10];
        let out = render_selection(&s, 1, (2, 8), 0.5, 2);
        assert_eq!(out.len(), 6);
        assert_eq!(out[0], 0.0);
        assert_eq!(out[2], 0.5);
        assert_eq!(out[5], 0.0);
        assert_eq!(render_selection(&s, 1, (8, 99), 1.0, 0).len(), 2);
    }

    #[test]
    fn wav_writer_roundtrips_header_and_clamps() {
        let dir = std::env::temp_dir().join("retroamp-edit-test.wav");
        write_wav_pcm16(&dir, &[0.0, 2.0, -2.0, 0.5], 2, 44100).unwrap();
        let bytes = std::fs::read(&dir).unwrap();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[36..40], b"data");
        assert_eq!(bytes.len(), 44 + 8);
        assert_eq!(i16::from_le_bytes([bytes[46], bytes[47]]), 32767);
        // Overwrite refusal: same path again fails, bytes unchanged.
        assert!(write_wav_pcm16(&dir, &[0.0], 1, 8000).is_err());
        assert_eq!(std::fs::read(&dir).unwrap(), bytes);
        let _ = std::fs::remove_file(dir);
    }

    #[test]
    fn non_finite_gain_and_target_never_produce_nan() {
        assert_eq!(normalize_gain(&[0.5], f32::NAN), 1.0);
        assert_eq!(normalize_gain(&[0.5], f32::INFINITY), 1.0);
        let samples = [f32::INFINITY, f32::NAN, 1.0];
        for gain in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(
                render_selection(&samples, 1, (0, 99), gain, 1),
                vec![0.0; 3]
            );
        }
    }

    #[test]
    fn wav_write_failure_preserves_file_renamed_into_destination() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.wav");
        let replacement = dir.path().join("replacement.wav");
        std::fs::write(&replacement, b"keep me").unwrap();

        let error = write_new_file(&path, |w| {
            w.write_all(b"RIFF")?;
            w.flush()?;
            std::fs::rename(&replacement, &path)?;
            Err(io::Error::from(io::ErrorKind::StorageFull))
        })
        .unwrap_err();

        assert_eq!(
            error,
            io::Error::from(io::ErrorKind::StorageFull).to_string()
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"keep me");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn wav_writer_refuses_file_created_during_export() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.wav");
        let result = write_new_file(&path, |w| {
            w.write_all(b"RIFF")?;
            std::fs::write(&path, b"keep me")
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"keep me");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn wav_writer_rejects_partial_frame_and_bad_rates_without_creating() {
        let dir = std::env::temp_dir().join("retroamp-edit-reject-test.wav");
        let _ = std::fs::remove_file(&dir);
        // 3 samples / 2 channels = partial frame.
        assert!(write_wav_pcm16(&dir, &[0.0, 0.0, 0.0], 2, 44100).is_err());
        assert!(!dir.exists());
        // byte_rate would overflow u32.
        assert!(write_wav_pcm16(&dir, &[0.0, 0.0], 2, u32::MAX).is_err());
        assert!(!dir.exists());
        // block_align would overflow u16.
        assert!(write_wav_pcm16(&dir, &vec![0.0; 40000], 40000, 8000).is_err());
        assert!(!dir.exists());
    }

    #[test]
    fn wav_writer_renders_nan_as_silence() {
        let dir = std::env::temp_dir().join("retroamp-edit-nan-test.wav");
        let _ = std::fs::remove_file(&dir);
        write_wav_pcm16(&dir, &[f32::NAN, 0.5], 2, 44100).unwrap();
        let bytes = std::fs::read(&dir).unwrap();
        assert_eq!(i16::from_le_bytes([bytes[44], bytes[45]]), 0);
        let _ = std::fs::remove_file(dir);
    }
}
