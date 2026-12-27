# ADR 0002: QuickJS-NG as an optional scripting layer

Date: 2026-12-27
Status: Proposed (no implementation yet)

## Decision

RetroAmp may gain an optional JavaScript scripting layer based on
QuickJS-NG via the `rquickjs` crate, behind a Cargo feature `scripting`
that is off by default. Scripting is a guest layer on top of the egui
player: it never replaces Rust logic, never runs on the audio callback
or UI thread, and is not a second UI framework (ADR 0001's anti-hybrid
rule still applies). Implementation starts only after this ADR is
accepted and a spike proves the sandbox limits below.

## Context

Winamp modern skins had MAKI scripting; classic `.wsz` skins are static
bitmaps. RetroAmp today has no extension point: skin behavior, playlist
rules, editor macros, and visualizer presets are all compiled in.
`rquickjs` is high-level Rust bindings for QuickJS-NG (the maintained
QuickJS fork), ES2020 with modules, small and embeddable, vendoring the
C sources. The build already compiles C (rodio/cpal), so this adds no
new toolchain class, roughly 0.5–1 MB of binary when enabled.

Use cases, ranked:

1. Skin scripting: optional `script.js` beside a `.wsz` for dynamic
   elements and reactions. The differentiator no classic-skin player
   offers.
2. User plugins/macros: automation (timed fade-out, playlist rules),
   editor batch macros (trim + normalize + export).
3. Visualizer presets defined in JS instead of hardcoded modes.

## Design constraints (binding for any implementation)

- Feature-flagged `scripting`, off by default; the default build must
  not link QuickJS-NG or change behavior.
- JS runs on its own thread. Scripts send commands
  (`retroamp.play()`, `seek()`, `setEq([...])`, playlist edits) through
  a channel into the app controller; events (`onTrackChange`,
  `onPlayState`, position ticks) flow back the same way. No script call
  may block the audio path or the UI — the non-blocking discipline of
  the audio locks/seek channel work applies unchanged.
- Sandboxed by default: no filesystem, network, process, or env access.
  A skin shipping JS must never be able to read user files. Any future
  capability grant is explicit, per-script, and user-approved.
- Resource limits are mandatory, not optional: memory cap and an
  interrupt handler (instruction/time budget) so `while (true) {}` or a
  memory bomb cannot hang or OOM the player. A script that exceeds its
  budget is stopped and reported, playback continues.
- The exposed API is a small, versioned `retroamp.*` surface. Scripts
  get plain data (track metadata, state snapshots), never pointers,
  handles, or direct `AudioEngine` access.
- Script errors are contained: a throwing script logs to a visible
  console/status, never crashes the player.

## Alternatives considered

- Rhai: pure Rust, safer build, but a niche language — skin authors
  know JS, not Rhai, and there is no module ecosystem.
- mlua (Lua): proven embedding, smaller, but same author-familiarity
  problem and weaker tooling for skin authors.
- Boa: pure-Rust JS, but slower and less complete than QuickJS-NG;
  revisit only if the C dependency becomes a problem.
- WASM plugins: strongest sandbox, heaviest authoring and runtime cost
  for a skin-scale feature. Overkill now.
- No scripting: keeps the player lean; loses the skin-differentiator
  and macro use cases. This remains the default until the spike passes.

## Consequences

- New C dependency in the `scripting` build; CI must build and test
  both feature configurations so the default build never regresses.
- A new security surface exists the moment skins can ship code; the
  sandbox constraints above are the price of admission, reviewed like
  any untrusted-input boundary.
- API stability becomes a promise to script authors once shipped;
  version the `retroamp.*` surface from day one.

## Spike gate (before any feature work)

A throwaway branch must prove, with tests: feature off = no QuickJS in
the binary; a script can play/pause/seek via the channel API; an
infinite loop is interrupted within budget; memory cap holds; no
fs/network globals exist; a throwing script leaves playback running.
Only then does implementation get scheduled.
