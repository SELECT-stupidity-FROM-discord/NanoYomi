<p align="center"><img src="./.github/readme-images/logo.png" alt="Nano" width="128"></p>

<h1 align="center">Nano</h1>

<p align="center">
  <img src="https://img.shields.io/badge/macOS%20·%20Windows%20·%20Linux-desktop-e85a3c" alt="macOS · Windows · Linux">
  <a href="https://www.gpui.rs"><img src="https://img.shields.io/badge/Rust-GPUI-e85a3c" alt="Rust + GPUI"></a>
  <img src="https://img.shields.io/badge/Mihon-extensions-e85a3c" alt="Mihon extensions">
</p>

<p align="center">
  <a href="https://discord.gg/BhgUAXHKzr"><img src="https://img.shields.io/badge/Discord-join%20the%20server-e85a3c?logo=discord&logoColor=white" alt="Discord"></a>
</p>

Nano is a free and open source manga reader for the desktop. It runs the same extensions as [Mihon](https://github.com/mihonapp/mihon) and Tachiyomi, so the sources you use on your phone work on your computer too. The app is native (Rust and [GPUI](https://www.gpui.rs), the UI framework behind Zed), and runs Koma-compatible WASM extensions directly through Wasmtime. A bundled JVM host starts on demand for legacy JAR extensions.

![Library](./.github/readme-images/library.jpg)

| Browse | Series |
|-------|-------|
| ![Browse](./.github/readme-images/browse.jpg) | ![Series](./.github/readme-images/series.jpg) |
| **Reader** | **History** |
| ![Reader](./.github/readme-images/reader.jpg) | ![History](./.github/readme-images/history.jpg) |
| **Extensions** | **Settings** |
| ![Extensions](./.github/readme-images/extensions.jpg) | ![Settings](./.github/readme-images/settings.jpg) |

## Features

* Supports signed WASM and Mihon desktop repositories. You choose which repositories to add.
* A library with unread counts, the latest chapters and your history.
* Left to right, right to left and vertical reading, with a page scrubber and chapter list.
* Per-series scanlator filters and migration to another source.
* Cloudflare checks passed in a built-in web engine.
* Mihon `.tachibk` backup and restore, [SyncYomi](https://github.com/syncyomi/syncyomi) sync, and MyAnimeList, AniList, Kitsu and MangaUpdates tracking.
* Bounded memory use, and a bundled Java runtime so there is nothing else to install.

## Extension runtimes

Open **Extensions → Repos** and add the HTTPS address of a repository you trust. Nano ships without any repositories. The **WASM** and **JVM** filters identify which runtime each package uses. A WASM-only library can browse, read and download without starting Java or connecting to a Koma server.

Nano pins the repository key on first use. For WASM it verifies the Ed25519 signature over the catalog, rejects older sequences and checks the SHA-256 of each download. **Install from file** accepts standalone WASM components and JARs. Local WASM files are unsigned. Shared components that need a site descriptor must be installed through their repository. WASM extensions can make HTTP requests through Nano. They have no direct socket or filesystem access. Only use trusted JARs, which run with desktop permissions.

When both repositories list the same package, choose **Switch to WASM** or **Switch to JVM**. Nano checks that the replacement covers the existing source IDs and retains the names used by downloads. Updates stay on the selected runtime. Library entries and reading progress keep their original IDs and URLs. Each runtime keeps separate preferences. On a first switch, Nano can copy matching switches and list choices from settings previously viewed in Nano. Free-text settings and sign-ins stay separate.

The JVM stops after 10 minutes of inactivity by default. Change this in Settings. JARs installed before this version may start Java once to discover and cache their sources.

## Download

Builds for macOS, Windows and Linux (x64 and ARM64) come from the Build workflow under the Actions tab. Each one includes the extension host and a small Java runtime, so you don't need to install Java.

| Platform | File |
|-------|-------|
| macOS | `.dmg` (drag Nano to Applications) |
| Windows | `.msi` (installs for your user without admin rights, with a Start menu entry and a desktop shortcut) |
| Linux | `.flatpak` (`flatpak install nano-linux-x64.flatpak`) |

The macOS app isn't signed yet. The first time, right-click it and choose Open, or run `xattr -cr /Applications/Nano.app`.

### Portable

Each platform also has a portable download (`nano-<platform>-portable.zip`, or `.tar.gz` on Linux). Unpack it anywhere, such as a USB drive. Your library, settings, extensions and downloads stay in a `data` folder inside it, so the whole folder can be moved. To update, move your `data` folder into the new copy.

* The `data` folder holds your sync key and tracker sign-ins, so look after the drive.
* A download only runs on the platform it was built for. The `data` folder can be moved between them.
* On macOS, run `xattr -cr` on the unpacked folder before the first launch. macOS keeps the built-in browser's site data on the computer, so you may need to pass site checks again on another Mac.
* On Linux, the portable build uses the system's WebKitGTK 4.1 and GTK 3, and needs a distribution as new as Ubuntu 24.04. The drive must allow running programs.
* On Windows it needs the WebView2 runtime, which Windows 10 and 11 normally include.

## Building

Use current stable Rust and NASM on x86-64. Build the JVM host with JDK 17 or 21 for JAR support. For WASM alone, run `cargo run --release` from `app`.

```sh
# The extension host
cd host && ./gradlew installDist

# The app (finds the host build next to it)
cd ../app && cargo run --release
```

### Extension tests

From `app`, run the following in a POSIX shell. If you set `CARGO_TARGET_DIR`, use its path for the fixture output.

```sh
rustup target add wasm32-wasip2
cargo build --locked --manifest-path testdata/wasm/Cargo.toml --target wasm32-wasip2 --release
export NANO_TEST_WASM="$PWD/testdata/wasm/target/wasm32-wasip2/release/nano_test_source.wasm"
cargo test --locked
```

The fixture exercises search, chapter loading and image download offline. To test a signed store with both standalone and descriptor-based packages, set `NANO_TEST_REPO` and run `cargo test --locked signed_store_install -- --ignored`.

The source API, WIT definitions and Wasmtime bindings are adapted from [Koma Server](https://github.com/koma-reader/koma-server/tree/0fd31a6125dc76127230f320cc6733aa3cd8bd04) under MPL-2.0. The local copies live under `app/source-api` and `app/src/runtime`.

Environment variables:
* `NANO_HOST`: path to the extension host launcher, if it isn't the dev build in `host/`.
* `NANO_DATA`: where Nano keeps its library, extensions and caches.

A build with a `portable.txt` file beside the binary (in `Contents/Resources` for a macOS app) keeps them in a `data` folder instead.

macOS is the most complete platform. On Windows the built-in web engine (WebView2) handles Cloudflare checks and extensions that drive a hidden WebView. On Linux the app builds and plain extensions work, but the hidden-WebView calls are not wired up yet.

## Issues, Feature Requests and Contributing

Questions and quick bug reports are welcome on [Discord](https://discord.gg/BhgUAXHKzr). Anything that needs tracking belongs in a GitHub issue.

<details><summary>Issues</summary>

Check the open issues before filing a new one. One issue per problem, please.

</details>

<details><summary>Bugs</summary>

Include your OS, the extension and series involved, and the steps that reproduce it. Logs from a terminal run (`cargo run`) help a lot.

</details>

<details><summary>Feature Requests</summary>

Describe what you want to do and why. Source requests belong in the extension repo that hosts the source, not here.

</details>

## Disclaimer

Nano isn't affiliated with Mihon, Tachiyomi or any extension repo. It doesn't host any content; extensions fetch it from third-party sites.

## License

NanoYomi is licensed under the [Mozilla Public License 2.0](./LICENSE).
