-- This configuration only sees the disposable server and synthetic input.
local wezterm = require 'wezterm'
local act = wezterm.action
local root = assert(os.getenv('CHECK_ROOT'))
if os.getenv("CHECK_ORDERED_INPUT") then
  local function notice(name)
    return wezterm.action_callback(function(_,pane)
      local f=assert(io.open(root.."/dialog-events","a"))
      f:write(name," ",tostring(pane:pane_id()),"\n")
      f:close()
    end)
  end
  local pattern=os.getenv("CHECK_OVERLAY_KEYS")=="search" and "SPOT-065" or ""
  local close=act.Multiple{
    act.CloseCurrentTab{confirm=false},act.Multiple{act.PasteFrom("Clipboard")}
  }
  if os.getenv("CHECK_ORDERED_INPUT")=="deferred-close-dialog" then
    close=act.Multiple{
      notice("dialog"),act.CloseCurrentTab{confirm=false},
      act.Multiple{act.PasteFrom("Clipboard"),notice("after")}
    }
  end
  local keys = {
    {key="c",mods="CMD",action=act.CopyTo("Clipboard")},
    {key="t",mods="CTRL|SHIFT",action=close},
    {key="d",mods="CTRL|SHIFT",action=act.Multiple{notice("split"),act.ShowDebugOverlay}},
    {key="b",mods="CTRL|SHIFT",action=notice("queued")},
    {key="y",mods="CTRL|SHIFT",action=notice("confirm")},
    {key="z",mods="CTRL|SHIFT",action=act.Multiple{notice("split"),act.CloseCurrentPane{confirm=true}}},
    {key="a",mods="CTRL|SHIFT",action=notice("next")},
    {key="g",mods="CTRL|SHIFT",action=act.Multiple{
      act.SwitchToWorkspace{name="disposable-input",spawn={args={"/bin/sleep","20"}}},
      act.CloseCurrentPane{confirm=false},act.Multiple{act.PasteFrom("Clipboard")}
    }},
    {key="j",mods="CTRL|SHIFT",action=act.Multiple{
      act.ActivateTab(1),act.Multiple{act.PasteFrom("Clipboard")}
    }},
    {key="h",mods="CTRL|SHIFT",action=act.ActivatePaneByIndex(0)},
    {key="l",mods="CTRL|SHIFT",action=act.ActivatePaneByIndex(1)},
    {key="f",mods="CTRL|SHIFT",action=act.Search{CaseSensitiveString=pattern}},
    {key="r",mods="CTRL|SHIFT",action=act.ScrollToTop},
    {key="0",mods="CTRL|SHIFT",action=act.ActivateTab(0)},
    {key="m",mods="CTRL|SHIFT",action=act.Multiple{act.PasteFrom("Clipboard"),act.ActivateTab(1)}},
    {key="v",mods="CTRL|SHIFT",action=act.SendString("s")},
    {key="u",mods="CTRL|SHIFT",action=act.SendKey{key="k",mods="NONE"}},
    {key="k",mods="CTRL|SHIFT",action=act.PasteFrom("Clipboard")},
    {key="q",mods="CTRL|SHIFT",action=act.Multiple{act.SendString("m")}},
    {key="w",mods="CTRL|SHIFT",action=wezterm.action_callback(function(_,pane)
      pane:send_text("l")
    end)},
  }
  local later=os.getenv("CHECK_OVERLAY_KEYS")
  if later=="leader" or later=="table" then
    local bindings={
      {key="z",action=notice("stolen")},
      {key="b",action=notice("later")},
    }
    if later=="table" then
      table.insert(keys,{key="e",mods="CTRL|SHIFT",action=act.ActivateKeyTable{
        name="later",one_shot=true,
      }})
      return keys,{later=bindings}
    end
    for _,binding in ipairs(bindings) do
      binding.mods="LEADER"
      table.insert(keys,binding)
    end
  end
  return keys
end
local function record(value)
  local f=assert(io.open(root..'/panel-actions','a'))
  f:write(value,'\n')
  f:close()
end
local registry=os.getenv('CHECK_REGISTRY')
if registry then
  -- The two interpreters register callbacks in exactly the same order.
  -- Re-evaluate the keys but keep a mouse binding from the first caller.
  local owner=wezterm.GLOBAL.registry or 'first'
  local choose=wezterm.action_callback(function() record(owner) end)
  local saved
  wezterm.on('augment-command-palette',function()
    return saved and {{brief='zzq',action=saved}} or {}
  end)
  local function returned(key,open)
    return {key=key,mods='CTRL|SHIFT',action=wezterm.action_callback(function(win,pane)
      assert(owner=='second')
      saved=win:get_config_overrides().mouse_bindings[1].action
      open(win,pane,saved)
    end)}
  end
  return {
    {key='s',mods='CTRL|SHIFT',action=choose},
    {key='r',mods='CTRL|SHIFT',action=wezterm.action_callback(function(win,pane)
      assert(owner=='first')
      wezterm.GLOBAL.registry='second'
      win:set_config_overrides{
        scrollback_lines=2001,
        mouse_bindings={{event={Down={streak=1,button='Left'}},mods='NONE',action=choose}},
      }
      assert(win:effective_config().scrollback_lines==2001)
      record(choose.EmitEvent)
      if registry=='registry-palette' then win:perform_action(act.ActivateCommandPalette,pane)
      elseif registry=='registry-launcher' then
        win:perform_action(act.ShowLauncherArgs{flags='FUZZY|KEY_ASSIGNMENTS'},pane)
      end
    end)},
    returned('v',function(w,p,a) w:perform_action(act.Multiple{act{Multiple={a}}},p) end),
    returned('p',function(w,_,a) w:show_picker{items={{id='it',label='Item'}},action=a} end),
    returned('c',function(w,_,a) w:show_card_grid{cards={{id='it',title='Item'}},action=a} end),
    returned('a',function(w,p) w:perform_action(act.ActivateCommandPalette,p) end),
  }
end
local chosen=wezterm.action_callback(function() record('palette') end)
wezterm.on('augment-command-palette',function()
  return {{brief='zzq',doc='fixture item',action=chosen}}
end)
local selected=wezterm.action_callback(function(win,pane)
  local text=win:get_selection_text_for_pane(pane)
  record(text:match("^Choice[1234]$") or 'wrong')
end)
return {
  {key='p',mods='CTRL|SHIFT',action=act.ActivateCommandPalette},
  {key='g',mods='CTRL|SHIFT',action=act.CharSelect{group='UnicodeNames', copy_on_select=false}},
  {key='s',mods='CTRL|SHIFT',action=act.PaneSelect{alphabet='ab',show_pane_ids=true}},
  {key='z',mods='CTRL|SHIFT',action=act.TogglePaneZoomState},
  {key='t',mods='CTRL|SHIFT',action=act.ShowTabNavigator},
  {key='b',mods='CTRL|SHIFT',action=act.ActivateTab(1)},
  {key='l',mods='CTRL|SHIFT',action=act.ActivatePaneByIndex(1)},
  {key='d',mods='CTRL|SHIFT',action=act.ShowDebugOverlay},
  {key='j',mods='CTRL|SHIFT',action=act.QuickSelectArgs{alphabet='ab',patterns={'Choice[1234]'},action=selected}},
}
