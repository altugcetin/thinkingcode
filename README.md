# ThinkingCode

Claude Code and Codex in one terminal, with shared projects, all your accounts and one chat history.

ThinkingCode has no agent of its own. It runs the official `claude` and `codex` command line tools you already have, with your own subscriptions.

## Features

- **Switch between Claude and Codex in the middle of a chat.** The whole conversation goes along, including tool calls and their output.
- **Use many accounts at once.** Each window can run on a different subscription. On `auto`, a new chat gets the least busy account with the lowest 5-hour usage, keeps it while it has room, and moves to another one when a limit is near.
- **See what is happening.** Background commands and agents show a spinning marker with their name and running time, a queued message stays visible until it is sent, and `Ctrl+S` sends a message right away, in the middle of a turn.
- **One list of projects and chats.** Chats belong to the project, not to the tool. Existing Claude Code and Codex history is imported at launch.
- **Split windows.** Run several chats side by side, then move, resize and zoom them from the keyboard.
- **Usage screen.** See the 5-hour and weekly limits of the current account, of every Claude and OpenAI account, and tokens and cost per model and chat at API list prices.
- **Lossless context saving.** At the point where Claude Code would auto-compact (~360k tokens), the chat is packed down to the size Claude Code keeps after compacting (~85k tokens). When the cache is cold anyway, it is folded before being rewritten. Old tool output, long earlier replies and, in very long chats, whole earlier turns are moved to a local archive instead of being summarized. The model can read back the exact original at any time.
- **Git status.** The repository, branch, changed files and commits ahead or behind are shown for the project folder.
- **Images, videos and files.** Paste them, drag them in or use `/attach`.
- **Automatic updates.** New versions are checked at launch and every 6 hours. `/update off` turns this off.

## Install

### Requirements

