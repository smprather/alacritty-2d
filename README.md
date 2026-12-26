# alacritty-2d

> [!NOTE]
> **alacritty-2d** is an experimental fork of [Alacritty](https://github.com/alacritty/alacritty),
> not affiliated with the Alacritty project. It adds a CPU renderer for X11 built on VTE's
> Cairo/Pango drawing code, for machines without a GPU that are used through remote desktops
> (TigerVNC, NoMachine). It is the default with an X11 display, and loads no OpenGL.
>
> Status: work in progress, but the CPU renderer draws, scrolls by copying (tmux panes included)
> and repaints only the cells that changed. Configuration can also be written in Lua: see [`docs/lua.md`](docs/lua.md).
> It builds for and runs on RHEL 8: see [`packaging`](packaging/README.md). It also starts on X
> servers without XInput 2, as NX servers can be. Benchmarks: [`docs/bench`](docs/bench). Design: [`vtedraw/CONTRACT.md`](vtedraw/CONTRACT.md).
>
> `vtedraw/vte/` holds unmodified files from VTE 0.84.2 (LGPL-3.0-or-later; see the `COPYING`
> files there). Everything else keeps Alacritty's Apache-2.0/MIT terms. Report bugs in this
> fork here, not upstream.

## How it compares

On a machine without a GPU, seen through a remote desktop, with five or six panes in tmux:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/bench/2026-12-26-terminals-dark.svg">
  <img alt="Time from key to screen in tmux, over NX and TigerVNC, for Alacritty on software OpenGL, gnome-terminal and alacritty-2d. The numbers are in docs/bench/2026-12-26-terminals.md." src="docs/bench/2026-12-26-terminals-light.svg" width="600">
</picture>

What it costs while one pane pours out 2,000 lines a second and you type in another:

| | Alacritty, software OpenGL | alacritty-2d | gnome-terminal |
|---|---:|---:|---:|
| NX: terminal CPU, % of a core | 26 | **5.6** | 18 |
| TigerVNC: terminal CPU, % of a core | 101 | **6.5** | 18 |
| NX: display server CPU, % of a core | 24 | **12** | 48 |
| TigerVNC: display server CPU, % of a core | 41 | **23** | 64 |
| NX: data sent, kB/s | 889 | **29** | 164 |
| TigerVNC: data sent, kB/s | 2,793 | **1,940** | 3,231 |
| TigerVNC: memory, MB | 140 | **29** | 38 |
| TigerVNC: window on screen after start, ms | 133 | **51** | 192 |

**Bold** is clearly best: more than 5% ahead, and none of its three runs overlaps another terminal's.

- **Not faster everywhere.** Its lead over gnome-terminal in switching tmux layouts is within the noise, and
  scrolling in nvim is slightly slower than there.
- **Zoom over NX:** two of the three runs of Alacritty failed, as nothing appeared within 1.5 seconds, so its
  figure is from one run.
- **Same conditions.** DejaVu Sans Mono 12, grayscale antialiasing, slight hinting, 10x19 pixel cells, 191x56
  cells in a 1920x1080 window, same colours and scrollback. Alacritty and alacritty-2d draw the test page
  identically, to the pixel. gnome-terminal differs slightly in how it blends the edges of letters.
- **Real NoMachine is not tested.** NX here is the open-source nxagent 3.5.99, over a simulated 25 ms round trip.
  Unmodified Alacritty does not start on it, so there it runs with this fork's input fallback added.
- **Versions.** Alacritty 407c3980, which this fork is based on, on Mesa's llvmpipe; gnome-terminal 3.52 with
  VTE 0.76 (Ubuntu 24.04). Two cores at 2.1 GHz: software OpenGL uses every core it gets, so more cores will help it.

[All results, ranges and method](docs/bench/2026-12-26-terminals.md)

**With a long tmux history, tmux itself is the slowest part** of a layout change, in any terminal:
[patches for tmux 3.8](contrib/tmux/README.md) take that from 64 to 2 ms with 10,000 lines in each of six panes.

---

The rest of this page is Alacritty's own README.

<p align="center">
    <img width="200" alt="Alacritty Logo" src="https://raw.githubusercontent.com/alacritty/alacritty/master/extra/logo/compat/alacritty-term%2Bscanlines.png">
</p>

<h1 align="center">Alacritty - A fast, cross-platform, OpenGL terminal emulator</h1>

<p align="center">
  <img alt="Alacritty - A fast, cross-platform, OpenGL terminal emulator"
       src="https://raw.githubusercontent.com/alacritty/alacritty/master/extra/promo/alacritty-readme.png">
</p>

## About

Alacritty is a modern terminal emulator that comes with sensible defaults, but
allows for extensive [configuration](#configuration). By integrating with other
applications, rather than reimplementing their functionality, it manages to
provide a flexible set of [features](./docs/features.md) with high performance.
The supported platforms currently consist of BSD, Linux, macOS and Windows.

The software is considered to be at a **beta** level of readiness; there are
a few missing features and bugs to be fixed, but it is already used by many as
a daily driver.

Precompiled binaries are available from the [GitHub releases page](https://github.com/alacritty/alacritty/releases).

Join [`#alacritty`] on libera.chat if you have questions or looking for a quick help.

[`#alacritty`]: https://web.libera.chat/gamja/?channels=#alacritty

## Features

You can find an overview over the features available in Alacritty [here](./docs/features.md).

## Further information

- [Announcing Alacritty, a GPU-Accelerated Terminal Emulator](https://jwilm.io/blog/announcing-alacritty/) January 6, 2017
- [A talk about Alacritty at the Rust Meetup January 2017](https://www.youtube.com/watch?v=qHOdYO3WUTk) January 19, 2017
- [Alacritty Lands Scrollback, Publishes Benchmarks](https://jwilm.io/blog/alacritty-lands-scrollback/) September 17, 2018

## Installation

Alacritty can be installed by using various package managers on Linux, BSD,
macOS and Windows.

Prebuilt binaries for macOS and Windows can also be downloaded from the
[GitHub releases page](https://github.com/alacritty/alacritty/releases).

For everyone else, the detailed instructions to install Alacritty can be found
[here](INSTALL.md).

### Requirements

- At least OpenGL ES 2.0
- [Windows] ConPTY support (Windows 10 version 1809 or higher)

## Configuration

You can find the documentation for Alacritty's configuration in `man 5
alacritty`, or by looking at [the website] if you do not have the manpages
installed.

[the website]: https://alacritty.org/config-alacritty.html

Alacritty doesn't create the config file for you, but it looks for one in the
following locations:

1. `$XDG_CONFIG_HOME/alacritty/alacritty.toml`
2. `$XDG_CONFIG_HOME/alacritty.toml`
3. `$HOME/.config/alacritty/alacritty.toml`
4. `$HOME/.alacritty.toml`
5. `/etc/alacritty/alacritty.toml`

The configuration can also be written [in Lua](docs/lua.md).

On Windows, the config file will be looked for in:

* `%APPDATA%\alacritty\alacritty.toml`

## Contributing

A guideline about contributing to Alacritty can be found in the
[`CONTRIBUTING.md`](CONTRIBUTING.md) file.

## FAQ

**_Is it really the fastest terminal emulator?_**

Benchmarking terminal emulators is complicated. Alacritty uses
[vtebench](https://github.com/alacritty/vtebench) to quantify terminal emulator
throughput and manages to consistently score better than the competition using
it. If you have found an example where this is not the case, please report a
bug.

Other aspects like latency or framerate and frame consistency are more difficult
to quantify. Some terminal emulators also intentionally slow down to save
resources, which might be preferred by some users.

If you have doubts about Alacritty's performance or usability, the best way to
quantify terminal emulators is always to test them with **your** specific
usecases.

**_Why isn't feature X implemented?_**

Alacritty has many great features, but not every feature from every other
terminal. This could be for a number of reasons, but sometimes it's just not a
good fit for Alacritty. This means you won't find things like tabs or splits
(which are best left to a window manager or [terminal multiplexer][tmux]) nor
niceties like a GUI config editor.

[tmux]: https://github.com/tmux/tmux

## License

Alacritty is released under the [Apache License, Version 2.0].

[Apache License, Version 2.0]: https://github.com/alacritty/alacritty/blob/master/LICENSE-APACHE
