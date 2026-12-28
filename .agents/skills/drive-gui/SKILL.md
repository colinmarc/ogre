---
name: drive-gui
description: >-
  Launch, drive and screenshot the real Ogre app to check a UI change: click,
  type, press keys, and look at the result. Use whenever a change to Ogre's
  interface needs to be seen working, or when asked to run or screenshot the
  app.
---

# Driving the Ogre GUI

`.agents/skills/drive-gui/drive` runs a debug build of Ogre in the background
and sends it clicks, keys and screenshots through the `gpui-kit` driver. The
window never appears on screen and never takes the pointer or the foreground,
so it stays out of the user's way. Screenshots are the only way to see it.

```sh
D=.agents/skills/drive-gui/drive
$D start 'owner/repo#123'    # build, launch, wait for loading; omit the PR for the inbox
$D shot before               # prints the PNG's path: Read it to look
$D key cmd-4
$D click label:Refresh
$D shot after
$D stop
```

The app keeps running between shell calls, one per worktree, so each command
is its own short call. Nothing needs exporting or remembering: the session
lives in `/tmp/ogre-drive-<hash>` (`$D status` prints it), with its own data
and cache directories, so the user's drafts, viewed files and read markers are
never touched.

## Don't touch the real world

The app acts with the user's GitHub credentials and talks to the real API.
Submitting a review (`cmd-shift-enter`, `cmd-shift-a`, `cmd-shift-x`, the
Review button, "Submit now" on a comment) and resolving or unresolving a
thread write to GitHub for real. Don't do either unless the user asked for it
on that specific pull request. `cmd-shift-o` opens the user's browser. Draft
comments, viewed marks and read state are local to the session.

## Commands

| Command | |
| --- | --- |
| `start [PULL] [--size WxH] [--fresh] [--foreground]` | Runs `cargo build --features driver`, replaces any running app, and waits until loading finishes. `--fresh` wipes the session's drafts, viewed marks and read state. `--foreground` shows the window, for the user to watch. |
| `stop`, `status`, `log [-n N]` | `log` is the app's stderr: look there when something fails. |
| `shot [NAME] [--crop X,Y,W,H] [--full]` | Waits for the window to stop changing, then captures it. |
| `find [SELECTOR] [--all] [--json]` | Lists controls, one per line, with the centre of each. Without a selector, lists all of them. |
| `wait-for SELECTOR [--gone] [--timeout S]` | Waits for a control to appear or disappear. |
| `settle [--timeout S]` | Waits for the window to stop changing. |
| `run [LINE...]` | Several commands in order, from arguments or lines on stdin. Stops at the first failure. |
| anything else | Sent to the driver as written: see below. |

Every command exits non-zero and prints `error: …` when it fails.

### Driver commands

| Command | Notes |
| --- | --- |
| `click <target> [right\|middle] [count=N] [mods=cmd,shift]` | |
| `move <target>` | Hover. |
| `down <target>` / `up <target>` | Separate press and release. |
| `drag <target> [to] <target> [steps=N] [duration=ms]` | |
| `scroll <target> <dx> <dy> [line\|pixel]` | Negative `dy` scrolls down. |
| `key <keystroke>…` | `key cmd-k`, `key down down enter`, `key g d`. |
| `type <text>` | Types into the focused input. Quote text whose spacing matters. |
| `wait <ms>` | Rarely needed: `shot` and `wait-for` already wait. |
| `resize <w> <h>` / `appearance light\|dark` | |
| `record start <path.mp4\|gif> [fps=N]` / `record stop` | Needs `ffmpeg`. |

A **target** is `X Y` in window coordinates, or a **selector**: any of
`id:<id>`, `label:<label>`, `role:<role>`, plus `within=<ancestor id>` and
`nth=<zero-based index>`. Labels match exactly and are case-sensitive. Quote
as usual in the shell: `$D click label:"Mark all read"`.

## Looking

- **`shot` is scaled so that image pixels are click coordinates.** See
  something at (640, 210) in the image, `click 640 210`.
- **To read small details, crop instead of squinting**: `shot NAME --crop
  600,80,400,200` gives that region at full Retina resolution. The region is
  in click coordinates, and the output line says how to map back.
- **`shot` waits for loading by itself.** Loading placeholders animate, and it
  waits for the window to hold still, so don't put `wait` before it. If
  something never stops moving it captures anyway after 20 seconds and says
  so. `--no-settle` captures immediately, for catching a transition.
- Screenshots go to the session's `shots/` directory unless `NAME` contains a
  slash. Without a name they are numbered.

## Acting

- **Prefer the keyboard.** Every action is bound in `DEFAULT_KEYS` in
  `src/app/mod.rs`, and `cmd-k` opens the command palette, which lists them
  all: `key cmd-k`, `type <a few letters>`, `key enter`. In the inbox, `down`,
  `up` and `enter` move and open; `cmd-1`…`cmd-5` switch between inbox, files,
  comments, commits and activity; `cmd-w` closes a review. Single-letter keys (`n`,
  `j`, `v`, `c`, …) only fire when no text input has focus.
- **Selectors only find controls**: buttons, inputs, checkboxes and the like.
  Run `find` to see what is there. Inbox rows, file-tree rows, palette entries
  and other plain text are not observable: use the keyboard for those, or
  click coordinates read off a `shot`.
- **A failed selector lists the visible labels**, and `find` gives each
  control's `id:`, which is steadier than a label that contains a count.
- **To comment on a diff line**, `move` to the line then `key c`, or click its
  `label:"Select Modified line N"` gutter button first.
- **After changing code, run `start` again.** It rebuilds and relaunches; the
  running app is still the old binary until then. Session state survives the
  restart unless you pass `--fresh`.

## Setting up state

The session's data is an SQLite file at `<session>/data/ogre.sqlite` (drafts,
visits, viewed files). The CLI works on it when pointed at the same
directory, which is the quickest way to stage a draft comment or check what
the GUI saved:

```sh
export OGRE_DATA_DIR=$($D status | awk '/^data:/ {print $2}')
target/debug/ogre comment 'owner/repo#123' --path src/x.rs --line 3 -m 'draft'
target/debug/ogre drafts 'owner/repo#123'
```

`ogre list`, `show`, `diff` and `files` read a pull request without the GUI at
all (see `ogre --help`).

## When it goes wrong

- `start` fails with the app's last log lines. A missing GitHub token is the
  usual cause: the app reads `OGRE_GITHUB_TOKEN`, `GITHUB_TOKEN`, `GH_TOKEN`,
  or `gh auth token`.
- `no driven app is running`: it was never started, or it crashed. `log` has
  the panic.
- The driver only exists in debug builds with the `driver` cargo feature.
  `start` takes care of both; a release build ignores it.

## Underneath

The driver speaks one command per line over a Unix socket and answers each
with a line of JSON; `drive` is a thin client. The socket path must stay under
about 100 bytes, which is why the session is in `/tmp` and not in a scratch
directory. To run the app by hand:

```sh
GPUI_KIT_DRIVER=socket:/tmp/o.sock GPUI_KIT_DRIVER_SIZE=1200x800 \
  OGRE_DATA_DIR=/tmp/o-data OGRE_CACHE_DIR=/tmp/o-cache target/debug/ogre &
printf 'screenshot /tmp/o.png\n' | nc -U -w 20 /tmp/o.sock
```

`GPUI_KIT_DRIVER=stdin` reads a script from standard input instead and quits
when it ends. Raw `screenshot` images are `scale`× the window size (2× on a
Retina display), so divide by `scale` before clicking.
