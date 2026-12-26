//! Main Winamp Application with window snapping, keyboard shortcuts,
//! audio playback coordination, and skin switching.

use crate::audio::{AudioEngine, PlaybackState};
use crate::config::AppConfig;
use crate::skin::{Skin, MAIN_WIDTH, MAIN_HEIGHT, EQ_WIDTH, EQ_HEIGHT, PL_DEFAULT_WIDTH};
use crate::ui::classic_vector::{render_vector_eq, render_vector_main, render_vector_playlist};
use crate::ui::cyberpunk::{render_cyberpunk_eq, render_cyberpunk_main, render_cyberpunk_playlist};
use crate::ui::edit_window::{render_edit_window, EditWindowState};
use crate::ui::eq_window::{render_eq_window, EqAction, EqWindowState};
use crate::ui::main_window::{render_main_window, MainAction, MainWindowState, VisMode};
use crate::ui::modern_hifi::{render_hifi_eq, render_hifi_main, render_hifi_playlist};
use crate::ui::playlist_window::{render_playlist_window, PlaylistAction, PlaylistEntry, PlaylistWindowState};
use crate::ui::textures::SkinTextures;
use eframe::App;
use egui::{Color32, Context, Key};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UiTheme {
    /// Vector re-creation of the classic design — crisp at any zoom. Default.
    WinampRedrawn,
    /// The original bitmap skin (best at exactly 1x / 2x zoom).
    ClassicWinamp,
    ModernHifi,
    CyberpunkTerminal,
}

impl UiTheme {
    pub fn as_str(self) -> &'static str {
        match self {
            UiTheme::WinampRedrawn => "redrawn",
            UiTheme::ClassicWinamp => "classic",
            UiTheme::ModernHifi => "hifi",
            UiTheme::CyberpunkTerminal => "cyberpunk",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "redrawn" | "vector" | "winamp" => UiTheme::WinampRedrawn,
            "hifi" | "studio" => UiTheme::ModernHifi,
            "cyberpunk" | "terminal" => UiTheme::CyberpunkTerminal,
            _ => UiTheme::ClassicWinamp,
        }
    }
}

/// The config is written this long after the last change that dirtied it.
const MIN_CONFIG_SAVE_INTERVAL: Duration = Duration::from_millis(800);
/// Failed saves back off up to this interval rather than retrying forever at
/// the normal rate.
const MAX_CONFIG_SAVE_INTERVAL: Duration = Duration::from_secs(60);

fn persistable_skin_path(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

/// Extensions the file dialog offers; folder arguments are filtered to the
/// playable ones.
const AUDIO_EXTENSIONS: [&str; 5] = ["mp3", "flac", "wav", "ogg", "aac"];

fn is_audio_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            AUDIO_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str())
        })
}

/// The next index an EOF auto-advance should try: sequential past the origin
/// without wrapping, or a random one under shuffle. Each entry is tried once
/// per chain, so a playlist full of broken files cannot loop forever.
fn next_advance_candidate(
    item_count: usize,
    origin: Option<usize>,
    attempted: &[usize],
    shuffle: bool,
) -> Option<usize> {
    if item_count == 0 {
        return None;
    }
    if shuffle {
        let mut candidates: Vec<usize> = (0..item_count).collect();
        fastrand::shuffle(&mut candidates);
        candidates
            .into_iter()
            .find(|index| !attempted.contains(index))
    } else {
        let start = origin.map_or(0, |index| index.saturating_add(1));
        (start..item_count).find(|index| !attempted.contains(index))
    }
}

/// One EOF auto-advance chain: the row it started from and every index it has
/// tried, so an exhausted chain can restore the selection to its origin.
#[derive(Clone)]
struct AdvanceChain {
    origin: usize,
    attempted: Vec<usize>,
}

/// A track load running on a worker thread. The UI holds a standby engine
/// until the outcome arrives, exactly like the GPUI frontend.
enum LoadOutcome {
    Loaded(AudioEngine),
    Failed(String),
}

pub struct PendingLoad {
    index: usize,
    title: String,
    chain: Option<AdvanceChain>,
    cancel: Arc<AtomicBool>,
    result: std::sync::mpsc::Receiver<LoadOutcome>,
}

pub struct WinampApp {
    pub skin: Skin,
    pub textures: Option<SkinTextures>,
    pub audio: AudioEngine,
    pub main_state: MainWindowState,
    pub eq_state: EqWindowState,
    pub edit_state: EditWindowState,
    pub playlist_state: PlaylistWindowState,
    pub current_track_index: Option<usize>,
    pub playback_error: Option<String>,
    /// Why the last opened or dropped skin was refused, if it was.
    pub skin_error: Option<String>,
    pub snap_distance: f32,
    pub eq_docked: bool,
    pub pl_docked: bool,
    /// UI scale (Winamp-style "double size"): 1.0 = normal, 2.0 = double.
    /// Also settable at launch with the WINAMP_SCALE env var (e.g. =2).
    pub ui_scale: f32,
    pub show_skin_picker: bool,
    pub show_about: bool,
    pub active_theme: UiTheme,
    /// Bitmap skin source: "nord_frost" or an absolute imported .wsz path.
    /// None means the embedded default skin; alternative renderers don't use it.
    pub skin_source: Option<String>,
    /// Last-saved configuration (change detection + persistence).
    pub config_cache: AppConfig,
    pub config_dirty: bool,
    pub last_config_save: Instant,
    /// How long to wait before saving a dirty config. Doubles after each failed
    /// save, so an unwritable config location cannot keep an idle UI awake.
    pub config_save_interval: Duration,
    /// Playlist duration scanner: jobs go out, (path, seconds) come back.
    /// Both stay None until the first track is queued for scanning.
    duration_jobs: Option<std::sync::mpsc::Sender<PathBuf>>,
    duration_results: Option<std::sync::mpsc::Receiver<(PathBuf, u64)>>,
    /// A track load decoding on a worker thread, with the standby engine
    /// standing in on the UI side until its outcome arrives.
    pub pending_load: Option<PendingLoad>,
    /// Monotonic counter; bumping it invalidates any load kicked before.
    pub load_generation: u64,
    /// Repaint handle for worker threads: an idle UI is not drawing frames, so
    /// a result arriving on a channel must wake it or it is never polled.
    ctx: egui::Context,
}

impl Drop for WinampApp {
    fn drop(&mut self) {
        // The worker checks this token between decode steps; the process is
        // on its way out, but release it properly anyway.
        if let Some(pending) = self.pending_load.take() {
            pending.cancel.store(true, Ordering::SeqCst);
        }
    }
}

/// Colors so popup dialogs blend with the active theme's look.
#[derive(Clone, Copy)]
pub struct MenuPalette {
    pub frame_fill: Color32,
    pub frame_stroke: Color32,
    pub section: Color32,
    pub text: Color32,
    pub hover_bg: Color32,
    pub hover_text: Color32,
    pub accent: Color32,
}

impl MenuPalette {
    pub fn for_theme(theme: UiTheme) -> Self {
        match theme {
            // 1998-authentic: classic Windows 95 popup menu over the retro skin.
            UiTheme::WinampRedrawn | UiTheme::ClassicWinamp => Self {
                frame_fill: Color32::from_rgb(192, 192, 192),
                frame_stroke: Color32::BLACK,
                section: Color32::from_rgb(62, 62, 62),
                text: Color32::BLACK,
                hover_bg: Color32::from_rgb(0, 0, 128),
                hover_text: Color32::WHITE,
                accent: Color32::from_rgb(0, 0, 128),
            },
            // OLED glass with cyan highlight.
            UiTheme::ModernHifi => Self {
                frame_fill: Color32::from_rgb(12, 14, 18),
                frame_stroke: Color32::from_rgb(60, 70, 90),
                section: Color32::from_rgb(150, 162, 182),
                text: Color32::from_rgb(225, 230, 240),
                hover_bg: Color32::from_rgb(0, 240, 255),
                hover_text: Color32::from_rgb(0, 10, 16),
                accent: Color32::from_rgb(0, 200, 255),
            },
            // CRT phosphor terminal.
            UiTheme::CyberpunkTerminal => Self {
                frame_fill: Color32::from_rgb(2, 10, 5),
                frame_stroke: Color32::from_rgb(0, 180, 80),
                section: Color32::from_rgb(0, 150, 60),
                text: Color32::from_rgb(0, 255, 100),
                hover_bg: Color32::from_rgb(0, 255, 100),
                hover_text: Color32::from_rgb(0, 12, 5),
                accent: Color32::from_rgb(0, 255, 100),
            },
        }
    }
}

