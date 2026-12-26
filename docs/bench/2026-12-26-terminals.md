# Alacritty on software OpenGL, alacritty-2d and gnome-terminal

Measured 2026-12-25 and 26 on a two-core Ubuntu 24.04 VM (Xeon, 2.1 GHz) without a GPU. The harness is on branch
`bench-xtrp`: `bench/frontpage run --out DIR`, then `bench/frontpage-report DIR --out DIR2`. Its raw records are in
`results/frontpage` there. 162 runs, three per figure; none failed and every key got a visible answer.

**Bold** is clearly best: more than 5% ahead of both others, and none of its runs overlaps one of theirs.

![Time from key to screen](2026-12-26-terminals-light.svg)

## Over NX

Open-source nxagent, the closest stand-in for NoMachine; 25 ms network round trip included.

| | Alacritty, software OpenGL | alacritty-2d | gnome-terminal |
|---|---:|---:|---:|
| Type a key, logs ticking in two panes (ms) | 89 | **28** | 40 |
| Type a key while another pane floods (ms) | 287 | **33** | 47 |
| Scroll one line in less (ms) | 234 | **30** | 44 |
| Switch the tmux layout (ms) | 323 | 65 | 59 |
| Zoom a pane (ms) | 150 | **45** | 66 |
| Unzoom it (ms) | 347 | **60** | 88 |
| Drag a pane border: how far it trails (ms) | 767 | **69** | 84 |
| Terminal CPU while a pane floods (% of a core) | 26 | **5.0** | 16 |
| Display server CPU while a pane floods (% of a core) | 23 | **11** | 44 |
| Data sent while a pane floods (kB/s) | 902 | **30** | 168 |
| Data sent per layout switch (kB) | 252 | 3.0 | 3.4 |
| `cat` a 60 MB file (MB/s, more is better) | 41 | **57** | 34 |
| The same in one half of tmux (MB/s, more is better) | 6.9 | 9.5 | 9.4 |
| 2,000 scroll steps in nvim (s) | 0.71 | 0.50 | 0.41 |
| Window on screen after start (ms) | 152 | **60** | 208 |
| Memory (MB) | 139 | **30** | 38 |

<details><summary>Lowest and highest of the runs</summary>

| | Alacritty, software OpenGL | alacritty-2d | gnome-terminal |
|---|---:|---:|---:|
| Type a key, logs ticking in two panes (ms) | 85 to 180 | 28 to 28 | 38 to 42 |
| Type a key while another pane floods (ms) | 263 to 317 | 32 to 34 | 44 to 51 |
| Scroll one line in less (ms) | 225 to 292 | 30 to 30 | 42 to 44 |
| Switch the tmux layout (ms) | 165 to 364 | 61 to 68 | 58 to 65 |
| Zoom a pane (ms) | 135 to 152 | 44 to 47 | 62 to 67 |
| Unzoom it (ms) | 152 to 413 | 59 to 64 | 84 to 102 |
| Drag a pane border: how far it trails (ms) | 740 to 926 | 61 to 70 | 74 to 97 |
| Terminal CPU while a pane floods (% of a core) | 26 to 27 | 4.7 to 5.3 | 16 to 19 |
| Display server CPU while a pane floods (% of a core) | 22 to 23 | 10 to 11 | 44 to 49 |
| Data sent while a pane floods (kB/s) | 876 to 920 | 28 to 30 | 162 to 169 |
| Data sent per layout switch (kB) | 247 to 274 | 2.7 to 3.6 | 3.4 to 3.5 |
| `cat` a 60 MB file (MB/s, more is better) | 30 to 41 | 53 to 59 | 33 to 44 |
| The same in one half of tmux (MB/s, more is better) | 5.7 to 7.6 | 8.5 to 10 | 8.9 to 9.6 |
| 2,000 scroll steps in nvim (s) | 0.61 to 0.92 | 0.41 to 0.58 | 0.39 to 0.46 |
| Window on screen after start (ms) | 149 to 156 | 57 to 67 | 173 to 244 |
| Memory (MB) | 139 to 139 | 30 to 30 | 37 to 38 |

</details>

## Over TigerVNC

Same machine, no network delay.

