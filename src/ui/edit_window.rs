//! Waveform editor window: peaks, drag selection, trim-silence,
//! normalize stats, A-B loop, export selection as WAV.
//!
//! Ideas adopted clean-room from ruAudacity's editor workflow; all code
//! is RetroAmp's own (see docs/EDITOR_PLAN.md). Editing is
//! non-destructive: the source file is never written.

use crate::audio::{decode_file_samples, AudioEngine, DecodedAudio, PlaybackState};
use crate::edit;
use egui::{Color32, Pos2, Rect, Sense, Stroke, Ui, Vec2};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

const PEAK_BUCKETS: usize = 1200;

/// What to do on the frame a selection boundary at track EOF is first
/// observed, given whether the player has already drained.
#[derive(Debug, PartialEq, Eq)]
enum EofAction {
    /// A-B loop, already drained: restart this frame.
    RestartNow,
    /// Still draining: hold auto-advance suppression until drained.
    SuppressWait,
    /// One-shot, already drained: handled this frame, finish consumed.
    EndNow,
}

fn eof_action(ab_loop: bool, drained: bool) -> EofAction {
    match (ab_loop, drained) {
        (true, true) => EofAction::RestartNow,
        (false, true) => EofAction::EndNow,
        (_, false) => EofAction::SuppressWait,
    }
}

pub struct EditWindowState {
    pub show: bool,
    loaded_path: Option<PathBuf>,
    audio: Option<DecodedAudio>,
    peaks: Vec<(f32, f32)>,
    /// Selection in frames `[start, end)`.
    selection: Option<(usize, usize)>,
    drag_anchor: Option<usize>,
    pub ab_loop: bool,
    normalize_on_export: bool,
    fade_on_export: bool,
        status: String,
    loading: Option<Receiver<(PathBuf, Result<(DecodedAudio, Vec<(f32, f32)>), String>)>>,
    /// One-shot selection playback end frame (A-B loop uses selection).
    play_until: Option<usize>,
    /// Cached (range, peak_db, rms_db, normalize_gain_db); recomputed only
    /// when the selection changes, never per frame.
    stats_cache: Option<((usize, usize), f32, f32, f32)>,
    exporting: Option<Receiver<String>>,
    /// EOF boundary suppression held until the player actually drains
    /// and update() consumes the finish (one frame is not enough).
    eof_suppress: bool,
    /// Last playing-track path seen; a change clears one-shot state so
    /// A->B->A never reapplies a stale boundary.
    last_track_path: Option<PathBuf>,
}

impl Default for EditWindowState {
    fn default() -> Self {
        Self {
            show: false,
            loaded_path: None,
            audio: None,
            peaks: Vec::new(),
            selection: None,
            drag_anchor: None,
            ab_loop: false,
            normalize_on_export: true,
            fade_on_export: true,
            status: "Load the current track to edit its waveform.".into(),
            loading: None,
            play_until: None,
            stats_cache: None,
            exporting: None,
            eof_suppress: false,
            last_track_path: None,
        }
    }
}

impl EditWindowState {
    fn frames(&self) -> usize {
        self.audio
            .as_ref()
            .map(|a| a.samples.len() / usize::from(a.channels.max(1)))
            .unwrap_or(0)
    }

    fn frame_to_duration(&self, frame: usize) -> Duration {
        match &self.audio {
            Some(a) if a.sample_rate > 0 => {
                Duration::from_secs_f64(frame as f64 / f64::from(a.sample_rate))
            }
            _ => Duration::ZERO,
        }
    }

    /// Transport actions only ever touch the player while it is playing
    /// the loaded waveform's track — never a different track that was
    /// switched to after loading.
    fn is_current_track(&self, engine: &AudioEngine) -> bool {
        match (&engine.current_track, &self.loaded_path) {
            (Some(track), Some(loaded)) => &track.path == loaded,
            _ => false,
        }
    }

