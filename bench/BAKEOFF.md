# The bake-off: VTE 0.84.2 builds against Alacritty's CPU renderer

Native, on the Ubuntu host.

    bench/build-bakeoff vte vte084               # the repo's VTE, then xfce4-terminal 1.0.4 on it
    bench/build-bakeoff <tree> vte084opt         # an optimised VTE: that is all it takes to add it
    bench/bakeoff                                # measure whatever is built, write one summary
    bench/bakeoff --gl                           # with alacritty-gl as well
    bench/bakeoff bakeoff-smoke                  # does everything work? not for timings
    bench/bakeoff --check-echo                   # does latency_ms time a visible change?
    bench/bakeoff --iterations 4                 # more runs, when a row is close
    bench/bakeoff --workload tmux-zoom           # only this workload (repeatable)
    bench/bakeoff --build alacritty-cpu          # only this build (repeatable)
    bench/bakeoff --report results/raw/<run>     # rewrite a summary

`--workload` keeps the preset's displays and iterations and runs only the named workloads, which
may be any in `workloads.py`. `--build` replaces the list of builds with the named ones, from
`builds.json`.

Run it on an idle machine. It warns, on screen and at the top of the summary, when other processes
use more than 10% of the CPUs, measured for 3 seconds before and after the run. The load average is
printed but not judged, as it still counts work that has ended. The summary is
`results/raw/<time>-bakeoff/bakeoff.md`.

## What is built

`build-bakeoff` installs into `/home/claude/work/bake-build/<name>` (`--root`, `$XTRP_BAKE_ROOT`).
It copies the source tree first, records its git commit in `bake-info.json`, and checks that the
binary loads its own libvte through `RUNPATH`. The meson options are those of `build/build-vte.sh`
(release, so `-O3`; GTK3 only; ICU off, so UTF-8 only; fmt, simdutf and fast_float from the pinned
tarballs). lz4 is Ubuntu's shared library. The compiler is GCC 14, which VTE 0.84 needs
(`std::out_ptr`); `CC`, `CXX` and `CXXFLAGS` are honoured and recorded.

The repo's `vte/` is 0.84.2 with the EL8 portability patches and no performance work.

The builds are `xfce-vte084`, `xfce-vte084-opt` (`$XTRP_VTE084` and `$XTRP_VTE084OPT` name other
build directories), `alacritty-cpu` and `alacritty-gl` (`$XTRP_ALACRITTY`). One that is not there is
skipped with a message. Alacritty is not built here: the summary shows its checkout's commit and the
binary's date and sha1, and a binary older than the checkout does not contain that commit.

## The workloads

The many-pane ones come first: this is daily use. All run tmux on a private `-L xtrp-*` socket, with
a window of 190x55 whatever the terminal's grid, so tmux sends every terminal the same layouts.

| workload | what happens | what to read |
|---|---|---|
| **tmux-5pane-type** | typing in a shell pane; nvim, a log ticking twice a second, a second shell, a narrow idle pane | `latency_ms` |
| **tmux-5pane-load** | the same, the narrow pane flooded with compiler output at 2000 lines a second | `latency_ms`, CPU, bytes |
| **tmux-5pane-scroll** | `less` paging one line per key in one pane while two logs tick | `latency_ms`, `complete_ms`, CPU, bytes |
| **tmux-layout-switch** | six full panes; each key selects the next of main-vertical, main-horizontal, tiled, even-horizontal and two custom layouts | `complete_ms`, CPU, bytes |
| **tmux-zoom** | six panes of full-screen programs; prefix z zooms and unzooms the narrowest and the largest | ZOOM and UNZOOM `complete_ms`, CPU, bytes |
| **tmux-border-drag** | a real mouse drag (XTEST) of a pane border, mouse mode on: 20 cells at 60 moves a second, six times | `drag_lag_ms`, CPU, bytes |

The drag is checked: the run fails unless tmux's pane width changed by exactly 20 cells. Its panes
hold static text. A program that redraws on a resize would add tmux's own delay (it holds a pane's
new size back for up to 250 ms) to every terminal alike. Redraws are also paced by tmux during a
drag, so compare terminals with each other and do not read the lag as the terminal's alone.

### tmux-zoom

The keys are those a user types: C-b, then z, sent with XTEST to the terminal's window and handled
by tmux's own binding (`resize-pane -Z`). C-b is sent 30 ms ahead and not timed; times start at z.
The layout has two wide panes on the left, three in the middle and a 22-column side pane. In turn
the side pane, the large top left pane, the side pane and the large pane are selected and zoomed and
unzoomed 5 times each: 20 zooms and 20 unzooms a run, 600 ms apart.

Each pane runs a small program that draws for its pty's size (a header naming the size, then
compiler output, source, box tables or SGR runs, clipped at the edge) and draws again on SIGWINCH,
as nvim does. A toggle resizes only the pane being zoomed, so only its program repaints. The screen
changes twice: tmux first redraws the window from what it already holds (on unzoom, all six panes),
then the program's repaint arrives.

