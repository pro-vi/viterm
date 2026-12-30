# hidden-window-probe

Does a window that nobody can see keep its priority on a busy machine? macOS
puts such an app in App Nap and runs it at priority 4.

Both scripts run in the checks VM, open throwaway GUIs as apps of their own and
print each GUI's priority and how long its own socket takes to answer a pane
list. Name two folders with binaries to compare them. Give each folder a name
that the VM has not seen before: it can go on reading the old contents of a
replaced file.

- `hidden.sh base=<folder> changed=<folder>`: GUIs with one local pane that hide
  themselves. Takes 80 s.
- `covered.py <cover> 3:60,5:60,7:60,10:45 base=<folder> changed=<folder>`: GUIs
  attached to a mux server of their own with 24 busy panes, behind an opaque
  window. The load rises in steps. It also prints memory and processor time.
  Takes 5 minutes. Build the cover first:
  `clang -O1 -fobjc-arc -framework Cocoa cover.m -o cover-1`.

What `covered.py` did not show on 2026-12-28, in four runs: a GUI that piles up
messages in memory while it naps, as a window with 220 panes did.
