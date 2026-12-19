# Driving the GUI

To see a UI change working, drive the real app instead of guessing from the
code. `.agents/skills/drive-gui/drive` builds Ogre with the in-process
`gpui-kit` driver, runs it off screen with throwaway state, and clicks, types
and takes screenshots in it:

```sh
D=.agents/skills/drive-gui/drive
$D start 'owner/repo#123'   # or no argument, for the inbox
$D shot before              # prints a PNG path; image pixels are click coordinates
$D key cmd-4
$D find                     # the controls on screen, with ids and positions
$D stop
```

Read `.agents/skills/drive-gui/SKILL.md` before the first use: it covers the
commands, what selectors can and cannot find, and how to stage state.

## Don't touch the real world

The driven app acts with the user's GitHub credentials. Submitting a review
(`cmd-shift-enter`, `cmd-shift-a`, `cmd-shift-x`, the Review button, "Submit
now" on a comment) and resolving or unresolving a thread write to GitHub for
real. Don't do either unless the user asked for it on that specific pull
request. `cmd-shift-o` opens the user's browser. Draft comments, viewed marks
and read state are local to the driven session.

## Without the GUI

For reading or acting on pull requests rather than testing the UI, the CLI is
simpler: `ogre list`, `show`, `diff`, `files`, `comment`, `drafts`, `submit`,
`note`, `notes`, `seen` (see `ogre --help`).
