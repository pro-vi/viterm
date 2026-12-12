-- The config of both the probe's mux server and its GUI. The GUI runs the
-- steps below from update-status: a window attached to a mux server reloads
-- its config after attaching, and wezterm.time.call_after drops a timer set
-- before a reload.
local wezterm = require 'wezterm'
local act = wezterm.action
local here = os.getenv('PROBE_HERE')
local out = os.getenv('PROBE_OUT')
local config = wezterm.config_builder()
config.front_end = 'WebGpu'
config.automatically_reload_config = false
config.initial_cols = 100
config.initial_rows = 30
config.unix_domains = { { name = 'probe', socket_path = os.getenv('PROBE_SOCK') } }
config.default_prog = { here .. '/pane.sh', out }

local view = { args = { here .. '/view.sh', out } }
local function key(k)
  return function(w) w:perform_action(act.SendKey { key = k }, w:active_pane()) end
end
local steps = {
  { 3, 'tab2', function(w) w:perform_action(act.SpawnTab 'CurrentPaneDomain', w:active_pane()) end },
  { 6, 'tab1', function(w) w:perform_action(act.ActivateTab(0), w:active_pane()) end },
  { 9, 'on', function(w) w:perform_action(act.ToggleCommandOverlay(view), w:active_pane()) end },
  { 15, 'key2', key('2') },
  { 21, 'off', function(w) w:perform_action(act.ToggleCommandOverlay(view), w:active_pane()) end },
  { 29, 'on2', function(w) w:perform_action(act.ToggleCommandOverlay(view), w:active_pane()) end },
  { 35, 'resize', function(w) w:set_inner_size(1200, 800) end },
  { 41, 'to-tab2', function(w) w:perform_action(act.ActivateTab(1), w:active_pane()) end },
  { 47, 'back-tab1', function(w) w:perform_action(act.ActivateTab(0), w:active_pane()) end },
  { 53, 'on3', function(w) w:perform_action(act.ToggleCommandOverlay(view), w:active_pane()) end },
  { 59, 'keyq', key('q') },
  { 65, 'on4', function(w) w:perform_action(act.ToggleCommandOverlay(view), w:active_pane()) end },
  { 71, 'self-tab', function(w) w:perform_action(act.ActivateTab(0), w:active_pane()) end },
  { 77, 'on5', function(w) w:perform_action(act.ToggleCommandOverlay(view), w:active_pane()) end },
  { 83, 'close', function(w) w:perform_action(act.CloseCurrentPane { confirm = false }, w:active_pane()) end },
  { 89, 'end', function(_) end },
}

-- Records, per tab position, whether the tab bar last drew it as the active
-- tab: by position, since a GUI attached to a mux server can renumber its tab
-- ids, and in plain keys, since wezterm.GLOBAL turns a table keyed "0", "1"
-- into a list.
wezterm.on('format-tab-title', function(tab)
  wezterm.GLOBAL['probe_bar_' .. tab.tab_index] = tab.is_active
  return tab.active_pane.title
end)

wezterm.on('update-status', function(w, _)
  -- Without a status change the window schedules no further update-status.
  w:set_right_status('probe ' .. os.time())
  local g = wezterm.GLOBAL
  g.probe_t0 = g.probe_t0 or os.time()
  g.probe_done = g.probe_done or 0
  local s = steps[g.probe_done + 1]
  if not s or os.time() - g.probe_t0 < s[1] then
    return
  end
  g.probe_done = g.probe_done + 1
  local p = w:active_pane()
  local bar_active = 0
  for i = 0, 1 do
    if wezterm.GLOBAL['probe_bar_' .. i] then bar_active = bar_active + 1 end
  end
  wezterm.log_info(string.format('probe: before %s shown=%s pane=%s domain=%s bar_active=%d', s[2],
    tostring(w:is_command_overlay_shown()), tostring(p and p:pane_id()),
    tostring(p and p:get_domain_name()), bar_active))
  s[3](w)
  local f = io.open(out .. '/step.txt', 'w')
  f:write(s[2])
  f:close()
  f = io.open(out .. '/steps.log', 'a')
  f:write(s[2] .. ' t=' .. os.time() .. '\n')
  f:close()
end)
return config
