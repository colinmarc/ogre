# Driving the GUI

Ogre is a GPUI app built on `gpui-kit`, which ships an in-process driver: you
send it one command per line and it clicks, types, and takes screenshots in the
real app, without moving the system pointer or taking the foreground. Use it to
check UI changes instead of guessing from the code.

The driver only starts when all three hold:

- the build has the `driver` cargo feature;
- it is a debug build (release builds ignore the request);
- `GPUI_KIT_DRIVER` is `stdin` or `socket:<path>`.

## Launching

```sh
cargo build --features driver
```

Always point the app at throwaway state, so a session can't touch the user's
drafts, viewed files, or read markers:

```sh
export OGRE_DATA_DIR=/tmp/ogre-data OGRE_CACHE_DIR=/tmp/ogre-cache
export GPUI_KIT_DRIVER_SIZE=1200x800   # fixed window size, in logical pixels
```

A driven window never appears on screen: it renders, takes input and can be
captured as usual, but it stays out of the way of whatever the user is doing.
Screenshots are the only way to see it. To watch it live instead, launch with
`GPUI_KIT_DRIVER_FOREGROUND=1`, which shows the window and lets it take focus.

The app still needs a GitHub token (`OGRE_GITHUB_TOKEN`, `GITHUB_TOKEN`,
`GH_TOKEN`, or `gh auth token`) and talks to the real GitHub API.

**One-shot script (stdin).** Replies come back on stdout, one JSON line per
command. The app quits when stdin ends, and exits 1 if any command failed.

```sh
printf 'wait 4000\nscreenshot /tmp/inbox.png\n' \
  | GPUI_KIT_DRIVER=stdin ./target/debug/ogre
```

**Interactive session (socket).** Better when you need to look at a screenshot
before deciding what to do next. The app runs until you send `quit`.

```sh
GPUI_KIT_DRIVER=socket:/tmp/ogre.sock ./target/debug/ogre &
until [ -S /tmp/ogre.sock ]; do sleep 0.2; done
d() { printf '%s\n' "$1" | nc -U -w 20 /tmp/ogre.sock; }
d 'wait 4000'
d 'screenshot /tmp/inbox.png'
d 'quit'
```

Pass a pull request (`owner/repo#123` or a URL) as the first argument to open
straight into a review instead of the inbox.

## Commands

Each reply is `{"ok":true,...}` or `{"ok":false,"error":"..."}`. Lines starting
with `#` are comments.

| Command | Notes |
| --- | --- |
| `screenshot <path.png>` | Reply includes `scale`; the image is `scale`× the logical size. |
| `find <selector>` | Lists matching elements with role, label, bounds, state. |
| `click <target> [left\|right\|middle] [count=N] [mods=cmd,shift]` | |
| `move <target>` | Hover. |
| `down <target>` / `up <target>` | Separate press and release. |
| `drag <target> [to] <target> [steps=N] [duration=ms] [mods=…]` | |
| `scroll <target> <dx> <dy> [line\|pixel]` | Negative `dy` scrolls down. |
| `key <keystroke>…` | e.g. `key cmd-k`, `key down down enter`, `key g d`. |
| `type [delay=ms] <text>` | Types the rest of the line into the focused input. |
| `wait <ms>` / `frame [N]` | Wait for time, or for N frames. |
| `resize <w> <h>` / `appearance light\|dark` | |
| `record start <path.mp4\|gif> [fps=N]` / `record stop` | Needs `ffmpeg` on `PATH`. |
| `windows` / `target <id\|title>` | Ogre has a single window, so rarely needed. |
| `foreground on\|off` | Let the app become active. Does not show a window launched hidden. |
| `quit` | |

A **target** is either `x y` in window-local logical pixels, or a **selector**:
any of `id:<element id>`, `label:<accessibility label>`, `role:<role>`, plus
`within=<ancestor id>` and `nth=<zero-based index>`. Quote values with spaces:
`click label:"Mark all read"`. Labels match exactly and are case-sensitive.

## What works in Ogre

- **Selectors only find controls**: buttons, inputs, checkboxes and the like
  (`find role:button` to see them). Inbox rows, file-tree rows, diff lines and
  other plain text are not observable. For those, use the keyboard, or take a
  screenshot and click coordinates.
- **Screenshot pixels are not click coordinates.** Divide by the `scale` in the
  screenshot reply (2.0 on a Retina display) to get logical pixels.
- **A failed selector tells you what exists**: the error lists the visible
  labels, which is the quickest way to discover what you can click.
- **Loading is asynchronous.** After launch, opening a pull request, or
  refreshing, `wait` a few seconds and screenshot to confirm before going on.
- **Prefer the keyboard.** Every action is bound in `DEFAULT_KEYS` in
  `src/app/mod.rs`, and `cmd-k` opens the command palette, which lists them
  all: `key cmd-k`, `type <a few letters>`, `key enter`. In the inbox, `down`,
  `up` and `enter` move and open; `cmd-1`…`cmd-4` switch between inbox, files,
  conversation and commits; `cmd-w` closes a review. Single-letter keys (`n`,
  `j`, `v`, `c`, …) only fire when no text input has focus.

## Don't touch the real world

The driver acts with the user's GitHub credentials. Submitting a review
(`cmd-shift-enter`, `cmd-shift-a`, `cmd-shift-x`, the Review button) and
resolving or unresolving a thread write to GitHub for real. Don't do either
unless the user asked for it on that specific pull request. `cmd-shift-o`
opens the user's browser. Draft comments, viewed marks and read state are
local, and stay out of the way as long as `OGRE_DATA_DIR` points somewhere
temporary.

## Without the GUI

For reading or acting on pull requests rather than testing the UI, the CLI is
simpler: `ogre list`, `show`, `diff`, `files`, `comment`, `drafts`, `submit`,
`seen` (see `ogre --help`).
