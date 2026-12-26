local w = require 'wezterm'
local root = assert(os.getenv('CHECK_ROOT'))
local paints = { '#ff0000','#00ff00','#ffff00','#0000ff','#ff00ff','#00ffff' }
local first = true

local function record(key, data)
  local dest = root .. '/' .. key .. '.json'
  local f = assert(io.open(dest .. '.tmp','w'))
  f:write(w.json_encode(data))
  f:close()
  assert(os.rename(dest .. '.tmp',dest))
end

return function(c)
  c.tab_bar_at_bottom = true
  c.use_fancy_tab_bar = true
  c.enable_tab_bar = true
  c.hide_tab_bar_if_only_one_tab = false
  c.show_new_tab_button_in_tab_bar = false
  c.show_close_tab_button_in_tabs = false
  c.tab_bar_rows = 2
  c.tab_min_width = 4
  c.tab_max_width = 17
  c.fancy_tab_bar_style = { tab_gap=0,tab_corner_size=0 }
  c.initial_cols = 118
  c.initial_rows = 14
  c.periodic_stat_logging = w.gui and 1 or 0
  c.window_decorations = "RESIZE"
  w.on('format-tab-title',function(tab)
    local titles = {'1','2','Packing','Another title','Arc','Target','Notes'}
    local i = tab.tab_index+1
    if i <= 2 then return titles[i] end
    return {{Background={Color=paints[i-1]}},{Foreground={Color='#202020'}},
            {Text=titles[i]}}
  end)
  local configured = {}
  local requested
  w.on('window-config-reloaded',function()
    if not first then return end
    first = false
    local function sample()
      local windows = w.gui.gui_windows()
      if #windows == 2 then
        local focus = io.open(root..'/focus','r')
        local desired
        if focus then desired = focus:read('*a');focus:close() end
        local control=io.open(root..'/partial','r')
        local early
        if control then early=control:read('*a');control:close() end
        for _,win in ipairs(windows) do
          local mw = win:mux_window()
          local tabs = mw:tabs()
          local ids = {}
          for i,tab in ipairs(tabs) do ids[i] = tab:tab_id() end
          local key = #ids == 7 and 'strip' or 'reader'
          if os.getenv('CHECK_PAIR') then key='strip-'..tostring(win:window_id()) end
          local label=early==key and 'Premature' or 'Fold'
          if #ids == 7 and configured[key]~=label then
            win:set_tab_groups({{tabs={ids[1],ids[2]},label=label,background=paints[1]}})
            configured[key] = label
          end
          local fit, active = win:tab_bar_fit(), mw:active_tab()
          if fit and active and (#ids == 1 or #ids == 7) then
            if desired == key and requested ~= key then
              requested = key
              win:focus()
            end
            record(key, {counts=fit.tabs_per_row, width=fit.title_width, tabs=ids,
                  active=active:tab_id(), focused=win:is_focused(), window=win:window_id()})
          end
        end
      end
      w.time.call_after(.10,sample)
    end
    w.time.call_after(.10,sample)
  end)
end
