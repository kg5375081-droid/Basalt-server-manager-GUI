# Basalt Server Manager GUI

A native Windows desktop app for managing a local [Basalt](https://github.com) inference engine installation: start/stop the server, pick models, edit settings, and watch resources — all from one dark-themed window. Built with **Rust** and [GPUI](https://github.com/zed-industries/gpui).

![Dashboard](assets/dashboard.png)

Downloads for Windows x64 are on the [releases page](../../releases).

## Features

- **Server control** — start, stop, and restart the Basalt server; auto-detects an already-running instance on the configured port. Confirmation dialogs for destructive actions.
- **Model picker** — lists models available to the server; click a card to edit its alias or sampling temperature (written back to the server config on save).
- **Settings editor** — edit `basalt_config.json` values (model, host/port, VRAM reserve, ...) from the GUI; applied on *Save* or *Restart*.
- **Dependency manager** — scans `requirements.txt`, shows what is installed vs. required, and reinstalls missing Python dependencies.
- **Live log tail** — tails the last lines of the server's stdout, scrollable in-app.
- **Resource meters** — CPU, memory, VRAM and GPU utilization (via `nvidia-smi`), TCP listener status, server uptime, disk space.
- **Zero-install friendly** — single `.exe`, no runtime dependencies beyond Windows.

## How it finds Basalt

On first launch the app searches for a Basalt installation root (a folder containing `basalt_config.json` and the engine binaries). Your choice is persisted next to the executable; if nothing is found it falls back to the folder containing the `.exe`.

## Requirements

- Windows 10/11 (x64)
- A local Basalt engine installation
- An NVIDIA GPU with `nvidia-smi` on `PATH` (for the GPU meters; everything else works without it)

## Build

```sh
# Rust stable toolchain required
cargo build --release
# binary: target/release/basalt_gui_rs.exe
```

The window icon is embedded at build time via `winresource` (`build.rs` + `basalt_gui.ico`).

## Notes

- Servers launched by the GUI run detached — closing the app does not stop the server.
- The log card tails stdout of servers started **by this GUI instance**; it does not persist log history across GUI restarts.

## License

MIT — see [LICENSE](LICENSE).
