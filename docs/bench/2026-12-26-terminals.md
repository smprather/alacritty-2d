# Alacritty on software OpenGL, alacritty-2d and gnome-terminal

Measured 2026-12-26 on a two-core Ubuntu 24.04 VM (Xeon, 2.1 GHz) without a GPU. The harness is on branch
`bench-xtrp`: `bench/frontpage run --out DIR`, then `bench/frontpage-report DIR --out DIR2`. Its raw records are in
`results/frontpage` there. 180 runs, three per figure. Two failed, both of Alacritty zooming over NX, where nothing
was painted within 1.5 seconds: its zoom and unzoom figures there are from one run. Three of its 108 keys for
layouts and windows over NX got no visible answer in time either.

**Bold** is clearly best: more than 5% ahead of both others, and none of its runs overlaps one of theirs.

![Time from key to screen](2026-12-26-terminals-light.svg)

## Over NX

Open-source nxagent, the closest stand-in for NoMachine; 25 ms network round trip included.

| | Alacritty, software OpenGL | alacritty-2d | gnome-terminal |
|---|---:|---:|---:|
| Type a key, logs ticking in two panes (ms) | 166 | **28** | 41 |
| Type a key while another pane floods (ms) | 287 | **33** | 48 |
| Scroll one line in less (ms) | 164 | **30** | 43 |
| Switch the tmux layout (ms) | 240 | 54 | 61 |
| Switch to another tmux window (ms) | 149 | 48 | 55 |
| Zoom a pane (ms) | 416 | **48** | 66 |
| Unzoom it (ms) | 268 | **62** | 89 |
| Drag a pane border: how far it trails (ms) | 695 | **71** | 87 |
| Terminal CPU while a pane floods (% of a core) | 26 | **5.6** | 18 |
| Display server CPU while a pane floods (% of a core) | 24 | **12** | 48 |
| Data sent while a pane floods (kB/s) | 889 | **29** | 164 |
| Data sent per layout switch (kB) | 249 | 3.3 | 3.8 |
| `cat` a 60 MB file (MB/s, more is better) | 32 | **47** | 33 |
| The same in one half of tmux (MB/s, more is better) | 6.0 | 9.1 | 8.9 |
| 2,000 scroll steps in nvim (s) | 0.81 | 0.56 | 0.43 |
| Window on screen after start (ms) | 153 | **69** | 203 |
| Memory (MB) | 140 | **29** | 38 |

<details><summary>Lowest and highest of the runs</summary>

| | Alacritty, software OpenGL | alacritty-2d | gnome-terminal |
|---|---:|---:|---:|
| Type a key, logs ticking in two panes (ms) | 87 to 187 | 28 to 28 | 40 to 41 |
| Type a key while another pane floods (ms) | 268 to 312 | 33 to 35 | 47 to 52 |
| Scroll one line in less (ms) | 140 to 196 | 30 to 30 | 42 to 46 |
| Switch the tmux layout (ms) | 179 to 280 | 54 to 58 | 57 to 65 |
| Switch to another tmux window (ms) | 126 to 150 | 46 to 53 | 51 to 56 |
| Zoom a pane (ms) | 416 to 416 | 43 to 48 | 63 to 74 |
| Unzoom it (ms) | 268 to 268 | 48 to 66 | 83 to 110 |
| Drag a pane border: how far it trails (ms) | 692 to 787 | 61 to 72 | 77 to 88 |
| Terminal CPU while a pane floods (% of a core) | 25 to 26 | 5.0 to 5.7 | 18 to 19 |
| Display server CPU while a pane floods (% of a core) | 23 to 24 | 11 to 12 | 48 to 50 |
| Data sent while a pane floods (kB/s) | 879 to 908 | 28 to 29 | 153 to 165 |
| Data sent per layout switch (kB) | 243 to 260 | 2.8 to 3.5 | 3.4 to 4.1 |
| `cat` a 60 MB file (MB/s, more is better) | 30 to 40 | 47 to 55 | 25 to 43 |
| The same in one half of tmux (MB/s, more is better) | 5.7 to 7.4 | 7.3 to 9.9 | 8.2 to 9.5 |
| 2,000 scroll steps in nvim (s) | 0.69 to 0.83 | 0.46 to 0.63 | 0.41 to 0.46 |
| Window on screen after start (ms) | 150 to 160 | 55 to 76 | 187 to 220 |
| Memory (MB) | 140 to 140 | 29 to 29 | 38 to 38 |

</details>

## Over TigerVNC

Same machine, no network delay.

| | Alacritty, software OpenGL | alacritty-2d | gnome-terminal |
|---|---:|---:|---:|
| Type a key, logs ticking in two panes (ms) | 15 | **1.1** | 13 |
| Type a key while another pane floods (ms) | 43 | **3.7** | 17 |
| Scroll one line in less (ms) | 26 | **2.6** | 10 |
| Switch the tmux layout (ms) | 66 | 19 | 20 |
| Switch to another tmux window (ms) | 55 | **8.8** | 12 |
| Zoom a pane (ms) | 41 | **14** | 42 |
| Unzoom it (ms) | 78 | **16** | 38 |
| Drag a pane border: how far it trails (ms) | 117 | **36** | 55 |
| Terminal CPU while a pane floods (% of a core) | 101 | **6.5** | 18 |
| Display server CPU while a pane floods (% of a core) | 41 | **23** | 64 |
| Data sent while a pane floods (kB/s) | 2,793 | **1,940** | 3,231 |
| Data sent per layout switch (kB) | 361 | 363 | **333** |
| `cat` a 60 MB file (MB/s, more is better) | 50 | **62** | 33 |
| The same in one half of tmux (MB/s, more is better) | 6.5 | 8.9 | 9.3 |
| 2,000 scroll steps in nvim (s) | 0.40 | 0.50 | 0.38 |
| Window on screen after start (ms) | 133 | **51** | 192 |
| Memory (MB) | 140 | **29** | 38 |

