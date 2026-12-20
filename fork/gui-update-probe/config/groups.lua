local w = require 'wezterm'
local root = assert(os.getenv('CHECK_ROOT'))
local case = assert(os.getenv('CHECK_GROUPS'))
local function record(name,text)
  local out = assert(io.open(root .. '/' .. name .. '.tmp', 'w'))
  out:write(tostring(text))
  out:close()
  assert(os.rename(root .. '/' .. name .. '.tmp', root .. '/' .. name))
end

return function(c)
  c.tab_bar_at_bottom = true
  c.use_fancy_tab_bar = true
  c.enable_tab_bar = true
  c.tab_max_width = 14
  c.quick_select_alphabet = 'asdfghjkl'
  c.fancy_tab_bar_style = { active_tab_title_background=false }
  c.status_update_interval = 150
  if case=='group-expand' or case=='group-expand-fit' then
    c.tab_group_expand_active = true
  end
  if case=='group-expand-fit' then
    c.tab_min_width = 5
    c.tab_bar_rows = 2
  end
  w.on('format-tab-title',function(tab)
    return string.format('Document %02d', tab.tab_index + 1)
  end)
  local configured = {}
  w.on('update-status',function(win)
    local mw = win:mux_window()
    local tabs = mw:tabs()
    if #tabs < 4 then return end
    local key = tostring(win:window_id())
    local ids = {}
    for i,tab in ipairs(tabs) do ids[i] = tab:tab_id() end
    if not configured[key] then
      win:set_tab_groups({
        {tabs={ids[1],ids[2]},label='Left',marks={{tab=ids[2],glyph='!'}}},
        {tabs={table.unpack(ids,3)},label='Right',busy='*',marks={{tab=ids[3],glyph='+'}}},
      })
      configured[key] = true
      record('configured.' .. key, #ids)
    end
    local tab = mw:active_tab()
    if tab then record('active.'..key, tab:tab_id()) end
  end)
  local function action(win,kind)
    local tabs = win:mux_window():tabs()
    local key = tostring(win:window_id())
    local ok
    if kind=='hints' then
      ok = win:show_tab_group_hints()
    elseif case=='group-grid' then
      ok = win:open_tab_group_popup(4)
    else
      ok = win:toggle_tab_group_popup()
    end
    record('open-'..kind,w.json_encode({
      window=key,ok=ok,second=tabs[2]:tab_id(),
      active=win:mux_window():active_tab():tab_id()
    }))
  end
  c.keys = {
    {key='g',mods='CTRL|SHIFT',action=w.action_callback(function(win) action(win,'popup') end)},
    {key='h',mods='CTRL|SHIFT',action=w.action_callback(function(win) action(win,'hints') end)},
  }
end
