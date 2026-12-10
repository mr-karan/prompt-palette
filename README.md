# prompt-palette

![Prompt Palette demo](assets/demo.gif)

A keyboard-driven launcher for prompt templates. Press a hotkey, type a few
letters, fill in the blanks, and the expanded prompt is on your clipboard.
The window closes, and you paste wherever you were.

It reads the same Markdown files [Pi](https://github.com/badlogic/pi-mono)
uses for its slash commands (`~/.pi/agent/prompts/*.md`). Pi keeps working as
before, and the palette makes those prompts available in any other app: T3 Code,
Claude, Codex, OpenCode, a browser tab or a terminal.

It's a native window, drawn on the GPU with Anomaly's
[Rune](https://github.com/anomalyco/rune) UI toolkit. It isn't Electron or a
webview.

| Search | Fill |
|---|---|
| ![Search view with prompt list and preview](assets/search.png) | ![Fill view with variable fields and live preview](assets/fill.png) |

## Install

You need Rust 1.99 or newer.

```bash
cargo install --git https://github.com/mr-karan/prompt-palette
```

You can also build from a checkout:

```bash
git clone https://github.com/mr-karan/prompt-palette
cd prompt-palette
cargo build --release   # binary at target/release/prompt-palette
```

On Linux, the clipboard needs `wl-copy` (Wayland), `xclip` or `xsel` (X11).
macOS uses `pbcopy`. These tools keep the clipboard filled after the window
closes.

## Usage

```
prompt-palette [--dir <path>] [--stay] [--print]
```

| Flag | Effect |
|---|---|
| `--dir <path>` | Read prompts from `<path>` |
| `--stay` | Keep the window open after copying |
| `--print` | Also write the expanded prompt to stdout |
| `-h`, `--help` / `-V`, `--version` | Usage / version |

Prompts are read from the first of these that's set:

1. `--dir <path>`
2. `$PROMPT_PALETTE_DIR`
3. `~/.pi/agent/prompts`

If the directory is empty, the palette offers to create a few starter prompts.

## Prompt format

A prompt is a Markdown file with optional YAML frontmatter:

```markdown
---
name: Diff Review
description: Bug and regression audit on a branch diff
shortcut: rev
tags: [review, git]
argument-hint: <base-branch>
---
Review the diff against {{base:main}}, focusing on {{scope:the changed files}}.
Report findings as file:line. Extra context: $@
```

| Field | Used for |
|---|---|
| `name` | Display name. Defaults to the file path without `.md` (`git/review.md` → `git/review`) |
| `description` | Subtitle in the list. Defaults to the first line of the body, as in Pi |
| `shortcut` | Alias: `rev`, typed as `rev`, `:rev` or `/rev`, puts this prompt first |
| `tags` | Searchable labels, as `[a, b]` or a `- item` list |

Other keys, like Pi's `argument-hint` or Claude Code's `allowed-tools`, are
kept when you edit a prompt in the palette.

### Placeholders

| Syntax | Field label | Notes |
|---|---|---|
| `{{name}}` | `{{name}}` | Palette-only. Pi leaves it as literal text |
| `{{name:default}}` | `{{name}}` | Uses the default when the field is empty. Everything after the first `:` is the default, so `{{url:https://x}}` works |
| `$1`, `$2`, … `$12` | `$1` | Pi positional arguments |
| `$@`, `$ARGUMENTS` | `$@` | Both fill one field, matching Pi |
| `${1:-default}`, `${@:-default}` | `$1`, `$@` | Pi defaults |

Each placeholder appears once in the form, however many times it occurs in the
body. A placeholder with no value and no default stays in the output as
written, so you can see what's still missing. Pi's `${@:N}` slices aren't
fields and are copied unchanged.

Press `Enter` to copy immediately (expanding any placeholder defaults), or press `Tab` to open the fill form when you want to customize placeholder values before copying.

The palette searches subdirectories too. Pi reads only the top level of the
prompts directory, so prompts in subfolders appear in the palette but not as
Pi commands.

## Keys

`Ctrl` is `⌘` on macOS.

| Where | Key | Action |
|---|---|---|
| Search | type | Fuzzy-match shortcut, name and tags. Description and body must match as a substring. Each word must match somewhere |
| | `↑` / `↓` | Move the selection |
| | `Enter` | Copy immediately (expanding any defaults) and close |
| | `Tab` | Open the fill form for prompts with placeholders |
| | `Ctrl+N` / `Ctrl+E` | New prompt / edit the selected one |
| | `Ctrl+R` | Reload from disk |
| | `Esc` | Close the palette |
| Fill | `Tab` / `Shift+Tab`, `↑` / `↓` | Next / previous field |
| | `Enter` / `Ctrl+Enter` | Copy and close |
| | `Esc` | Back to search |
| Editor | `Tab` / `Shift+Tab` | Next / previous field |
| | `Ctrl+Enter` | Save the `.md` file |
| | `Esc` | Cancel |

Click a row to select it, and click it again to copy it. Launching `prompt-palette` while a window is already open closes the existing window instead of spawning a second instance.

## Global hotkey

The palette opens, does one job and exits, so bind it to a key.

**GNOME (Wayland or X11):** go to Settings → Keyboard → View and Customize
Shortcuts → Custom Shortcuts → `+`. Set the command to the full path, e.g.
`/home/you/.cargo/bin/prompt-palette` (shortcuts don't read your shell's
`PATH`), and the shortcut to e.g. `Super+Shift+P`. To do it from a terminal:

```bash
p=/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/prompt-palette/
gsettings set org.gnome.settings-daemon.plugins.media-keys custom-keybindings "['$p']"  # replaces existing custom shortcuts
gsettings set org.gnome.settings-daemon.plugins.media-keys.custom-keybinding:$p name 'Prompt Palette'
gsettings set org.gnome.settings-daemon.plugins.media-keys.custom-keybinding:$p command "$HOME/.cargo/bin/prompt-palette"
gsettings set org.gnome.settings-daemon.plugins.media-keys.custom-keybinding:$p binding '<Super><Shift>p'
```

**macOS:** the window opens as a launcher-style panel. Bind
`~/.cargo/bin/prompt-palette` to a hotkey with Raycast (Script Command),
Hammerspoon (`hs.hotkey.bind` + `hs.task`), skhd, or a Shortcuts "Run Shell
Script" action with a keyboard shortcut.

## Development

```bash
cargo test
```

The tests cover parsing, placeholders, search, saving and clipboard piping. They
also drive the UI headlessly: key presses, focus, the fill form and the editor.

Rune can render the app without opening a window. Named scenes use the built-in
starter prompts, so the output doesn't depend on your prompts directory:

```bash
cargo run -- --list-scenes                           # search, demo, search-filtered, fill, editor, light
cargo run -- --scene search --snap target/search.png
cargo run -- --scene fill   --snap target/fill.png
cargo run -- --scene light  --snap target/light.png   # forced light theme
```

Re-record the demo from the scripted input in `scripts/demo.json`. This needs
`ffmpeg`:

```bash
cargo run --release -- --scene demo --script scripts/demo.json \
  --video target/demo.mp4 --duration auto --keys
ffmpeg -i target/demo.mp4 -vf "fps=30,scale=700:-1:flags=lanczos,split[a][b];[a]palettegen[p];[b][p]paletteuse" assets/demo.gif
```

`cargo run -- --help` lists the app's flags. Rune's capture flags (`--at`,
`--size`, `--scale`, `--frames`, `--strip`, …) are described in its
[docs](https://github.com/anomalyco/rune).

## License

MIT
