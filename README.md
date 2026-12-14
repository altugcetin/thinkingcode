# ThinkingCode

## Requirements

- [Claude Code](https://code.claude.com/docs/en/setup) and/or [Codex CLI](https://developers.openai.com/codex/cli), installed and signed in
- [GitHub CLI](https://cli.github.com), signed in with `gh auth login` (needed for installs and updates while this repository is private)
- Optional, for video attachments: [FFmpeg](https://ffmpeg.org/download.html)
- Optional, for pasting images on Linux: `wl-clipboard` (Wayland) or `xclip` (X11)

## Linux and macOS

```sh
gh api -H "Accept: application/vnd.github.raw" repos/altugcetin/thinkingcode/contents/install.sh | sh
```

Linux x86_64, Apple Silicon and Intel Macs are supported. The binary goes to `~/.local/bin`.

On macOS, let the Option key work as Alt:

- Terminal: Settings → Profiles → Keyboard → Use Option as Meta key
- iTerm2: Settings → Profiles → Keys → Left Option key → Esc+

## Windows

In PowerShell, inside Windows Terminal:

```powershell
gh api -H "Accept: application/vnd.github.raw" repos/altugcetin/thinkingcode/contents/install.ps1 | Out-String | Invoke-Expression
```

The binary goes to `%LOCALAPPDATA%\Programs\ThinkingCode`, which is added to your PATH.

## From source

Needs [Rust](https://rustup.rs).

```sh
gh repo clone altugcetin/thinkingcode
cargo install --locked --path thinkingcode
```

## Start

```sh
thinkingcode
```
