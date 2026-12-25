//! Lua configuration files.
//!
//! A Lua config returns a table with the same layout as `alacritty.toml`, which is converted to
//! the [`toml::Value`] the rest of the config loading works with.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::path::{self, MAIN_SEPARATOR, Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};
use std::{env, fs};

use log::{error, info, warn};
use mlua::{ChunkMode, HookTriggers, Lua, Value as LuaValue, VmState};
use toml::{Table, Value};

use crate::config::{Error, Result};
use crate::logging::LOG_TARGET_CONFIG;

/// Maximum time a single config file may run.
const TIME_LIMIT: Duration = Duration::from_secs(5);

/// Instructions between checks of the time limit.
const HOOK_INTERVAL: u32 = 10_000;

/// Keeps a runaway config from exhausting the machine's memory.
const MEMORY_LIMIT: usize = 256 * 1024 * 1024;

/// Maximum table nesting in the returned config.
const MAX_DEPTH: usize = 64;

/// Maximum number of values in the returned config.
///
/// Tables referencing each other can expand exponentially without containing a cycle.
const MAX_VALUES: usize = 100_000;

/// Keys which hold a list, used to decide what an empty Lua table is.
const LIST_KEYS: &[&str] = &["args", "bindings", "import", "indexed_colors"];

/// Paths which hold a list, for keys which are too generic for [`LIST_KEYS`].
const LIST_PATHS: &[&str] = &["hints.enabled"];

const PRELUDE: &str = include_str!("prelude.lua");

/// Run a Lua config file.
///
/// Every Lua file it loads is appended to `config_paths`, even when this fails.
pub fn load(path: &Path, config_paths: &mut Vec<PathBuf>) -> Result<Value> {
    load_with_limit(path, config_paths, TIME_LIMIT)
}

fn load_with_limit(
    path: &Path,
    config_paths: &mut Vec<PathBuf>,
    time_limit: Duration,
) -> Result<Value> {
    // Read through Rust so that a missing import is reported like a missing TOML file.
    let contents = fs::read_to_string(path)?;
    let contents = contents.strip_prefix('\u{FEFF}').unwrap_or(&contents);
    let path = path::absolute(path)?;

    let loaded = Rc::new(RefCell::new(Vec::new()));
    let result = run(&path, contents, loaded.clone(), time_limit);

    for file in loaded.borrow_mut().drain(..) {
        if !config_paths.contains(&file) {
            config_paths.push(file);
        }
    }

    result
}

/// Evaluate the file in a fresh Lua state.
fn run(
    path: &Path,
    contents: &str,
    loaded: Rc<RefCell<Vec<PathBuf>>>,
    time_limit: Duration,
) -> Result<Value> {
    let expired = Rc::new(Cell::new(false));

    // Must outlive the returned values.
    let lua = Lua::new();
    let value = (|| -> mlua::Result<LuaValue> {
        lua.set_memory_limit(MEMORY_LIMIT)?;
        setup(&lua, path, loaded, expired.clone())?;

        let start = Instant::now();
        let hook_expired = expired.clone();
        let triggers = HookTriggers::new().every_nth_instruction(HOOK_INTERVAL);
        // A global hook is inherited by coroutines.
        lua.set_global_hook(triggers, move |_, _| {
            if start.elapsed() < time_limit {
                return Ok(VmState::Continue);
            }
            hook_expired.set(true);
            Err(mlua::Error::runtime("time limit exceeded"))
        })?;

        let value = lua
            .load(contents)
            .set_name(format!("@{}", path.display()))
            .set_mode(ChunkMode::Text)
            .into_function()?
            .call::<LuaValue>(())?;

        Ok(value)
    })();

    if expired.get() {
        return Err(Error::Lua(format!(
            "{}: stopped after running for {time_limit:?}; is there an endless loop?",
            path.display(),
        )));
    }

    let value = value.map_err(|err| Error::Lua(error_message(&err)))?;

    match value {
        LuaValue::Table(_) => {
            let value = Converter::default().convert(&value).map_err(Error::Lua)?;
            match value {
                Value::Array(array) if array.is_empty() => Ok(Value::Table(Table::new())),
                Value::Table(_) => Ok(value),
                _ => Err(Error::Lua("the config must return a table with named keys".into())),
            }
        },
        value => Err(Error::Lua(format!(
            "{}: the config must return a table, not {}",
            path.display(),
            value.type_name(),
        ))),
    }
}

