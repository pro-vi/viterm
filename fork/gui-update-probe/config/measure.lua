local w = require 'wezterm'
local root = assert(os.getenv('CHECK_ROOT'))
local started = false

return function(c)
  c.initial_cols = 90
  c.initial_rows = 26
  c.enable_tab_bar = false
  c.window_decorations = 'RESIZE'
  c.window_padding = {left=0,right=0,top=0,bottom=0}
  c.window_background_opacity = .92
  c.text_background_opacity = .88
  c.webgpu_shader = root..'/shader.glsl'
  c.webgpu_shader_fps = 60
  c.webgpu_shader_animation_duration_ms = 1300
  c.periodic_stat_logging = w.gui and 1 or 0
  c.scrollback_lines = 1200
  c.adjust_window_size_when_changing_font_size = true
  w.on('window-config-reloaded',function()
    if started then return end
    started = true
    local adjusted = false
    local function sample()
      local windows = w.gui.gui_windows()
      if #windows == 2 then
        local data = {}
        for _,win in ipairs(windows) do
          local pane = win:active_pane()
          if pane then
            local focused = win:is_focused()
            local dims = pane:get_dimensions()
            local g = win:get_dimensions()
            local cfg = win:effective_config()
            if not focused and not adjusted then
              adjusted = true
              win:set_config_overrides({dpi=120, font_size=17.0})
            end
            table.insert(data,{id=win:window_id(),focused=focused,dpi=g.dpi,
              window_width=g.pixel_width,window_height=g.pixel_height,
              cols=dims.cols,rows=dims.viewport_rows,
              shader=cfg.webgpu_shader~=nil,fps=cfg.webgpu_shader_fps,
              opacity=cfg.window_background_opacity,cell=cfg.text_background_opacity})
          end
        end
        if #data==2 then
          local f = assert(io.open(root..'/pair.tmp','w'))
          f:write(w.json_encode(data))
          f:close()
          assert(os.rename(root..'/pair.tmp',root..'/pair.json'))
          local finish=io.open(root..'/configured','r')
          if finish then finish:close();return end
        end
      end
      w.time.call_after(.25,sample)
    end
    w.time.call_after(.25,sample)
  end)
end
