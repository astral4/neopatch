# neopatch

neopatch is a Touhou game mod for end-to-end latency reductions, optimizations, and other fixes.

Touhou 6 through Touhou 20 are supported, including Touhou 9.5, 12.5, 12.8, 14.3, 16.5, and 18.5. neopatch works with both CD/standalone and Steam releases.

The side games made with Twilight Frontier (Touhou 7.5, 10.5, 12.3, 13.5, 14.5, 15.5, and 17.5) are not supported.

## System requirements

neopatch runs on:

- Windows 10 version 1803 or later.
- Wine 10 or later. Version 11 or later is recommended.
- Proton 10 or later. Version 11 or later is recommended.

Direct3D 9Ex is required. If there is a `d3d9.dll` in the game directory, it must support Direct3D 9Ex.

On Windows, the `Windowed` and `Borderless` display modes have the lowest latency with a graphics card that supports Direct3D feature level 10_0 and a driver that supports tearing. Otherwise, neopatch falls back to presenting through Direct3D 9Ex.

## Usage

neopatch ships as a DLL file. The file should be named `dinput8.dll` and placed in the game directory alongside the game executable.

Wine and Proton load their own `dinput8.dll` by default. To load neopatch, set the environment variable `WINEDLLOVERRIDES="dinput8=n,b"`. For Steam games running through Proton, set the launch options to `WINEDLLOVERRIDES="dinput8=n,b" %command%`.

neopatch is configured through a `neopatch.ini` file, which should also be placed in the game directory. Check out [`neopatch.ini.example`](neopatch.ini.example) to see what's possible!

neopatch is not compatible with similar mods like vpatch and OpenInputLagPatch (OILP). Attempting to use them at the same time may cause hard-to-troubleshoot issues.

## Development

neopatch is cross-compiled from Linux to `i686-pc-windows-gnu`. Build hosts need a mingw-w64 i686 toolchain. [Wine](https://www.winehq.org/) is used as the Cargo test runner.

See [`justfile`](justfile) for commands you can run via [`just`](https://github.com/casey/just).

## Acknowledgements

neopatch would not be possible without these projects:

- [OpenInputLagPatch](https://github.com/khang06/OpenInputLagPatch) by Khangaroo
- vpatch by swmpLV/75E
- [Decompilation of 東方紅魔郷](https://github.com/GensokyoClub/th06)

And special thanks to all pre-release testers!

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or https://www.apache.org/licenses/LICENSE-2.0)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or https://opensource.org/licenses/MIT)

at your option.

## Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.