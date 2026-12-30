local wezterm = require 'wezterm'
local socket = assert(os.getenv 'KEY_LATENCY_SOCKET')
assert(socket:match '^/private/tmp/vkl%.', 'a disposable socket is required')
local helper = assert(os.getenv 'KEY_LATENCY_HELPER')
local printing = assert(tonumber(os.getenv 'KEY_LATENCY_PRINTING'))
local idle = assert(tonumber(os.getenv 'KEY_LATENCY_IDLE'))
local board = assert(os.getenv 'KEY_LATENCY_BOARD')
local period = assert(tonumber(os.getenv 'KEY_LATENCY_PERIOD_MS'))

local function start_panes()
  -- A run's keys stay on one row, so the cursor's column counts them.
  wezterm.mux.spawn_window { args = { '/bin/cat' }, width = 1000, height = 40 }
  local window
  for index = 1, printing + idle do
    local every = index <= printing and period or 0
    local phase = (index * 37) % math.max(period, 1)
    local args = { helper, 'pane', '1000', tostring(every), tostring(phase), board, tostring(index) }
    if window then
      window:spawn_tab { args = args }
    else
      _, _, window = wezterm.mux.spawn_window { args = args, width = 173, height = 40 }
    end
  end
end

wezterm.on('mux-startup', function()
  local ok, problem = pcall(start_panes)
  if not ok then
    -- A server with some of its panes is of no use to the bench, which sees at once that this one ended.
    io.stderr:write('the panes did not start: ', tostring(problem):sub(1, 200), '\n')
    os.exit(1)
  end
end)

return {
  unix_domains = { { name = 'key-latency', socket_path = socket } },
  scrollback_lines = 20000,
}
