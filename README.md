# 💸 MoneyBoard

**[⬇ Download MoneyBoard.exe](https://github.com/Moneyguy008/MoneyBoard/releases/latest/download/MoneyBoard.exe)** (Windows 10/11, single file)

A Windows soundboard that plugs straight into your **real microphone**, so every app and game that uses your mic hears your sounds. You don't need a virtual audio cable or any setup in other apps.

It also keeps the **last 30 seconds** of audio. Hit a hotkey and the clip opens with a **word-by-word transcript**, so you can click exactly what someone said and drop it onto the board. You get the classic "replay their own voice back at them" bit in about five seconds.

Written in Rust. It ships as one ~10 MB exe and uses about 0.2% CPU when idle.

## Features

- **Mic hook (Clownfish-style).** A tiny audio plugin (an APO) mixes sounds into your actual mic, so nothing needs to be selected in Discord or games. One click to install, one click to remove, and the original mic settings are backed up and restored.
- **Instant replay + clip editor.** It keeps the last 5–300 s of your mic and/or PC audio. Press `Ctrl+Shift+C`, and a waveform with an aligned transcript opens: click words to cut, drag edges to trim, scroll to zoom.
- **Live captions.** Offline speech-to-text ([whisper.cpp](https://github.com/ggerganov/whisper.cpp)) runs in the background, so clips open already transcribed.
- **Per-sound effects:** Chipmunk, Deep, Fast, Slow-mo, Reverse, Echo, Robot, Earrape, plus pitch/speed/echo sliders. They're never destructive; change or remove them any time.
- **Live voice changer:** Chipmunk, Kid, Deep, Demon, Robot, Echo, Earrape, Alien and Stadium, applied to your real voice in real time. `Ctrl+Shift+V` toggles it from anywhere.
- **🌐 Online sounds:** browse Trending, Popular, or search [MyInstants](https://www.myinstants.com) inside the app. Each sound streams on click (~20 KB) and can be saved to your board with one click.
- **😈 Play all:** every sound at once, with an optional limiter (or not).
- **Folders:** drag sounds onto folder tabs.
- **Global hotkeys** per sound, which work while you're in a game.
- **🎧 One-click mute** for your own headphones; everyone else still hears the sounds.
- MP3 / WAV / OGG / FLAC / M4A import with drag & drop.

## Install

1. Download `MoneyBoard.exe` from [Releases](../../releases), or build it yourself (see below).
2. Run it. Windows SmartScreen may warn because the exe isn't code-signed: **More info → Run anyway**.
3. Click **Plug it in** and accept the admin prompt. Your audio blips for a second while Windows reloads it.
4. That's it. Anything using your mic now hears your sounds.

**Stuck on "Ready"?** Open ⚙ Settings → **Try another way** (some mics only accept the hook in a different slot). Still stuck? Click **Copy diagnostics** and open an issue with the report.

**To remove it:** ⚙ Settings → **Unplug**. This restores your mic's original effects and settings.

## What "Plug it in" changes on your PC

It needs admin rights, so here's exactly what it does:

- Copies the hook DLL to `C:\Program Files\MoneyBoard\` and registers it as an audio effect.
- Adds that effect to the chosen mic's effect slot. The previous values are backed up under `HKLM\SOFTWARE\MoneyBoard` and restored on Unplug.
- Sets `DisableProtectedAudioDG = 1` so Windows loads the unsigned audio plugin. Clownfish and Equalizer APO do the same thing. The original value is restored on Unplug.
- Restarts the Windows audio service.

## Build

Requirements: Windows 10/11 x64, [Rust](https://rustup.rs), Visual Studio 2022+ with the C++ workload, CMake, and Ninja (the last two ship with Visual Studio).

```
build.cmd
```

This produces a single self-contained `MoneyBoard.exe`, with the mic hook embedded and the C runtime statically linked.

Layout:

| Path | What |
|---|---|
| `src/` | The app (egui UI, audio engine, transcription, effects, installer, MyInstants client) |
| `apo/` | The mic hook: a COM Audio Processing Object loaded by `audiodg.exe` |
| `apo/src/proto.rs` | Shared-memory protocol between the app and the hook |
| `vendor/whisper-rs-sys` | Patched copy of `whisper-rs-sys` (Windows-compatible pre-generated bindings, static CRT) |

## Notes

- Online sounds come from MyInstants' public pages. MoneyBoard only fetches what you open or click. It isn't affiliated with MyInstants, and the sounds belong to their uploaders.
- The speech model downloads once (75–466 MB depending on the model you pick) from the whisper.cpp model repo on Hugging Face.
- Your sounds and settings live in `%APPDATA%\MoneyBoard`.

## License

MIT; see [LICENSE](LICENSE). Bundles [whisper.cpp](https://github.com/ggerganov/whisper.cpp) (MIT) via `whisper-rs` (Unlicense).
