local wezterm = require 'wezterm'
local home = assert(os.getenv 'TYPED_PROGRAM_HOME')
assert(home:match '^/private/tmp/vtp%.', 'a disposable folder is required')

wezterm.on('mux-startup', function()
  -- The program that is typed into, and a pane for the focus to be in when it is not in that one.
  local _, typed, window = wezterm.mux.spawn_window {
    args = { '/bin/sh', home .. '/program.sh' },
    width = 130,
    height = 45,
  }
  local _, other = window:spawn_tab { args = { '/bin/cat' } }
  local file = assert(io.open(home .. '/panes.new', 'w'))
  file:write(typed:pane_id(), ' ', other:pane_id())
  file:close()
  assert(os.rename(home .. '/panes.new', home .. '/panes'))
end)

-- The probe replaces this file to switch the option. The server watches the folder that its config is in.
local file = assert(io.open(home .. '/config/option'))
local option = file:read 'a'
file:close()

return {
  unix_domains = { { name = 'typed-program', socket_path = home .. '/sock' } },
  mux_server_interactive_priority = option == 'on',
  mux_enable_ssh_agent = false,
}