/// One selectable menu row, painted in the theme palette.
fn menu_item(ui: &mut egui::Ui, p: &MenuPalette, label: &str, checked: bool) -> bool {
    menu_item_with_initial_focus(ui, p, label, checked, false)
}

fn menu_item_with_initial_focus(
    ui: &mut egui::Ui,
    p: &MenuPalette,
    label: &str,
    checked: bool,
    request_focus: bool,
) -> bool {
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 16.0), egui::Sense::click());
    if request_focus {
        resp.request_focus();
    }
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, checked, label));
    if resp.gained_focus() {
        resp.scroll_to_me(None);
    }
    let highlighted = resp.hovered() || resp.is_pointer_button_down_on() || resp.has_focus();
    if highlighted {
        ui.painter().rect_filled(rect, 2.0, p.hover_bg);
    }
    let text = if checked { format!("✓  {label}") } else { format!("    {label}") };
    ui.painter().text(
        rect.min + egui::vec2(8.0, rect.height() / 2.0),
        egui::Align2::LEFT_CENTER,
        &text,
        egui::FontId::new(10.5, egui::FontFamily::Proportional),
        if highlighted { p.hover_text } else { p.text },
    );
    resp.clicked()
}

/// A dim section caption (FILE / PLAYBACK / VIEW / ...).
fn menu_section(ui: &mut egui::Ui, p: &MenuPalette, title: &str) {
    ui.add_space(3.0);
    ui.painter().text(
        ui.cursor().min + egui::vec2(8.0, 6.0),
        egui::Align2::LEFT_CENTER,
        title,
        egui::FontId::new(8.5, egui::FontFamily::Proportional),
        p.section,
    );
    ui.add_space(13.0);
}