**Complete** is the last damage in the 600 ms after z. A run fails unless, for every toggle, tmux's
`window_zoomed_flag` flipped, the program redrew at the pane's new width, that last damage came
after the redraw began, and it came at least 100 ms before the window ended. Nothing else paints in
this scene. `bench/bakeoff --check-echo --workload tmux-zoom` checks that by pixels: the first damage
had changed the screen, the screen at the end of each window is unchanged 0.7 s later, it is the same
every time a pane is in the same state (the split view from before the first zoom included), and it
differs between split and zoomed. It also prints how long after the last pixel change "complete"
came. On the development host, for `xfce-vte084` and `alacritty-cpu`, all 20 final screens were
right and "complete" was the last pixel change (median 0 ms; worst 4 ms, Alacritty).

**tmux's own delay.** tmux 3.4, having passed a new size on to a pane, holds that pane's next one
back until 250 ms have passed. It does not apply here: toggles are 600 ms apart, and the program had
its SIGWINCH a few ms after the key (the "to the program's SIGWINCH" rows). A probe on this host
confirmed the limit: with 330 or 630 ms between toggles SIGWINCH came 1 to 8 ms after the key; with
230 ms it came later each time (4, 24, 46 up to 154 ms); closer still, tmux merged resizes and
skipped redraws. So a user who zooms and unzooms within a quarter of a second waits for tmux, in any
terminal.

Each toggle's CPU and bytes are those of its own 600 ms window, and zoom and unzoom are never
averaged together; the run's totals are left out of the summary. The X server's figure includes a
little for connecting the program that types the key. The two panes differ a lot (which is why the
tables also give each one's complete time): a median over both can fall between them, so read it with
them. First damage is tmux's paint, not the program's, and is not marked between terminals.

After them: `shell-echo`, `nvim-type`, `nvim-scroll`, `bulk-ascii`, `sgr-color`, `unicode` and
**tmux-bulk-split** (bulk output cut to 20 MiB). `compare` has the others. Both display setups run:
Xvnc, and Xvnc with the terminal on a remote X link. Two runs of each, in the order A B C, then
C B A. Three builds take about 25 minutes (an estimate from a run on a loaded machine), four about
33. Two runs make a thin estimate of the noise.

## Alike

- DejaVu Sans Mono 12 at 96 dpi, 10x19 cells in both. Colours, a steady block cursor, bold that is
  not brightened, 1000 lines of scrollback, no scrollbar or menu.
- `TERM=xterm-256color` and `COLORTERM=truecolor`; `screen-256color` inside tmux.
- The environment: `LANG` (set to C.UTF-8 if it is not a UTF-8 one), a private `HOME`, a private
  D-Bus session, no window manager.

## Not alike

- **Grid.** At 1920x1080 VTE has 191x56 cells (it pads by 1 px), Alacritty 192x56. The many-pane
  workloads use 190x55 in both; the others differ by one column.
- **`VTE_VERSION=8402`** is set by VTE only. nvim 0.9.5 writes byte-identical output with and
  without it. Shell startup files that react to it are not read here (`bash --norc`). tmux was not
  checked for it, but it can treat the two terminals differently after asking them what they are.
- **Accessibility.** `NO_AT_BRIDGE=1`, so no accessibility client listens. VTE is built with
  accessibility support; on a desktop with a screen reader or other AT client it would do more work.
- **Scrollback.** VTE writes it compressed and encrypted to disk, Alacritty keeps it in memory. Its
  CPU is part of VTE's figure in the bulk workloads; inside tmux neither terminal keeps any.
- **Glyphs.** Alacritty draws box-drawing characters itself (tmux borders among them), and fallback
  fonts differ.
- **Synchronized output** (mode 2026): Alacritty supports it, VTE 0.84.2 does not. No workload here
  uses it.
- **Where drawing happens.** Both leave much of the drawing to the X server. Read terminal CPU and X
  server CPU together.

## Is `latency_ms` the same event?

It is the time from the injected key to the first XDamage on the terminal's window. Both draw off
screen first (GTK into its own surface, the CPU renderer into a pixmap) and then copy to the window,
so damage means pixels visible. It is still only the first damage:

- `--check-echo` compares the pixels after each damage. For `shell-echo` and `nvim-type` in both
  `xfce-vte084` and `alacritty-cpu`, the first damage of all 40 keys had already changed the screen,
  with no second paint. Run it again for a new build.
- In the 5-pane type, load and scroll workloads the sample is the first damage after which the
  typing (or paged) pane's pixels changed, so it is the same visible event in all. A tick in another
  pane can repaint the cursor there, so this is not proof that the change was the key's.
- **tmux-layout-switch** repaints in several steps: its first damage is not comparable between
  terminals (left unmarked). Read `complete_ms`, the last damage before the next key.
- **tmux-zoom**'s first damage and complete times are described above.
- `complete_ms` with a pixel check (**tmux-5pane-scroll**) times later paints by the X server's clock,
  in whole milliseconds. A paint caused by a tick within the 120 ms after a key counts too.

## Which numbers compare

Bold means: better than the next build by more than 5% and more than either build's run-to-run
spread. Between terminals some rows are never bold, though they are between two VTE builds: damage
area (what each toolkit declares; GTK declares the whole window where Alacritty declares lines), X11
requests and replies (how each toolkit splits its work), start-up time (to a mapped window, not to
the first text). CopyRect area and frames per drag are never bold: they describe how, not how well.
`e2e_latency_ms` is the first VNC update after the key, not checked against pixels, and is not
measured where other panes are printing.