<details><summary>Lowest and highest of the runs</summary>

| | Alacritty, software OpenGL | alacritty-2d | gnome-terminal |
|---|---:|---:|---:|
| Type a key, logs ticking in two panes (ms) | 13 to 17 | 1.0 to 1.4 | 11 to 13 |
| Type a key while another pane floods (ms) | 37 to 49 | 3.2 to 3.9 | 9.2 to 19 |
| Scroll one line in less (ms) | 24 to 27 | 2.1 to 2.9 | 8.4 to 10 |
| Switch the tmux layout (ms) | 48 to 74 | 17 to 19 | 18 to 22 |
| Switch to another tmux window (ms) | 35 to 73 | 8.8 to 9.7 | 12 to 12 |
| Zoom a pane (ms) | 34 to 45 | 12 to 14 | 39 to 43 |
| Unzoom it (ms) | 67 to 87 | 14 to 21 | 24 to 50 |
| Drag a pane border: how far it trails (ms) | 108 to 132 | 26 to 36 | 55 to 58 |
| Terminal CPU while a pane floods (% of a core) | 99 to 102 | 5.8 to 7.2 | 17 to 18 |
| Display server CPU while a pane floods (% of a core) | 40 to 42 | 22 to 25 | 62 to 64 |
| Data sent while a pane floods (kB/s) | 2,781 to 2,935 | 1,903 to 1,953 | 3,199 to 3,283 |
| Data sent per layout switch (kB) | 359 to 362 | 363 to 364 | 333 to 333 |
| `cat` a 60 MB file (MB/s, more is better) | 47 to 53 | 58 to 63 | 31 to 43 |
| The same in one half of tmux (MB/s, more is better) | 6.3 to 7.0 | 8.7 to 9.4 | 8.5 to 9.5 |
| 2,000 scroll steps in nvim (s) | 0.39 to 0.42 | 0.47 to 0.51 | 0.38 to 0.46 |
| Window on screen after start (ms) | 117 to 159 | 46 to 63 | 169 to 223 |
| Memory (MB) | 138 to 140 | 29 to 29 | 38 to 38 |

</details>

## What was made equal

- Font: DejaVu Sans Mono 12, one fontconfig file for all: grayscale antialiasing, slight hinting, no subpixels.
- Grid: 10x19 pixel cells, 191x56 of them in a 1920x1080 window without a window manager. VTE pads its grid by one
  pixel, so both Alacrittys do too.
- Colours, 1,000 lines of scrollback, block cursor without blinking; no menu, scroll bar, header bar or bell.
- The same tmux 3.4 scenes, of a fixed 190x55 cells, the same text in them and the same keys.
- The terminals ran back to back for each test, in an order that rotated from round to round.

Screenshots of the same page of text were compared first, over TigerVNC: Alacritty and alacritty-2d were identical in every pixel.
gnome-terminal differed in 27,081 of 2 million, by at most 102 of 255: the same letter shapes with their edges blended
a little differently. Over NX, Alacritty's picture is also slightly blurred, because NX sends its frames as JPEG images.

## What was not equal, or not tested

- **Real NoMachine is not tested.** NX is the open-source nxagent and nxproxy 3.5.99 (link `adsl`, pack `16m-jpeg-9`), with a
  relay between them that adds a 25 ms round trip. NoMachine's own agent and codecs may behave differently.
- **Unmodified Alacritty does not start on that nxagent**, which lacks XInput 2. For NX it was built from the same
  source with this fork's patched winit, which adds the fallback and nothing to the drawing. TigerVNC ran it unmodified.
- **Two cores.** llvmpipe spreads its drawing over every core, and here it shares two with the display server, tmux
  and the viewer. On a machine with many free cores Alacritty will do better than this, at the cost of using them.
- **Versions.** gnome-terminal is 3.52.0 with VTE 0.76.0 and GTK 3.24.41, as Ubuntu 24.04 ships it. RHEL 8 has an
  older one, not tested. Alacritty is 407c3980, the commit this fork is based on, with Mesa 25.2.8. alacritty-2d is 2026.12.1.
  The others are TigerVNC 1.13.1 and nvim 0.9.5.

## How to read the rows

- Keys come slowly, 500 to 800 ms apart, so that each terminal has finished one before the next. With faster keys Alacritty
  fell behind over NX, and late paints passed for quick answers.
- Typing and scrolling: from the key to the first paint after which the pixels of that pane have changed. Layouts and
  zoom: to the last paint, the redraw of the program in the pane included.
- Over NX the time ends when the picture is on the viewer's screen. Over TigerVNC it ends when the terminal's
  window has changed on the server.
- "While a pane floods": one pane prints 2,000 lines a second and another ticks, while keys are typed in a third.
- Another tmux window: two windows of six panes each, going back and forth between them.
- Border drag: from the last mouse move to the last paint, after a 20-cell drag at 60 moves a second.
