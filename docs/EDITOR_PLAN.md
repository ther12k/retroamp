# Waveform editor — ideas adopted from ruAudacity (clean-room)

RetroAmp is MIT; ruAudacity is GPL-3.0. We adopt *ideas and architecture*
only — no code, text, or artwork is copied. Everything below is written
from scratch against RetroAmp's existing egui 0.31 / symphonia 0.5 /
rodio stack (ruAudacity uses egui 0.29 + cpal; the shared symphonia 0.5
is what makes the ideas portable).

## Ranked ideas

| # | Idea (ruAudacity module) | Fit for a Winamp player | Slice |
|---|--------------------------|-------------------------|-------|
| 1 | Peaks waveform + selection (`peaks`, `model`) | High: seek/selection you can see | 1 (this PR) |
| 2 | Trim-silence detection, normalize gain (`edit`, `effects`) | High: one-click cleanup | 1 (this PR) |
| 3 | Cut selection + export (`edit`, `encode`) | High: ringtone/clip export | 1 (WAV; MP3/FLAC later) |
| 4 | A–B loop over a selection (editor playback) | High: practice/loop | 1 (this PR) |
| 5 | Spectrogram view (`spectral`) | Medium: rustfft already in tree | 2 |
| 6 | Markers/bookmarks per track (`model`) | Medium: playlist jump points | 2 |
| 7 | Fade/crossfade between tracks (`mix`) | Medium: DJ feel, engine work | 3 |
| 8 | Speed/pitch, noise reduction (`effects2`, `advanced`) | Low-medium: heavy DSP | 3+ |
| — | Multitrack, Nyquist, plugin hosting (VST3/CLAP/LV2), `.aup3`, MIDI | Reject: bloat, GPL surface, not a player | never |

## Slice 1 (implemented)

- `src/edit.rs` — pure, GUI-free core (the ruAudacity core/UI split,
  applied our way): peak buckets, silence trim range, peak/RMS dB,
  normalize gain, gain+fade render, 16-bit PCM WAV writer. Unit-tested.
- `audio::decode_file_samples` — whole-file symphonia decode for editing,
  reusing the probe/track pattern playback already trusts; mid-stream
  format changes stop the decode instead of corrupting the buffer.
- `src/ui/edit_window.rs` — floating egui editor: load current track on a
  worker thread (UI never blocks, result wakes the idle UI), waveform with
  drag selection, playhead, Trim silence, selection stats (peak/RMS/
  normalize gain), A–B loop, Export selection as WAV with optional
  normalize (−1 dB) and 10 ms fades. Opened from the main menu
  ("Waveform Editor"); editing never mutates the source file.

## Later slices

2. Spectrogram tab (rustfft), markers persisted in config, MP3/FLAC
   export behind a feature flag (encoder deps are the licence-sensitive
   part — evaluate per crate, keep MIT tree clean).
3. Crossfade/gapless in the engine; speed control.

## Gates

Exact-head CI green + Dot/Gemini review ≥95 before merge; visual check
on the laptop after merge (editor window, selection drag, export file
plays back). Publish/release stays Rizky's call.
