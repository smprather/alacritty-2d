# Alacritty with the CPU renderer on RHEL 8

## Build

From the top of the repository, on any machine with Docker:

    packaging/el8/build

The tarball is written to `dist/`. The build runs in an AlmaLinux 8.10 image
with gcc-toolset-14 and Rust from rustup; crates and objects are kept in
`~/.cache/alacritty-el8`.

Restricted networks:

    HTTPS_PROXY=http://proxy:3128 packaging/el8/build --ca corporate-ca.pem
    packaging/el8/build --network host          # proxy listening on 127.0.0.1
    packaging/el8/build --rust distro           # no rustup: AppStream's Rust
    packaging/el8/build --rust /path/toolchain  # or a toolchain of your own
    packaging/el8/build --vendor ~/vendor       # crates gathered beforehand

`--vendor` fills the directory with the host's cargo if it is missing, then
builds offline. On a machine with no network at all, carry the image over with
`docker save` and `docker load` and add `--no-image`. `--base` takes a Rocky or
UBI 8 image instead; UBI may lack some -devel packages without a subscription.

Where Docker Hub cannot be reached but repo.almalinux.org can, make the base
image from AlmaLinux's signed packages first (as root, with dnf and gpg):

    packaging/el8/make-base
    packaging/el8/build --base almalinux-repo:8.10

The build ends with `packaging/el8/check`, which fails if the binary needs
anything newer than EL8's glibc 2.28 and GCC 8 libstdc++, has a symbol EL8's
libraries do not provide, or links a GPU library.

## Install

Unpack anywhere and put `bin/` in `PATH`. Copy `share/terminfo/*` to
`~/.terminfo/` for hosts that lack the `alacritty` entry.

To see whether it works in a session of yours, such as NoMachine's, run
`bin/session-check` in it. It lists the X server's extensions, asks for a few
mouse and keyboard steps, and saves the result to `session-check.txt`.

The OpenGL renderer is still the default. Without a GPU, put this in
`~/.config/alacritty/alacritty.toml`:

    [debug]
    renderer = "cpu"

## Needed on the target

    dnf install cairo pango glib2 fontconfig freetype libxcb libX11 \
        libX11-xcb libXcursor libXi libxkbcommon libxkbcommon-x11 \
        dejavu-sans-mono-fonts

The X libraries from libX11 to libxkbcommon-x11 are opened at run time, so
`ldd` does not list them. No libGL or EGL is needed. For CJK text and colour
emoji, add fonts which cover them (for example
google-noto-sans-cjk-ttc-fonts and google-noto-emoji-color-fonts).

## Limits

- X11 only. Wayland is left out of this build (XWayland works).
- EL8's cairo 1.15 cuts glyphs a little differently from newer versions,
  depending on which glyphs are sent together. With subpixel antialiasing a
  pixel at a glyph's edge can differ from a full repaint until the line is
  drawn again (seen up to 25 of 255 in one channel). Without it, random tests
  found no difference.
- The VTE drawing code is LGPL 3 and linked statically: whoever gets the binary
  must be able to get the sources and rebuild it.