/// Set up module search paths and the `alacritty` module.
fn setup(
    lua: &Lua,
    path: &Path,
    loaded: Rc<RefCell<Vec<PathBuf>>>,
    expired: Rc<Cell<bool>>,
) -> mlua::Result<()> {
    let dir = path.parent().unwrap_or(path);
    let display = |path: &Path| path.to_string_lossy().into_owned();

    // Search next to the config first, then in Lua's system directories. Relative entries are
    // dropped, since they would load modules from whatever directory the terminal started in.
    let package: mlua::Table = lua.globals().get("package")?;
    let system_path: String = package.get("path")?;
    let base = display(dir);
    let sep = MAIN_SEPARATOR;
    let mut search_path = [
        format!("{base}{sep}?.lua"),
        format!("{base}{sep}?{sep}init.lua"),
        format!("{base}{sep}lua{sep}?.lua"),
        format!("{base}{sep}lua{sep}?{sep}init.lua"),
    ]
    .join(";");
    for entry in system_path.split(';').filter(|entry| Path::new(entry).is_absolute()) {
        search_path.push(';');
        search_path.push_str(entry);
    }
    package.set("path", search_path)?;

    let module = lua.create_table()?;
    module.set("config_dir", base)?;
    module.set("config_file", display(path))?;
    module.set("home_dir", home::home_dir().map(|home| display(&home)))?;
    module.set("hostname", hostname())?;
    module.set("os", env::consts::OS)?;
    module.set("version", env!("CARGO_PKG_VERSION"))?;

    let watch = lua.create_function(move |_, file: String| {
        if let Ok(file) = path::absolute(file) {
            if file.is_file() && !loaded.borrow().contains(&file) {
                loaded.borrow_mut().push(file);
            }
        }
        Ok(())
    })?;
    let log = lua.create_function(|_, (level, message): (u8, String)| {
        match level {
            1 => error!(target: LOG_TARGET_CONFIG, "{message}"),
            2 => warn!(target: LOG_TARGET_CONFIG, "{message}"),
            _ => info!(target: LOG_TARGET_CONFIG, "{message}"),
        }
        Ok(())
    })?;
    let expired = lua.create_function(move |_, ()| Ok(expired.get()))?;
    let null_device = if cfg!(windows) { "NUL" } else { "/dev/null" };

    lua.load(PRELUDE).set_name("=alacritty").into_function()?.call((
        module,
        watch,
        log,
        expired,
        null_device,
    ))
}

#[cfg(not(windows))]
fn hostname() -> Option<String> {
    let mut buffer = [0u8; 256];
    // SAFETY: The pointer and length describe the buffer.
    let result = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    if result != 0 {
        return None;
    }
    let len = buffer.iter().position(|&byte| byte == 0).unwrap_or(buffer.len());
    Some(String::from_utf8_lossy(&buffer[..len]).into_owned())
}

#[cfg(windows)]
fn hostname() -> Option<String> {
    env::var("COMPUTERNAME").ok()
}

/// Short form of a Lua error, without the stack traceback which would fill the message bar.
fn error_message(err: &mlua::Error) -> String {
    let message = match err {
        mlua::Error::CallbackError { cause, .. } => return error_message(cause),
        mlua::Error::RuntimeError(message) => message.clone(),
        err => err.to_string(),
    };

    match message.split_once("\nstack traceback:") {
        Some((message, _)) => message.to_owned(),
        None => message,
    }
}

/// Conversion of Lua values to TOML values.
#[derive(Default)]
struct Converter {
    /// Keys leading to the current value.
    path: String,
    /// Tables containing the current value, to detect cycles.
    parents: Vec<*const c_void>,
    /// Number of values converted so far.
    values: usize,
}

impl Converter {
    fn convert(&mut self, value: &LuaValue) -> std::result::Result<Value, String> {
        self.values += 1;
        if self.values > MAX_VALUES {
            return Err(self.error("the config has too many values"));
        }

        match value {
            LuaValue::Boolean(value) => Ok(Value::Boolean(*value)),
            LuaValue::Integer(value) => Ok(Value::Integer(*value)),
            LuaValue::Number(value) if value.is_nan() => {
                Err(self.error("cannot convert NaN (not a number)"))
            },
            LuaValue::Number(value) => Ok(Value::Float(*value)),
            LuaValue::String(value) => match value.to_str() {
                Ok(value) => Ok(Value::String(value.to_owned())),
                Err(_) => Err(self.error("string is not valid UTF-8")),
            },
            LuaValue::Table(table) => {
                let pointer = table.to_pointer();
                if self.parents.contains(&pointer) {
                    return Err(self.error("table contains itself"));
                }
                if self.parents.len() >= MAX_DEPTH {
                    return Err(self.error("tables are nested too deeply"));
                }

                self.parents.push(pointer);
                let value = self.convert_table(table);
                self.parents.pop();
                value
            },
            value => Err(self.error(&format!("cannot convert a {}", value.type_name()))),
        }
    }

