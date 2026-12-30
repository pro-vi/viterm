#!/bin/zsh -f
# hidden.sh <name>=<folder with wezterm-gui and wezterm> ...
#
# Does a hidden window keep its priority on a busy machine? Opens one throwaway GUI for each folder, each as an app of its own, with a
# program that prints all the time. Each window hides itself after 8 s. From 50 s on, twice as many busy programs run as the machine has
# cores. Every 5 s it prints each GUI's priority and how long its own socket took to answer a pane list. Run it in the checks VM:
#   checks-vm run --timeout 170 -- <this file> base=<folder> changed=<folder>
[ "${CHECKS_VM:-}" = 1 ] || { echo "run this in the checks VM: checks-vm run -- $0 ..."; exit 2; }
setopt extendedglob; T=$(mktemp -d /private/tmp/hidden.XXXX); typeset -A P S; N=(); unset WEZTERM_UNIX_SOCKET WEZTERM_PANE WEZTERM_CONFIG_FILE
print "macOS $(sw_vers -productVersion), $(sysctl -n hw.ncpu) cores"; since=$(date '+%Y-%m-%d %H:%M:%S')
for a in "$@"; do
  n=${a%%=*} d=${a#*=}; N+=($n); A=$T/$n.app/Contents; mkdir -p $A/MacOS $T/cfg-$n; cp $d/wezterm-gui $A/MacOS/wezterm-gui && cp $d/wezterm $T/cli-$n || exit 3
  print "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>probe.hidden.$n</string><key>CFBundleExecutable</key><string>wezterm-gui</string><key>CFBundlePackageType</key><string>APPL</string><key>NSHighResolutionCapable</key><true/></dict></plist>" > $A/Info.plist
  cat > $T/cfg-$n/w.lua <<L
local w = require 'wezterm'
w.on('gui-startup', function()
  local _, pane, win = w.mux.spawn_window { args = { '/bin/sh', '-c', 'i=0; while :; do i=\$((i+1)); echo "line \$i"; sleep 0.02; done' } }
  w.time.call_after(8, function() win:gui_window():perform_action(w.action.HideApplication, pane) end)
end)
return { front_end = 'WebGpu', automatically_reload_config = false, check_for_updates = false }
L
  codesign --force --sign - $T/$n.app 2>/dev/null; open -n $T/$n.app --args --config-file $T/cfg-$n/w.lua start --always-new-process || exit 3
done
for n in $N; do for i in {1..40}; do P[$n]=$(ps -axo pid=,command= | awk -v a="$T/$n.app/Contents/MacOS/wezterm-gui" '$2==a {print $1; exit}'); [[ -n $P[$n] ]] && break; sleep .5; done; S[$n]=$HOME/.local/share/wezterm/gui-sock-$P[$n]; [[ -n $P[$n] ]] || { print "$n did not open; running: $(ps -axo pid=,command= | grep '[w]ezterm-gui' | cut -c1-120)"; ls -t ~/Library/Logs/DiagnosticReports 2>/dev/null | head -3; exit 3 }; done; print "pids: ${(kv)P}"
zmodload zsh/datetime; B=(); t0=$EPOCHREALTIME
while (( EPOCHREALTIME - t0 < 74 )); do
  s=$(( EPOCHREALTIME - t0 )); line=$(printf '%3.0f s' $s)
  if (( s > 46 && ! $#B )); then for i in {1..$(( $(sysctl -n hw.ncpu) * 2 ))}; do /usr/bin/python3 -c 'import time
e=time.time()+24
while time.time()<e: pass' & B+=($!); done; line+=' busy'; fi
  for n in $N; do a=$EPOCHREALTIME; WEZTERM_UNIX_SOCKET=$S[$n] /usr/bin/perl -e 'alarm 20; exec @ARGV' $T/cli-$n cli --no-auto-start list > $T/list 2>&1 && r=$(printf '%5.0f ms' $(( (EPOCHREALTIME - a) * 1000 ))) || r='no answer'; line+=$(printf '   %s: priority %2s, pane list %s' $n "$(ps -o pri= -p $P[$n] | tr -d ' ')" $r); done
  print -- "$line"; sleep 4
done
for n in $N; do ps -o pid=,time= -p $P[$n] | awk -v n=$n '{print n": processor time "$2}'; kill $P[$n]; done; wait $B 2>/dev/null
print "== App Nap record"; log show --start "$since" --style compact --predicate 'process == "runningboardd" AND eventMessage CONTAINS "AppNap state" AND eventMessage CONTAINS "probe.hidden"' 2>/dev/null | grep -oE '[0-9]{2}:[0-9]{2}:[0-9]{2}|probe\.hidden\.[a-z]+|enabled:[^>]*' | paste -s -d' ' - | cut -c1-1500
