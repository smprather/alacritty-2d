-- Runs before every Lua config file. The arguments come from lua.rs.
local info, watch, log, expired, null_device = ...

local error, next, rawget, select, tostring, type = error, next, rawget, select, tostring, type
local concat = table.concat

-- The `alacritty` module.

local MAX_DEPTH = 64

local function deeper(depth)
    if depth >= MAX_DEPTH then
        error("merge: tables are nested too deeply (or contain a cycle)", 0)
    end
    return depth + 1
end

local function is_sequence(t)
    local n = 0
    for _ in next, t do n = n + 1 end
    for i = 1, n do
        if rawget(t, i) == nil then return false end
    end
    return n > 0
end

local function copy(value, depth)
    if type(value) ~= "table" then return value end
    depth = deeper(depth)
    local result = {}
    for k, v in next, value do result[k] = copy(v, depth) end
    return result
end

-- Same rules as `general.import`: maps merge, lists append, otherwise `b` wins.
local function merge(a, b, depth)
    if b == nil then return copy(a, depth) end
    if type(a) ~= "table" or type(b) ~= "table" then return copy(b, depth) end
    if next(a) == nil then return copy(b, depth) end
    if next(b) == nil then return copy(a, depth) end

    local a_sequence, b_sequence = is_sequence(a), is_sequence(b)
    if a_sequence ~= b_sequence then return copy(b, depth) end

    local result = copy(a, depth)
    depth = deeper(depth)
    if a_sequence then
        for i = 1, #b do result[#result + 1] = copy(b[i], depth) end
    else
        for k, v in next, b do result[k] = merge(rawget(a, k), v, depth) end
    end
    return result
end

info.merge = function(a, b) return merge(a, b, 0) end

local function logger(level)
    return function(...)
        local words = {}
        for i = 1, select("#", ...) do words[i] = tostring((select(i, ...))) end
        log(level, concat(words, " "))
    end
end

info.log_error = logger(1)
info.log_warn = logger(2)
info.log_info = logger(3)

alacritty = info
package.loaded.alacritty = info

-- Record every Lua file which gets loaded, so it can be watched for changes.

local searchpath, loadfile_, dofile_ = package.searchpath, loadfile, dofile

package.searchers = {
    package.searchers[1],
    function(name)
        local file, err = searchpath(name, package.path)
        if not file then return err end
        -- Watch before loading, so that fixing a broken module triggers a reload.
        watch(file)
        local chunk, load_error = loadfile_(file)
        if not chunk then error(load_error, 0) end
        return chunk, file
    end,
}

function loadfile(file, ...)
    if type(file) ~= "string" then error("loadfile: expected a file path", 2) end
    watch(file)
    return loadfile_(file, ...)
end

function dofile(file)
    if type(file) ~= "string" then error("dofile: expected a file path", 2) end
    watch(file)
    return dofile_(file)
end

-- Keep the config from stopping or blocking the terminal.

function os.exit() error("os.exit is not available in the config", 2) end

io.input(null_device)
io.stdin = io.input()

-- Finalizers run with hooks disabled, so the time limit could not stop them.
local setmetatable_ = setmetatable
function setmetatable(t, metatable)
    if type(metatable) == "table" and rawget(metatable, "__gc") ~= nil then
        error("__gc is not supported in the config", 2)
    end
    return setmetatable_(t, metatable)
end

-- Do not let the time limit error be caught and ignored.
local function check(...)
    if expired() then error("time limit exceeded", 0) end
    return ...
end

local pcall_, xpcall_, resume_, load_ = pcall, xpcall, coroutine.resume, load
function pcall(...) return check(pcall_(...)) end
function xpcall(...) return check(xpcall_(...)) end
function coroutine.resume(...) return check(resume_(...)) end
function load(...) return check(load_(...)) end
