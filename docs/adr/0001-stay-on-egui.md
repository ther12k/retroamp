# ADR 0001: Stay on egui, freeze the GPUI experiment

Date: 2026-12-12
Status: Accepted

## Decision

RetroAmp's frontend stays on egui/eframe (`main`). The
`experiment/gpui` branch is frozen as a read-only learning archive: no new
commits, no hybrid two-frontend maintenance, and no UI-agnostic abstraction
layer built to swap frontends. Patterns worth keeping from the experiment
(off-UI-thread track loading with a cancel token, visible-rows-only playlist
rendering) are ported into the egui frontend as patterns, not as a second
framework.

## Context

RetroAmp is a Winamp-skin player: `.wsz` bitmap sprite atlases, a 3-piece
main/EQ/playlist layout, bitmap text, a 10-band EQ editor, and an FFT
visualizer. egui already implements all of that (skin loader, 4 themes,
100-300% scaling, persistent config, borderless transparent chrome).
The GPUI branch is a 725-line prototype with the same `AudioEngine` but no
skin loader, no skinned windows, no EQ editor, and no saved preferences.
It also pins `gpui =0.2.2` plus `libc =0.2.189` (xattr 0.2.3 needs
`libc::ENOATTR`, removed in libc 0.2.190), holds mio at 1.2.4, and requires
`--locked`, so one prototype holds the whole dependency tree hostage.

An external architecture review (Gemini Neon, 2026-12-12) scored the
current egui frontend 74/100, the current GPUI frontend 38/100, GPUI at
feature parity 66/100, and egui after refactor ~85/100, and recommended
stopping at egui with no hybrid path. Reaching GPUI parity was estimated
at 3,500-6,000 new lines plus API-churn tax. GPUI's strength (text
shaping for IDE-scale documents) is not used by a 275x116 px bitmap skin.

## Benchmark (Fase B, 2026-12-12, this VM)

Release builds were attempted on a headless VM (Xvfb, no audio device,
shared CPU under heavy parallel load). Honest results and limits:

| Metric | egui (`main` 4859d05) | GPUI (`experiment/gpui` 2edf557) |
| --- | --- | --- |
| Release build | OK | Not finished in 30 min budget (286 crates compiled, still in dependencies; build stopped per timebox) |
| Binary size | 20,297,568 bytes (not stripped) | Not measured (no binary) |
| Idle CPU / RAM | Not measurable here: panics at startup under Xvfb, `libxkbcommon-x11.so could not be loaded` | Not measured |
| Playing CPU | Not measurable here (no audio device, GUI does not start) | Not measured |

Build times in this VM are dominated by shared-CPU contention and are not
comparable; they are not used as evidence. The only runtime numbers on
record are the older local X11 idle medians in the GPUI branch README
(debug builds, different windows/backends, empty queues): egui 0.0% of one
core / 89.9 MiB RSS vs GPUI 1.2% / 138.2 MiB. Those are labeled
debug/not-equivalent and do not by themselves prove toolkit speed; they
are consistent with GPUI carrying a heavier baseline (Vulkan context,
Cargo.lock roughly 2x: 226.1 KB vs 115.5 KB).

A fair release benchmark (same window/view, idle wakeups, playback+FFT
frame times, PSS/Private Dirty, playlist 10k) still needs a real desktop
session; it is not a blocker for this decision because the deciding
factors are feature parity, skin-bitmap fit, and the dependency pin.

## Consequences

- New work lands on the egui frontend only, one measured problem per
  small PR/branch in the fork.
- `experiment/gpui` stays as an archive; revisiting GPUI needs a new ADR
  (e.g. GPUI stable on crates.io without the libc/mio pin, or a product
  pivot to a modern library manager).
- Known egui-side debts are addressed directly: non-blocking locks on the
  audio path, `src/ui/app.rs` size, duplicated skin assets.
- The classic skin artwork's redistribution rights are unverified;
  a license audit / original default skin is required before any public
  binary release. Internal fork work is not distribution.