- [Claude Code](https://code.claude.com/docs/en/setup) and/or [Codex CLI](https://developers.openai.com/codex/cli), installed and signed in
- Optional, for video attachments: [FFmpeg](https://ffmpeg.org/download.html)
- Optional, for pasting images on Linux: `wl-clipboard` (Wayland) or `xclip` (X11)

### Linux and macOS

```sh
curl -fsSL https://raw.githubusercontent.com/altugcetin/thinkingcode/main/install.sh | sh
```

Works on Linux x86_64, Apple Silicon and Intel Macs, and installs to `~/.local/bin`. Then run `thinkingcode`.

On macOS, let the Option key work as Alt:

- Terminal: Settings → Profiles → Keyboard → Use Option as Meta key
- iTerm2: Settings → Profiles → Keys → Left Option key → Esc+

### Windows

In PowerShell, inside Windows Terminal:

```powershell
irm https://raw.githubusercontent.com/altugcetin/thinkingcode/main/install.ps1 | iex
```

Installs to `%LOCALAPPDATA%\Programs\ThinkingCode` and adds it to your PATH. Then run `thinkingcode`.

### From git

Needs [Rust](https://rustup.rs).

```sh
cargo install --locked --git https://github.com/altugcetin/thinkingcode
```

## Getting started

Run `thinkingcode` inside a project folder, type a message and press `Enter`. Press `/` for commands and `F2` for all shortcuts.

To add a subscription, press `Alt+A`, choose **Add a Claude account** or **Add a Codex account**, and log in in your browser. This also works before you have any account.

- The first account of each kind goes to `~/.claude` or `~/.codex`, so the `claude` and `codex` commands use it too.
- Later accounts need a name and get their own folder, such as `~/.claude-work`.
- Accounts already kept in these folders are found automatically.

> **New chats start in `bypass` mode: Claude and Codex run commands and edit files without asking.** Press `Ctrl+Y` or use `/perm` to switch to `ask` or `auto-edit`. Your choice is kept for new chats.

## Keyboard shortcuts

### Chat

| Key | Action |
| --- | --- |
| `Enter` | Send, or queue the message while a turn runs |
| `Ctrl+S` | Send now, in the middle of the running turn |
| `↑` on an empty box | Take the last queued message back to edit it |
| `Shift+Enter`, `Alt+Enter`, `Ctrl+J` | New line |
| `Esc`, `Ctrl+C` | Stop the running turn |
| `Ctrl+V`, `Alt+V`, middle click | Paste text, an image, a video or a file |
| `Ctrl+A`, `Shift+arrows` | Select all, or part of the message you are writing |
| `Ctrl+C`, `Ctrl+X` | Copy or cut the selected text |
| `↑` `↓` | Previous and next message you sent |
| `PgUp` `PgDn`, mouse wheel | Scroll |
| `Ctrl+Home`, `Ctrl+End` | Jump to the start or end of the chat |
| `Ctrl+T` | Show tool output in full or as a summary |
| Mouse drag, double or triple click | Select text, a word or a line in the chat or the message box, and copy it |

### Model, account and project

| Key | Action |
| --- | --- |
| `Ctrl+P` | Choose the model, effort and account |
| `Alt+A` | Accounts, limits, login and adding an account |
| `Ctrl+E` | Change the reasoning effort |
| `Ctrl+Y` | Change the permission mode |
| `Ctrl+N` | New chat |
| `Ctrl+O` | Add a project |
| `F1`, `Ctrl+B`, `Alt+B` | Show or hide the sidebar |
| `F2` | All shortcuts |
| `Ctrl+Q` | Quit |

### Windows

| Key | Action |
| --- | --- |
| `Alt+N` | Split the window |
| `Alt+Q`, `Alt+W` | Close the window |
| `Alt+arrows`, `Alt+H` `J` `K` `L` | Focus the window in that direction |
| `Alt+Shift+arrows` | Move the window |
| `Alt+Ctrl+arrows` | Resize the window |
| `Alt+F` | Full screen |
| `Alt+T` | Flip the split direction |
| `Alt+1` to `Alt+9` | Go to a window by number |

### Sidebar

`Tab` moves between the sidebar and the window.

| Key | Action |
| --- | --- |
| `↑` `↓`, `Enter` | Move and open |
| `←` `→` | Collapse and expand a project |
| `S` | Open the chat in a new window |
| `N` | New chat |
| `A` | Add a project |
| `D` | Delete the chat, or remove an empty project |

## Commands

| Command | Action |
| --- | --- |
| `/model [name]` | Choose a model from Claude or Codex |
| `/claude [model]`, `/codex [model]` | Switch to Claude Code or Codex |
| `/account [name\|auto]` | Use one account, or pick automatically |
| `/account add [claude\|codex]` | Add an account and log in |
| `/login [account]` | Log in to an account |
| `/effort [level]` | Reasoning effort |
| `/perm [ask\|auto-edit\|bypass]` | Permission mode |
| `/usage` | Limits, tokens and cost |
| `/attach [path]` | Attach an image, video or file |
| `/new`, `/rename <title>`, `/delete` | New chat, rename it or delete it |
| `/project [path]` | Switch project, or add one by path |
| `/split [v\|h]`, `/zoom`, `/close` | Split, zoom or close the window |
| `/compact` | Pack the context on the next message without losing anything |
| `/lossless [on\|off]` | Lossless context saving |
| `/tools`, `/panel` | Tool output, sidebar |
| `/stop` | Stop the running turn |
| `/update [on\|off]`, `/restart` | Update now or set automatic updates, restart the app |
| `/help`, `/quit` | Shortcuts, quit |

## License

[PolyForm Strict 1.0.0](LICENSE). The source is public, but this is not an open source license.

- You can use ThinkingCode for free for personal and other noncommercial purposes.
- You can't sell it, use it commercially, redistribute it, or make changed versions or other products from it.

ThinkingCode is an independent project and is not affiliated with Anthropic or OpenAI.