| | Alacritty, software OpenGL | alacritty-2d | gnome-terminal |
|---|---:|---:|---:|
| Type a key, logs ticking in two panes (ms) | 12 | **1.1** | 14 |
| Type a key while another pane floods (ms) | 36 | **3.2** | 9.1 |
| Scroll one line in less (ms) | 23 | **2.6** | 8.3 |
| Switch the tmux layout (ms) | 82 | 22 | 22 |
| Zoom a pane (ms) | 46 | **13** | 39 |
| Unzoom it (ms) | 80 | **18** | 52 |
| Drag a pane border: how far it trails (ms) | 122 | **22** | 65 |
| Terminal CPU while a pane floods (% of a core) | 103 | **5.7** | 16 |
| Display server CPU while a pane floods (% of a core) | 40 | **22** | 55 |
| Data sent while a pane floods (kB/s) | 2,888 | **1,923** | 3,175 |
| Data sent per layout switch (kB) | 362 | 354 | **333** |
| `cat` a 60 MB file (MB/s, more is better) | 52 | **64** | 46 |
| The same in one half of tmux (MB/s, more is better) | 6.5 | **10** | 9.2 |
| 2,000 scroll steps in nvim (s) | 0.43 | 0.48 | 0.38 |
| Window on screen after start (ms) | 121 | **52** | 173 |
| Memory (MB) | 139 | **30** | 38 |

<details><summary>Lowest and highest of the runs</summary>

| | Alacritty, software OpenGL | alacritty-2d | gnome-terminal |
|---|---:|---:|---:|
| Type a key, logs ticking in two panes (ms) | 11 to 15 | 0.99 to 1.1 | 13 to 15 |
| Type a key while another pane floods (ms) | 30 to 46 | 2.6 to 3.6 | 8.7 to 9.2 |
| Scroll one line in less (ms) | 22 to 27 | 2.4 to 2.6 | 8.1 to 8.8 |
| Switch the tmux layout (ms) | 61 to 102 | 20 to 24 | 19 to 23 |
| Zoom a pane (ms) | 37 to 53 | 11 to 14 | 38 to 43 |
| Unzoom it (ms) | 76 to 85 | 16 to 22 | 48 to 62 |
| Drag a pane border: how far it trails (ms) | 117 to 132 | 18 to 46 | 56 to 67 |
| Terminal CPU while a pane floods (% of a core) | 102 to 103 | 5.1 to 6.4 | 16 to 17 |
| Display server CPU while a pane floods (% of a core) | 39 to 40 | 20 to 23 | 53 to 60 |
| Data sent while a pane floods (kB/s) | 2,885 to 3,259 | 1,877 to 1,951 | 3,173 to 3,300 |
| Data sent per layout switch (kB) | 360 to 362 | 354 to 354 | 333 to 333 |
| `cat` a 60 MB file (MB/s, more is better) | 51 to 54 | 64 to 65 | 32 to 48 |
| The same in one half of tmux (MB/s, more is better) | 6.4 to 7.2 | 9.8 to 10 | 9.0 to 9.5 |
| 2,000 scroll steps in nvim (s) | 0.39 to 0.44 | 0.41 to 0.61 | 0.37 to 0.49 |
| Window on screen after start (ms) | 117 to 136 | 47 to 58 | 167 to 183 |
| Memory (MB) | 139 to 139 | 29 to 30 | 38 to 38 |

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
  older one, not tested. Alacritty is 407c3980, the commit this fork is based on, with Mesa 25.2.8. alacritty-2d is b43a76ff.
  The others are TigerVNC 1.13.1 and nvim 0.9.5.

## How to read the rows

- Keys come slowly, 500 to 800 ms apart, so that each terminal has finished one before the next. With faster keys Alacritty
  fell behind over NX, and late paints passed for quick answers.
- Typing and scrolling: from the key to the first paint after which the pixels of that pane have changed. Layouts and
  zoom: to the last paint, the redraw of the program in the pane included.
- Over NX the time ends when the picture is on the viewer's screen. Over TigerVNC it ends when the terminal's
  window has changed on the server.
- "While a pane floods": one pane prints 2,000 lines a second and another ticks, while keys are typed in a third.
- Border drag: from the last mouse move to the last paint, after a 20-cell drag at 60 moves a second.