    /// Bounded selection playback, called every frame *before* EOF
    /// auto-advance so a selection ending at track EOF loops/pauses
    /// instead of advancing. Returns true when it handled the boundary.
    pub fn enforce_selection_bounds(&mut self, engine: &mut AudioEngine) -> bool {
        let current_path = engine.current_track.as_ref().map(|t| t.path.clone());
        if current_path != self.last_track_path {
            self.last_track_path = current_path;
            self.play_until = None;
            self.eof_suppress = false;
        }
        if !engine.is_playing() || !self.is_current_track(engine) {
            self.eof_suppress = false;
            return false;
        }
        if self.eof_suppress {
            // Hold suppression until drained; then loop restart / one-shot
            // end is consumed by this frame's update().
            if engine.is_drained_finished() {
                self.eof_suppress = false;
                if self.ab_loop {
                    self.restart_loop(engine);
                }
            }
            return true;
        }
        // Selection ending at (or past) track EOF: the stream finishing
        // is the boundary signal, since position stops advancing there.
        let at_eof_boundary = |end: usize| {
            engine.is_stream_finished()
                && engine
                    .current_track
                    .as_ref()
                    .map(|track| {
                        self.frame_to_duration(end) + Duration::from_millis(50)
                            >= track.duration
                    })
                    .unwrap_or(false)
        };
        if self.ab_loop {
            if let Some((start, end)) = self.selection {
                if at_eof_boundary(end) {
                    // First frame observing EOF may already be drained
                    // (callback emptied between UI ticks): restart now,
                    // or update() stops playback this frame and the loop
                    // never resumes. Only wait while still draining.
                    match eof_action(true, engine.is_drained_finished()) {
                        EofAction::RestartNow => self.restart_loop(engine),
                        _ => self.eof_suppress = true,
                    }
                    return true;
                }
                if engine.position >= self.frame_to_duration(end) {
                    engine.seek(self.frame_to_duration(start));
                    return true;
                }
            }
            return false;
        }
        if let Some(end) = self.play_until {
            if at_eof_boundary(end) {
                self.play_until = None;
                // Already drained: this frame's handled=true suppresses
                // auto-advance and update() consumes the finish. Still
                // draining: hold suppression until drained.
                if eof_action(false, engine.is_drained_finished()) == EofAction::SuppressWait {
                    self.eof_suppress = true;
                }
                return true;
            }
            if engine.position >= self.frame_to_duration(end) {
                engine.pause();
                self.play_until = None;
                return true;
            }
        }
        false
    }

    fn restart_loop(&self, engine: &mut AudioEngine) {
        if let (Some((start, _)), Some(path)) = (self.selection, self.loaded_path.clone()) {
            let _ = engine.play_file(&path);
            engine.seek(self.frame_to_duration(start));
        }
    }

