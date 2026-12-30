-- The config of both the probe's mux server and its GUI. run.py writes one
-- step at a time into step.txt; the GUI does it from update-status and writes
-- what the window then says into state.txt.
local wezterm = require 'wezterm'
local act = wezterm.action
local here, out = os.getenv('PROBE_HERE'), os.getenv('PROBE_OUT')
local config = wezterm.config_builder()
config.front_end = 'WebGpu'
config.automatically_reload_config = false
config.status_update_interval = 200
config.initial_cols, config.initial_rows = 100, 30
config.window_background_opacity = 0.7
config.tab_bar_at_bottom = os.getenv('PROBE_BAR') ~= 'top'
config.window_padding = { left = 10, right = 10, top = 0, bottom = 8 }
config.unix_domains = { { name = 'probe', socket_path = os.getenv('PROBE_SOCK') } }
config.default_prog = { here .. '/program.py', out, 'tab' }

-- run.py names another program for the strip in strip.txt, for a reload.
local program = here .. '/program.py'
local named = io.open(out .. '/strip.txt')
if named then
  program = named:read('*l')
  named:close()
end
local drawer = { args = { program, out, 'drawer' } }
local strip = tonumber(os.getenv('PROBE_STRIP'))
if strip then
  config.command_drawer_strip = { cols = strip, command = drawer, slide_ms = tonumber(os.getenv('PROBE_SLIDE')) }
end
-- While the leader is held, the cursor's cell has this color.
config.leader = { key = 'a', mods = 'CTRL', timeout_milliseconds = 60000 }
config.colors = { compose_cursor = '#ff00ff' }

local function toggle(w)
  w:perform_action(act.ToggleCommandDrawer { cols = 30, command = drawer }, w:active_pane())
end
local steps = {
  toggle = toggle,
  overlay = function(w) w:perform_action(act.ToggleCommandOverlay { args = { here .. '/program.py', out, 'overlay' } }, w:active_pane()) end,
  close = function(w) w:perform_action(act.CloseCurrentPane { confirm = false }, w:active_pane()) end,
  smaller = function(w) w:set_inner_size(1100, 700) end,
  fullscreen = function(w) w:toggle_fullscreen() end,
  reload = function(w) w:perform_action(act.ReloadConfiguration, w:active_pane()) end,
  -- The text of the pane that has the keyboard, into text.txt.
  text = function(w)
    local f = io.open(out .. '/text.txt', 'w')
    f:write(w:active_pane():get_lines_as_text())
    f:close()
  end,
  tab1 = function(w) w:perform_action(act.ActivateTab(0), w:active_pane()) end,
  tab2 = function(w) w:perform_action(act.ActivateTab(1), w:active_pane()) end,
}
for _, k in ipairs { 'h', 'q', 'x' } do
  steps['key-' .. k] = function(w) w:perform_action(act.SendKey { key = k }, w:active_pane()) end
end

wezterm.on('user-var-changed', function(w, p, name, value)
  if name == 'drawer' and w:is_command_drawer_shown() then toggle(w) end
end)

wezterm.on('update-status', function(w, _)
  local f = io.open(out .. '/step.txt')
  local want = f and f:read('*l') or ''
  if f then f:close() end
  local n, name = want:match('^(%d+) (%S+)$')
  local g = wezterm.GLOBAL
  if n and g.probe_done ~= n then
    g.probe_done = n
    if steps[name] then steps[name](w) end
  end
  local known, p, tab = pcall(function() return w:active_pane(), w:active_tab() end)
  if not known then p, tab = nil, nil end
  -- The first status can come before the pane is known.
  local seen, id = pcall(function() return tab:active_pane():pane_id() end)
  local ok, domain = pcall(function() return p:get_domain_name() end)
  f = io.open(out .. '/state.tmp', 'w')
  f:write(string.format('%s %s %s %s %s\n', tostring(g.probe_done), tostring(w:is_command_drawer_shown()),
    ok and domain or '-', seen and tostring(id) or '-', tostring(w:is_command_overlay_shown())))
  f:close()
  os.rename(out .. '/state.tmp', out .. '/state.txt')
  if strip and seen then
    -- Where run.py finds a cell: the window's pixels, and those of the tab's cells.
    local known, d, t = pcall(function() return w:get_dimensions(), tab:get_size() end)
    if known then
      f = io.open(out .. '/cells.tmp', 'w')
      f:write(string.format('%d %d %d %d %d %d %s %d\n', d.pixel_width, d.pixel_height, t.cols, t.rows, t.pixel_width, t.pixel_height,
        tostring(d.is_full_screen), w:window_id()))
      f:close()
      os.rename(out .. '/cells.tmp', out .. '/cells.txt')
    end
  end
  -- Without a status change the window schedules no further update-status.
  w:set_right_status('probe ' .. tostring(wezterm.time.now()))
end)
return config
