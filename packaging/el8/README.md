# Building alacritty-2d for RHEL 8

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