impl WinampApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let _skin = Skin::load_default();
        let mut audio = AudioEngine::new();
        let mut playlist_state = PlaylistWindowState::default();

        // Load persisted configuration, then let env vars override at launch.
        let cfg = AppConfig::load();

        // Theme: env (RETROAMP_SKIN) wins over saved config.
        let env_override = std::env::var("RETROAMP_SKIN")
            .or_else(|_| std::env::var("WINAMP_SKIN"))
            .ok();
        let mut initial_theme = UiTheme::from_str(&cfg.theme);
        if let Some(skin_name) = env_override.as_deref() {
            initial_theme = match skin_name.to_lowercase().as_str() {
                "hifi" | "studio" | "silver" => UiTheme::ModernHifi,
                "cyberpunk" | "terminal" | "matrix" => UiTheme::CyberpunkTerminal,
                "nord" | "frost" | "catppuccin" => UiTheme::ClassicWinamp, // nord uses the classic renderer
                _ => initial_theme,
            };
        }
        let mut initial_skin = Skin::load_default();
        let mut skin_source = None;
        let env_requested_nord = env_override.as_deref().is_some_and(|name| {
            matches!(name.to_ascii_lowercase().as_str(), "nord" | "frost" | "catppuccin")
        });
        if env_requested_nord {
            match Skin::load_nord_frost() {
                Ok(skin) => {
                    initial_skin = skin;
                    skin_source = Some("nord_frost".to_string());
                }
                Err(error) => log::warn!("Bundled Nord Frost skin failed to load: {error}"),
            }
        } else if env_override.is_none() && initial_theme == UiTheme::ClassicWinamp {
            if let Some(saved) = cfg.skin.clone().filter(|saved| {
                !saved.is_empty()
                    && saved != "default"
                    && saved != "hifi_studio"
                    && saved != "cyberpunk"
            }) {
                // Keep the user's desired source even when it cannot be loaded
                // right now, so a temporary missing file does not erase it on exit.
                skin_source = Some(saved.clone());
                if saved == "nord_frost" {
                    match Skin::load_nord_frost() {
                        Ok(skin) => {
                            initial_skin = skin;
                            skin_source = Some(saved);
                        }
                        Err(error) => {
                            log::warn!("Saved Nord Frost skin failed to load: {error}");
                        }
                    }
                } else {
                    let path = PathBuf::from(&saved);
                    match Skin::load_wsz(&path) {
                        Ok(skin) => {
                            initial_skin = skin;
                            skin_source = Some(persistable_skin_path(&path));
                        }
                        Err(error) => {
                            log::warn!("Saved skin {} failed to load: {error}", path.display());
                        }
                    }
                }
            }
        }

        // Scale: env override, else saved config.
        let ui_scale = std::env::var("RETROAMP_SCALE")
            .or_else(|_| std::env::var("WINAMP_SCALE"))
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok())
            // "NaN"/"inf" parse as f32; clamp passes NaN through, so only a
            // finite override wins over the (already sanitized) config.
            .filter(|s| s.is_finite())
            .map(|s| s.clamp(1.0, 3.0))
            .unwrap_or(cfg.ui_scale);

        // Apply persisted playlist size (13px rows + 58px chrome, classic metric).
        playlist_state.height = 58.0 + cfg.playlist_rows.clamp(2.0, 64.0) * 13.0;
        playlist_state.height_unsnapped = playlist_state.height;

        // Apply persisted playback/UX toggles.
        audio.set_volume(cfg.volume.clamp(0.0, 1.0));
        let vis_mode = if cfg.vis_spectrum { VisMode::Spectrum } else { VisMode::Oscilloscope };
        let mut main_state = MainWindowState::default();
        main_state.shuffle = cfg.shuffle;
        main_state.repeat = cfg.repeat;
        main_state.show_eq = cfg.show_eq;
        main_state.show_playlist = cfg.show_playlist;
        main_state.vis_mode = vis_mode;

        // Config cache reflects *applied* values (env overrides included) so we
        // don't immediately flag the just-loaded config as dirty.
        let config_cache = AppConfig {
            ui_scale,
            theme: initial_theme.as_str().to_string(),
            playlist_rows: cfg.playlist_rows.clamp(2.0, 64.0),
            volume: cfg.volume.clamp(0.0, 1.0),
            shuffle: cfg.shuffle,
            repeat: cfg.repeat,
            show_eq: cfg.show_eq,
            show_playlist: cfg.show_playlist,
            vis_spectrum: cfg.vis_spectrum,
            skin: skin_source.clone(),
        };

        Self {
            skin: initial_skin,
            textures: None,
            audio,
            main_state,
            eq_state: EqWindowState::default(),
            edit_state: EditWindowState::default(),
            playlist_state,
            current_track_index: None,
            playback_error: None,
            skin_error: None,
            snap_distance: 12.0,
            eq_docked: true,
            pl_docked: true,
            ui_scale,
            show_skin_picker: false,
            show_about: false,
            active_theme: initial_theme,
            skin_source,
            config_cache,
            config_dirty: false,
            last_config_save: Instant::now(),
            config_save_interval: MIN_CONFIG_SAVE_INTERVAL,
            duration_jobs: None,
            duration_results: None,
            pending_load: None,
            load_generation: 0,
            ctx: cc.egui_ctx.clone(),
        }
    }

    /// Queue `index` for playback on a worker thread and immediately return:
    /// the UI never blocks on decoding. A standby engine (with the user's
    /// volume, balance and EQ) answers until the outcome lands. `chain`
    /// marks the load as part of an EOF auto-advance chain.
    fn request_play(&mut self, index: usize, chain: Option<AdvanceChain>) -> bool {
        if index >= self.playlist_state.items.len() {
            return false;
        }
        let path = self.playlist_state.items[index].path.clone();
        let title = self.playlist_state.items[index].title.clone();

        // A newer request invalidates everything in flight.
        self.load_generation += 1;
        if let Some(pending) = self.pending_load.take() {
            pending.cancel.store(true, Ordering::SeqCst);
        }

        // Swap the playing engine out to the worker; the standby keeps the
        // controls live. On adoption the loaded engine takes the standby's
        // settings back, so nothing changed meanwhile is lost.
        let mut loading = std::mem::replace(&mut self.audio, AudioEngine::new());
        let mut standby = AudioEngine::new();
        standby.set_volume(loading.volume);
        standby.set_balance(loading.balance);
        standby.update_eq(loading.eq);
        self.audio = standby;

        self.current_track_index = Some(index);
        self.playlist_state.selected_index = Some(index);
        self.playback_error = None;

        let cancel = Arc::new(AtomicBool::new(false));
        let (result_tx, result_rx) = std::sync::mpsc::channel::<LoadOutcome>();
        let worker_cancel = cancel.clone();
        let worker_ctx = self.ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("retroamp-track-load".into())
            .spawn(move || {
                let outcome = match loading.play_file_with_cancellation(&path, &worker_cancel) {
                    Ok(()) => LoadOutcome::Loaded(loading),
                    Err(error) => LoadOutcome::Failed(error),
                };
                let _ = result_tx.send(outcome);
                // The UI may be idle; without this the outcome sits in the
                // channel until some unrelated input produces a frame.
                worker_ctx.request_repaint();
            })
            .is_ok();
        if spawned {
            self.pending_load = Some(PendingLoad {
                index,
                title,
                chain,
                cancel,
                result: result_rx,
            });
        } else {
            self.playback_error = Some(format!(
                "Unable to play ‘{title}’: the load could not be started. Choose another track."
            ));
        }
        spawned
    }

    /// Cancel any load in flight and stop the standby engine.
    fn stop_playback(&mut self) {
        self.load_generation += 1;
        if let Some(pending) = self.pending_load.take() {
            pending.cancel.store(true, Ordering::SeqCst);
        }
        self.audio.stop();
    }

    /// Adopt a finished load, or report the failure and keep an EOF chain
    /// walking. Called with the pending load taken.
    fn finish_load(&mut self, pending: PendingLoad, outcome: LoadOutcome) {
        match outcome {
            LoadOutcome::Loaded(mut loaded) => {
                loaded.set_volume(self.audio.volume);
                loaded.set_balance(self.audio.balance);
                loaded.update_eq(self.audio.eq);
                self.audio = loaded;
                self.playback_error = None;
                if let Some(track) = self.audio.current_track.as_ref()
                    && let Some(entry) = self.playlist_state.items.get_mut(pending.index)
                {
                    entry.duration_secs = track.duration.as_secs();
                }
            }
            LoadOutcome::Failed(error) => {
                log::error!(
                    "Error playing audio file {:?}: {error}",
                    self.playlist_state.items.get(pending.index).map(|e| &e.path)
                );
                self.playback_error = Some(format!(
                    "Unable to play ‘{}’: {error}. Choose another track or open a different file.",
                    pending.title
                ));
                if let Some(chain) = pending.chain {
                    let shuffle = self.main_state.shuffle;
                    match next_advance_candidate(
                        self.playlist_state.items.len(),
                        Some(chain.origin),
                        &chain.attempted,
                        shuffle,
                    ) {
                        Some(next) => {
                            let mut attempted = chain.attempted;
                            attempted.push(next);
                            self.request_play(
                                next,
                                Some(AdvanceChain {
                                    origin: chain.origin,
                                    attempted,
                                }),
                            );
                        }
                        None => {
                            // Out of entries: return the selection to where the
                            // chain began so Play retries it, not a broken row.
                            self.audio.stop();
                            self.current_track_index = Some(chain.origin);
                            self.playlist_state.selected_index = Some(chain.origin);
                        }
                    }
                }
            }
        }
    }

    /// Drain the load outcome, if it has arrived.
    fn poll_pending_load(&mut self) {
        let outcome = match self.pending_load.as_ref() {
            Some(pending) => match pending.result.try_recv() {
                Ok(outcome) => Some(outcome),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                // The worker died before reporting: treat it as a failed load
                // instead of leaving `pending_load` stuck forever.
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Some(LoadOutcome::Failed("the load worker stopped unexpectedly".into()))
                }
            },
            None => None,
        };
        if let Some(outcome) = outcome
            && let Some(pending) = self.pending_load.take()
        {
            self.finish_load(pending, outcome);
        }
    }

    /// Start the one-shot duration scanner thread if it is not running. It
    /// probes one queued path at a time and reports back; when the UI drops
    /// its end of the channels the thread finishes after the current probe.
    fn ensure_duration_scanner(&mut self) {
        if self.duration_jobs.is_some() {
            return;
        }
        let (jobs, job_receiver) = std::sync::mpsc::channel::<PathBuf>();
        let (results, result_receiver) = std::sync::mpsc::channel::<(PathBuf, u64)>();
        let worker_ctx = self.ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("retroamp-duration-scan".into())
            .spawn(move || {
                while let Ok(path) = job_receiver.recv() {
                    if let Some(duration) = crate::audio::probe_duration(&path) {
                        let _ = results.send((path, duration.as_secs()));
                        // Wake an idle UI so the new duration is painted.
                        worker_ctx.request_repaint();
                    }
                }
            })
            .is_ok();
        if spawned {
            self.duration_jobs = Some(jobs);
            self.duration_results = Some(result_receiver);
        }
    }

    /// Apply whatever durations came back. Entries are matched by path, so a
    /// playlist edit between scan start and finish cannot misplace a duration.
    /// Returns true when something changed (the UI may need one more frame).
    fn drain_duration_results(&mut self) -> bool {
        let mut updated = false;
        if let Some(receiver) = &self.duration_results {
            while let Ok((path, seconds)) = receiver.try_recv() {
                for entry in &mut self.playlist_state.items {
                    if entry.path == path && entry.duration_secs == 0 {
                        entry.duration_secs = seconds;
                        updated = true;
                    }
                }
            }
        }
        updated
    }

    /// Snapshot of every user-adjustable setting that gets persisted.
    fn config_snapshot(&self) -> AppConfig {
        AppConfig {
            ui_scale: self.ui_scale,
            theme: self.active_theme.as_str().to_string(),
            playlist_rows: ((self.playlist_state.height - 58.0) / 13.0).clamp(2.0, 64.0),
            volume: self.audio.volume,
            shuffle: self.main_state.shuffle,
            repeat: self.main_state.repeat,
            show_eq: self.main_state.show_eq,
            show_playlist: self.main_state.show_playlist,
            vis_spectrum: self.main_state.vis_mode == VisMode::Spectrum,
            skin: self.skin_source.clone(),
        }
    }

    /// Start playing `index`. Returns false only when the index is out of
    /// range or the load could not be kicked; the load itself completes in
    /// the background and its outcome is applied on a later frame.
    pub fn play_track_index(&mut self, index: usize) -> bool {
        self.request_play(index, None)
    }

    pub fn play_next(&mut self) {
        if self.playlist_state.items.is_empty() {
            return;
        }

        let next_idx = if self.main_state.shuffle {
            fastrand::usize(..self.playlist_state.items.len())
        } else if let Some(curr) = self.current_track_index {
            (curr + 1) % self.playlist_state.items.len()
        } else {
            0
        };

        self.play_track_index(next_idx);
    }

    /// Auto-advance at end of track (EOF). Unlike manual Next — which wraps
    /// around like Winamp — this stops at the end of the playlist unless
    /// repeat or shuffle is on. Broken entries are skipped once per chain:
    /// each failed background load advances the chain until something plays
    /// or the queue is exhausted, at which point the selection returns to the
    /// row the chain started from.
    pub fn play_next_auto(&mut self) {
        let origin = self.current_track_index;
        let shuffle = self.main_state.shuffle;
        match next_advance_candidate(self.playlist_state.items.len(), origin, &[], shuffle) {
            Some(next) => {
                self.request_play(
                    next,
                    Some(AdvanceChain {
                        origin: origin.unwrap_or(next),
                        attempted: vec![next],
                    }),
                );
            }
            None => self.stop_playback(),
        }
    }

    pub fn play_prev(&mut self) {
        if self.playlist_state.items.is_empty() {
            return;
        }

        let prev_idx = if let Some(curr) = self.current_track_index {
            if curr > 0 { curr - 1 } else { self.playlist_state.items.len() - 1 }
        } else {
            0
        };

        self.play_track_index(prev_idx);
    }

    pub fn open_file_dialog(&mut self) {
        if let Some(paths) = rfd::FileDialog::new()
            .add_filter("Audio & Skins", &["mp3", "flac", "wav", "ogg", "aac", "wsz", "zip"])
            .pick_files()
        {
            for path in paths {
                self.handle_opened_file(path);
            }
        }
    }

    pub fn handle_opened_file(&mut self, path: PathBuf) {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        if ext == "wsz" || ext == "zip" {
            // Load custom Winamp skin
            match Skin::load_wsz(&path) {
                Ok(new_skin) => {
                    self.skin = new_skin;
                    self.active_theme = UiTheme::ClassicWinamp;
                    self.skin_error = None;
                    if let Some(ref mut textures) = self.textures {
                        textures.update(&self.skin);
                    }
                    // Store a stable absolute path so the custom skin survives restarts.
                    self.skin_source = Some(persistable_skin_path(&path));
                    log::info!("Loaded skin: {}", self.skin.name);
                }
                Err(e) => {
                    log::error!("Failed to load skin {}: {e}", path.display());
                    let name = path
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.display().to_string());
                    self.skin_error = Some(format!(
                        "‘{name}’ was not loaded: {e}. Choose another .wsz file."
                    ));
                }
            }
        } else {
            // Add track to playlist
            let new_idx = self.add_track(path);

            // If stopped, start playing this track
            if self.audio.state == PlaybackState::Stopped {
                self.play_track_index(new_idx);
            }
        }
    }

    /// A notice pinned above the bottom edge of the host window. Returns true
    /// once the reader dismisses it.
    fn show_notice(
        ctx: &Context,
        id: &'static str,
        heading: &str,
        message: &str,
        palette: &MenuPalette,
    ) -> bool {
        let mut dismiss = false;
        egui::Area::new(egui::Id::new(id))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -8.0))
            .show(ctx, |ui| {
                egui::Frame::window(&ctx.style())
                    .fill(palette.frame_fill)
                    .stroke(egui::Stroke::new(1.0_f32, palette.frame_stroke))
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        // The default host is 295pt wide. A notice wider than
                        // its host is centred on it and clipped on both sides,
                        // so stay inside it whatever the zoom or layout.
                        ui.set_max_width((ctx.screen_rect().width() - 32.0).clamp(120.0, 360.0));
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new(heading).strong().color(palette.accent),
                            );
                            if ui.small_button("Dismiss").clicked() {
                                dismiss = true;
                            }
                        });
                        ui.label(egui::RichText::new(message).color(palette.text));
                    });
            });
        dismiss
    }

    /// Add a track to the playlist without touching playback, and queue its
    /// duration for a background probe so rows never sit at 00:00.
    fn add_track(&mut self, path: PathBuf) -> usize {
        let title = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "Track".to_string());

        let index = self.playlist_state.items.len();
        self.playlist_state.items.push(PlaylistEntry {
            title,
            path: path.clone(),
            duration_secs: 0,
        });
        self.ensure_duration_scanner();
        if let Some(jobs) = &self.duration_jobs {
            let _ = jobs.send(path);
        }
        index
    }

    /// Add files passed on the command line or dropped as a folder: audio
    /// tracks join the playlist, `.wsz`/zip archives load as skins. Like
    /// Winamp, the first requested track starts — later ones only queue.
    pub fn open_paths(&mut self, paths: &[PathBuf]) {
        let mut first_track = None;
        for path in paths {
            let extension = path
                .extension()
                .and_then(|extension| extension.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if path.is_dir() {
                let mut tracks = match std::fs::read_dir(path) {
                    Ok(entries) => entries
                        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                        .filter(|entry| is_audio_path(entry))
                        .collect::<Vec<PathBuf>>(),
                    Err(error) => {
                        log::warn!("Cannot read folder {}: {error}", path.display());
                        continue;
                    }
                };
                tracks.sort();
                for track in tracks {
                    let index = self.add_track(track);
                    first_track.get_or_insert(index);
                }
            } else if matches!(extension.as_str(), "wsz" | "zip") {
                self.handle_opened_file(path.clone());
            } else if is_audio_path(path) {
                let index = self.add_track(path.clone());
                first_track.get_or_insert(index);
            } else {
                log::warn!("Ignoring {}: not an audio file or a skin", path.display());
            }
        }

        if let Some(index) = first_track {
            self.play_track_index(index);
        }
    }

    /// Snap windows together and track bidirectional magnetic docking status
    fn apply_window_docking(&mut self) {
        let main_top = self.main_state.position.y;
        let main_bottom = self.main_state.position.y + MAIN_HEIGHT;
        let main_left = self.main_state.position.x;
        let main_right = self.main_state.position.x + MAIN_WIDTH;

        // 1. Equalizer Window Docking
        if self.main_state.show_eq {
            // Snapping to Bottom of Main
            let near_main_bottom = (self.eq_state.position.y - main_bottom).abs() < self.snap_distance;
            let near_main_top = (self.eq_state.position.y + EQ_HEIGHT - main_top).abs() < self.snap_distance;
            let near_main_left = (self.eq_state.position.x - main_left).abs() < self.snap_distance;
            let near_main_right = (self.eq_state.position.x - main_right).abs() < self.snap_distance;

            if near_main_bottom && near_main_left {
                self.eq_state.position.x = main_left;
                self.eq_state.position.y = main_bottom;
                self.eq_docked = true;
            } else if near_main_top && near_main_left {
                self.eq_state.position.x = main_left;
                self.eq_state.position.y = main_top - EQ_HEIGHT;
                self.eq_docked = true;
            } else if near_main_right && (self.eq_state.position.y - main_top).abs() < self.snap_distance {
                self.eq_state.position.x = main_right;
                self.eq_state.position.y = main_top;
                self.eq_docked = true;
            } else if self.eq_docked {
                // Keep sticky alignment unless user dragged significantly away
                let dist_x = (self.eq_state.position.x - main_left).abs();
                let dist_y = (self.eq_state.position.y - main_bottom).abs();
                if dist_x < self.snap_distance * 1.5 && dist_y < self.snap_distance * 1.5 {
                    self.eq_state.position.x = main_left;
                    self.eq_state.position.y = main_bottom;
                } else {
                    self.eq_docked = false;
                }
            } else {
                self.eq_docked = false;
            }
        } else {
            self.eq_docked = false;
        }

        // 2. Playlist Window Docking
        if self.main_state.show_playlist {
            // Target can be either bottom of EQ (if EQ is docked below Main) or bottom of Main
            let eq_bottom = self.eq_state.position.y + EQ_HEIGHT;
            let eq_left = self.eq_state.position.x;

            let target_top = if self.main_state.show_eq && self.eq_docked {
                eq_bottom
            } else {
                main_bottom
            };
            let target_left = if self.main_state.show_eq && self.eq_docked {
                eq_left
            } else {
                main_left
            };

            let near_target_top = (self.playlist_state.position.y - target_top).abs() < self.snap_distance;
            let near_target_left = (self.playlist_state.position.x - target_left).abs() < self.snap_distance;

            // Also check docking directly below Main if EQ is undocked/elsewhere
            let near_main_bottom = (self.playlist_state.position.y - main_bottom).abs() < self.snap_distance;
            let near_main_left = (self.playlist_state.position.x - main_left).abs() < self.snap_distance;

            // Also check docking to the right of Main
            let near_main_right = (self.playlist_state.position.x - main_right).abs() < self.snap_distance;
            let near_main_top_align = (self.playlist_state.position.y - main_top).abs() < self.snap_distance;

            if near_target_top && near_target_left {
                self.playlist_state.position.x = target_left;
                self.playlist_state.position.y = target_top;
                self.pl_docked = true;
            } else if near_main_bottom && near_main_left {
                self.playlist_state.position.x = main_left;
                self.playlist_state.position.y = main_bottom;
                self.pl_docked = true;
            } else if near_main_right && near_main_top_align {
                self.playlist_state.position.x = main_right;
                self.playlist_state.position.y = main_top;
                self.pl_docked = true;
            } else if self.pl_docked {
                let dist_x = (self.playlist_state.position.x - target_left).abs();
                let dist_y = (self.playlist_state.position.y - target_top).abs();
                if dist_x < self.snap_distance * 1.5 && dist_y < self.snap_distance * 1.5 {
                    self.playlist_state.position.x = target_left;
                    self.playlist_state.position.y = target_top;
                } else {
                    self.pl_docked = false;
                }
            } else {
                self.pl_docked = false;
            }
        } else {
            self.pl_docked = false;
        }
    }

    /// Handle Winamp keyboard shortcuts
    fn handle_keyboard_shortcuts(&mut self, ctx: &Context) {
        let mut do_prev = false;
        let mut do_play = false;
        let mut do_pause = false;
        let mut do_stop = false;
        let mut do_next = false;
        let mut do_open = false;
        let mut vol_delta = 0.0f32;
        let mut zoom_action: Option<f32> = None;

        ctx.input(|i| {
            if i.key_pressed(Key::F10) {
                self.main_state.menu_open = !self.main_state.menu_open;
                self.main_state.menu_frames = 0;
            }
            if self.main_state.menu_open || (self.main_state.show_eq && self.eq_state.show_presets) || self.show_skin_picker || self.show_about {
                return;
            }
            if i.key_pressed(Key::Z) { do_prev = true; }
            if i.key_pressed(Key::X) { do_play = true; }
            if i.key_pressed(Key::C) { do_pause = true; }
            if i.key_pressed(Key::V) { do_stop = true; }
            if i.key_pressed(Key::B) { do_next = true; }
            if i.key_pressed(Key::L) { do_open = true; }
            if i.key_pressed(Key::S) && !i.modifiers.ctrl { self.show_skin_picker = !self.show_skin_picker; }
            if i.key_pressed(Key::ArrowUp) { vol_delta += 0.05; }
            if i.key_pressed(Key::ArrowDown) { vol_delta -= 0.05; }

            // Winamp-style scaling: Ctrl+D = double size toggle,
            // Ctrl+= / Ctrl+- = fine steps, Ctrl+0 = reset.
            if i.modifiers.ctrl && !i.modifiers.shift {
                if i.key_pressed(Key::D) {
                    zoom_action = Some(if self.ui_scale >= 1.99 { 1.0 } else { 2.0 });
                } else if i.key_pressed(Key::Plus) || i.key_pressed(Key::Equals) {
                    zoom_action = Some((self.ui_scale + 0.25).min(3.0));
                } else if i.key_pressed(Key::Minus) {
                    zoom_action = Some((self.ui_scale - 0.25).max(1.0));
                } else if i.key_pressed(Key::Num0) {
                    zoom_action = Some(1.0);
                }
            }
        });

        if let Some(new_scale) = zoom_action {
            self.ui_scale = new_scale;
        }
        if do_prev { self.play_prev(); }
        if do_play && self.pending_load.is_none() {
            // No row selected: mirror Winamp and start the first one.
            if let Some(idx) = self.current_track_index {
                self.play_track_index(idx);
            } else if !self.playlist_state.items.is_empty() {
                self.play_track_index(0);
            }
        }
        if do_pause {
            if self.audio.state == PlaybackState::Playing {
                self.audio.pause();
            } else if self.audio.state == PlaybackState::Paused {
                self.audio.resume();
            }
        }
        if do_stop { self.stop_playback(); }
        if do_next { self.play_next(); }
        if do_open { self.open_file_dialog(); }
        if vol_delta != 0.0 {
            let new_vol = (self.audio.volume + vol_delta).clamp(0.0, 1.0);
            self.audio.set_volume(new_vol);
        }
    }
}