    fn convert_table(&mut self, table: &mlua::Table) -> std::result::Result<Value, String> {
        let mut named = Vec::new();
        let mut indexed = Vec::new();

        // `pairs` is raw, so metamethods are not consulted.
        for pair in table.pairs::<LuaValue, LuaValue>() {
            let (key, value) = pair.map_err(|err| self.error(&error_message(&err)))?;
            match key {
                LuaValue::String(key) => match key.to_str() {
                    Ok(key) => named.push((key.to_owned(), value)),
                    Err(_) => return Err(self.error("key is not valid UTF-8")),
                },
                LuaValue::Integer(index) => indexed.push((index, value)),
                key => {
                    let message = format!("keys must be strings, found a {}", key.type_name());
                    return Err(self.error(&message));
                },
            }

            if named.len() + indexed.len() > MAX_VALUES {
                return Err(self.error("the config has too many values"));
            }
        }

        if !named.is_empty() && !indexed.is_empty() {
            return Err(self.error("table mixes list items and named keys"));
        }

        if named.is_empty() && indexed.is_empty() {
            let key = self.path.rsplit('.').next().unwrap_or_default();
            let list = LIST_KEYS.contains(&key) || LIST_PATHS.contains(&self.path.as_str());
            return Ok(if list { Value::Array(Vec::new()) } else { Value::Table(Table::new()) });
        }

        let len = self.path.len();

        if named.is_empty() {
            indexed.sort_unstable_by_key(|(index, _)| *index);
            let mut array = Vec::with_capacity(indexed.len());
            for (expected, (index, value)) in (1..).zip(indexed) {
                if index != expected {
                    let message = format!("list is missing index {expected} (nil in a list?)");
                    return Err(self.error(&message));
                }

                self.path.push_str(&format!("[{index}]"));
                array.push(self.convert(&value)?);
                self.path.truncate(len);
            }
            Ok(Value::Array(array))
        } else {
            // Sorted so that the same error is reported every time.
            named.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
            let mut map = Table::new();
            for (key, value) in named {
                if len != 0 {
                    self.path.push('.');
                }
                self.path.push_str(&key);
                let value = self.convert(&value)?;
                self.path.truncate(len);
                map.insert(key, value);
            }
            Ok(Value::Table(map))
        }
    }

