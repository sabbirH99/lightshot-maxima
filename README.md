# Lightshot Maxima

Screenshot and screen recording tool for Windows and macOS, with annotation and quick copy.

Created by **Sabbir Hossain** ([@sabbirH99](https://github.com/sabbirH99)).

## Download

**[Download the Windows installer (.exe)](../../releases/latest/download/Lightshot-Maxima_0.2.0_x64-setup.exe)**

**[Download the macOS installer (.dmg)](../../releases/latest/download/Lightshot-Maxima-macOS.dmg)**

All versions are on the [Releases page](../../releases).

The installer is not code-signed, so Windows SmartScreen may warn you:
choose **More info**, then **Run anyway**.

The Mac app is not notarized, so the first time: right-click it, choose **Open**, then **Open** again. macOS 13 or newer. Allow **Screen Recording** (and Microphone, if you record your voice) when asked.

## Features

- Screenshot a region or a full screen, with rectangle, arrow, ellipse, pen, lens and number pin tools
- Experimental, off by default (Settings > Experimental): a "Correct" (`C`) or "Wrong" (`W`) label, and an image name label (`I`) that counts Image A, Image B and so on; labels can be dragged and their text edited with a double-click
- Right double-click outside the selection to bring back the previous selection
- Record a region as MP4, with computer sound and microphone that can be muted while recording
- Click ripples and a highlight box tool while recording
- Cancel a recording with the bin button, or by pressing Esc twice quickly
- Choose a save folder; `Images` and `Videos` are created inside it
- Click the "saved" message to show the file in Explorer (Finder on Mac)

The default capture hotkey is `Ctrl+Shift+S`. It can be changed in Settings.
If [ffmpeg](https://ffmpeg.org/) is installed, saved videos are made smaller.

## Build from source

Needs Node.js, Rust and the Tauri 2 prerequisites for Windows.

```sh
npm install
npm run tauri build
```

The installer is written to `src-tauri/target/release/bundle/nsis/`.

## License

Copyright 2026 Sabbir Hossain. Licensed under the [Apache License 2.0](LICENSE).
Copies and derivative works must keep the license and the [NOTICE](NOTICE) file.

Lightshot Maxima is an independent project. It is not affiliated with or endorsed
by Lightshot or Skillbrains.
