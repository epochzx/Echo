# Echo

A lightweight game clipper for Windows. Echo keeps the last 30 seconds of the game you're
playing, saves them as a clip when you press a key, and gives you a fast place to watch,
trim and compress them. It runs quietly in the background and costs a fraction of what the
big clippers do.

![Echo vs Medal and ShadowPlay while clipping Call of Duty: Modern Warfare 4](bench/charts/echo-vs-medal-shadowplay-mw4.png)

## Features

**Clipping**

- Press **F7** to save the last 30 seconds as a clip, with a sound to say it saved.
- Clips from 5 seconds to 30 minutes. The newest 30 seconds are held in memory, and the
  rest of a longer clip is kept on the drive you save to.
- Press **Alt+F7** to record a whole session to one file, or have every game recorded from
  start to finish.
- Games are found on their own: anything installed by Steam, Epic, Riot, Xbox and other
  launchers, or anything running full screen. Exclude the ones you never want recorded.
- Record the game's window, the whole display, or the game when one is open and the
  desktop when not.
- Several games open? Pick which one is being clipped from the top bar.
- Hotkeys can be any key or combination, mouse side buttons, or held keys.

**Sound**

- PC audio, your microphone and Discord, each on its own track and mixed together.
- PC audio can be everything, only the game, or off.

**Quality**

- H.265 or H.264 on your graphics card's own encoder (NVIDIA, AMD or Intel), from 360p
  up to your display's resolution, at up to 240 fps.
- 60 fps H.265 at your display's resolution out of the box.

**The viewer**

- Every clip, sorted by game, with game art and thumbnails.
- Play, scrub, zoom in, trim, crop, and mute or pick sound tracks.
- Compress a clip to a smaller file on the graphics card or, for the best size, the
  processor.
- Save a clip's sound on its own, as an audio file.
- Start with Windows, start hidden in the tray, and keep recording with the window closed.
- Echo updates itself, and only when no game is open.

## Lightweight, measured

The chart above is each app alone, buffering Call of Duty: Modern Warfare 4 for five
minutes, one after another, at 1440p, 60 fps, 50 Mbps, 30 second clips, with PC and
microphone audio. The benchmark in [`bench/`](bench/) samples once a second from Windows'
performance counters and never touches the game. Each figure is the whole app's mean over
its run: CPU as a share of one core, memory as the private working set, GPU as the video
encoder's load, and VRAM as dedicated graphics memory.

Not everything is equal between them:
- ShadowPlay records H.264 at these settings where Echo and Medal record H.265.
- ShadowPlay keeps its buffer on disk, writing about 6 MB/s the whole time.
- ShadowPlay's VRAM includes the NVIDIA overlay, whose memory climbs whether Instant Replay
  is on or not, so read that bar loosely.
- Each run was a different match.

The recorder is the only part running while you play. The viewer is a separate program
that costs nothing until you open it.

## Install

1. Download `Echo-win-Setup.exe` from the latest [release](../../releases/latest).
2. Run it. Echo installs for your account alone, with no administrator prompt, and opens.

Echo isn't code-signed yet, so Windows SmartScreen may warn the first time: choose
**More info**, then **Run anyway**.

New versions download in the background and install at your next sign-in, or straight
away when you press **Update** in the top bar. Neither happens while a game is open or a
session is being recorded.

To uninstall, use **Settings › Apps › Installed apps** in Windows. Your clips and settings
stay where they are.

## Where things are

| What | Where |
| --- | --- |
| Clips | `Videos\Echo\Clips\<game>\` by default, changeable in Settings |
| Settings | `%APPDATA%\Echo\config.toml` |
| The app | `%LOCALAPPDATA%\Echo\` |

## Privacy and anti-cheat

- **Your clips never leave your PC.** Echo has no account, no telemetry and no cloud.
- Only the viewer goes online, for two things: art of your games from
  [SteamGridDB](https://www.steamgriddb.com/), which is sent the game's name, and checking
  this repository for a new version. The recorder never connects to anything.
- **Echo never touches a game.** It doesn't inject into, hook or read the memory of any
  game, and sees the screen only through Windows' own capture interface.

## Requirements

- Windows 11. Windows 10 may work but hasn't been tried.
- A graphics card with a hardware H.264 or H.265 encoder: any recent NVIDIA, AMD or Intel.
  So far it has only been run on NVIDIA.

## Building from source

You need Rust (stable, `x86_64-pc-windows-msvc`) and the Visual Studio 2022 Build Tools with
the C++ tools and the Windows 11 SDK.

```powershell
cargo build -p echo-viewer              # target\debug\echo-viewer.exe
cargo build --release -p echo-recorder  # target\release\echo-recorder.exe
cargo test --workspace
```

The ordinary build is optimised; run `echo-viewer.exe` and it starts the recorder for you.
Compress, Crop and Save audio need `ffmpeg.exe` beside the viewer or on your `PATH`.

For art of games, put a [SteamGridDB API key](https://www.steamgriddb.com/profile/preferences/api)
in `%APPDATA%\Echo\steamgriddb.key`. A build bakes in the key file of whoever builds it, so
don't hand out a build made with your key unless you mean to share it.

Releases are built, packed and published by GitHub Actions from a version tag
([`.github/workflows/release.yml`](.github/workflows/release.yml)).

### Layout

| Folder | What it is |
| --- | --- |
| `crates/core` | Shared library: settings, the clip library, MP4 reading and writing, displays, sound devices, encoders, games |
| `crates/recorder` | The background recorder: capture, encoding, sound, the replay buffer, hotkeys and the tray icon |
| `crates/viewer` | The window, built on [GPUI](https://www.gpui.rs/): gallery, player, editing, settings and updates |
| `bench` | The passive benchmark and its results |

## Credits

- [FFmpeg](https://ffmpeg.org/), the GPL build by [gyan.dev](https://www.gyan.dev/ffmpeg/builds/),
  ships beside the viewer for Compress, Crop and Save audio. Its licence and where its source is
  come with it.
- [Velopack](https://velopack.io/) installs and updates Echo.
- [GPUI](https://www.gpui.rs/) draws the viewer.
- Game art from [SteamGridDB](https://www.steamgriddb.com/).

Echo is not affiliated with Medal, NVIDIA or Activision.
