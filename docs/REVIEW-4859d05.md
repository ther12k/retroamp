# Playback and UI review — main at `4859d05`

**Reviewed commit:** `4859d0590766227c25e2e7d8c2a3203998ba200b`

**Review date:** 2026-12-15

**Scope:** the nine commits in `ee22e28..4859d05`, plus separately identified pre-existing issues discovered during the review. GPUI-only changes were not reviewed. At review time, `main` and `experiment/gpui` matched their respective remote tips.

This report records findings, not fixes. Priorities below reflect a second assessment of impact; the earlier re-review labeled batch opening and Clear as P1, but P2 better reflects their available workarounds and the absence of established data loss.

## Reproduced findings

### P2 — Clearing the playlist does not cancel a pending load

**Location:** [`src/ui/app.rs:1531–1536`](../src/ui/app.rs#L1531-L1536); compare [`stop_playback`](../src/ui/app.rs#L476-L483).

Clear stops the standby audio engine but leaves the background load alive. When the load completes, its result can be adopted after the playlist has been emptied. An EOF-chain failure can also restore selection indices into the empty list.

A delayed valid WAV load was cleared and then allowed to finish using a private silent audio sink: the app entered `Playing` with no playlist entries and no selected track. An earlier failed-load probe also restored an index onto an empty playlist.

**Suggested fix:** cancel and discard the pending load through `stop_playback()` when clearing. Check restored indices against current playlist state, and reset the playlist scroll offset when clearing.

### P2 — Opening several files while stopped starts the last one

**Location:** [`src/ui/app.rs:685–692`](../src/ui/app.rs#L685-L692), [`src/ui/app.rs:728–735`](../src/ui/app.rs#L728-L735), and the [drop loop](../src/ui/app.rs#L1080-L1086).

During a pending load, `self.audio` is a stopped standby engine. Each file in a multi-file dialog selection or drop therefore starts another load, canceling the preceding one. This differs from the command-line `open_paths` behavior, which queues the batch and starts its first track.

An offscreen drop of three valid WAV files played the third track. An earlier probe using invalid files likewise selected the third entry.

**Suggested fix:** enqueue the entire batch and start playback once, or otherwise ensure a pending load counts as active when deciding whether a newly opened file should start.

### P2 — Removing an earlier row assigns a loaded duration to the wrong track

**Location:** [`src/ui/app.rs:495–499`](../src/ui/app.rs#L495-L499), [`src/ui/app.rs:1504–1520`](../src/ui/app.rs#L1504-L1520).

Removing an entry above a loading track adjusts `current_track_index` but not `pending.index`. On successful completion, the duration is written to the row now occupying the old index.

In a delayed-load test, a 17-second track's duration overwrote the following track's existing 33-second duration.

**Suggested fix:** associate pending loads with stable playlist-entry IDs, or otherwise rebase and validate the pending entry on every playlist mutation. Match the specific entry rather than relying only on a mutable index; duplicate paths are possible.

### P2 — Removing an earlier row can break an EOF advance chain

**Location:** [`src/ui/app.rs:510–535`](../src/ui/app.rs#L510-L535), [`src/ui/app.rs:1504–1520`](../src/ui/app.rs#L1504-L1520).

An EOF chain retains its original row index and attempted indices while the playlist can change. Removing a preceding row during a failed load can make the chain skip an untried playable successor and restore the selection to the wrong row.

A delayed test using `[previous, origin, broken, playable]` removed `previous` while `broken` was loading. The chain stopped and selected the broken entry instead of playing `playable`.

**Suggested fix:** track the chain origin and attempts by stable entry identity, and resolve the next candidate against the current playlist after each mutation.

### P2 — A track starts before current volume is applied

**Location:** [`src/audio.rs:309–322`](../src/audio.rs#L309-L322), [`src/ui/app.rs:487–493`](../src/ui/app.rs#L487-L493).

The worker starts the player using the loading engine's settings before the UI adopts it and applies any settings changed on the standby engine. As a result, muting during a delayed load can still produce sound at the earlier volume.

Two private null-sink recordings each captured approximately 6.1 ms of a generated tone after volume was set to zero before decoding completed. A control muted before the load began was silent. The measurements establish the volume case; other controls were not measured.

**Suggested fix:** prepare the source without starting playback, then validate the pending request, apply the latest settings, and start it on adoption.

### P3 — Command-line and folder import reject playable `.m4a` files

**Location:** [`src/ui/app.rs:65–75`](../src/ui/app.rs#L65-L75), [`src/ui/app.rs:808–830`](../src/ui/app.rs#L808-L830).

The import whitelist accepts only `mp3`, `flac`, `wav`, `ogg`, and `aac`. A supported AAC stream in an `.m4a` container is therefore skipped when passed as an argument or found in a folder. The file-dialog filter is another separately maintained extension list.

A generated AAC-LC `.m4a` was rejected by `open_paths`, but successfully primed through the player's source; the opt-in playback and FFT test also passed with a generated `.m4a` on a private sink. This does not establish support for every codec that can occur in an `.m4a` file.

**Suggested fix:** include tested containers and codecs in a shared import/filter policy, and let the decoder report unsupported content rather than equating a file extension with a guarantee of playability.

## Source-review findings

The following have source-level evidence but were not reproduced in the re-review. Several predate the reviewed commit range.

### P2 — Fatal stream errors are treated as normal end of track

**Location:** [`src/audio.rs:824–849`](../src/audio.rs#L824-L849), [`src/ui/app.rs:1038–1061`](../src/ui/app.rs#L1038-L1061). **Pre-existing code.**

Non-EOF packet errors and non-recoverable decoder errors mark the source finished in the same way as normal EOF. A track that primes successfully and then repeatedly encounters such an error may be restarted by Repeat instead of presenting a playback failure. Recoverable `DecodeError` packets are handled separately by skipping them.

**Suggested fix:** propagate a distinct failed-playback outcome to the UI and keep it out of the normal EOF/repeat path. Add a fixture that produces a fatal error after successful priming.

### P2 — Dropped folders are not expanded

**Location:** the [drop handler](../src/ui/app.rs#L1080-L1086), [`handle_opened_file`](../src/ui/app.rs#L696-L735), and [`open_paths`](../src/ui/app.rs#L797-L823). **The drop path is pre-existing.**

The drop handler sends each path to `handle_opened_file`, which treats a directory as a track rather than enumerating it. Directory expansion exists in `open_paths`, whose documentation also describes dropped folders, but the drop handler does not call it.

**Suggested fix:** share folder expansion between drop and command-line paths while preserving the appropriate existing-playback behavior.

### P2 — A cleared and refilled playlist can appear empty

**Location:** [`src/ui/app.rs:1531–1536`](../src/ui/app.rs#L1531-L1536), [`src/ui/classic_vector.rs:529–540`](../src/ui/classic_vector.rs#L529-L540). **Pre-existing code.**

Clear does not reset `scroll_offset`, and the default vector playlist renderer does not clamp it when the list shrinks. After scrolling down, clearing, and adding fewer rows than the old offset, the new entries can be outside the rendered range.

**Suggested fix:** reset the offset on Clear and clamp it whenever the playlist size or visible row count changes.

### P2 — Keyboard Play differs from the button and can restart a paused track

**Location:** [keyboard shortcut](../src/ui/app.rs#L988-L995), [main action](../src/ui/app.rs#L1456-L1466).

Pressing X while paused calls `play_track_index`, restarting the selected track, whereas the Play button resumes it. During a pending load, X is ignored but the button or menu Play action can cancel and restart that load.

**Suggested fix:** route keyboard, button, and menu Play through a shared state-aware action that resumes paused playback and handles pending loads consistently.

### P3 — Container metadata may be omitted

**Location:** [`src/audio.rs:562–603`](../src/audio.rs#L562-L603). **Pre-existing code.**

The metadata reader checks `probed.metadata` for title and artist but does not inspect metadata held by the format reader. The source review identified native FLAC/Vorbis metadata as a potential affected case; when tags are not obtained, the code falls back to the filename and `Unknown Artist`. This was not validated against tagged fixtures, so it should not be read as a claim that every FLAC or Vorbis file is affected.

**Suggested fix:** test representative tagged files and read both applicable metadata sources with defined precedence.

### P3 — Successfully skipped tracks are not reported

**Location:** [`src/ui/app.rs:501–527`](../src/ui/app.rs#L501-L527), [`src/ui/app.rs:439–441`](../src/ui/app.rs#L439-L441).

When an EOF chain skips a broken entry, its error notice is cleared as soon as the next candidate is requested. If a later track plays, the listener gets no notice of the skipped entry. If the chain is exhausted, the final failure is reported. This is a UX/parity observation rather than proof of a required feature; the GPUI frontend reports skipped titles.

**Suggested fix:** if parity is desired, accumulate skipped titles and present them when the chain settles.

## Maintenance and test observations

- [`load_generation`](../src/ui/app.rs#L158-L161) is incremented when starting or stopping loads but never read. The comment claims generation-based invalidation; cancellation and dropping the old receiver are the mechanisms actually used. Remove the field or implement and document a real generation check. The unused counter alone does not prove cancellation is broken.
- The `actions/checkout` pin in [both CI jobs](../.github/workflows/ci.yml#L19) is labeled `v5.0.0`; the SHA matches upstream's `v5.1.0` tag. The pinned SHA is a genuine release commit, so this is a comment mismatch, not an established supply-chain defect.
- The [duration-scan test comment](../tests/ui_geometry.rs#L671-L674) says priming fails before the audio device is touched, but [`load_file` opens the sink before priming](../src/audio.rs#L274-L301). A failure due to no output device can therefore satisfy the test's playback-failure assertion. Keep tests isolated from the desktop audio device and distinguish the intended decode failure from device failure.
- The [second Repeat dot](../src/ui/classic_vector.rs#L362-L363) is always painted dim, but the first dot indicates Repeat state. Its intended visual role is unclear; this is not established as a functional defect.

## Corrections to the first review

- The earlier claim that a panic in sink opening or player creation necessarily bypasses the worker's panic guard was incorrect: those operations are inside `load_file`, which is called under `catch_unwind`. This does not prove that every possible worker panic is handled.
- The unused generation counter is misleading dead code, not itself evidence that superseded requests are adopted.
- The permanently dim second Repeat dot is not evidence that Repeat lacks an indicator.

## Verification and limitations

- `cargo test --locked` passed **42 tests**, with the audio-device test ignored, on local Rust 1.99.1. Clippy completed with warnings.
- GitHub CI was green at `main` `4859d05` and `experiment/gpui` `2edf557` on Rust 1.89.0 when checked. This is not a review of GPUI-only changes.
- The re-review repeated the baseline with isolated configuration, a private D-Bus session, and a private PulseAudio null sink: 42 passed and one was ignored. The opt-in playback and FFT test was then run separately with a generated AAC-LC tone and passed.
- The playback regression probes used an isolated source copy, offscreen egui, delayed file reads, and the private null sink. Four exposed the batch-open, Clear, stale-duration, and EOF-chain defects; a separate mute probe and muted-from-start control established the short audio burst. These temporary tests and recordings were removed; they are not checked-in regression tests.
- No GUI was shown on the live desktop during the re-review. The original baseline run did not document audio isolation, and the suite can open the default sink as described above.
- The source-only findings need targeted regression fixtures or interaction tests. No application fixes are included in this report.