    fn poll_loading(&mut self) {
        if let Some(rx) = &self.exporting {
            match rx.try_recv() {
                Ok(msg) => {
                    self.status = msg;
                    self.exporting = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.status = "Export worker stopped unexpectedly.".into();
                    self.exporting = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        let Some(rx) = &self.loading else { return };
        match rx.try_recv() {
            Ok((path, Ok((decoded, peaks)))) => {
                self.peaks = peaks;
                self.selection = None;
                self.stats_cache = None;
                self.play_until = None;
                self.status = format!(
                    "Loaded {} ({:.1}s, {} Hz, {} ch). Drag on the waveform to select.",
                    path.file_name().unwrap_or_default().to_string_lossy(),
                    decoded.samples.len() as f64
                        / f64::from(decoded.channels.max(1))
                        / f64::from(decoded.sample_rate.max(1)),
                    decoded.sample_rate,
                    decoded.channels,
                );
                self.loaded_path = Some(path);
                self.audio = Some(decoded);
                self.loading = None;
            }
            Ok((_, Err(e))) => {
                self.status = format!("Decode failed: {e}");
                self.loading = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.status = "Decode worker stopped unexpectedly.".into();
                self.loading = None;
            }
        }
    }

    fn start_load(&mut self, ctx: &egui::Context, path: PathBuf) {
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        self.status = format!("Decoding {}…", path.display());
        self.loading = Some(rx);
        std::thread::spawn(move || {
            // Decode + peaks off the UI thread.
            let result = decode_file_samples(&path).map(|decoded| {
                let peaks = edit::compute_peaks(
                    &decoded.samples,
                    usize::from(decoded.channels),
                    PEAK_BUCKETS,
                );
                (decoded, peaks)
            });
            let _ = tx.send((path, result));
            ctx.request_repaint();
        });
    }
}

fn fmt_time(d: Duration) -> String {
    let s = d.as_secs_f64();
    format!("{}:{:05.2}", (s / 60.0) as u64, s % 60.0)
}

pub fn render_edit_window(ui: &mut Ui, state: &mut EditWindowState, engine: &mut AudioEngine) {
    state.poll_loading();
    if !state.show {
        return;
    }
    let mut open = state.show;
    egui::Window::new("Waveform Editor")
        .open(&mut open)
        .default_pos(Pos2::new(10.0, 390.0))
        .default_size(Vec2::new(720.0, 320.0))
        .resizable(true)
        .show(ui.ctx(), |ui| {
            ui.horizontal(|ui| {
                let current = engine.current_track.as_ref().map(|t| t.path.clone());
                let label = if state.loading.is_some() {
                    "Decoding…"
                } else {
                    "Load current track"
                };
                if ui
                    .add_enabled(current.is_some() && state.loading.is_none(), egui::Button::new(label))
                    .clicked()
                {
                    if let Some(path) = current {
                        state.start_load(ui.ctx(), path);
                    }
                }
                if ui.button("Trim silence").clicked() {
                    if let Some(a) = &state.audio {
                        let pad = (a.sample_rate as usize) / 20; // 50 ms context
                        match edit::trim_silence_range(
                            &a.samples,
                            usize::from(a.channels),
                            -50.0,
                            pad,
                        ) {
                            Some(range) => {
                                state.selection = Some(range);
                                state.status = "Selection = trimmed range (-50 dB, 50 ms pad).".into();
                            }
                            None => state.status = "Track is all silence at -50 dB.".into(),
                        }
                    }
                }
                ui.checkbox(&mut state.ab_loop, "A-B loop selection");
                let current_loaded = state.is_current_track(engine);
                if ui
                    .add_enabled(current_loaded, egui::Button::new("Play selection"))
                    .clicked()
                {
                    if let Some((start, end)) = state.selection {
                        if engine.state == PlaybackState::Stopped {
                            if let Some(path) = state.loaded_path.clone() {
                                let _ = engine.play_file(&path);
                            }
                        }
                        engine.seek(state.frame_to_duration(start));
                        engine.resume();
                        state.play_until = if state.ab_loop { None } else { Some(end) };
                    }
                }
                if state.audio.is_some() && !current_loaded {
                    ui.label("(loaded waveform is not the playing track; transport disabled)");
                }
            });

            // Waveform
            let frames = state.frames();
            let (rect, response) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 140.0), Sense::click_and_drag());
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, 4.0, Color32::from_rgb(18, 22, 30));
            if frames > 0 && !state.peaks.is_empty() {
                if let Some((s, e)) = state.selection {
                    let x0 = rect.left() + rect.width() * (s as f32 / frames as f32);
                    let x1 = rect.left() + rect.width() * (e as f32 / frames as f32);
                    painter.rect_filled(
                        Rect::from_min_max(Pos2::new(x0, rect.top()), Pos2::new(x1, rect.bottom())),
                        0.0,
                        Color32::from_rgba_unmultiplied(80, 160, 255, 60),
                    );
                }
                let mid = rect.center().y;
                let half = rect.height() / 2.0 - 4.0;
                let n = state.peaks.len();
                for (i, (lo, hi)) in state.peaks.iter().enumerate() {
                    let x = rect.left() + rect.width() * (i as f32 / n as f32);
                    painter.line_segment(
                        [
                            Pos2::new(x, mid - hi.clamp(-1.0, 1.0) * half),
                            Pos2::new(x, mid - lo.clamp(-1.0, 1.0) * half),
                        ],
                        Stroke::new(1.0_f32, Color32::from_rgb(120, 220, 140)),
                    );
                }
                // Playhead
                if let Some(track) = &engine.current_track {
                    if Some(&track.path) == state.loaded_path.as_ref()
                        && track.duration > Duration::ZERO
                    {
                        let ratio =
                            engine.position.as_secs_f32() / track.duration.as_secs_f32();
                        let x = rect.left() + rect.width() * ratio.clamp(0.0, 1.0);
                        painter.line_segment(
                            [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
                            Stroke::new(1.5_f32, Color32::from_rgb(255, 200, 80)),
                        );
                    }
                }
                // Drag selection
                let frame_at = |pos: Pos2| -> usize {
                    let ratio = ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
                    (ratio * frames as f32) as usize
                };
                if response.drag_started() {
                    if let Some(pos) = response.interact_pointer_pos() {
                        state.drag_anchor = Some(frame_at(pos));
                    }
                }
                if response.dragged() {
                    if let (Some(anchor), Some(pos)) =
                        (state.drag_anchor, response.interact_pointer_pos())
                    {
                        let cur = frame_at(pos);
                        state.selection = Some((anchor.min(cur), anchor.max(cur).max(anchor.min(cur) + 1)));
                    }
                }
                if response.drag_stopped() {
                    state.drag_anchor = None;
                }
                if response.clicked() && state.is_current_track(engine) {
                    if let Some(pos) = response.interact_pointer_pos() {
                        engine.seek(state.frame_to_duration(frame_at(pos)));
                    }
                }
            } else {
                painter.text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "No waveform loaded",
                    egui::FontId::proportional(14.0),
                    Color32::GRAY,
                );
            }

            // Selection stats + export
            ui.horizontal(|ui| {
                match (state.selection, &state.audio) {
                    (Some((s, e)), Some(a)) => {
                        // Never scan on the GUI thread mid-drag; stats
                        // recompute once when the drag ends.
                        let stale = state.drag_anchor.is_none()
                            && state
                                .stats_cache
                                .map(|(range, ..)| range != (s, e))
                                .unwrap_or(true);
                        if stale {
                            let ch = usize::from(a.channels);
                            let slice = &a.samples[s * ch..e.min(frames) * ch];
                            state.stats_cache = Some((
                                (s, e),
                                edit::peak_db(slice),
                                edit::rms_db(slice),
                                20.0 * edit::normalize_gain(slice, -1.0).log10(),
                            ));
                        }
                        if state.drag_anchor.is_some() {
                            ui.label(format!(
                                "Selection {} – {} ({:.2}s) · stats updating…",
                                fmt_time(state.frame_to_duration(s)),
                                fmt_time(state.frame_to_duration(e)),
                                (e - s) as f64 / f64::from(a.sample_rate.max(1)),
                            ));
                        } else {
                            let (_, peak, rms, norm) =
                                state.stats_cache.unwrap_or(((s, e), 0.0, 0.0, 0.0));
                            ui.label(format!(
                                "Selection {} – {} ({:.2}s) · peak {:.1} dB · RMS {:.1} dB · normalize {:+.1} dB",
                                fmt_time(state.frame_to_duration(s)),
                                fmt_time(state.frame_to_duration(e)),
                                (e - s) as f64 / f64::from(a.sample_rate.max(1)),
                                peak,
                                rms,
                                norm,
                            ));
                        }
                    }
                    _ => {
                        ui.label("No selection (export uses the whole track).");
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.checkbox(&mut state.normalize_on_export, "Normalize to -1 dB");
                ui.checkbox(&mut state.fade_on_export, "10 ms fades");
                if ui.button("Export selection as WAV…").clicked() {
                    if let Some(a) = &state.audio {
                        let range = state.selection.unwrap_or((0, frames));
                        let ch = usize::from(a.channels);
                        let normalize = state.normalize_on_export; // gain in worker
                        let fade = if state.fade_on_export {
                            (a.sample_rate as usize) / 100
                        } else {
                            0
                        };
                        if let Some(path) = rfd::FileDialog::new()
                            .add_filter("WAV audio", &["wav"])
                            .set_file_name("retroamp-clip.wav")
                            .save_file()
                        {
                            // Never overwrite the loaded source (aliases
                            // included via canonicalize); the WAV writer
                            // additionally refuses any existing file.
                            let same_as_source = match (
                                std::fs::canonicalize(&path),
                                state.loaded_path.as_ref().and_then(|p| std::fs::canonicalize(p).ok()),
                            ) {
                                (Ok(out), Some(src)) => out == src,
                                _ => Some(&path) == state.loaded_path.as_ref(),
                            };
                            if same_as_source {
                                state.status =
                                    "Export refused: target is the source track.".into();
                            } else if state.exporting.is_none() {
                                // Render + write off the UI thread.
                                let samples = std::sync::Arc::clone(&a.samples);
                                let (channels, sample_rate) = (a.channels, a.sample_rate);
                                let (tx, rx) = channel();
                                state.exporting = Some(rx);
                                state.status = format!("Exporting {}…", path.display());
                                let ctx = ui.ctx().clone();
                                std::thread::spawn(move || {
                                    let gain = if normalize {
                                        let slice =
                                            &samples[range.0 * ch..range.1.min(samples.len() / ch) * ch];
                                        edit::normalize_gain(slice, -1.0)
                                    } else {
                                        1.0
                                    };
                                    let rendered =
                                        edit::render_selection(&samples, ch, range, gain, fade);
                                    let msg = match edit::write_wav_pcm16(
                                        &path, &rendered, channels, sample_rate,
                                    ) {
                                        Ok(()) => format!("Exported {}", path.display()),
                                        Err(e) => format!("Export failed: {e}"),
                                    };
                                    let _ = tx.send(msg);
                                    ctx.request_repaint();
                                });
                            }
                        }
                    }
                }
            });
            ui.label(&state.status);
        });
    state.show = open;
}

#[cfg(test)]
mod tests {
    use super::{eof_action, EofAction};

    #[test]
    fn eof_first_frame_already_drained_restarts_loop() {
        // Decoder EOF + player empty on first observing frame: restart
        // same frame, never wait for a suppression frame that update()
        // would consume as stop.
        assert_eq!(eof_action(true, true), EofAction::RestartNow);
    }

    #[test]
    fn eof_pending_drain_suppresses_until_drained() {
        assert_eq!(eof_action(true, false), EofAction::SuppressWait);
        assert_eq!(eof_action(false, false), EofAction::SuppressWait);
    }

    #[test]
    fn eof_one_shot_already_drained_ends_now() {
        assert_eq!(eof_action(false, true), EofAction::EndNow);
    }
}
