---
tags:
  - gpu
---
# `webgpu_shader_animation_duration_ms`

{{since('nightly')}}

When `webgpu_shader` names a `.glsl` file, the shader is
read as one written for Ghostty's `custom-shader` option and runs once for each
pane. Frames for its animation are drawn at
`webgpu_shader_fps`. When this option is set, those
frames are drawn only for this many milliseconds after the focused pane's
cursor moves or changes shape or color or its composed text changes, or a pane
gains focus; outside that time the window is drawn only when its content
changes. A change in a pane without focus starts no frames, because cursor
shaders draw their effects only in the focused pane. When it is not set, the
frames are drawn all the time.

Cursor shaders animate only after such a change, so a duration as long as the
longest of their effects lets them run in full while an idle window costs
nothing:

```lua
config.front_end = 'WebGpu'
config.webgpu_shader = wezterm.config_dir .. '/shaders/cursor.glsl'
config.webgpu_shader_fps = 60
config.webgpu_shader_animation_duration_ms = 1500
```

A `.glsl` shader defines Shadertoy's entry point,
`void mainImage(out vec4 fragColor, in vec2 fragCoord)`, and reads the pane
from `iChannel0` and the uniforms Ghostty 1.4.0 provides: `iResolution`,
`iTime`, `iTimeDelta`, `iFrame`, `iCurrentCursor`, `iPreviousCursor`,
`iCurrentCursorColor`, `iPreviousCursorColor`, `iCurrentCursorStyle`,
`iPreviousCursorStyle`, `iCursorVisible`, `iTimeCursorChange`, `iFocus`,
`iTimeFocus`, `iPalette`, `iBackgroundColor`, `iForegroundColor`,
`iCursorColor`, `iCursorText`, `iSelectionForegroundColor` and
`iSelectionBackgroundColor`. `fragCoord`, `iResolution` and the cursor
rectangles are in pixels within the pane's area, with y growing downward.
Colors are sRGB values; the pane in `iChannel0` holds linear values.

While the picker that [window:show_picker()](../window/show_picker.md) opens
is shown, `iFocus` is 0 in every pane. When it closes, the active pane counts
as gaining focus, and `iTimeFocus` is that moment.

While an input method or a dead key composes text, no cursor is shown:
`iCursorVisible` is 0 and the other cursor uniforms keep their last values.
A shader can light the composition from uniforms that only WezTerm provides:
`wezterm_composing` is 1 while text is composed, `wezterm_composing_rect` is
its box (given like `iCurrentCursor`, and kept after the composition ends),
`wezterm_composing_color` is its color, and `wezterm_time_composing` is when
it last started, changed or ended.

`iTime` counts seconds as a 32-bit float, which gets coarser as it grows. When
this option is set, `iTime` starts again from zero once it is an hour old and
the frames for the last change have been drawn; the times of earlier changes
(`iTimeCursorChange`, `iTimeFocus`, `wezterm_time_composing`) then turn
negative, so the time since each change stays right. When this option is not
set, `iTime` counts on, because an effect timed by `iTime` alone may be running.
