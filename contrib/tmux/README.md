# Patches for tmux 3.8

With many panes and a long history, tmux itself is the slowest part of changing a layout. These
patches are independent of this terminal and help with any other too. Each applies with
`patch -p1` to the source of tmux 3.8, in any order.

| patch | what it does |
|---|---|
| `3.8-defer-reflow.patch` | rewraps only what is on the screen when panes change their width, and the older history when something reads it |
| `3.8-faster-resize.patch` | tells a program about its next resize after 100 ms instead of 250 ms |

Time in tmux alone, for a switch between layouts of six panes with a full history (2.1 GHz Xeon):

| `history-limit` | tmux 3.8 | with `3.8-defer-reflow.patch` |
|---:|---:|---:|
| 2,000 | 13.8 ms | 2.0 ms |
| 10,000 | 63.8 ms | 2.0 ms |

`reflow-fuzz STOCK PATCHED --narrow --strict` gives two tmux binaries the same random output,
layouts and resizes, and compares text, colours, screen and cursor. In 90 runs all text was the
same. In one, a pane showed one more line of history above the cursor. tmux counts how many lines
it may bring back when a pane grows, and that count depends on what was rewrapped.

Without `--narrow` it also uses wide characters and tabs. tmux 3.8 garbles some lines with tabs
when it rewraps them, with or without these patches.
