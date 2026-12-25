-- A throwaway window with many tabs that changes its own size, font size and
-- tab_min_width, and records what window:tab_bar_fit() says right after each
-- change and once the tab bar has settled. run.sh starts it, check.py reads it.
-- With PROBE_FOLLOW=1 its update-status handler also sets the row count from the
-- report, as a config would.
local wezterm = require 'wezterm'
local act = wezterm.action
local config = wezterm.config_builder()
local OUT = os.getenv 'PROBE_OUT'
local FOLLOW = os.getenv 'PROBE_FOLLOW' == '1'
local TABS = 40

config.front_end = 'WebGpu'
config.default_prog = { '/bin/sleep', '900' }
-- The active tab keeps printing, as a busy program does, so a paint has nearly
-- always just happened when the size changes. The window then waits out the rest
-- of its frame interval before it paints again, and max_fps sets that interval.
local PRINTS = { '/bin/sh', '-c', 'i=0; while :; do i=$((i+1)); echo line $i; sleep 0.02; done' }
config.max_fps = 2
config.use_fancy_tab_bar = true
config.tab_bar_rows = 2
config.tab_min_width = 8
config.tab_bar_status_width = 10
-- Long enough that every update-status seen is one the window asked for.
config.status_update_interval = 3600000
config.automatically_reload_config = false
config.check_for_updates = false
config.window_close_confirmation = 'NeverPrompt'

-- Records are kept until a step is over: a write between two reads would let
-- the paint in before the second one.
local step, label = 0, 'start'
local pending = {}
local function record(kind, fields)
  fields.kind, fields.step, fields.label = kind, step, label
  fields.t = tonumber(wezterm.time.now():format '%s%.3f')
  table.insert(pending, fields)
end
local function flush()
  local lines = {}
  for _, fields in ipairs(pending) do table.insert(lines, wezterm.json_encode(fields) .. '\n') end
  pending = {}
  local f = assert(io.open(OUT, 'a'))
  f:write(table.concat(lines))
  f:close()
end

-- The report with the width and option it is read at. A sample whose width or
-- option changed while it was read says nothing about either.
local function inputs(window)
  return window:get_dimensions().pixel_width, (window:get_config_overrides() or {}).tab_min_width or 8
end
local function sample(window, source)
  local width_before, min_before = inputs(window)
  local fit = window:tab_bar_fit()
  local after, min_width = inputs(window)
  if width_before ~= after or min_before ~= min_width then
    record('dropped', {})
    return nil
  end
  record('sample', {
    source = source, width = after, min_width = min_width, is_nil = fit == nil,
    rows = fit and fit.rows, rows_min = fit and fit.rows_min, rows_full = fit and fit.rows_full,
  })
  return fit, after, min_width
end

local function guarded(name, f)
  return function(...)
    local ok, err = pcall(f, ...)
    if not ok then record('error', { source = name, error = tostring(err) }); flush() end
  end
end

wezterm.on('window-resized', guarded('window-resized', function(window) sample(window, 'window-resized') end))
wezterm.on('update-status', guarded('update-status', function(window)
  record('event', {})
  local fit, width, min_width = sample(window, 'update-status')
  if FOLLOW and fit and fit.rows_min and fit.rows ~= fit.rows_min then
    record('set-rows', { rows = fit.rows_min, width = width, min_width = min_width })
    window:set_tab_bar_rows(fit.rows_min)
  end
end))

wezterm.on('gui-startup', function()
  local tab, _, mux_window = wezterm.mux.spawn_window { args = PRINTS }
  tab:set_title 'tab title 1'
  for i = 2, TABS do
    mux_window:spawn_tab({}):set_title('tab title ' .. i)
  end
  tab:activate()
  local screen = wezterm.gui.screens().active
  local wide, narrow = math.floor(screen.width * 0.9), math.floor(screen.width * 0.45)
  local height = math.floor(screen.height * 0.6)
  local function size(w) return function(window) window:set_inner_size(w, height) end end
  local function action(a) return function(window, pane) window:perform_action(a, pane) end end
  local function min_width(n) return function(window) window:set_config_overrides { tab_min_width = n } end end
  local steps = {}
  for _ = 1, 5 do
    table.insert(steps, { 'narrow', size(narrow) })
    table.insert(steps, { 'wide', size(wide) })
  end
  table.insert(steps, { 'narrow', size(narrow) })
  for _ = 1, 2 do
    table.insert(steps, { 'font+', action(act.IncreaseFontSize) })
    table.insert(steps, { 'font+', action(act.IncreaseFontSize) })
    table.insert(steps, { 'font0', action(act.ResetFontSize) })
  end
  for _ = 1, 3 do
    table.insert(steps, { 'min 12', min_width(12) })
    table.insert(steps, { 'min 8', min_width(8) })
  end
  local function run(i)
    local window = mux_window:gui_window()
    if not steps[i] then
      step, label = i, 'idle'
      record('step', {})
      wezterm.time.call_after(6, function() record('done', {}); flush() end)
      return
    end
    step, label = i, steps[i][1]
    record('step', {})
    steps[i][2](window, mux_window:active_pane())
    -- Each sample gives the window's queue a turn, so these fall before,
    -- between and after the size change and the paint that follows it.
    for _ = 1, 40 do sample(window, 'poll') end
    wezterm.time.call_after(2.5, guarded('settle', function()
      sample(window, 'settled')
      flush()
      wezterm.time.call_after(0.1, guarded('run', function() run(i + 1) end))
    end))
  end
  wezterm.time.call_after(8, guarded('run', function() run(1) end))
end)

return config
