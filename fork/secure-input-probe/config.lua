local wezterm = require 'wezterm'
local act = wezterm.action
local root = assert(os.getenv('PROMPT_ROOT'))
local config = wezterm.config_builder()
config.detect_password_input = true
config.front_end = 'WebGpu'
config.check_for_updates = false
config.automatically_reload_config = false
config.window_close_confirmation = 'NeverPrompt'
config.default_prog = { '/bin/sleep', '420' }
if os.getenv('PROMPT_MUX') == '1' then
  config.unix_domains = {
    { name = 'fixture', socket_path = root .. '/sock', separate_control_socket = true,
      no_serve_automatically = true },
  }
end

local command = { args = config.default_prog }
local function bind(n, action)
  return { key = 'F' .. n, mods = 'NONE', action = action }
end
config.keys = {
  bind(1, act.ActivateCopyMode),
  bind(2, act.Search { CaseSensitiveString = 'Hidden' }),
  bind(3, act.ShowLauncher),
  bind(4, act.ToggleCommandDrawer { cols = 20, command = command }),
  bind(5, act.ToggleCommandOverlay(command)),
  bind(6, wezterm.action_callback(function(win)
    win:show_picker {
      items = { { id = 'one', label = 'Item' } },
      action = wezterm.action_callback(function() end),
    }
  end)),
  bind(7, act.SplitHorizontal { domain = 'CurrentPaneDomain', args = command.args }),
  bind(8, act.ActivatePaneByIndex(0)),
  bind(9, act.QuitApplication),
  bind(10, act.SpawnCommandInNewTab { domain = 'CurrentPaneDomain', args = command.args }),
  bind(11, act.ActivateTab(0)),
  bind(12, wezterm.action_callback(function(win)
    win:set_config_overrides { detect_password_input = not win:effective_config().detect_password_input }
  end)),
}

local function ready(win)
  if win:is_focused() then
    assert(io.open(root .. '/focused', 'w')):close()
  end
end
wezterm.on('window-config-reloaded', ready)
wezterm.on('window-focus-changed', ready)
return config
