-- The config of the hover preview probe's GUI: one local pane that prints a
-- cited path, and the helper under test. The run writes its logs elsewhere,
-- because the GUI watches this file's folder.
local wezterm = require 'wezterm'
local config = wezterm.config_builder()
config.front_end = 'WebGpu'
config.automatically_reload_config = false
config.initial_cols = 100
config.initial_rows = 30
config.enable_tab_bar = false
config.window_decorations = 'RESIZE'
config.window_padding = { left = 0, right = 0, top = 0, bottom = 0 }
config.default_prog = { os.getenv('PROBE_HERE') .. '/pane.sh', os.getenv('PROBE_FILE') }
config.hover_preview = {
  mods = 'ALT',
  domains = { 'local' },
  command = { os.getenv('PROBE_HELPER'), '--peek' },
  rules = { { regex = [[/[\w./-]+\.swift(?::\d+)?]], format = '$0' } },
  delay_ms = 180,
}
return config
