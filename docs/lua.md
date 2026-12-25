# Lua configuration

Instead of `alacritty.toml`, Alacritty can read `alacritty.lua`, a Lua 5.4
script which returns a table with the same keys. Everything documented in
`alacritty(5)` applies to it.

```lua
local alacritty = require("alacritty")

-- A larger font on the machine with the dense screen.
local sizes = { workbox = 14.5, laptop = 11 }
local size = sizes[alacritty.hostname] or 12

local function scheme(background, foreground, accent)
    return {
        primary = { background = background, foreground = foreground },
        cursor = { cursor = accent, text = background },
    }
end

-- Ctrl+1 to Ctrl+9 select tabs in the program running inside.
local bindings = {}
for i = 1, 9 do
    bindings[#bindings + 1] = {
        key = "Key" .. i,
        mods = "Control",
        chars = "\x1b" .. i,
    }
end

return {
    -- "none" for slow VNC links; avoid "subpixel" over remote desktops.
    font = { size = size, antialiasing = "default" },
    window = { padding = { x = math.floor(size / 3), y = 2 } },
    colors = scheme("#1d1f21", "#c5c8c6", "#f0c674"),
    keyboard = { bindings = bindings },
}
```

## Which file is used

Each location in the usual list is checked for `alacritty.lua` and then for
`alacritty.toml`, before moving on to the next one. So Lua wins over TOML in the
same directory, but a user's TOML file wins over `/etc/alacritty/alacritty.lua`.
When a TOML file is being ignored this way, that is logged at info level (`-v`).

`--config-file` and `-o` work as with TOML. `-o` overrides and `alacritty msg
config` values are still written in TOML syntax.

## Modules and imports

`require` searches the directory of the config file and its `lua/`
subdirectory, then Lua's system directories (but never the working directory).
C modules cannot be loaded.

`general.import` may name `.toml` and `.lua` files, from either kind of config.
Each file is run on its own and the results are merged as usual.

All Lua files loaded through `require`, `dofile`, `loadfile` or an import are
watched for changes. Files read with `io.open` are not.

## The `alacritty` module

It is available as a global and through `require("alacritty")`.

| Name | Value |
|---|---|
| `config_dir`, `config_file` | Location of the file being run |
| `home_dir`, `hostname` | May be `nil` if unknown |
| `os` | `"linux"`, `"freebsd"`, `"macos"`, `"windows"`, ... |
| `version` | Alacritty's version, like `"0.18.0-dev"` |
| `log_info(...)`, `log_warn(...)`, `log_error(...)` | Write to Alacritty's log; warnings and errors also appear in the terminal |
| `merge(a, b)` | New table with `b` deep-merged into `a`: maps merge, lists are appended, otherwise `b` wins |

Environment variables are available through `os.getenv`.

## Conversion to config values

Strings, booleans, integers, floats and tables are supported. A table is either
a list (indexes `1` to `n` without gaps) or has string keys.

* An integer setting does not accept a float. `/` always produces a float, so use
  `//` or `math.floor`.
* An empty table is an empty list for `args`, `bindings`, `import`,
  `indexed_colors` and `hints.enabled`, and an empty map everywhere else.
  `hints = { enabled = {} }` therefore removes the default hints.
* A key set to `nil` is absent. Use the string `"None"` to unset a setting.
* Metatables are ignored: only a table's own fields are converted.

## Limits

A config file is stopped after running for 5 seconds, or when it uses more than
256 MiB of memory. A single long built-in call, such as `os.execute` or a
pathological `string.find`, cannot be interrupted. `os.exit` and `__gc`
metamethods are not available, and reading standard input returns nothing.

After a failed reload the previous settings stay in effect.
