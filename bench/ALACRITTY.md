# Comparing Alacritty with xfce4-terminal

One command, on the Ubuntu host:

    bench/compare-terminals

It runs `xfce-ubuntu`, `alacritty-gl` and `alacritty-cpu` interleaved (preset `compare`) and writes
three reports into `results/raw/<time>-compare/`: xfce against each Alacritty, and GL against cpu.
`bench/compare-terminals smoke` is the quick machinery check. Without a CPU renderer yet:

    XTRP_BUILDS="xfce-ubuntu alacritty-gl" bench/compare-terminals smoke

Needs `apt-get install xfce4-terminal` and an Alacritty binary. `XTRP_ALACRITTY` names it (default
`/home/claude/work/vtacritty/target/release/alacritty`). Do not judge speed with a debug binary or on
a busy machine.

## The builds

- `alacritty-gl`: software Mesa (`LIBGL_ALWAYS_SOFTWARE=1`).
- `alacritty-cpu`: the same binary with `[debug] renderer = "cpu"`. A run fails if Alacritty rejects
  the setting, or logs that it started an OpenGL text renderer. Today's binary rejects it.
- `xfce-ubuntu`: `/usr/bin/xfce4-terminal` with the distribution's VTE.

A build in `builds.json` with `"kind": "alacritty"` may add `"env"`, `"config"` (TOML that overrides
the pinned file, `conf/alacritty.toml.in`) and `"reject_log"` (strings that fail the run when logged).
Any config error or unused key fails the run too.

## What is pinned alike, and what differs

Alike: DejaVu Sans Mono 12 at 96 dpi with 10x19 cells, colours, block cursor without blinking, 1000
lines of scrollback, no padding, `TERM=xterm-256color`, the same commands and environment.

Different:

- xfce4-terminal sets `VTE_VERSION`, which programs may act on. Alacritty does not.
- VTE pads by 1 px. At 1920x1080 it has 191x56 cells, Alacritty 192x56. At 120x40 the grids match.
- Fallback fonts and box-drawing glyphs differ (Alacritty draws its own).
- CaskaydiaCove cells are not matched, and it is not installed here: presets `quick`, `full` and
  `rtt-sweep` use it and warn. Use `compare` or `smoke`.
- There is no mutter or marco here, so `compare` runs without a window manager.

## Which numbers compare

| metric | xfce vs Alacritty |
|---|---|
| `total_s`, `elapsed_s`, `drain_s`, `throughput_mb_s`, `frames` | yes (`unicode`, `box-drawing`: fallback and glyph differences are part of the result) |
| `term_cpu_s`, `xserver_cpu_s` | yes; llvmpipe threads count as terminal CPU |
| `vnc_bytes`, `x11_*_bytes` | yes: what goes over the wire |
| `e2e_latency_ms` | yes, as "first VNC update after the key"; it is not pixel-checked |
| `latency_ms` | only where `latency_multi_paint` is 0 for both, and for the pixel-checked tmux-type-load workload. Otherwise it may time the first part of a frame, or an earlier paint |
| `startup_ms` | roughly: time to a mapped window, not to the first text |
| `damage_area_px` | roughly: what each toolkit declares, not what changed |
| `damage_events`, `vnc_updates`, `vnc_rects`, `x11_requests`, `x11_replies`, `startup_x11_replies` | no: they count how each toolkit splits its work |

Between `alacritty-gl` and `alacritty-cpu` all of these compare, with the same `latency_ms` caveat.
In reports between terminals, "Regressions" only means "worse than the base".
