# macos: keep the app out of App Nap

## Problem

When none of the app's windows can be seen, because another app covers them or
the display is off, macOS puts the app in App Nap after half a minute or so. Its
threads then run at priority 4 instead of 31 or more. The programs in its panes
are not slowed down, and neither is a mux server the GUI is attached to.

On a busy machine the main thread then gets almost no processor time. Output
arrives faster than it is taken in, each message waits in memory, and requests
to the GUI's own socket wait too. A GUI attached to a mux server with 220 panes
grew by 9.9 GB in 3.5 hours this way. In 4.8 hours at its normal priority the
same window grew by 0.9 GB.

## Change

`Connection` holds an `NSProcessInfo` activity for as long as the app runs. Its
options are those of `NSActivityUserInteractive`, except that an idle system may
still go to sleep.

## Evidence

Two debug builds of this branch, with the change and without it, ran side by side
in a macOS 26.6.2 virtual machine with 8 cores. In each a program printed 50 lines
a second. Both windows were hidden after 8 seconds, and after 48 seconds 16 busy
programs started:

| | without | with |
|---|---|---|
| priority from about 35 s on | 4 | 46 |
| `wezterm cli list` on the GUI's socket, machine idle | 0.07 s | 0.06 s |
| the same, machine busy, two readings | 17.5 s, 2.2 s | 0.14 s, 0.21 s |
| processor time after 74 s | 35 s | 34 s |

Two release builds of a tree that carries other patches, one with this change,
ran in the same machine, each attached to a mux server of its own with 24 busy
panes and covered by another window. While 3 to 10 busy programs ran, the GUI
without the change fell to priority 4 and took up to 34 seconds to answer
`wezterm cli list`. The one with it stayed at 46 and answered within 1.2 seconds.
It used 143 seconds of processor time on its main thread in 274 seconds, the other
73: keeping up costs what the output costs.

The growth in memory described above did not appear in these runs, with or
without the change. That the change prevents it is inferred: in the half hour
before its priority fell, the window that grew handled each message after a
millisecond on average.

In a small test app, an activity without `NSActivityLatencyCritical` left the
hidden app at priority 28, and `NSAppSleepDisabled` in `Info.plist` had no effect.

There is no automated test: App Nap needs an app with a window that nobody sees
for longer than half a minute.

## How it was made

An AI coding agent found the cause, wrote the change and this text, and took the
measurements. Nothing was tested by hand. The effect on battery life was not
measured.
