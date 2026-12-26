# alacritty-2d

A fork of Alacritty that draws text on the CPU, for machines without a GPU that are seen through
a remote desktop. https://github.com/smprather/alacritty-2d

## Install

Unpack anywhere and put `bin/` in `PATH`. Copy `share/terminfo/*` to
`~/.terminfo/` for hosts that lack the `alacritty` entry.

To see whether it works in a session of yours, such as NoMachine's, run
`bin/session-check` in it. It lists the X server's extensions, asks for a few
mouse and keyboard steps, and saves the result to `session-check.txt`.

The CPU renderer is the default wherever there is an X11 display. To use OpenGL, put this in
`~/.config/alacritty/alacritty.toml`:

    [debug]
    renderer = "glsl3"

A script that starts the terminal should name itself, so that the
`SpawnNewInstance` action goes through it too. The variable is not passed on to the shell:

    export ALACRITTY_LAUNCHER=/path/to/this-script
    exec /path/to/alacritty "$@"

## Needed on RHEL 8

    dnf install cairo pango glib2 fontconfig freetype libxcb libX11 \
        libX11-xcb libXcursor libXi libxkbcommon libxkbcommon-x11 \
        dejavu-sans-mono-fonts

The X libraries from libX11 to libxkbcommon-x11 are opened at run time, so
`ldd` does not list them. No libGL or EGL is needed. For CJK text and colour
emoji, add fonts which cover them (for example
google-noto-sans-cjk-ttc-fonts and google-noto-emoji-color-fonts).

## Needed on Ubuntu

    sudo apt install libcairo2 libpango-1.0-0 libpangocairo-1.0-0 libfontconfig1 libfreetype6 \
        libxcb1 libx11-6 libx11-xcb1 libxcursor1 libxi6 libxkbcommon0 libxkbcommon-x11-0 \
        fonts-dejavu-core

## Limits

- X11 only. Wayland is left out of this build (XWayland works).
- RHEL 8: its cairo 1.15 cuts glyphs a little differently from newer versions,
  depending on which glyphs are sent together. With subpixel antialiasing a
  pixel at a glyph's edge can differ from a full repaint until the line is
  drawn again (seen up to 25 of 255 in one channel). Without it, random tests
  found no difference.
- The VTE drawing code is LGPL 3 and linked statically: whoever gets the binary
  must be able to get the sources and rebuild it.
