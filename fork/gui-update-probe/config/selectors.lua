-- Test only. All choices and targets are synthetic.
local wz = require 'wezterm'
local root = assert(os.getenv('CHECK_ROOT'))
local function version()
  local f = io.open(root .. '/revision','r')
  if not f then return 0 end
  local n = tonumber(f:read('*a'))
  f:close()
  return n
end
local rev=version()
local function record(value)
  local f=assert(io.open(root .. '/selector-events','a'))
  f:write(tostring(rev),' ',value,'\n')
  f:close()
end
for _=1,rev do wz.action_callback(function() record('wrong') end) end
local started=false
wz.on('window-config-reloaded',function()
  if started then return end
  started=true
  record('ready')
  local function reload()
    if version()~=rev then wz.reload_configuration()
    else wz.time.call_after(.1,reload) end
  end
  wz.time.call_after(.1,reload)
end)

local picker,source
local function target(win,pane)
  if source~=pane:pane_id() then record('wrong-pane') return false end
  return true
end
local function show(win,drill)
  local first={id='alpha',text='reading'}
  local second={id='beta',text='reading'}
  local order=(rev%2==0) and {first,second} or {second,first}
  local items=drill and {{id='history',label='History'},{id='active',label='Active'}} or
    {{label='Toolbox',id='project',sub_items=order},{label='Extra',id='other'}}
  win:show_picker{
    action=picker,initial_query=drill and '' or 'read',
    initial_selected_id=drill and 'active' or 'project',items=items,
    breadcrumb=drill and 'Inside' or nil,
    keys={{key='Enter',name='confirm'},{key='Tab',name='drill'},
          {key='Escape',name='back'},{key='F6',name='again',keep_open=true}},
    style={max_rows=3},
  }
  record(drill and 'drill' or 'root')
end
picker=wz.action_callback(function(win,pane,r)
  if not target(win,pane) then return end
  if r.key=='back' and r.id=='active' then show(win,false) return end
  if r.id~='project' or r.query~='read' then record('wrong-selection') return end
  if r.key=='drill' then show(win,true) return end
  record(r.key..'-'..(r.sub_id or 'none'))
end)
local cards=wz.action_callback(function(win,pane,r)
  if not target(win,pane) then return end
  if r.kind=='key' and r.action_id=='again' then record('page-'..r.id) return end
  record(r.kind..'-'..(r.id or 'none')..'-'..(r.query or ''))
end)
local choose=wz.action_callback(function(win,pane)
  source=pane:pane_id()
  show(win,false)
end)
local grid=wz.action_callback(function(win,pane)
  source=pane:pane_id()
  local rows={{id='one',title='North'},{id='two',title='East'},
              {id='three',title='South'},{id='four',title='West'}}
  if rev%2==0 then rows[3],rows[4]=rows[4],rows[3] end
  win:show_card_grid{
    title='Spaces',action=cards,cards=rows,initial_selected_id='three',
    keys={{key='F6',name='again',keep_open=true}},
    style={columns=1,max_cards_per_page=2,card_selected_bg_color='#ff00ff'},
  }
  record('grid')
end)
return {{key='p',mods='CTRL|SHIFT',action=choose},{key='o',mods='CTRL|SHIFT',action=grid}}
