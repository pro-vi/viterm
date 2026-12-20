-- Synthetic actions. Never run these callbacks in a user's configuration.
local wezterm = require 'wezterm'
local action = wezterm.action
local root = assert(os.getenv('CHECK_ROOT'))
local function current()
  local f = io.open(root .. '/revision','r')
  if not f then return 0 end
  local n = tonumber(f:read('*a'))
  f:close()
  return n
end
local revision = current()
local function record(value)
  local f = assert(io.open(root .. '/dialog-events','a'))
  f:write(tostring(revision),' ',value,'\n')
  f:close()
end

-- Incrementally shift the numeric callback names to reproduce a collision.
for _=1,revision do
  wezterm.action_callback(function() record('wrong') end)
end
local function result(win,pane,id,label)
  if id == nil and label == nil then record('dismiss')
  elseif id=='second' and label=='duplicate' then record('second')
  elseif id=='first' and label=='duplicate' then record('first')
  else record('unknown') end
end
local choose = wezterm.action_callback(result)
local prompt = wezterm.action_callback(function(win,pane,line)
  record(line=='ab' and 'edited' or (line==nil and 'cancel' or 'wrong-text'))
end)
local yes = wezterm.action_callback(function() record('yes') end)
local no = wezterm.action_callback(function() record('no') end)
local nested = wezterm.action_callback(function(win,pane,id)
  record(id=='first' and 'nested' or 'wrong-choice')
  win:perform_action(action.PromptInputLine{description='nested prompt',action=prompt},pane)
end)
local choices={{id='first',label='duplicate'},{id='second',label='duplicate'},{label='other'}}
local function picker(callback)
  return action.InputSelector{title='Choose',choices=choices,action=callback}
end
local function open(name,command)
  return wezterm.action_callback(function(win,pane)
    record('open-'..name)
    win:perform_action(command,pane)
    record('visible-'..name)
  end)
end
local started=false
wezterm.on('window-config-reloaded',function()
  if started then return end
  started=true
  record('ready')
  local function refresh()
    if current()~=revision then wezterm.reload_configuration()
    else wezterm.time.call_after(.12,refresh) end
  end
  wezterm.time.call_after(.12,refresh)
end)
return {
  {key='s',mods='CTRL|SHIFT',action=open('choose',picker(choose))},
  {key='n',mods='CTRL|SHIFT',action=open('nested',picker(nested))},
  {key='p',mods='CTRL|SHIFT',action=open('prompt',action.PromptInputLine{
    description='Enter text',action=prompt
  })},
  {key='y',mods='CTRL|SHIFT',action=open('confirm',action.Confirmation{
    message='Continue?',action=yes,cancel=no
  })},
  {key='r',mods='CTRL|SHIFT',action=wezterm.action_callback(function(win)
    local supplied = {key='s',mods='CTRL|SHIFT',action=open('supplied',picker(choose))}
    win:set_config_overrides({keys={supplied},scrollback_lines=7891})
    local saved = win:get_config_overrides()
    saved.scrollback_lines=7892
    win:set_config_overrides(saved)
    if win:effective_config().scrollback_lines==7892 then record('visible-binding') end
  end)},
}
