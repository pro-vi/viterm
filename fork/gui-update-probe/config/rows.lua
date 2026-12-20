local w=require 'wezterm'
local root=assert(os.getenv('CHECK_ROOT'))
local started=false
w.on('window-config-reloaded',function()
  if started then return end
  started=true
  local requested
  local variant=os.getenv('CHECK_TAB_FIT')
  local observation=0
  local function read()
    local windows=w.gui.gui_windows()
    if #windows==2 then
      local states={}
      observation=observation+1
      local f=io.open(root..'/override','r')
      if f then f:close() end
      for i,win in ipairs(windows) do
        local n=#win:mux_window():tabs()
        local id=tostring(win:window_id())
        local owner=(variant=='tab-fit-one' and n==1)
                or (variant=='tab-fit-seven' and n==7) or (variant=='tab-fit' and i==1)
        if f and owner and not requested then
          win:set_tab_bar_rows(3)
          requested=id
        end
        local fit=win:tab_bar_fit()
        local d=win:active_pane():get_dimensions()
        local pixels=win:get_dimensions()
        states[id]={tabs=n,rows=win:get_tab_bar_rows(),
          cols=d.cols,viewport=d.viewport_rows,
          width=pixels.pixel_width,height=pixels.pixel_height,
          fit=fit and {rows=fit.rows,min=fit.rows_min,full=fit.rows_full,
            width=fit.title_width,counts=fit.tabs_per_row} or nil}
      end
      local sample={sequence=observation,selected=requested,windows=states}
      local out=assert(io.open(root..'/fit.tmp','w'))
      out:write(w.json_encode(sample))
      out:close()
      assert(os.rename(root..'/fit.tmp',root..'/fit.json'))
    end
    w.time.call_after(.15,read)
  end
  w.time.call_after(.15,read)
end)

return function(c)
  c.tab_bar_at_bottom=true
  c.use_fancy_tab_bar=true
  c.enable_tab_bar=true
  c.hide_tab_bar_if_only_one_tab=false
  c.tab_bar_rows=2
  c.tab_min_width=5
  c.tab_max_width=26
  c.tab_bar_status_width=10
  w.on('format-tab-title',function(tab)
    return string.format('Document %02d  abcdefghij',tab.tab_index+1)
  end)
  w.on('update-status',function(win)
    win:set_right_status('First row',1)
    win:set_right_status('Second row',2)
  end)
end
