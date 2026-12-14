# ThinkingCode

## Requirements

- [Claude Code](https://code.claude.com/docs/en/setup) and/or [Codex CLI](https://developers.openai.com/codex/cli), installed and signed in
- Optional, for video attachments: [FFmpeg](https://ffmpeg.org/download.html)
- Optional, for pasting images on Linux: `wl-clipboard` (Wayland) or `xclip` (X11)

## Linux and macOS

```sh
curl -fsSL https://raw.githubusercontent.com/altugcetin/thinkingcode/main/install.sh | sh
```

Works on Linux x86_64, Apple Silicon and Intel Macs, and installs to `~/.local/bin`. Then run `thinkingcode`.

On macOS, let the Option key work as Alt:

- Terminal: Settings → Profiles → Keyboard → Use Option as Meta key
- iTerm2: Settings → Profiles → Keys → Left Option key → Esc+

## Windows

In PowerShell, inside Windows Terminal:

```powershell
irm https://raw.githubusercontent.com/altugcetin/thinkingcode/main/install.ps1 | iex
```

Installs to `%LOCALAPPDATA%\Programs\ThinkingCode` and adds it to your PATH. Then run `thinkingcode`.

## From git

Needs [Rust](https://rustup.rs).

```sh
cargo install --locked --git https://github.com/altugcetin/thinkingcode
```