impl App for WinampApp {
    /// Transparent clear color: pixels not covered by the skinned windows are
    /// see-through to the desktop (requires `with_transparent(true)`).
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        Color32::TRANSPARENT.to_normalized_gamma_f32()
    }

    /// Save the final configuration on graceful shutdown.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.config_snapshot().save();
    }

    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        // Apply UI scale (auto-fit below works in points, so it composes
        // with the zoom: the window grows physically as the skin grows).
        ctx.set_zoom_factor(self.ui_scale);

        // Initialize textures on first frame
        if self.textures.is_none() {
            self.textures = Some(SkinTextures::new(ctx, &self.skin));
        }

        // Update audio engine (positions, FFT calculation)
        // Adopt a finished background load before anything else: the outcome
        // may start or stop playback, which changes what update() reports.
        self.poll_pending_load();
        // Editor selection bounds arbitrate before EOF auto-advance, so a
        // selection ending at track EOF loops/pauses instead of advancing.
        let editor_handled_boundary =
            self.edit_state.enforce_selection_bounds(&mut self.audio);
        let track_finished = self.audio.update() && !editor_handled_boundary;
        if track_finished {
            if self.main_state.repeat {
                // Replay the finished row; if it turns out broken, the chain
                // skips onward instead of retrying the same entry forever.
                let origin = self.current_track_index;
                match origin
                    .filter(|&index| index < self.playlist_state.items.len())
                    .map(|index| {
                        self.request_play(
                            index,
                            Some(AdvanceChain {
                                origin: index,
                                attempted: vec![index],
                            }),
                        )
                    }) {
                    Some(true) => {}
                    _ => self.play_next_auto(),
                }
            } else {
                self.play_next_auto();
            }
        }

        // Sync DSP Equalizer settings
        self.audio.update_eq(self.audio.eq);

        // Process seek bar requests
        if let Some(ratio) = self.main_state.seek_target_ratio.take() {
            if let Some(ref track) = self.audio.current_track {
                if track.duration > Duration::ZERO {
                    let target_secs = track.duration.as_secs_f64() * (ratio as f64);
                    self.audio.seek(Duration::from_secs_f64(target_secs));
                }
            }
        }

        // Keyboard shortcuts
        self.handle_keyboard_shortcuts(ctx);

        // Handle dropped files (drag & drop)
        let dropped_paths: Vec<PathBuf> = ctx.input(|i| {
            i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect()
        });
        for path in dropped_paths {
            self.handle_opened_file(path);
        }

        let old_eq_pos = self.eq_state.position;
        let textures = self.textures.take().unwrap();

        let mut main_action = MainAction::None;
        let mut eq_action = EqAction::None;
        let mut pl_action = PlaylistAction::None;
        let active_track_index = self
            .current_track_index
            .filter(|_| self.audio.state != PlaybackState::Stopped);

        // Root container: no fill — the skin panels float directly on the
        // desktop (transparent window), like real Winamp.
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                match self.active_theme {
                    UiTheme::WinampRedrawn => {
                        main_action = render_vector_main(ui, &mut self.main_state, &mut self.audio);
                        if self.main_state.show_eq {
                            eq_action = render_vector_eq(ui, &mut self.eq_state, &mut self.audio);
                        }
                        if self.main_state.show_playlist {
                            pl_action = render_vector_playlist(ui, &mut self.playlist_state, active_track_index, &self.audio);
                        }
                    }
                    UiTheme::ModernHifi => {
                        main_action = render_hifi_main(ui, &mut self.main_state, &mut self.audio);
                        if self.main_state.show_eq {
                            eq_action = render_hifi_eq(ui, &mut self.eq_state, &mut self.audio);
                        }
                        if self.main_state.show_playlist {
                            pl_action = render_hifi_playlist(ui, &mut self.playlist_state, active_track_index, &self.audio);
                        }
                    }
                    UiTheme::CyberpunkTerminal => {
                        main_action = render_cyberpunk_main(ui, &mut self.main_state, &mut self.audio);
                        if self.main_state.show_eq {
                            eq_action = render_cyberpunk_eq(ui, &mut self.eq_state, &mut self.audio);
                        }
                        if self.main_state.show_playlist {
                            pl_action = render_cyberpunk_playlist(ui, &mut self.playlist_state, active_track_index, &self.audio);
                        }
                    }
                    UiTheme::ClassicWinamp => {
                        // 1. Render Main Window
                        main_action = render_main_window(
                            ui,
                            &mut self.main_state,
                            &mut self.audio,
                            &self.skin,
                            &textures,
                        );

                        // 2. Render Equalizer Window (if visible)
                        if self.main_state.show_eq {
                            eq_action = render_eq_window(
                                ui,
                                &mut self.eq_state,
                                &mut self.audio,
                                &self.skin,
                                &textures,
                            );
                        }

                        // 3. Render Playlist Window (if visible)
                        if self.main_state.show_playlist {
                            pl_action = render_playlist_window(
                                ui,
                                &mut self.playlist_state,
                                active_track_index,
                                &self.audio,
                                &self.skin,
                                &textures,
                            );
                        }
                    }
                }
            });

        // Restore textures
        self.textures = Some(textures);

        // Waveform editor (floating window; expands the viewport below).
        // Only touch egui when open: an idle player must sleep, and even an
        // empty foreground Area keeps requesting frames.
        if self.edit_state.show {
            egui::Area::new(egui::Id::new("retroamp-editor-host"))
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    render_edit_window(ui, &mut self.edit_state, &mut self.audio);
                });
        }

        // Sticky window movement: if Equalizer was moved and Playlist is docked to it, carry Playlist along
        let eq_delta = self.eq_state.position - old_eq_pos;
        if eq_delta != egui::Vec2::ZERO && self.pl_docked && self.eq_docked {
            self.playlist_state.position += eq_delta;
        }

        // Apply magnetic snapping / sticky docking
        self.apply_window_docking();

        // --- Borderless (skin-chrome) window management ----------------------
        // 1) Dragging the main skinned titlebar hands the move off to the
        //    window manager (native interactive move — perfectly smooth,
        //    no per-frame position feedback lag). Docked panels travel with
        //    the window because they are glued to the stack.
        if self.main_state.os_drag_started {
            self.main_state.os_drag_started = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }

        // 2) Keep panels inside the window.
        let min_pos = egui::Pos2::new(10.0, 10.0);
        self.main_state.position = self.main_state.position.max(min_pos);
        if self.main_state.show_eq {
            self.eq_state.position = self.eq_state.position.max(min_pos);
        }
        if self.main_state.show_playlist {
            self.playlist_state.position = self.playlist_state.position.max(min_pos);
        }

        // 3) Auto-fit the borderless window to the visible stack so no
        //    empty background shows (like real Winamp's fixed-size windows).
        let mut w = self.main_state.position.x + MAIN_WIDTH;
        let mut h = self.main_state.position.y + MAIN_HEIGHT;
        if self.main_state.show_eq {
            w = w.max(self.eq_state.position.x + EQ_WIDTH);
            h = h.max(self.eq_state.position.y + EQ_HEIGHT);
        }
        if self.main_state.show_playlist {
            w = w.max(self.playlist_state.position.x + PL_DEFAULT_WIDTH);
            h = h.max(self.playlist_state.position.y + self.playlist_state.height);
        }
        if self.edit_state.show {
            w = w.max(760.0);
            h = h.max(730.0);
        }
        let needed = egui::vec2(w + 10.0, h + 10.0);
        let current = ctx.input(|i| i.screen_rect().size());
        if (needed.x - current.x).abs() > 0.5 || (needed.y - current.y).abs() > 0.5 {
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(needed));
        }

        // --- RetroAmp Main Menu (classic Winamp-style) ------------------------
        if self.main_state.menu_open {
            self.main_state.menu_frames = self.main_state.menu_frames.saturating_add(1);
            let mut menu_action: Option<MainAction> = None;
            let mut close_menu = false;
            let mut menu_zoom: Option<f32> = None;
            let mut menu_theme: Option<UiTheme> = None;
            let p = MenuPalette::for_theme(self.active_theme);

            let menu_pos = self.main_state.position + egui::vec2(8.0, 20.0);
            let menu_id = egui::Id::new("retroamp-main-menu");
            // `Modal::default_area` also anchors the popup to the screen centre,
            // and egui lets an anchor override a fixed position. Rebuild it
            // without one so the menu drops down under the titlebar logo while
            // keeping the modal's focus containment and backdrop.
            let menu_area = egui::Area::new(menu_id)
                .kind(egui::UiKind::Modal)
                .sense(egui::Sense::hover())
                .order(egui::Order::Foreground)
                .interactable(true)
                .fixed_pos(menu_pos);
            // The full item list is ~520pt tall — taller than the default
            // 362pt stack. Cap the popup to the space below its anchor and
            // scroll inside, so it can never spill past the viewport.
            let menu_max_h =
                (ctx.input(|i| i.screen_rect().bottom()) - menu_pos.y - 14.0).max(1.0);
            let menu_win = egui::Modal::new(menu_id)
                .area(menu_area)
                .backdrop_color(Color32::TRANSPARENT)
                .frame(
                    egui::Frame::window(&ctx.style())
                        .fill(p.frame_fill)
                        .stroke(egui::Stroke::new(1.0_f32, p.frame_stroke))
                        .inner_margin(egui::Margin::symmetric(4, 4)),
                )
                .show(ctx, |ui| {
                    ui.set_min_width(210.0);
                    ui.set_max_width(210.0);

                    egui::ScrollArea::vertical()
                        .max_height(menu_max_h)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            menu_section(ui, &p, "FILE");
                            if menu_item_with_initial_focus(
                                ui,
                                &p,
                                "Open File(s)…   (L)",
                                false,
                                self.main_state.menu_frames == 1,
                            ) {
                                menu_action = Some(MainAction::Eject);
                                close_menu = true;
                            }
                            if menu_item(ui, &p, "Open Skin / Themes…   (S)", false) { menu_action = Some(MainAction::LoadSkin); close_menu = true; }
                            if menu_item(ui, &p, "Exit", false) { menu_action = Some(MainAction::Close); close_menu = true; }

                            ui.separator();
                            menu_section(ui, &p, "PLAYBACK");
                            if menu_item(ui, &p, "Previous   (Z)", false) { menu_action = Some(MainAction::Prev); close_menu = true; }
                            if menu_item(ui, &p, "Play   (X)", false) { menu_action = Some(MainAction::Play); close_menu = true; }
                            if menu_item(ui, &p, "Pause / Resume   (C)", false) { menu_action = Some(MainAction::Pause); close_menu = true; }
                            if menu_item(ui, &p, "Stop   (V)", false) { menu_action = Some(MainAction::Stop); close_menu = true; }
                            if menu_item(ui, &p, "Next   (B)", false) { menu_action = Some(MainAction::Next); close_menu = true; }
                            if menu_item(ui, &p, "Shuffle", self.main_state.shuffle) {
                                self.main_state.shuffle = !self.main_state.shuffle;
                                close_menu = true;
                            }
                            if menu_item(ui, &p, "Repeat", self.main_state.repeat) {
                                self.main_state.repeat = !self.main_state.repeat;
                                close_menu = true;
                            }

                            ui.separator();
                            menu_section(ui, &p, "VIEW");
                            if menu_item(ui, &p, "Equalizer", self.main_state.show_eq) {
                                self.main_state.show_eq = !self.main_state.show_eq;
                                close_menu = true;
                            }
                            if menu_item(ui, &p, "Playlist Editor", self.main_state.show_playlist) {
                                self.main_state.show_playlist = !self.main_state.show_playlist;
                                close_menu = true;
                            }
                            if menu_item(ui, &p, "Waveform Editor", self.edit_state.show) {
                                self.edit_state.show = !self.edit_state.show;
                                close_menu = true;
                            }
                            for (label, val) in [("Scale 100%", 1.0), ("Scale 150%", 1.5), ("Scale 200%", 2.0), ("Scale 300%", 3.0)] {
                                if menu_item(ui, &p, label, (self.ui_scale - val).abs() < 0.01) {
                                    menu_zoom = Some(val);
                                    close_menu = true;
                                }
                            }

                            ui.separator();
                            menu_section(ui, &p, "THEMES");
                            if menu_item(ui, &p, "Winamp (Redrawn)", self.active_theme == UiTheme::WinampRedrawn) {
                                menu_theme = Some(UiTheme::WinampRedrawn);
                                close_menu = true;
                            }
                            if menu_item(ui, &p, "Winamp (Bitmap 1:1)", self.active_theme == UiTheme::ClassicWinamp) {
                                menu_theme = Some(UiTheme::ClassicWinamp);
                                close_menu = true;
                            }
                            if menu_item(ui, &p, "Hi-Fi Studio", self.active_theme == UiTheme::ModernHifi) {
                                menu_theme = Some(UiTheme::ModernHifi);
                                close_menu = true;
                            }
                            if menu_item(ui, &p, "Cyberpunk Terminal", self.active_theme == UiTheme::CyberpunkTerminal) {
                                menu_theme = Some(UiTheme::CyberpunkTerminal);
                                close_menu = true;
                            }

                            ui.separator();
                            menu_section(ui, &p, "HELP");
                            if menu_item(ui, &p, "About RetroAmp…", false) {
                                self.show_about = true;
                                close_menu = true;
                            }
                        });
                });

            // Close on click outside (after the opening click has settled)
            if menu_win.backdrop_response.clicked() && self.main_state.menu_frames > 2 {
                close_menu = true;
            }
            if ctx.input(|i| i.key_pressed(Key::Escape)) {
                close_menu = true;
            }

            if close_menu {
                self.main_state.menu_open = false;
            }
            if let Some(z) = menu_zoom {
                self.ui_scale = z;
            }
            if let Some(theme) = menu_theme {
                self.active_theme = theme;
                // Only the classic bitmap renderer consumes SkinTextures.
                if matches!(theme, UiTheme::WinampRedrawn | UiTheme::ClassicWinamp) {
                    self.skin = Skin::load_default();
                    if let Some(ref mut textures) = self.textures {
                        textures.update(&self.skin);
                    }
                }
                self.skin_source = None;
            }
            if let Some(a) = menu_action {
                main_action = a;
            }
        }

        // --- About dialog ------------------------------------------------------
        if self.show_about {
            let p = MenuPalette::for_theme(self.active_theme);
            egui::Window::new("About RetroAmp")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .frame(
                    egui::Frame::window(&ctx.style())
                        .fill(p.frame_fill)
                        .stroke(egui::Stroke::new(1.0_f32, p.frame_stroke))
                        .inner_margin(egui::Margin::symmetric(10, 10)),
                )
                .show(ctx, |ui| {
                    ui.set_min_width(280.0);
                    ui.vertical_centered(|ui| {
                        ui.label(egui::RichText::new("⚡ RetroAmp").size(22.0).strong().color(p.accent));
                        ui.label(egui::RichText::new("v0.1.0 — Linux Edition").weak().color(p.section));
                    });
                    ui.separator();
                    ui.label(egui::RichText::new("Modular retro multimedia player in pure Rust.").color(p.text));
                    ui.label(egui::RichText::new("Skin engine, 10-band biquad EQ, FFT visualizer,").color(p.text));
                    ui.label(egui::RichText::new("borderless transparent skinned windows.").color(p.text));
                    ui.separator();
                    ui.label(egui::RichText::new("Built with: egui · symphonia · rodio · rustfft").weak().color(p.section));
                    ui.label(egui::RichText::new("Reverse-engineered with craft-anything; an homage to Winamp.").weak().color(p.section));
                    ui.separator();
                    if menu_item(ui, &p, "Close", false) {
                        self.show_about = false;
                    }
                });
        }

        // --- EQ Presets popup (classic Winamp preset list) ---------------------
        if self.eq_state.show_presets && self.main_state.show_eq {
            self.eq_state.presets_frames = self.eq_state.presets_frames.saturating_add(1);
            let p = MenuPalette::for_theme(self.active_theme);
            let mut close_presets = false;
            let mut applied_preset: Option<[f32; 10]> = None;

            let screen = ctx.input(|i| i.screen_rect());
            let mut presets_pos = self.eq_state.position + egui::vec2(196.0, 32.0);
            presets_pos.x = presets_pos.x.min(screen.right() - 184.0).max(screen.left());
            let presets_max_h = (screen.bottom() - presets_pos.y - 32.0).clamp(1.0, 238.0);
            let presets_win = egui::Window::new("retroamp_eq_presets")
                .id(egui::Id::new("retroamp-eq-presets"))
                .title_bar(false)
                .resizable(false)
                .collapsible(false)
                .fixed_pos(presets_pos)
                .frame(
                    egui::Frame::window(&ctx.style())
                        .fill(p.frame_fill)
                        .stroke(egui::Stroke::new(1.0_f32, p.frame_stroke))
                        .inner_margin(egui::Margin::symmetric(4, 4)),
                )
                .show(ctx, |ui| {
                    ui.set_min_width(170.0);
                    ui.set_max_width(170.0);
                    menu_section(ui, &p, "EQUALIZER PRESETS");
                    egui::ScrollArea::vertical().max_height(presets_max_h).show(ui, |ui| {
                        for (name, bands) in crate::audio::EQ_PRESETS {
                            let active = self.audio.eq.enabled && self.audio.eq.bands[..] == bands[..];
                            if menu_item(ui, &p, name, active) {
                                applied_preset = Some(*bands);
                                close_presets = true;
                            }
                        }
                    });
                });

            // Ignore outside clicks for the first frames after opening —
            // otherwise the very click that opened the popup dismisses it.
            if let Some(r) = &presets_win {
                if r.response.clicked_elsewhere() && self.eq_state.presets_frames > 2 {
                    close_presets = true;
                }
            }
            if ctx.input(|i| i.key_pressed(Key::Escape)) {
                close_presets = true;
            }

            if close_presets {
                self.eq_state.show_presets = false;
                self.eq_state.presets_frames = 0;
            }
            if let Some(bands) = applied_preset {
                self.audio.eq.bands = bands;
            }
        }

        // Process Main actions
        match main_action {
            MainAction::Play => {
                if self.audio.state == PlaybackState::Paused {
                    self.audio.resume();
                } else if let Some(idx) = self.current_track_index {
                    self.play_track_index(idx);
                } else if !self.playlist_state.items.is_empty() {
                    self.play_track_index(0);
                }
            }
            MainAction::Pause => {
                if self.audio.state == PlaybackState::Playing {
                    self.audio.pause();
                } else if self.audio.state == PlaybackState::Paused {
                    self.audio.resume();
                }
            }
            MainAction::Stop => {
                self.stop_playback();
            }
            MainAction::Prev => self.play_prev(),
            MainAction::Next => self.play_next(),
            MainAction::Eject => self.open_file_dialog(),
            MainAction::ToggleEq => {},
            MainAction::TogglePlaylist => {},
            MainAction::LoadSkin => { self.show_skin_picker = true; }
            MainAction::Minimize => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
            MainAction::Close => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            MainAction::None => {}
        }

        // Process EQ actions
        if let EqAction::Close = eq_action {
            self.main_state.show_eq = false;
            self.eq_state.show_presets = false;
        }

        // Process Playlist actions
        match pl_action {
            PlaylistAction::PlayIndex(idx) => {
                self.play_track_index(idx);
            }
            PlaylistAction::AddFiles => self.open_file_dialog(),
            PlaylistAction::RemoveSelected => {
                if let Some(idx) = self.playlist_state.selected_index {
                    if idx < self.playlist_state.items.len() {
                        self.playlist_state.items.remove(idx);

                        // Safely adjust current track index
                        if let Some(curr) = self.current_track_index {
                            if curr == idx {
                                self.stop_playback();
                                self.current_track_index = if self.playlist_state.items.is_empty() {
                                    None
                                } else {
                                    Some(idx.min(self.playlist_state.items.len() - 1))
                                };
                            } else if curr > idx {
                                self.current_track_index = Some(curr - 1);
                            }
                        }

                        if self.playlist_state.items.is_empty() {
                            self.playlist_state.selected_index = None;
                        } else {
                            self.playlist_state.selected_index = Some(idx.min(self.playlist_state.items.len() - 1));
                        }
                    }
                }
            }
            PlaylistAction::Clear => {
                self.playlist_state.items.clear();
                self.playlist_state.selected_index = None;
                self.current_track_index = None;
                self.audio.stop();
            }
            PlaylistAction::Close => {
                self.main_state.show_playlist = false;
            }
            PlaylistAction::None => {}
        }

        // Render Skin Switcher Dialog if open
        if self.show_skin_picker {
            let p = MenuPalette::for_theme(self.active_theme);
            let mut close_picker = false;
            let mut switch_nord_frost = false;
            let mut switch_to_classic = false;

            egui::Window::new("🎨 RetroAmp Theme Picker")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .frame(
                    egui::Frame::window(&ctx.style())
                        .fill(p.frame_fill)
                        .stroke(egui::Stroke::new(1.0_f32, p.frame_stroke))
                        .inner_margin(egui::Margin::symmetric(8, 8)),
                )
                .show(ctx, |ui| {
                    ui.set_min_width(280.0);
                    ui.label(egui::RichText::new("Choose an iconic skin or load custom:").color(p.section));

                    if menu_item(ui, &p, "⭐  Winamp (Redrawn) — crisp at any zoom", self.active_theme == UiTheme::WinampRedrawn) {
                        self.active_theme = UiTheme::WinampRedrawn;
                        switch_to_classic = true;
                        close_picker = true;
                    }
                    if menu_item(ui, &p, "🖥  Winamp (Bitmap 1:1)", self.active_theme == UiTheme::ClassicWinamp && self.skin.name.contains("Winamp")) {
                        self.active_theme = UiTheme::ClassicWinamp;
                        switch_to_classic = true;
                        close_picker = true;
                    }
                    if menu_item(ui, &p, "🟢  Cyberpunk Terminal (Tokyo Phosphor)", self.active_theme == UiTheme::CyberpunkTerminal) {
                        self.active_theme = UiTheme::CyberpunkTerminal;
                        self.skin_source = None;
                        close_picker = true;
                    }
                    if menu_item(ui, &p, "📻  Hi-Fi Studio (Audiophile Aluminum)", self.active_theme == UiTheme::ModernHifi) {
                        self.active_theme = UiTheme::ModernHifi;
                        self.skin_source = None;
                        close_picker = true;
                    }
                    if menu_item(ui, &p, "❄️  Nord Frost (Slate & Ice Pastel)", self.active_theme == UiTheme::ClassicWinamp && self.skin.name == "nord_frost") {
                        switch_nord_frost = true;
                        close_picker = true;
                    }

                    ui.separator();
                    if menu_item(ui, &p, "📂  Load Custom .wsz Skin File...", false) {
                        close_picker = true;
                        self.open_file_dialog();
                    }

                    if menu_item(ui, &p, "Close   (Esc)", false) || ctx.input(|i| i.key_pressed(Key::Escape)) {
                        close_picker = true;
                    }
                });

            if switch_to_classic {
                self.skin = Skin::load_default();
                if let Some(ref mut textures) = self.textures {
                    textures.update(&self.skin);
                }
                self.skin_source = None;
            } else if switch_nord_frost {
                match Skin::load_nord_frost() {
                    Ok(new_skin) => {
                        self.skin = new_skin;
                        self.active_theme = UiTheme::ClassicWinamp;
                        if let Some(ref mut textures) = self.textures {
                            textures.update(&self.skin);
                        }
                        self.skin_source = Some("nord_frost".to_string());
                    }
                    Err(error) => log::error!("Failed to load bundled Nord Frost skin: {error}"),
                }
            }

            if close_picker {
                self.show_skin_picker = false;
            }
        }

        // Show one notice at a time so two never land on the same anchor; a
        // dismissed one reveals the other on the next frame.
        let notice = self
            .playback_error
            .as_deref()
            .map(|message| ("retroamp-playback-error", "Playback stopped", message))
            .or_else(|| {
                self.skin_error
                    .as_deref()
                    .map(|message| ("retroamp-skin-error", "Skin not loaded", message))
            });
        if let Some((id, heading, message)) = notice
            && Self::show_notice(
                ctx,
                id,
                heading,
                message,
                &MenuPalette::for_theme(self.active_theme),
            )
        {
            if id == "retroamp-playback-error" {
                self.playback_error = None;
            } else {
                self.skin_error = None;
            }
        }

        // Persist after the interaction completes, then only wake the UI when
        // playback, a popup's opening debounce, or a pending save needs it.
        let current_cfg = self.config_snapshot();
        if current_cfg != self.config_cache {
            self.config_dirty = true;
        }
        if self.config_dirty && self.last_config_save.elapsed() >= self.config_save_interval {
            if current_cfg.save() {
                self.config_cache = current_cfg;
                self.config_dirty = false;
                self.config_save_interval = MIN_CONFIG_SAVE_INTERVAL;
            } else {
                self.config_save_interval = self
                    .config_save_interval
                    .saturating_mul(2)
                    .min(MAX_CONFIG_SAVE_INTERVAL);
            }
            self.last_config_save = Instant::now();
        }

        let durations_arrived = self.drain_duration_results();
        let mut repaint_after = None::<Duration>;
        if ctx.input(|input| !input.raw.events.is_empty()) {
            // Some custom-rendered controls apply their action after painting.
            // Give the resulting state one prompt frame, then return to idle.
            repaint_after = Some(Duration::from_millis(16));
        }
        if self.audio.is_playing() {
            repaint_after = Some(Duration::from_millis(33));
        }
        if (self.main_state.menu_open && self.main_state.menu_frames <= 2)
            || (self.eq_state.show_presets && self.eq_state.presets_frames <= 2)
        {
            repaint_after = Some(Duration::from_millis(16));
        }
        if durations_arrived {
            // Fresh row durations are user-visible state; one prompt frame.
            repaint_after = Some(Duration::from_millis(16));
        }
        if self.config_dirty {
            let remaining = self
                .config_save_interval
                .saturating_sub(self.last_config_save.elapsed());
            repaint_after = Some(repaint_after.map_or(remaining, |delay| delay.min(remaining)));
        }
        if let Some(delay) = repaint_after {
            ctx.request_repaint_after(delay.max(Duration::from_millis(1)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_advance_candidates_continue_after_the_origin_without_wrapping() {
        let mut attempted = Vec::new();
        let mut current = Some(0);
        while let Some(next) = next_advance_candidate(4, current, &attempted, false) {
            attempted.push(next);
            current = Some(next);
        }

        // Reaching the end of the playlist ends the chain; it never wraps.
        assert_eq!(attempted, vec![1, 2, 3]);
    }

    #[test]
    fn auto_advance_candidates_skip_already_attempted_entries() {
        assert_eq!(next_advance_candidate(4, Some(0), &[1], false), Some(2));
        // Every entry tried: the chain is exhausted.
        assert_eq!(next_advance_candidate(3, Some(0), &[1, 2], false), None);
        // Under shuffle, the one entry left is the only possible outcome.
        assert_eq!(next_advance_candidate(3, Some(0), &[0, 1], true), Some(2));
        assert_eq!(next_advance_candidate(3, Some(0), &[0, 1, 2], true), None);
    }

}
