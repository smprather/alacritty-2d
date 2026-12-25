# Build environment for the EL8 binary of Alacritty with the CPU renderer.
# Only the tools are baked in; packaging/el8/build mounts the sources, so the
# image does not go stale when they change. Built from EL8's own userland
# because the glibc 2.28 floor is a property of what we link against.
ARG BASE=almalinux:8.10
FROM ${BASE}

# rustup: a toolchain from rustup. distro: AppStream's rust-toolset.
# host: none here, packaging/el8/build mounts one.
ARG RUST_FROM=rustup
ARG RUST_VERSION=1.92.0

# Networks which intercept TLS need their CA first. The file is empty when
# there is none. The proxy comes from Docker's predefined build args.
COPY extra-ca.crt /etc/pki/ca-trust/source/anchors/extra-ca.crt
RUN update-ca-trust

# PowerTools is "powertools" on Alma and Rocky, and CodeReady Builder on RHEL
# and UBI. scdoc only builds the man pages and is in EPEL, so it may be absent.
RUN dnf install -y dnf-plugins-core \
    && { dnf config-manager --set-enabled powertools \
        || dnf config-manager --set-enabled codeready-builder-for-rhel-8-x86_64-rpms \
        || dnf config-manager --set-enabled ubi-8-codeready-builder-rpms; } \
    && dnf install -y \
        gcc-toolset-14-gcc gcc-toolset-14-gcc-c++ gcc-toolset-14-binutils \
        make pkgconf-pkg-config git file findutils tar gzip xz ncurses \
        cairo-devel pango-devel glib2-devel harfbuzz-devel \
        fontconfig-devel freetype-devel libxcb-devel libX11-devel \
        libXcursor libXi \
        libxkbcommon-devel libxkbcommon-x11-devel \
    && { dnf install -y epel-release && dnf install -y scdoc \
        || echo "no scdoc: the tarball will carry the man page sources"; } \
    && dnf clean all

ENV RUSTUP_HOME=/opt/rustup
RUN set -e; case "${RUST_FROM}" in \
    rustup) \
        curl -fsSL -o /tmp/rustup-init \
            https://static.rust-lang.org/rustup/dist/x86_64-unknown-linux-gnu/rustup-init; \
        chmod +x /tmp/rustup-init; \
        CARGO_HOME=/opt/rust /tmp/rustup-init -y --no-modify-path --profile minimal \
            --default-toolchain "${RUST_VERSION}"; \
        rm /tmp/rustup-init; \
        chmod -R a+rX /opt/rust /opt/rustup ;; \
    distro) dnf install -y rust-toolset && dnf clean all ;; \
    host) ;; \
    *) echo "RUST_FROM must be rustup, distro or host" >&2; exit 1 ;; \
    esac
