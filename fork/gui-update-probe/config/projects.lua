-- Load the launcher's real model builders with an isolated data set.
local w = require 'wezterm'
local root = assert(os.getenv('CHECK_ROOT'))
local ps = dofile(root .. '/project_switcher.lua')
local sl = dofile(root .. '/space_launcher.lua')
local themes = dofile(root .. '/tab_themes.lua')
local function record(value)
  local f = assert(io.open(root .. '/product-actions', 'a'))
  f:write(value,'\n')
  f:close()
end
local state,query,selected_pane,selected_tab
local function opening_project(win,pane)
  local remote=win:remote_window_id()
  local tab=win:active_tab()
  local halves=tab:panes_with_info()
  table.sort(halves,function(a,b) return a.left < b.left end)
  if #halves~=2 or halves[1].pane:pane_id()~=pane:pane_id() then record('not-left') return false end
  local file=assert(io.open(root..'/project-'..remote..'.json'))
  local ids=w.json_parse(file:read('*a'))
  file:close()
  file=assert(io.open(root..'/opening-window','w'))
  file:write(tostring(remote))
  file:close()
  local targets={}
  for i,part in ipairs(halves) do
    targets[i]={gui_id=part.pane:pane_id(),mux_id=ids[i],agent='shell',left=part.left,
      top=part.top,width=part.width,height=part.height,is_active=part.is_active}
  end
  selected_pane,selected_tab=targets[2].gui_id,tab:tab_id()
  query='p'..tostring(ids[2])
  state={mode='root',snapshot=ps.build_snapshot({
    home='/fixture',domain='fixture',remote=false,map_rows={},tabs={{
      window_id=win:window_id(),tab_id=selected_tab,tab_index=1,title='editor',
      is_current_window=true,project='Sample',cwd='/fixture/Sample',panes=targets,
    }},
  })}
  return true
end
local pick,grid,origin
local function show(win)
  local options={look='pills'}
  if state.mode=='root' then
    options.initial_query=state.root_query or query
    win:show_picker(ps.build_root_picker(state.snapshot,themes.picker('pills'),pick,options))
    record('root')
  else
    win:show_picker(ps.build_drill_picker(state.snapshot,state.project,themes.picker('pills'),pick,options))
    record('drill')
  end
end
pick=w.action_callback(function(win,pane,result)
  if origin~=pane:pane_id() then record('source-changed') return end
  local intent=ps.decide(state,result)
  if intent.kind=='drill' then
    state.mode,state.project,state.root_query='drill',intent.project,intent.root_query
    show(win)
  elseif intent.kind=='back' then
    state.mode,state.root_query='root',intent.root_query
    show(win)
  elseif intent.kind=='activate' and intent.pane_id==selected_pane
      and intent.tab_id==selected_tab and result.query==query then
    w.mux.get_pane(intent.pane_id):activate()
    record('target')
  else record('unexpected') end
end)
local spaces,selected
local function collect(win)
  local windows={}
  selected=nil
  for _,mw in ipairs(w.mux.all_windows()) do
    local workspace,title=mw:get_workspace(),mw:get_title()
    if workspace=='slate' and title==os.getenv("CHECK_PROJECTS") then selected=mw:window_id() end
    windows[#windows+1]={
      window_id=mw:window_id(), workspace=workspace, window_name=title,
      tabs={{folder_key=workspace,title=title}},
    }
  end
  if #windows~=4 or not selected then record('missing-parked-window') return false end
  spaces=sl.build_snapshot({
    current_domain='fixture',current_window_id=win:window_id(),
    active_workspace=w.mux.get_active_workspace(),windows=windows,
  })
  return true
end
grid=w.action_callback(function(win,pane,result)
  if origin~=pane:pane_id() then record('source-changed') return end
  local intent=sl.decide(spaces,result)
  if intent.kind=='switch_workspace' and intent.workspace=='slate' and intent.window_id==selected then
    if sl.focus_window(w.mux,intent) then record('workspace') else record('unavailable') end
  else record('unexpected') end
end)
return {
  {key='h',mods='CTRL|SHIFT',action=w.action.ActivatePaneByIndex(0)},
  {key='p',mods='CTRL|SHIFT',action=w.action_callback(function(win,pane)
     origin=pane:pane_id()
     if opening_project(win,pane) then show(win) end
  end)},
  {key='o',mods='CTRL|SHIFT',action=w.action_callback(function(win,pane)
     origin=pane:pane_id()
     if not collect(win) then return end
     win:show_card_grid(sl.build_card_grid(spaces,themes.card_grid('pills'),grid,{
       look='pills',quiet_expanded=true,initial_filter_active=true,initial_query='slate',initial_selected_id='win:'..tostring(selected)
     }))
     record('spaces')
  end)},
}