    fn error(&self, message: &str) -> String {
        if self.path.is_empty() { message.into() } else { format!("{}: {message}", self.path) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use alacritty_config::SerdeReplace;
    use serde::Deserialize;
    use tempfile::TempDir;

    use crate::config::{IMPORT_RECURSION_LIMIT, UiConfig, parse_config};

    /// Temporary config directory containing the given files.
    fn config_dir(files: &[(&str, &str)]) -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, contents) in files {
            let path = dir.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
        dir
    }

    /// Load a config the way Alacritty does, including imports.
    fn parse(dir: &TempDir, name: &str) -> (Result<Value>, Vec<PathBuf>) {
        let mut paths = Vec::new();
        let value = parse_config(&dir.path().join(name), &mut paths, IMPORT_RECURSION_LIMIT);
        (value, paths)
    }

    fn value(lua: &str) -> Value {
        parse(&config_dir(&[("alacritty.lua", lua)]), "alacritty.lua").0.unwrap()
    }

    fn toml_value(toml: &str) -> Value {
        toml::from_str(toml).unwrap()
    }

    fn error(lua: &str) -> String {
        let dir = config_dir(&[("alacritty.lua", lua)]);
        parse(&dir, "alacritty.lua").0.unwrap_err().to_string()
    }

    #[test]
    fn parity_with_toml() {
        let toml = r##"
            [env]
            TERM = "xterm-256color"

            [font]
            size = 13.5
            normal = { family = "Hack", style = "Regular" }

            [window]
            padding = { x = 4, y = 2 }
            opacity = 0.9
            dynamic_title = false

            [terminal]
            shell = { program = "/bin/sh", args = ["-l"] }

            [colors.primary]
            background = "#101010"

            [[colors.indexed_colors]]
            index = 16
            color = "#ff0000"

            [[keyboard.bindings]]
            key = "N"
            mods = "Control|Shift"
            action = "CreateNewWindow"

            [[keyboard.bindings]]
            key = "F1"
            chars = "\u001b[11~"
        "##;
        let lua = r##"
            return {
                env = { TERM = "xterm-256color" },
                font = { size = 27 / 2, normal = { family = "Hack", style = "Regular" } },
                window = { padding = { x = 4, y = 2 }, opacity = 0.9, dynamic_title = false },
                terminal = { shell = { program = "/bin/sh", args = { "-l" } } },
                colors = {
                    primary = { background = "#101010" },
                    indexed_colors = { { index = 16, color = "#ff0000" } },
                },
                keyboard = { bindings = {
                    { key = "N", mods = "Control|Shift", action = "CreateNewWindow" },
                    { key = "F1", chars = "\x1b[11~" },
                } },
            }
        "##;

        let (lua, toml) = (value(lua), toml_value(toml));
        assert_eq!(lua, toml);

        let lua = UiConfig::deserialize(lua).unwrap();
        assert_eq!(lua, UiConfig::deserialize(toml).unwrap());
        assert_ne!(lua, UiConfig::default());
    }

    #[test]
    fn empty_tables() {
        assert_eq!(value("return {}"), toml_value(""));

        let lua = "return {
            env = {},
            window = {},
            general = { import = {} },
            colors = { indexed_colors = {} },
            keyboard = { bindings = {} },
            mouse = { bindings = {} },
            hints = { enabled = {} },
            terminal = { shell = { program = 'sh', args = {} } },
        }";
        let toml = "
            env = {}
            window = {}
            general.import = []
            colors.indexed_colors = []
            keyboard.bindings = []
            mouse.bindings = []
            hints.enabled = []
            terminal.shell = { program = 'sh', args = [] }
        ";
        assert_eq!(value(lua), toml_value(toml));

        // An empty list of hints removes the default ones, unlike leaving it out.
        let config = UiConfig::deserialize(value(lua)).unwrap();
        assert!(config.hints.enabled.is_empty());
    }

    #[test]
    fn overrides() {
        let mut config = UiConfig::deserialize(value("return { font = { size = 10 } }")).unwrap();
        config.replace(toml_value("font.size = 20")).unwrap();
        let expected = UiConfig::deserialize(toml_value("font.size = 20")).unwrap();
        assert_eq!(config, expected);
    }

    #[test]
    fn require_modules() {
        let dir = config_dir(&[
            (
                "alacritty.lua",
                "local alacritty = require('alacritty')
                 return {
                     env = { A = require('beside'), B = require('below'), C = require('pkg.sub') },
                     general = { working_directory = alacritty.config_dir },
                 }",
            ),
            ("beside.lua", "return 'a'"),
            ("lua/below.lua", "return 'b'"),
            ("lua/pkg/sub/init.lua", "return dofile(alacritty.config_dir .. '/data.lua')"),
            ("data.lua", "return 'c'"),
        ]);

        let (value, paths) = parse(&dir, "alacritty.lua");
        let value = value.unwrap();

        assert_eq!(value["env"], toml_value("A = 'a'\nB = 'b'\nC = 'c'"));
        assert_eq!(value["general"]["working_directory"].as_str(), dir.path().to_str());

        let files =
            ["alacritty.lua", "beside.lua", "lua/below.lua", "lua/pkg/sub/init.lua", "data.lua"];
        assert_eq!(paths, files.map(|file| dir.path().join(file)));
    }

    #[test]
    fn broken_module_is_watched() {
        let dir = config_dir(&[("alacritty.lua", "require('bad')"), ("bad.lua", "\n\nreturn (")]);
        let (value, paths) = parse(&dir, "alacritty.lua");

        let message = value.unwrap_err().to_string();
        assert!(message.contains("bad.lua:3:"), "{message}");
        assert_eq!(paths, [dir.path().join("alacritty.lua"), dir.path().join("bad.lua")]);
    }

