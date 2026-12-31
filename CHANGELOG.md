# Changelog

All notable changes to neopatch will be documented in this file.

## [Unreleased]

### Changed

- When a window is too large and at most one of `[window] width` and `[window] height` is set, the window is now scaled down to the largest size in the game's own aspect ratio.
- Touhou 10 through Touhou 20 now keep the display mode and resolution saved in their own configuration. Previously, these were overwritten with `[display] mode` and `resolution`.
- In the `Windowed` and `Borderless` display modes on Windows, the game no longer slows down when the system falls behind on showing frames. Frames that cannot be shown in time are now skipped instead.

### Fixed

- Controllers without a D-pad no longer act as if "up" were held. This affected games that read them through winmm, such as Touhou 9 with fewer than two controllers. This resolves a regression introduced in version 0.13.0.
- Touhou 6 starts again from a folder where its files have garbled names from being installed on a non-Japanese system. Its settings also stay in the same file with and without neopatch. This resolves a regression introduced in version 0.13.0.
- Windows that are slightly too large for the screen no longer open at a much smaller size, such as 683x384 for a 1366x768 window.
- The screenshot key no longer misses presses while not every tick is drawn, such as during replay fast-forward or with `draw_interval` above 1. This affected Touhou 7 and all supported games from Touhou 10 onward.
- Starting Touhou 7 through Touhou 12 while the game is already running no longer erases its configuration.
- With `[window] frame = Frameless`, the window now keeps its size when it is dragged to a monitor with a different display scale on Windows 11 version 24H2 or later.
- If resizing the picture to a window size fails once, that size is now tried again the next time the window has it, such as after being minimized and restored.
- If something maximizes the window while Alt+Enter switches it from `Borderless` to `Windowed`, it no longer switches back to `Borderless` the next time the system resizes it.
- Touhou 13 no longer waits for a click in its startup dialog on every launch when started through [thcrap](https://github.com/thpatch/thcrap).

## [0.13.0] - 2026-12-27

### Added

- Support for the Steam releases of Touhou 9 through Touhou 20.
- Support for Touhou 9 ~ Phantasmagoria of Flower View (`th09.exe v1.50a`).
- Support for Touhou 14.3 ~ Impossible Spell Card (`th143.exe v1.00a`).
- Support for Touhou 16.5 ~ Violet Detector (`th165.exe v1.00a`).
- Support for Touhou 18.5 ~ 100th Black Market (`th185.exe v1.00a`).
- Support for Touhou 19 ~ Unfinished Dream of All Living Ghost (`th19.exe v1.10c`).
- `[framerate] draw_interval` controls how often frames are drawn. This replaces the drawing interval (描画間隔) set in `custom.exe`.
- `[display] mode = Borderless` for all games, consisting of a window covering a monitor with the game scaled inside. The monitor is the one that `[window] x` and `[window] y` would place the window on, which is the main monitor when both are unset.
- `[display] scaling` controls how the picture fills a screen or window of a different size.
- Alt+Enter switches between the `Windowed` and `Borderless` display modes while the game runs under either one. Maximizing the window also switches from `Windowed` to `Borderless`. Alt+Enter has no effect under the `Fullscreen` display mode.
- Windows can be resized to any shape by dragging their border. The picture follows the new area and is placed according to `[display] scaling`.
- `[window] frame = Frameless` window gestures: while holding Alt, drag the picture to move, drag an edge to resize, and double-click to maximize. Maximize in the window menu also works.

### Changed

- The minimum supported versions are now Windows 10 version 1803, Wine 10, and Proton 10.
- All games are now unified under a single `dinput8.dll` and `neopatch.ini`. Releases no longer have one folder per game.
- A program that is not recognized as a supported game no longer gets a session log folder.
- Unknown keys, invalid values and otherwise-malformed lines are now logged as warnings instead of being ignored silently.
- Configuration values can no longer be quoted.
- In configuration files, `;` or `#` now starts a comment only at the start of a line, after a space, or after a tab. For example, `mode = Windowed ; note` works, but `game_fps = 120;note` is an invalid value.
- `replay_skip_fps` now defaults to 480 instead of 240.
- `[display] mode = Fullscreen` now uses exclusive fullscreen at the desktop's resolution and refresh rate, with the game scaled inside according to `[display] scaling`. Previously, the monitor was switched to the game's resolution.
- `[window] frame` now defaults to `Framed` instead of `Frameless`.
- When window position is unset (i.e. `[window] x` and `[window] y` are unset), the window is now centered on the main monitor instead of being placed by the system.
- Window sizes and positions are now in physical pixels.
- When a framed window is moved to a monitor with a different display scale, or its monitor's display scale changes, its picture area keeps its size in physical pixels. Only the title bar and borders change size.
- An invalid position (e.g. one not corresponding to any monitor location) is now ignored.
- When one window dimension is unset (i.e. `[window] width` xor `[window] height` are unset), the unset dimension defaults to preserving a 4:3 aspect ratio. For example, `height = 720` alone yields a 960x720 window. Previously, the unset dimension defaulted to the game's resolution on its axis.
- When a window is too large, it is scaled down to fit in the available space while preserving aspect ratio.
- Touhou 18 through Touhou 20 no longer put their window in the always-on-top layer while it has focus and take it out when it loses focus. The behavior now follows `[window] always_on_top`.
- Touhou 6 and Touhou 7 now continue running when their window loses focus, like the other games. Previously, they froze until the window had focus again.
- For Touhou 6 through Touhou 10, pressing Alt or F10 on its own no longer freezes the game in the window menu until Esc is pressed. Alt+Space no longer opens the window menu.
- `Windowed` and `Borderless` display modes now present with Direct3D 9Ex's flip model (`D3DSWAPEFFECT_FLIPEX`), falling back to the previous blit model (`D3DSWAPEFFECT_DISCARD`).
- Lower input latency: neopatch now waits for the next tick right after the game finishes a frame, instead of just before showing it. The game reads input after the wait and the frame is shown as soon as it is drawn. This means the input in a frame is no longer an entire frame old when the frame reaches the screen.
- After a stall, the game now continues at its normal pace instead of running the missed ticks back-to-back to catch up. However, if not every tick is drawn (i.e. the game runs faster than the display can show or `draw_interval` is above 1), up to one drawn frame's worth of ticks is still caught up to prevent the game from slowing down.
- neopatch now wakes 1 ms before each tick and spins until the tick is due (previously 0.2 ms). This keeps ticks on time with the high-resolution timers on Windows 11.
- Whenever the game runs faster than the display can show, only about one frame per display refresh is drawn and presented. The game still runs every tick.
- If supported by the system, under the `Windowed` and `Borderless` display modes, frames are now shown through DXGI with tearing allowed.
- With DXGI, picture scaling uses a custom shader for consistent results across graphics drivers.
- Touhou 11 through Touhou 20 now always render to a 32-bit back buffer, ignoring the 16-bit color option in `custom.exe`.
- Session logs are now kept per game. Folders are named `YYYYMMDD_HHMMSS_p<pid>_<game>`, with the date and time in UTC. Each game keeps its last 10 sessions, including the current one. Logs go to `neopatch_logs` in the game folder, falling back to `neopatch_logs` in `%LOCALAPPDATA%` and then in `%TEMP%`.
- Crash minidumps are now written when Windows reports heap corruption.
- Crash minidumps are no longer written for exceptions handled by the game itself, only for crashes and faults inside neopatch.
- A crash minidump's file name now includes its session folder's name.
- If writing one of neopatch's patches fails, every patch already written is now undone and the game runs without neopatch. Previously, the game was terminated.
- Pressing Ctrl+C again now terminates the game if it has not closed within 3 seconds of the first Ctrl+C.

### Fixed

- Games now handle display scaling themselves, so the game window is no longer enlarged and blurred on a display scaled above 100%.
- Replay fast-forward and slow motion controls no longer apply in a replay's pause menu.
- D-pad input now also works on controllers read through winmm, such as in Touhou 9 with fewer than two controllers.
- Pressing Ctrl+C after the game has started closing on its own and its window is gone no longer immediately terminates the game.
- Managed-pool textures that a game creates empty now start as transparent. Previously, lines of text could show uncleared fragments of other pictures underneath.
- Under Wine, Touhou 6's loading screen is no longer replaced by a white window while the game starts.
- Touhou 9 now works from a folder with a long path (up to 259 bytes). Previously, it corrupted score and configuration file names from paths of about 137 bytes, and failed to start from 141 bytes.
- Replay fast-forwarding in Touhou 10 now runs at `replay_skip_fps`. Previously the game's own fast-forward stacked on top of neopatch's, causing the replay to run several times faster.
- A bug in Touhou 10 through Touhou 19 where the music stream's fade state was read before initialization.
- A bug in Touhou 16.5's photo result screen where data was written past the end of a memory block.
- In Touhou 17, Touhou 18 and Touhou 20, the music is now resynced with a replay when it returns to normal speed after fast-forwarding or slow motion.

### Removed

- `[display] refresh_rate`. `[display] mode = Fullscreen` uses the desktop's refresh rate.
- `[window] frame = Borderless`. Use `[window] frame = Frameless` instead.
- `[process] priority` and `[process] affinity_mask`. Use an external application instead.
- `[log] log_dir`, `[log] sessions_to_keep` and `[log] level = trace`.
- neopatch's own screenshot writer.

## [0.12.1] - 2026-08-14

### Changed

- When another tool (e.g. [thcrap](https://github.com/thpatch/thcrap) or [thprac](https://github.com/touhouworldcup/thprac)) layers its own hook over one of neopatch's between two device creations, its hook is now left in place instead of silently displacing it.
- Session-log directory names are now based on UTC instead of the local timezone.

### Fixed

- Clicking no longer drops Touhou 6 through 10 out of fullscreen when another tool has taken neopatch's window-creation hook. The window is now shown after creating the graphics device. This resolves a regression introduced in version 0.11.0.
- The `[window]` frame, position, size, `always_on_top`, and title suffix are all applied even when another tool has taken neopatch's window-creation hook.
- Screenshots now support games running in 16-bit color (`R5G6B5`, `X1R5G5B5`, `A1R5G5B5`) instead of failing to save.
- Startup dialogs no longer abort the game at launch if neopatch's import-table lookup misses.
- D3DX9 texture loads onto a non-session device no longer have their memory pool rewritten, which could leave such a device unable to recover from a lost state.

## [0.12.0] - 2026-08-12

### Added

- Support for Touhou 9.5 ~ Shoot the Bullet (`th095.exe v1.02a`).
- Support for Touhou 12.5 ~ Double Spoiler (`th125.exe v1.00a`).

### Changed

- Pressing Ctrl+C while a quit is already in progress now prints a hint to the launching terminal instead of being absorbed silently.
- A patch write that fails read-back verification now terminates the game immediately with a logged error instead of continuing partially patched.
- The number of crash minidumps written per session is no longer capped.
- Screenshot capture performance has been optimized.

### Fixed

- The in-game UI for [thprac](https://github.com/touhouworldcup/thprac) is now displayed for the Direct3D 8 games (Touhou 6, 7, 8, and 9.5) when using neopatch.
- A nonzero frameskip value (描画間隔) set in `custom.exe` no longer causes Touhou 10 onward to run at 2× or 3× speed. The setting is now forced to zero in memory for the session.
- A `log_dir` path that cannot actually be claimed no longer silently disables logging and crash dumps.
- Log-session retention now deletes only directories containing a manifest or event log.
- Configuration files saved as UTF-16 are now decoded correctly instead of having every setting silently fall back to defaults.
- Unquoted configuration values containing an apostrophe are now parsed more robustly.
- Fullscreen refresh rate selection no longer rejects NTSC-skewed values under the `Native` and `Fixed` refresh rate modes.
- DirectInput calls are now properly forwarded per interface.
- Applying D3D9Ex tunables can no longer abort the game from inside a hook.
- A failed `CreateThread` call observed by the game now reports the operating system's error code instead of one overwritten by neopatch's own logging.
- A refused timer resolution request no longer suppresses the games' own timer-resolution calls.
- Crash reports no longer fabricate a zeroed stack readout when the faulting thread's stack is unreadable.

## [0.11.0] - 2026-08-07

### Added

- Support for Touhou 7 ~ Perfect Cherry Blossom (`th07.exe v1.00b`).
- Support for Touhou 8 ~ Imperishable Night (`th08.exe v1.00d`).

### Changed

- The game window is now created directly in its final styled state instead of being restyled after creation.
- `x` and `y` under the `[window]` configuration section are now unset by default, which lets the system and window manager place the game window instead of forcing it to the top-left corner.

### Fixed

- Touhou 10 through Touhou 18 now select the game's intended Japanese font and show dialog text without mojibake on non-Japanese system locales.
- Ctrl+C signals are now handled properly and trigger graceful termination instead of writing crash minidumps.

## [0.10.0] - 2026-07-30

### Added

- Support for Touhou 6 ~ Embodiment of Scarlet Devil (`東方紅魔郷.exe v1.02h`).
- Support for Touhou 12.8 ~ Great Fairy Wars (`th128.exe v1.00a`).

### Changed

- Releases are now packaged as a single ZIP archive with one directory per game instead of a separate archive per game.
- `[window]` geometry and frame settings now apply only to windowed-mode game windows.
- Every patch site is now verified before modifying anything. If a patch site does not match, then nothing is installed and the game runs exactly as it would without neopatch.
- A 16-bit back buffer refused by the adapter is now retried as 32-bit instead of immediately failing.

### Fixed

- Fullscreen refresh rate selection is now validated for support at the chosen resolution.
- D3D9 devices are now created with `D3DCREATE_MULTITHREADED` to prevent graphics-driver crashes at scene transitions, since the games use D3D from worker threads.
- Ctrl key detection for Touhou 18 and Touhou 20 no longer introduces a polling race that can drop keypress events.
- In Touhou 18 and Touhou 20, holding Ctrl no longer fast-forwards replays while the game window is inactive.
- Non-ASCII text in window titles and dialogs now correctly renders without mojibake even when using an incompatible system locale or ANSI code page.
- neopatch no longer risks faulting from unmapped memory when the `dinput8.dll` file is loaded by a non-game executable.
- D3D objects created by other software in the same process (e.g. overlays) are no longer accidentally affected by neopatch.

### Removed

- Removed the hang watchdog.

## [0.9.1] - 2026-06-02

### Fixed

- Games now have improved compatibility with [thcrap](https://github.com/thpatch/thcrap) due to reworking startup dialog auto-dismissal.

## [0.9.0] - 2026-06-02

### Added

- Support for Touhou 17 ~ Wily Beast and Weakest Creature (`th17.exe v1.00b`).
- Support for Touhou 18 ~ Unconnected Marketeers (`th18.exe v1.00a`).
- Support for Touhou 20 ~ Fossilized Wonders (`th20.exe v1.00a`).

### Fixed

- Touhou 10, Touhou 11, Touhou 12, Touhou 13, Touhou 14, Touhou 15, and Touhou 16 no longer deadlock from an I/O loader synchronization fix. This resolves a regression introduced in version 0.7.0.

## [0.8.0] - 2026-05-29

### Added

- Support for Touhou 16 ~ Hidden Star in Four Seasons (`th16.exe v1.00a`).

## [0.7.0] - 2026-05-28

### Added

- Support for Touhou 14 ~ Double Dealing Character (`th14.exe v1.00b`).

### Changed

- D3D9 hooks now defend against downstream IAT hijacks of `Direct3DCreate9` for Touhou 10, 11, and 12. Previously, only Touhou 13 and 15 had this protection.
- D3D9 device tunables (frame latency cap, GPU thread priority) are now reapplied after a successful `Reset` / `ResetEx` invocation. Previously, they were assumed to persist across swap chain reinitialization, which holds for D3D9Ex but isn't guaranteed across translation layers.

### Fixed

- Replay speed control now works for Touhou 12.
- Touhou 10 screenshot capture no longer silently drops a still-pending screenshot if the screenshot key fires twice in quick succession.
- Touhou 10 screenshot capture no longer captures the wrong frame if the D3D9 device is recreated between the trigger and the next `Present` invocation.
- Touhou 10, Touhou 11, Touhou 12, and Touhou 15 no longer race their BGM-init and I/O loader threads at startup. Touhou 13 already had this fix.
- Touhou 11, Touhou 12, and Touhou 13 no longer risk deadlocking at scene transitions when the `AsciiInf` text-renderer destructor blocks main while its worker thread is still preloading `.anm` assets. Touhou 15 already had this fix.

## [0.6.0] - 2026-05-27

### Added

- Support for Touhou 13 ~ Ten Desires (`th13.exe v1.00c`).

### Changed

- Session log writing now accounts for UAC virtualization. neopatch first tries `<install>\neopatch_logs\`, then `%LOCALAPPDATA%\neopatch_logs\`, and finally `%TEMP%\neopatch_logs\`.

### Fixed

- Screenshot functionality is fixed across all games. This resolves a regression introduced in version 0.1.0.

## [0.5.1] - 2026-05-23

### Fixed

- `A8R8G8B8` (with transparency) backbuffer format usage is no longer forcibly converted to `X8R8G8B8` (without transparency). This resolves a regression introduced in version 0.3.0.

## [0.5.0] - 2026-05-23

### Added

- Support for Touhou 12 ~ Undefined Fantastic Object (`th12.exe v1.00b`).

### Fixed

- Z (depth) coordinates of certain sprites and transformation matrices in the vanilla games are now computed correctly.

## [0.4.1] - 2026-05-23

### Changed

- More detailed thread information is logged when the process becomes stuck before the render thread has been identified.

### Fixed

- Launching a game via the [thprac](https://github.com/touhouworldcup/thprac) launcher no longer causes an abort.
- MMCSS "Games" task registration is now applied to the render thread regardless of which thread loaded neopatch. Previously, under loaders that inject via `CreateRemoteThread` (e.g. the thprac launcher), the registration was applied to the short-lived injection thread and lost as soon as that thread exited.

## [0.4.0] - 2026-05-22

### Added

- Support for Touhou 11 ~ Subterranean Animism (`th11.exe v1.00a`).
- Support for D-pad input from controllers. The vanilla games only read the analog stick, so the D-pad on modern gamepads was previously silently dropped.

### Changed

- Log write operations are now unbuffered, so a process abort no longer silently truncates the session log. Every event that completes before the panic/abort should be on disk.

### Fixed

- Recapturing vtable slots no longer aborts the process.
- Reinstalling vtable intercepts no longer aborts the process.

## [0.3.0] - 2026-05-20

### Added

- Support for Touhou 10 ~ Mountain of Faith (`th10.exe v1.00a`).

### Changed

- Color depth is now normalized to 32-bit regardless of what the game requests.

## [0.2.0] - 2026-05-17

### Added

- Patch verification: every patch now compares the bytes at its target address to the expected pattern before writing. In the case of a mismatch, the patch is not applied and the mismatch is logged.

### Changed

- Session log directories are now named `YYYYMMDD_HHMMSS_pPID`. Two concurrent launches in the same second no longer overwrite each other's logs.
- `[log] sessions_to_keep = 0` now falls back to the default of `10` instead of being treated as `1`. To disable logging entirely, use `level = off`.

### Fixed

- When the number of logged sessions reaches the configured limit, neopatch now only deletes directories with the expected naming structure. User files dropped into the log root are preserved.
- Crash diagnostics no longer risk deadlocking when a fault occurs during a log write.

## [0.1.0] - 2026-05-16

### Added

- Initial release!
