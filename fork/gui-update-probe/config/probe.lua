local wezterm = require 'wezterm'
local config = wezterm.config_builder()
config.front_end = "WebGpu"
config.default_prog = { "/bin/sleep", "300" }
config.check_for_updates = false
config.automatically_reload_config = false
local marker = os.getenv("TEST_GUI_CONFIG_MARKER")
if marker then
  local file = assert(io.open(marker, "w"))
  file:write("loaded")
  file:close()
end
if os.getenv('CHECK_MUX') then
  if os.getenv("CHECK_CLOSED_INPUT") then config.exit_behavior = "Hold" end
  config.unix_domains = {{ name=os.getenv('CHECK_DOMAIN'), socket_path=os.getenv('CHECK_MUX'), no_serve_automatically=true }}
  config.default_prog = { "/usr/bin/python3","-B",os.getenv("CHECK_PANE") }
  config.cursor_blink_rate = 0
  local history = os.getenv("CHECK_HISTORY")
  if history == "active-overlap" then
    config.enable_kitty_graphics = true
    config.window_decorations = "RESIZE"
  elseif history then
    config.initial_rows = 16
    config.initial_cols = 68
    config.enable_tab_bar = false
    config.window_decorations = "RESIZE"
    config.scrollback_lines = 512
    config.scroll_to_bottom_on_input = false
    local root = assert(os.getenv("CHECK_ROOT"))
    local function sample(win, pane)
      local d = pane:get_dimensions()
      local f = assert(io.open(root.."/extent-tmp", "w"))
      f:write(wezterm.json_encode({
        active=win:is_focused(), top=d.physical_top, rows=d.viewport_rows, cols=d.cols,
      }))
      f:close()
      assert(os.rename(root.."/extent-tmp", root.."/extent.json"))
    end
    config.keys = {
      {key="g", mods="CTRL|SHIFT", action=wezterm.action_callback(function(win)
        local d = win:get_dimensions()
        win:set_inner_size(d.pixel_width, d.pixel_height + 320)
      end)},
      {key="s", mods="CTRL|SHIFT", action=wezterm.action_callback(sample)},
      {key="u", mods="CTRL|SHIFT", action=wezterm.action.ScrollByLine(-1)},
    }
  end
  if os.getenv("CHECK_READING") or os.getenv("CHECK_OVERLAY_KEYS") then
    config.font = wezterm.font_with_fallback{"JetBrains Mono", "Hiragino Sans GB"}
    config.keys = {
      {key="f",mods="CTRL|SHIFT",action=wezterm.action.Search{Regex="Spot-[0-9]+"}},
      {key="c",mods="CMD",action=wezterm.action.CopyTo("Clipboard")},
    }
    config.status_update_interval=120
    local seq={}
    local function observe(win)
      local marker=io.open(os.getenv("CHECK_ROOT").."/observe-reading","r")
      if not marker then return end
      marker:close()
      local id=win:window_id()
      local pane=win:active_pane()
      if not pane then return end
      seq[id]=(seq[id] or 0)+1
      local mode=win:active_key_table()
      local text=win:get_selection_text_for_pane(pane)
      local value=text:match("^Spot%-%d%d%d$") or "-"
      local table_name=mode=="search_mode" and "search" or (mode=="copy_mode" and "copy" or "-")
      local later=os.getenv("CHECK_OVERLAY_KEYS")
      if later=="leader" or later=="table" then
        if text=="z" then value=text end
        if mode=="later" then table_name="table" end
        if not mode and win:leader_is_active() then table_name="leader" end
      end
      local dest=os.getenv("CHECK_ROOT").."/selection."..tostring(win:window_id())
      local staging=dest..".writing"
      local function fail(code)
        local file=assert(io.open(os.getenv("CHECK_ROOT").."/observer-errors","a"))
        file:write(code.."\n")
        file:close()
      end
      local f,_,code=io.open(staging,"w")
      if not f then fail("OPEN_"..tostring(code)) return end
      local metrics=wezterm.metrics.get_latency()
      local raw=(metrics["gui.event.RawKeyEvent"] or {}).count or "0"
      local keys=(metrics["gui.event.KeyEvent"] or {}).count or "0"
      f:write(value," ",tostring(seq[id])," ",table_name," ",raw," ",keys)
      f:close()
      local moved,_,errno=os.rename(staging,dest)
      if not moved then fail("RENAME_"..tostring(errno)) end
    end
    local started=false
    wezterm.on("window-config-reloaded",function()
      if started then return end
      started=true
      local function sample()
        for _,win in ipairs(wezterm.gui.gui_windows()) do
          observe(win)
        end
        wezterm.time.call_after(.13,sample)
      end
      wezterm.time.call_after(.13,sample)
    end)
  end
  if os.getenv("CHECK_SILENT_FONTS") then config.warn_about_missing_glyphs = false end
  if os.getenv("CHECK_PANELS") then
    local keys,tables=dofile(wezterm.config_dir .. '/panels.lua')
    config.keys=keys
    if tables then config.key_tables=tables end
    if os.getenv("CHECK_OVERLAY_KEYS")=="leader" then
      config.leader={key="a",mods="CTRL",timeout_milliseconds=60000}
    end
    local input=os.getenv("CHECK_ORDERED_INPUT")
    if input=="split-drag" or input=="split-chord" or input=="split-shift" or input=="split-reporting" then
      config.enable_tab_bar=true
      config.hide_tab_bar_if_only_one_tab=false
      config.tab_bar_at_bottom=true
      config.window_decorations="RESIZE"
    end
  end
  if os.getenv("CHECK_BUSY_OWNER") then
    config.keys={{key="b",mods="CTRL|SHIFT",action=wezterm.action_callback(function()
      local function mark(name)
        local f=assert(io.open(os.getenv("CHECK_ROOT").."/"..name,"w"))
        f:close()
      end
      mark("busy")
      os.execute("/bin/sleep 4")
      mark("resumed")
    end)}}
  end
  local effect=os.getenv("CHECK_SHADER")
  if effect then
    config.window_background_opacity=0.78
    config.text_background_opacity=0.87
    local function mark(win, label)
      local cfg=win:effective_config()
      local f=assert(io.open(os.getenv("CHECK_ROOT").."/shader-state","a"))
      f:write(label," ",cfg.webgpu_shader and "loaded" or "none"," ",
        tostring(cfg.webgpu_shader_fps)," ",win:is_focused() and "focused" or "other","\n")
      f:close()
    end
    config.keys={
      {key="s",mods="CTRL|SHIFT",action=wezterm.action_callback(function(win)
        local file=os.getenv("CHECK_ROOT").."/shader."
        local pane=effect=="pane-shader" or effect=="lantern"
        local overrides={webgpu_shader=file..(pane and "glsl" or "wgsl"),webgpu_shader_fps=0}
        if effect=="animated" then overrides.webgpu_shader_fps=20 end
        if effect=="lantern" then
          overrides.webgpu_shader_fps=60
          overrides.webgpu_shader_animation_duration_ms=1300
        end
        win:set_config_overrides(overrides)
        mark(win,"enabled")
      end)},
      {key="d",mods="CTRL|SHIFT",action=wezterm.action_callback(function(win)
        win:set_config_overrides({})
        mark(win,"disabled")
      end)},
    }
  end
  if os.getenv("CHECK_TEXT_TARGET") then
    local wrapped = os.getenv("CHECK_TEXT_TARGET") == "wrapped-target"
    local target = wrapped and "alphaOmega" or "https://example.invalid/ink"
    if wrapped then
      wezterm.on("text-target-spans",function(text)
        local rows={}
        local number=0
        for line in (text.."\n"):gmatch("([^\n]*)\n") do
          number=number+1
          local first,last=line:find("alpha",1,true)
          if not first then first,last=line:find("Omega",1,true) end
          if first then table.insert(rows,{number,first,last}) end
        end
        if #rows==2 then return {rows} end
        return {}
      end)
    end
    local selected=wezterm.action_callback(function(win,pane)
      local text=win:get_selection_text_for_pane(pane)
      local f=assert(io.open(os.getenv("CHECK_ROOT").."/target-result","a"))
      f:write(text==target and "exact" or "other")
      f:close()
    end)
    config.keys={
      {key="j",mods="CTRL|SHIFT",action=wezterm.action.QuickSelectArgs{
         alphabet="ab",patterns={"absent-from-fixture"},action=selected,
         target_rules={{regex=wrapped and "alphaOmega" or "https://example[.]invalid/ink",format="$0"}},
      }},
      {key="c",mods="CMD",action=wezterm.action.CopyTo("Clipboard")},
    }
  end
  if os.getenv("CHECK_COMMAND_VIEW") then
    local view={label="Local",args={"/usr/bin/python3","-B",os.getenv("CHECK_PANE"),"view"}}
    config.use_fancy_tab_bar=true
    config.enable_tab_bar=true
    config.hide_tab_bar_if_only_one_tab=false
    if os.getenv("CHECK_COMMAND_VIEW") ~= "command-search" then config.command_overlay_tab=view end
    local observing=false
    wezterm.on('window-config-reloaded',function()
      if observing then return end
      observing=true
      local seq=0
      local function sample()
        for _,win in ipairs(wezterm.gui.gui_windows()) do
          local pane=win:active_pane()
          if pane and win:is_command_overlay_shown() then
            seq=seq+1
            local active=win:active_key_table()
            local selected=win:get_selection_text_for_pane(pane)
            local dest=os.getenv("CHECK_ROOT").."/command-state"
            local f=assert(io.open(dest..".tmp","w"))
            f:write(wezterm.json_encode({
              seq=seq,search=active=="search_mode",copy=active=="copy_mode",match=selected=="OverlayOnly"
            }))
            f:close()
            assert(os.rename(dest..".tmp",dest))
          end
        end
        wezterm.time.call_after(.15,sample)
      end
      wezterm.time.call_after(.15,sample)
    end)
    local toggle=wezterm.action.ToggleCommandOverlay(view)
    if os.getenv("CHECK_COMMAND_VIEW") == "command-retirement" then
      toggle=wezterm.action.Multiple{toggle, wezterm.action_callback(function()
        local file=assert(io.open(os.getenv("CHECK_ROOT").."/command-routed","w"))
        file:close()
      end)}
    end
    config.keys={
      {key="0",mods="CMD",action=toggle},
      {key="f",mods="CTRL|SHIFT",action=wezterm.action.Search{CaseSensitiveString="OverlayOnly"}},
      {key="c",mods="CMD",action=wezterm.action.CopyTo("Clipboard")},
    }
  end
  if os.getenv("CHECK_GROUPS") then
    dofile(wezterm.config_dir .. '/groups.lua')(config)
  end
  if os.getenv("CHECK_TAB_FIT") then
    dofile(wezterm.config_dir .. '/rows.lua')(config)
  end
  if os.getenv("CHECK_PROJECTS") then
    config.keys=dofile(wezterm.config_dir .. '/projects.lua')
  end
  if os.getenv("CHECK_SELECTORS") then
    config.keys=dofile(wezterm.config_dir .. '/selectors.lua')
  end
  if os.getenv("CHECK_DIALOG") then
    config.keys = dofile(wezterm.config_dir .. '/dialogs.lua')
  end
  if os.getenv("CHECK_MINIMIZE") then
    config.keys = {{key="m",mods="CTRL|SHIFT",action=wezterm.action.Hide}}
  end
  if os.getenv("CHECK_CARET") then
    config.colors={cursor_bg="#0000ff",cursor_border="#0000ff",cursor_fg="#000000"}
    local root=os.getenv("CHECK_ROOT")
    local watching=false
    wezterm.on("window-config-reloaded",function()
      if watching then return end
      watching=true
      local function read_cursor()
        local request=io.open(root.."/cursor-request","r")
        if request then
          local serial=request:read("*a")
          request:close()
          for _,w in ipairs(wezterm.gui.gui_windows()) do
            local d=w:get_dimensions()
            local pane=w:active_pane()
            if d.is_full_screen and pane then
              local c=pane:get_cursor_position()
              local t=pane:get_dimensions()
              local sample={id=serial,x=c.x,y=c.y-t.physical_top,focused=w:is_focused(),
                window=w.remote_window_id and w:remote_window_id(),
                cols=t.cols,rows=t.viewport_rows,width=t.pixel_width,height=t.pixel_height}
              local f=assert(io.open(root.."/cursor-tmp","w"))
              f:write(wezterm.json_encode(sample))
              f:close()
              assert(os.rename(root.."/cursor-tmp",root.."/cursor.json"))
              os.remove(root.."/cursor-request")
              break
            end
          end
        end
        wezterm.time.call_after(.12,read_cursor)
      end
      wezterm.time.call_after(.12,read_cursor)
    end)
  end
  local fullscreen = os.getenv("CHECK_FULLSCREEN")
  if fullscreen then
    config.native_macos_fullscreen_mode = fullscreen == "native"
    config.keys = {{key="f",mods="CTRL|SHIFT",action=wezterm.action.ToggleFullScreen}}
    if os.getenv("CHECK_LUA_FULLSCREEN") then
      local requested=false
      wezterm.on("window-config-reloaded", function(win)
        if requested then return end
        requested = true
        local function full()
          local f = io.open(os.getenv("CHECK_ROOT") .. "/enter", "r")
          if not f then wezterm.time.call_after(.10, full);return end
          f:close()
          win:toggle_fullscreen()
        end
        wezterm.time.call_after(.10, full)
      end)
    end
    wezterm.on("window-resized",function(win)
      local d=win:get_dimensions()
      if d.is_full_screen then wezterm.log_info("CHECK_IN_FULLSCREEN") end
    end)
  end
  config.initial_cols = os.getenv("CHECK_PROJECTS") and 125 or 65
  config.initial_rows = os.getenv("CHECK_PROJECTS") and 38 or 16
  if os.getenv("CHECK_KEYS") then
    config.use_ime=os.getenv('CHECK_KEYS')~='keys-uncomposed'
    config.periodic_stat_logging=wezterm.gui and 1 or 0
  end
  if os.getenv("CHECK_MEASURE") then dofile(wezterm.config_dir.."/measure.lua")(config) end
  if os.getenv("CHECK_PACKING") then dofile(wezterm.config_dir.."/packing.lua")(config) end
  local native=os.getenv("CHECK_NATIVE_INPUT")
  if native then
    if native=="pinyin-display" then
      config.force_reverse_video_cursor=true
      config.font=wezterm.font_with_fallback{"JetBrains Mono","Heiti SC"}
    end
    config.use_ime=native~="dead-key"
    config.use_dead_keys=true
    config.send_composed_key_when_left_alt_is_pressed=true
    config.keys={
      {key="v",mods="CMD",action=wezterm.action.PasteFrom("Clipboard")},
      {key="c",mods="CMD",action=wezterm.action.CopyTo("Clipboard")},
    }
    if native=="hover" then
      config.hover_preview = {
        mods='ALT', domains={os.getenv("CHECK_DOMAIN")},
        command={'/usr/bin/python3','-B',os.getenv('CHECK_PANE'),'preview'},
        rules={{regex=[[/synthetic/preview[.]swift]],format='$0'}},
        delay_ms=100,
      }
    end
    if native=="replay" then
      config.status_update_interval=140
      config.initial_cols=67
      config.initial_rows=18
      config.font_size=14.0
      config.colors={background="#131c27",foreground="#e1e9f2",selection_bg="#7dd7c7",selection_fg="#152333"}
      table.insert(config.keys,{key="b",mods="CTRL|SHIFT",action=wezterm.action.ScrollToBottom})
    end
    if native=="drag" or native=="hover" or native=="replay" then
      config.enable_tab_bar=false
      config.window_decorations="RESIZE"
      config.window_padding={left=0,right=0,top=0,bottom=0}
      config.mouse_bindings={
        {event={Down={streak=1,button="Left"}},mods="NONE",action=wezterm.action.SelectTextAtMouseCursor("Block")},
        {event={Drag={streak=1,button="Left"}},mods="NONE",action=wezterm.action.ExtendSelectionToMouseCursor("Block")},
        {event={Up={streak=1,button="Left"}},mods="NONE",action=wezterm.action.CompleteSelection("Clipboard")},
      }
      local function size(win)
        if not win:is_focused() then return end
        local pane=win:active_pane()
        if pane==nil then return end
        local dims=pane:get_dimensions()
        local dest=os.getenv("CHECK_ROOT").."/focused-size"
        local info={cols=dims.cols,rows=dims.viewport_rows}
        if native=="replay" then
          info.prompt=pane:get_cursor_position().y-dims.physical_top
          info.sample=pane:get_lines_as_text():find("window_host.rs",1,true)~=nil
        end
        if native=="hover" then
          info.domain=pane:get_domain_name()==os.getenv("CHECK_DOMAIN")
          info.available=pane:get_lines_as_text():find("/synthetic/preview.swift",1,true)~=nil
          info.configured=win:effective_config().hover_preview~=nil
        end
        local f=assert(io.open(dest..".tmp","w"))
        f:write(wezterm.json_encode(info))
        f:close()
        assert(os.rename(dest..".tmp",dest))
      end
      if native=="replay" then
        local sampling=false
        wezterm.on("window-config-reloaded",function()
          if sampling then return end
          sampling=true
          local function update()
            for _,win in ipairs(wezterm.gui.gui_windows()) do size(win) end
            wezterm.time.call_after(.15,update)
          end
          wezterm.time.call_after(.15,update)
        end)
      else
        wezterm.on("window-focus-changed",size)
        wezterm.on("update-status",size)
      end
    end
  end
  if os.getenv("CHECK_MANY") then
    local started=false
    wezterm.on("window-config-reloaded",function()
      if started then return end
      started=true
      local function sample()
        local seen=0
        for _,w in ipairs(wezterm.gui.gui_windows()) do
          local pane=w:active_pane()
          if pane and pane:get_lines_as_text():find("Retained window",1,true) then
            local f=assert(io.open(os.getenv("CHECK_ROOT").."/received."..tostring(w:window_id()),"w"))
            f:close()
            seen=seen+1
          end
        end
        if seen~=2 then wezterm.time.call_after(.15,sample) end
      end
      wezterm.time.call_after(.15,sample)
    end)
  end
  if os.getenv("CHECK_GROUPS")=="group-grid" or os.getenv("CHECK_MANY") then
    config.initial_cols=32
    config.initial_rows=7
  end
end
return config