    #[test]
    fn imports_in_both_directions() {
        let dir = config_dir(&[
            ("lua.lua", "return { general = { import = { 'a.toml' } }, env = { LUA = '1' } }"),
            ("a.toml", "general.import = ['b.lua']\nenv = { TOML = '2' }"),
            ("b.lua", "return { env = { LAST = '3', TOML = 'overridden' } }"),
        ]);

        let (value, paths) = parse(&dir, "lua.lua");

        let env = toml_value("LUA = '1'\nTOML = '2'\nLAST = '3'");
        assert_eq!(value.unwrap()["env"], env);
        assert_eq!(paths, ["lua.lua", "a.toml", "b.lua"].map(|file| dir.path().join(file)));
    }

    #[test]
    fn errors_name_the_key() {
        let cases = [
            (
                "return { colors = { primary = { background = print } } }",
                "colors.primary.background: cannot convert a function",
            ),
            (
                "return { keyboard = { bindings = { {}, { key = 0/0 } } } }",
                "keyboard.bindings[2].key: cannot convert NaN",
            ),
            ("local t = {} t.a = t return { env = t }", "env.a: table contains itself"),
            ("return { env = { 'x', y = 'z' } }", "env: table mixes list items and named keys"),
            ("return { env = { [true] = 1 } }", "env: keys must be strings, found a boolean"),
            ("return { a = { 1, nil, 3 } }", "a: list is missing index 2"),
            ("return { a = coroutine.create(print) }", "a: cannot convert a thread"),
            ("return { a = '\\255' }", "a: string is not valid UTF-8"),
            ("local t = {} for i = 1, 100 do t = { t } end return { a = t }", "nested too deeply"),
            ("local t = {1} for i = 1, 40 do t = { t, t } end return { a = t }", "too many values"),
            ("return { 1, 2 }", "must return a table with named keys"),
            ("return 4", "must return a table, not integer"),
            ("local x = 1", "must return a table, not nil"),
        ];

        for (lua, expected) in cases {
            let message = error(lua);
            assert!(message.contains(expected), "{lua}: {message}");
        }
    }

    #[test]
    fn errors_have_file_and_line() {
        let cases = [
            "local a\nreturn {",
            "local a\nreturn a.b",
            "local a\nerror('oops')",
            "local a\nos.exit()",
            "local a\nrequire('missing')",
            "local a\nsetmetatable({}, { __gc = print })",
        ];

        for lua in cases {
            let message = error(lua);
            assert!(message.contains("alacritty.lua:2:"), "{lua}: {message}");
            assert!(!message.contains("stack traceback"), "{message}");
        }
    }

    #[test]
    fn missing_import_is_not_found() {
        let dir = config_dir(&[]);
        let err = load(&dir.path().join("no.lua"), &mut Vec::new()).unwrap_err();
        assert!(matches!(err, Error::Io(err) if err.kind() == std::io::ErrorKind::NotFound));
    }

    #[test]
    fn time_limit() {
        let cases = [
            "while true do end",
            "while true do pcall(function() while true do end end) end",
            "coroutine.wrap(function() while true do end end)()",
            "local co = coroutine.create(function() while true do end end)
             while true do coroutine.resume(co) end",
            "pcall(function() while true do end end) return {}",
        ];

        for lua in cases {
            let dir = config_dir(&[("alacritty.lua", lua)]);
            let path = dir.path().join("alacritty.lua");
            let limit = Duration::from_millis(100);

            let start = Instant::now();
            let err = load_with_limit(&path, &mut Vec::new(), limit).unwrap_err();

            assert!(err.to_string().contains("endless loop"), "{lua}: {err}");
            assert!(start.elapsed() < Duration::from_secs(5), "{lua}");
        }
    }

    #[test]
    fn alacritty_module() {
        let value = value(
            "local a, b = { l = { 1 }, m = { x = 1, y = 2 }, s = 1 },
                          { l = { 2 }, m = { y = 3 }, s = { 'new' } }
             local merged = alacritty.merge(a, b)
             alacritty.log_info('test', 1, nil)
             return {
                 merged = merged,
                 kept = a,
                 info = { alacritty.os, alacritty.version, alacritty.config_file ~= nil },
             }",
        );

        let merged = toml_value("l = [1, 2]\nm = { x = 1, y = 3 }\ns = ['new']");
        let kept = toml_value("l = [1]\nm = { x = 1, y = 2 }\ns = 1");
        assert_eq!(value["merged"], merged);
        assert_eq!(value["kept"], kept);
        assert_eq!(value["info"][0].as_str(), Some(env::consts::OS));
        assert_eq!(value["info"][1].as_str(), Some(env!("CARGO_PKG_VERSION")));
    }
}
