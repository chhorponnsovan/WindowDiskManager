# Window Disk Manager

A small, fast Windows app that shows **what is filling your drives** and lets **you** clean it up safely.
It's a single `.exe` with no installer, it works offline, and an optional **local AI helper** explains what files and folders are. Nothing leaves your PC.

## What it does

- **Scans every fixed drive** (C:, D:, …) in the background. About 20 seconds for 1.4 million files.
- **Explore folders**: a coloured map of what takes space, plus a sortable list. Double-click to go into a folder; right-click for actions.
- **Largest files**: the 500 biggest files on each drive.
- **File types**: which kinds of files (videos, ISOs, games, …) use the most space.
- **Quick cleanup**: temp files, browser, pip, npm and cargo caches, Windows Update leftovers, crash dumps, the Recycle Bin, old installers in Downloads, and the hibernation file.
- **Actions you control**: Show in Explorer, Move (for example from a full C: to D:), Send to Recycle Bin, Delete permanently. Every action asks you to confirm first.
- **Safety locks**: Windows, Program Files, ProgramData, system files and your main profile folders can't be deleted or moved from the app. Installed programs point you to Windows' own uninstaller instead.
- **Honest numbers**: cloud-only OneDrive files and links (junctions) are not counted twice, and the app tells you how much space is in system areas it can't read without admin rights.

> Tip: files you *recycle* still use space until the Recycle Bin is emptied. The app shows each drive's bin size and has a button to empty it.

## Download and run

1. Go to [Releases](https://github.com/chhorponnsovan/WindowDiskManager/releases) and download `window-disk-manager.exe`.
2. Double-click it. Windows SmartScreen may warn about an unknown app: click **More info → Run anyway**.

Optional: start it on a folder or tab, for example
`window-disk-manager.exe --open "C:\Users\me\Downloads" --tab cleanup`
(tabs: `explore`, `largest`, `types`, `cleanup`, `ai`).

## Local AI helper (optional)

Select any file or folder and click **Ask AI what this is**, or ask it to **review the current folder**.
A model running on your own computer explains what the item probably is and recommends one of:
*Keep · Move to another drive · Uninstall via Settings · Clear contents · Safe to delete*.
The AI only sees names, sizes and dates, never file contents, and it never deletes anything itself.

Setup, all from the app's **AI helper** tab:

1. Install [Ollama](https://ollama.com/download/windows) (free). The app has a button for it.
2. Click **Download phi3.5** (2.2 GB, one time).
3. Done. Pick any other model you have installed from the list if you prefer.

**Which model?** The default is [`phi3.5`](https://ollama.com/library/phi3.5) (3.8B parameters, MIT licence).
It was chosen because it runs on an ordinary laptop: 8 GB of RAM is enough, and no graphics card is needed (one makes it faster).
On a test laptop the first answer took about 40 seconds while the model loaded, and later answers took about 1 second.
On PCs with less than 8 GB of RAM, a smaller model such as `qwen2.5:1.5b` is faster. Type its name in the app's *Download another model* box.
Small models can be wrong, so check before deleting anything.

To check that your model works from the command line:

```powershell
cargo test --release -- --ignored --nocapture
```

## Build from source

Install Rust from <https://rustup.rs> (the default MSVC toolchain on Windows), then:

```powershell
git clone https://github.com/chhorponnsovan/WindowDiskManager.git
cd WindowDiskManager
cargo build --release
.\target\release\window-disk-manager.exe
```

If you use the `x86_64-pc-windows-gnu` toolchain instead, put MinGW-w64's `bin` folder (it provides `dlltool.exe`) on your `PATH` before building.

Every push is built and tested on GitHub Actions. Pushing a `v*` tag publishes a release with the `.exe`.

## How it is built

Rust with [egui/eframe](https://github.com/emilk/egui) for the interface. The Windows shell APIs handle the Recycle Bin and moves, so you get Windows' own progress and "too big for the Recycle Bin" prompts. [Ollama](https://ollama.com)'s local HTTP API (`http://127.0.0.1:11434`) powers the AI helper. Settings are saved in `%APPDATA%\WindowDiskManager\config.json`.

| File | What it does |
|---|---|
| `src/scan.rs` | Background drive scanner, folder sizes, largest files |
| `src/safety.rs` | Places the app refuses to delete or move |
| `src/cleanup.rs` | Known temp/cache locations |
| `src/ai.rs` | Ollama client: list, download and ask models |
| `src/win.rs` | Windows APIs: drives, Recycle Bin, move, Explorer |
| `src/app.rs` | The interface |

## License

MIT, see [LICENSE](LICENSE).
