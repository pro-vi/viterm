//! Shaders written for Ghostty's `custom-shader` option.
//!
//! Such a shader is GLSL with Shadertoy's entry point,
//! `void mainImage(out vec4 fragColor, in vec2 fragCoord)`. It reads the
//! terminal as drawn from `iChannel0`, and the inputs Ghostty declares in the
//! prelude it puts before the shader: the time, the cursor's current and
//! previous rectangle and color, when the cursor last changed, and whether the
//! terminal has focus.
//!
//! Ghostty runs one such shader for each terminal surface, so a shader in a
//! split sees only that split: its own cells, its own cursor and its own focus.
//! To keep that meaning the shader runs once for each pane here, over the
//! pane's area of the window. `fragCoord`, `iResolution` and the cursor are in
//! that area's coordinates, and `iChannel0` holds a copy of just that area.
//!
//! What is said of Ghostty here was read in Ghostty 1.4.0:
//! `src/renderer/generic.zig` and `src/renderer/shaders/shadertoy_prefix.glsl`.
use mux::pane::PaneId;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use wezterm_term::color::ColorPalette;
use window::color::{LinearRgba, SrgbaTuple};

/// Declarations put before the shader. They match the names and types of the
/// uniforms in Ghostty's prelude, so that a shader written for Ghostty
/// compiles unchanged. The members from `wezterm_pane_origin` on are ours:
/// where the pane's area starts in the window, and the text an input method
/// or a dead key is composing. Ghostty draws no cursor while such text is
/// shown, and neither do its cursor inputs here; a shader that wants to light
/// the composition reads `wezterm_composing` (1 while text is composed), its
/// box `wezterm_composing_rect` (given like `iCurrentCursor`, and kept after
/// the composition ends), `wezterm_composing_color`, and
/// `wezterm_time_composing`, when it last started, changed or ended.
///
/// `iChannelTime` is a constant outside the block. Ghostty never sets it, so
/// it is zero there too; and in the block it would be read wrongly on Metal:
/// naga's Metal output (as of naga 25.0.1) declares a float array in a
/// uniform block as a plain array, 4 bytes per element, where std140 and
/// naga's own layout give each element 16, so every member after it is read
/// from the wrong place. `uniform_arrays_keep_their_stride_on_metal` checks
/// that no array in the block is of that kind.
///
/// naga reads GLSL as written for Vulkan, which has no combined image
/// sampler, so `iChannel0` is a macro that pairs a texture with a sampler.
const PRELUDE: &str = "#version 450 core
layout(set = 0, binding = 0, std140) uniform Globals {
    vec3  iResolution;
    float iTime;
    float iTimeDelta;
    float iFrameRate;
    int   iFrame;
    vec3  iChannelResolution[4];
    vec4  iMouse;
    vec4  iDate;
    float iSampleRate;
    vec4  iCurrentCursor;
    vec4  iPreviousCursor;
    vec4  iCurrentCursorColor;
    vec4  iPreviousCursorColor;
    int   iCurrentCursorStyle;
    int   iPreviousCursorStyle;
    int   iCursorVisible;
    float iTimeCursorChange;
    float iTimeFocus;
    int   iFocus;
    vec3  iPalette[256];
    vec3  iBackgroundColor;
    vec3  iForegroundColor;
    vec3  iCursorColor;
    vec3  iCursorText;
    vec3  iSelectionForegroundColor;
    vec3  iSelectionBackgroundColor;
    vec2  wezterm_pane_origin;
    float wezterm_time_composing;
    int   wezterm_composing;
    vec4  wezterm_composing_rect;
    vec4  wezterm_composing_color;
};

const float iChannelTime[4] = float[4](0.0, 0.0, 0.0, 0.0);

#define CURSORSTYLE_BLOCK        0
#define CURSORSTYLE_BLOCK_HOLLOW 1
#define CURSORSTYLE_BAR          2
#define CURSORSTYLE_UNDERLINE    3
#define CURSORSTYLE_LOCK         4

layout(set = 0, binding = 1) uniform texture2D wezterm_channel0_texture;
layout(set = 0, binding = 2) uniform sampler wezterm_channel0_sampler;
#define iChannel0 sampler2D(wezterm_channel0_texture, wezterm_channel0_sampler)
#define texture2D texture

layout(location = 0) out vec4 wezterm_frag_color;
";

/// `main` comes after the shader because naga needs a function defined
/// before it is called.
const EPILOGUE: &str = "
void main() {
    mainImage(wezterm_frag_color, gl_FragCoord.xy - wezterm_pane_origin);
}
";

pub const CURSORSTYLE_BLOCK: i32 = 0;
pub const CURSORSTYLE_BLOCK_HOLLOW: i32 = 1;
pub const CURSORSTYLE_BAR: i32 = 2;
pub const CURSORSTYLE_UNDERLINE: i32 = 3;
pub const CURSORSTYLE_LOCK: i32 = 4;

/// Parses a shader into a module, or describes what is wrong with it,
/// with line numbers counted in `path`, the shader's own file.
pub fn parse(path: &str, shader: &str) -> Result<naga::Module, String> {
    let source = format!("{PRELUDE}{shader}{EPILOGUE}");
    let prelude_lines = PRELUDE.matches('\n').count() as u32;
    let place = |location: Option<naga::SourceLocation>| match location {
        Some(loc) if loc.line_number > prelude_lines => format!(
            "{path}:{}:{}",
            loc.line_number - prelude_lines,
            loc.line_position
        ),
        _ => path.to_string(),
    };

    let options = naga::front::glsl::Options::from(naga::ShaderStage::Fragment);
    let module = naga::front::glsl::Frontend::default()
        .parse(&options, &source)
        .map_err(|errors| {
            errors
                .errors
                .iter()
                .map(|err| format!("{}: {}", place(Some(err.meta.location(&source))), err.kind))
                .collect::<Vec<_>>()
                .join("\n")
        })?;

    // wgpu validates the module again when it is turned into a shader; this
    // pass is here to say where a problem is in the shader's own file.
    naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    )
    .validate(&module)
    .map_err(|err| {
        let mut message = format!("{}: {}", place(err.location(&source)), err.as_inner());
        let mut cause = std::error::Error::source(err.as_inner());
        while let Some(inner) = cause {
            message.push_str(&format!(": {inner}"));
            cause = inner.source();
        }
        message
    })?;

    Ok(module)
}

/// The uniform block declared in `PRELUDE`, laid out by GLSL's std140
/// rules: a vec3 or an array element takes 16 bytes, and a vec3 or vec4
/// starts on a multiple of 16. The `_pad` fields fill the gaps those rules
/// leave; the layout test below checks every offset against naga's.
#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
pub struct ShadertoyUniform {
    pub resolution: [f32; 3],
    pub time: f32,
    pub time_delta: f32,
    pub frame_rate: f32,
    pub frame: i32,
    _pad0: f32,
    pub channel_resolution: [[f32; 4]; 4],
    pub mouse: [f32; 4],
    pub date: [f32; 4],
    pub sample_rate: f32,
    _pad1: [f32; 3],
    pub current_cursor: [f32; 4],
    pub previous_cursor: [f32; 4],
    pub current_cursor_color: [f32; 4],
    pub previous_cursor_color: [f32; 4],
    pub current_cursor_style: i32,
    pub previous_cursor_style: i32,
    pub cursor_visible: i32,
    pub time_cursor_change: f32,
    pub time_focus: f32,
    pub focus: i32,
    _pad2: [f32; 2],
    pub palette: [[f32; 4]; 256],
    pub background_color: [f32; 4],
    pub foreground_color: [f32; 4],
    pub cursor_color: [f32; 4],
    pub cursor_text: [f32; 4],
    pub selection_foreground_color: [f32; 4],
    pub selection_background_color: [f32; 3],
    _pad3: f32,
    pub pane_origin: [f32; 2],
    pub time_composing: f32,
    pub composing: i32,
    pub composing_rect: [f32; 4],
    pub composing_color: [f32; 4],
}

/// The cursor as the renderer drew it, in window pixels with y growing
/// downward.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DrawnCursor {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
    /// One of the `CURSORSTYLE_*` values.
    pub style: i32,
    pub color: LinearRgba,
    /// What was drawn in the cursor's place is the background of text an
    /// input method or a dead key is composing, as wide as that text: no
    /// cursor is shown.
    pub composing: bool,
}

/// One pane as drawn in a frame.
pub struct PaneFrame {
    pub pane_id: PaneId,
    /// The pane's area of the window in whole pixels: x, y, width, height.
    pub area: [u32; 4],
    /// None when no cursor was drawn: the program hid it, or it is
    /// scrolled out of view.
    pub cursor: Option<DrawnCursor>,
    /// The pane takes keyboard input: it is the active pane of a focused
    /// window, and no open modal unfocuses it (`Modal::unfocuses_pane`).
    pub focused: bool,
    pub palette: ColorPalette,
}

/// Per-pane state that outlives a frame: what the previous cursor was and
/// when things changed.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_os = "macos", derive(serde::Serialize, serde::Deserialize))]
struct PaneState<T = Instant> {
    current: [f32; 4],
    previous: [f32; 4],
    current_color: [f32; 4],
    previous_color: [f32; 4],
    current_style: i32,
    previous_style: i32,
    changed: Option<T>,
    focused: bool,
    focus_gained: Option<T>,
    composing: bool,
    composing_rect: [f32; 4],
    composing_color: [f32; 4],
    composing_changed: Option<T>,
}

/// How long before now a change that never happened is placed: far enough
/// back that a shader treats it as long over.
const NEVER: f32 = 3600.;

/// How old `iTime` may get before the clock starts again from zero, which it
/// does only while no frame is owed to an effect. It is an f32 count of
/// seconds, whose step grows with its size: after four days it is 31 ms,
/// coarser than a frame.
const CLOCK_RESTART_AGE: Duration = Duration::from_secs(3600);

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_os = "macos", derive(serde::Serialize, serde::Deserialize))]
pub struct ShadertoyInputs<T = Instant> {
    epoch: T,
    last_frame: Option<T>,
    frame: i32,
    panes: HashMap<PaneId, PaneState<T>>,
}

#[cfg(target_os = "macos")]
impl<T: Copy> ShadertoyInputs<T> {
    fn map_time<U>(
        &self,
        convert: impl Fn(T) -> anyhow::Result<U> + Copy,
    ) -> anyhow::Result<ShadertoyInputs<U>> {
        let mut panes = HashMap::with_capacity(self.panes.len());
        for (&id, p) in &self.panes {
            panes.insert(
                id,
                PaneState {
                    current: p.current,
                    previous: p.previous,
                    current_color: p.current_color,
                    previous_color: p.previous_color,
                    current_style: p.current_style,
                    previous_style: p.previous_style,
                    changed: p.changed.map(convert).transpose()?,
                    focused: p.focused,
                    focus_gained: p.focus_gained.map(convert).transpose()?,
                    composing: p.composing,
                    composing_rect: p.composing_rect,
                    composing_color: p.composing_color,
                    composing_changed: p.composing_changed.map(convert).transpose()?,
                },
            );
        }
        Ok(ShadertoyInputs {
            epoch: convert(self.epoch)?,
            last_frame: self.last_frame.map(convert).transpose()?,
            frame: self.frame,
            panes,
        })
    }
}

#[cfg(target_os = "macos")]
impl ShadertoyInputs<Duration> {
    pub(super) fn restore(&self, start: Instant) -> anyhow::Result<ShadertoyInputs> {
        self.map_time(|d| {
            start
                .checked_add(d)
                .ok_or_else(|| anyhow::anyhow!("invalid shader time"))
        })
    }
    pub(super) fn covers(&self, ids: impl ExactSizeIterator<Item = PaneId>) -> bool {
        self.last_frame.is_some()
            && ids.len() == self.panes.len()
            && ids.into_iter().all(|id| self.panes.contains_key(&id))
    }
}

#[cfg(target_os = "macos")]
impl ShadertoyInputs {
    pub(super) fn snapshot(&self, start: Instant) -> anyhow::Result<ShadertoyInputs<Duration>> {
        self.map_time(|time| {
            time.checked_duration_since(start)
                .ok_or_else(|| anyhow::anyhow!("shader predates the window"))
        })
    }

    pub(super) fn accept(&mut self, frame: Self) {
        // A retiring renderer may have advanced the same effect while the
        // replacement compiled. Never move its clock back on acceptance.
        if frame.last_frame >= self.last_frame {
            *self = frame;
        }
    }
}

impl ShadertoyInputs {
    pub fn new(now: Instant) -> Self {
        Self {
            epoch: now,
            last_frame: None,
            frame: 0,
            panes: HashMap::new(),
        }
    }

    /// When the focused pane's cursor or composed text last changed, or a pane
    /// last gained focus, if any did. A change in a pane without focus is left
    /// out: cursor shaders written for Ghostty draw their effects only in the
    /// focused pane, so frames drawn for it would show nothing new.
    fn last_change(&self) -> Option<Instant> {
        self.panes
            .values()
            .flat_map(|state| {
                let own = |t: Option<Instant>| t.filter(|_| state.focused);
                [
                    own(state.changed),
                    own(state.composing_changed),
                    state.focus_gained,
                ]
            })
            .flatten()
            .max()
    }

    /// Whether a frame is still owed to an effect. An effect runs for
    /// `duration` after a change, and a frame is owed while the last frame took
    /// its uniforms before that time was up, because that frame shows the
    /// effect unfinished. This is asked of the last frame and not of the clock,
    /// because a frame can take longer to draw than the effect has left, and
    /// would then stay on screen. With no `duration` an effect may be running
    /// at any time, timed by `iTime` alone.
    pub fn animating(&self, duration: Option<Duration>) -> bool {
        let Some(duration) = duration else {
            return true;
        };
        match (self.last_change(), self.last_frame) {
            (Some(change), Some(frame)) => frame < change + duration,
            _ => false,
        }
    }

    /// The uniforms for each of this frame's panes, in their order. Panes
    /// not drawn in this frame are forgotten, so a pane shown again (after a
    /// tab switch) starts where its cursor is instead of gliding there.
    /// `effect_duration` is how long an effect runs after a change, if that
    /// is known: see `animating`.
    pub fn frame_uniforms(
        &mut self,
        panes: &[PaneFrame],
        effect_duration: Option<Duration>,
        now: Instant,
    ) -> Vec<ShadertoyUniform> {
        if now.duration_since(self.epoch) > CLOCK_RESTART_AGE && !self.animating(effect_duration) {
            self.epoch = now;
        }
        let epoch = self.epoch;
        let seconds = |t: Instant| -> f32 {
            match t.checked_duration_since(epoch) {
                Some(d) => d.as_secs_f32(),
                None => -epoch.duration_since(t).as_secs_f32(),
            }
        };
        let time = seconds(now);
        let time_delta = self
            .last_frame
            .map_or(0., |last| now.duration_since(last).as_secs_f32());
        self.last_frame = Some(now);
        self.frame = self.frame.wrapping_add(1);

        self.panes
            .retain(|id, _| panes.iter().any(|pane| pane.pane_id == *id));

        panes
            .iter()
            .map(|pane| {
                let [x, y, w, h] = pane.area.map(|v| v as f32);
                let drawn = pane.cursor.map(|c| {
                    // Ghostty gives the corner with the larger y: the
                    // bottom-left, with y growing downward.
                    let rect = [c.left - x, c.top + c.height - y, c.width, c.height];
                    (rect, srgb(c.color.to_srgb()), c.style, c.composing)
                });
                let cursor = drawn
                    .filter(|d| !d.3)
                    .map(|(rect, color, style, _)| (rect, color, style));
                let composition = drawn
                    .filter(|d| d.3)
                    .map(|(rect, color, _, _)| (rect, color));

                let state = self.panes.entry(pane.pane_id).or_insert_with(|| {
                    let (rect, color, style) = cursor.unwrap_or_default();
                    PaneState {
                        current: rect,
                        previous: rect,
                        current_color: color,
                        previous_color: color,
                        current_style: style,
                        previous_style: style,
                        changed: None,
                        focused: false,
                        focus_gained: None,
                        composing: false,
                        composing_rect: [0.; 4],
                        composing_color: [0.; 4],
                        composing_changed: None,
                    }
                });

                match composition {
                    Some((rect, color)) => {
                        if !state.composing
                            || rect != state.composing_rect
                            || color != state.composing_color
                        {
                            state.composing = true;
                            state.composing_rect = rect;
                            state.composing_color = color;
                            state.composing_changed = Some(now);
                        }
                    }
                    // The box stays where it was, for a shader that animates
                    // from it to the cursor once the text is committed.
                    None if state.composing => {
                        state.composing = false;
                        state.composing_changed = Some(now);
                    }
                    None => {}
                }

                if let Some((rect, color, style)) = cursor {
                    if rect != state.current
                        || color != state.current_color
                        || style != state.current_style
                    {
                        state.previous = state.current;
                        state.previous_color = state.current_color;
                        state.previous_style = state.current_style;
                        state.current = rect;
                        state.current_color = color;
                        state.current_style = style;
                        state.changed = Some(now);
                    }
                }
                if pane.focused && !state.focused {
                    state.focus_gained = Some(now);
                }
                state.focused = pane.focused;

                let palette = &pane.palette;
                let mut uniform: ShadertoyUniform = bytemuck::Zeroable::zeroed();
                uniform.resolution = [w, h, 1.];
                uniform.time = time;
                uniform.time_delta = time_delta;
                uniform.frame = self.frame;
                uniform.channel_resolution[0] = [w, h, 1., 0.];
                uniform.current_cursor = state.current;
                uniform.previous_cursor = state.previous;
                uniform.current_cursor_color = state.current_color;
                uniform.previous_cursor_color = state.previous_color;
                uniform.current_cursor_style = state.current_style;
                uniform.previous_cursor_style = state.previous_style;
                uniform.cursor_visible = cursor.is_some() as i32;
                uniform.time_cursor_change = state.changed.map_or(time - NEVER, seconds);
                uniform.time_focus = state.focus_gained.map_or(time - NEVER, seconds);
                uniform.focus = state.focused as i32;
                for (slot, color) in uniform.palette.iter_mut().zip(palette.colors.0.iter()) {
                    *slot = srgb(*color);
                }
                uniform.background_color = srgb(palette.background);
                uniform.foreground_color = srgb(palette.foreground);
                uniform.cursor_color = srgb(palette.cursor_bg);
                uniform.cursor_text = srgb(palette.cursor_fg);
                uniform.selection_foreground_color = srgb(palette.selection_fg);
                let [r, g, b, _] = srgb(palette.selection_bg);
                uniform.selection_background_color = [r, g, b];
                uniform.pane_origin = [x, y];
                uniform.time_composing = state.composing_changed.map_or(time - NEVER, seconds);
                uniform.composing = state.composing as i32;
                uniform.composing_rect = state.composing_rect;
                uniform.composing_color = state.composing_color;
                uniform
            })
            .collect()
    }
}

/// Ghostty's color uniforms hold sRGB-encoded values, as a config writes them.
fn srgb(c: SrgbaTuple) -> [f32; 4] {
    [c.0, c.1, c.2, c.3]
}

#[cfg(test)]
mod test {
    use super::*;
    use std::mem::offset_of;

    /// How long an effect runs after a change, in these tests.
    const EFFECT: Option<Duration> = Some(Duration::from_millis(1500));

    const SHADER: &str = "void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    fragColor = texture(iChannel0, fragCoord / iResolution.xy);
}
";

    #[test]
    fn uniform_layout_matches_the_glsl_block() {
        let module = parse("test.glsl", SHADER).unwrap();
        let globals = module
            .global_variables
            .iter()
            .find_map(|(_, var)| match &var.binding {
                Some(b) if b.group == 0 && b.binding == 0 => Some(var.ty),
                _ => None,
            })
            .expect("uniform block at binding 0");
        let naga::TypeInner::Struct { members, span } = &module.types[globals].inner else {
            panic!("binding 0 is not a struct");
        };

        let ours = [
            ("iResolution", offset_of!(ShadertoyUniform, resolution)),
            ("iTime", offset_of!(ShadertoyUniform, time)),
            ("iTimeDelta", offset_of!(ShadertoyUniform, time_delta)),
            ("iFrameRate", offset_of!(ShadertoyUniform, frame_rate)),
            ("iFrame", offset_of!(ShadertoyUniform, frame)),
            (
                "iChannelResolution",
                offset_of!(ShadertoyUniform, channel_resolution),
            ),
            ("iMouse", offset_of!(ShadertoyUniform, mouse)),
            ("iDate", offset_of!(ShadertoyUniform, date)),
            ("iSampleRate", offset_of!(ShadertoyUniform, sample_rate)),
            (
                "iCurrentCursor",
                offset_of!(ShadertoyUniform, current_cursor),
            ),
            (
                "iPreviousCursor",
                offset_of!(ShadertoyUniform, previous_cursor),
            ),
            (
                "iCurrentCursorColor",
                offset_of!(ShadertoyUniform, current_cursor_color),
            ),
            (
                "iPreviousCursorColor",
                offset_of!(ShadertoyUniform, previous_cursor_color),
            ),
            (
                "iCurrentCursorStyle",
                offset_of!(ShadertoyUniform, current_cursor_style),
            ),
            (
                "iPreviousCursorStyle",
                offset_of!(ShadertoyUniform, previous_cursor_style),
            ),
            (
                "iCursorVisible",
                offset_of!(ShadertoyUniform, cursor_visible),
            ),
            (
                "iTimeCursorChange",
                offset_of!(ShadertoyUniform, time_cursor_change),
            ),
            ("iTimeFocus", offset_of!(ShadertoyUniform, time_focus)),
            ("iFocus", offset_of!(ShadertoyUniform, focus)),
            ("iPalette", offset_of!(ShadertoyUniform, palette)),
            (
                "iBackgroundColor",
                offset_of!(ShadertoyUniform, background_color),
            ),
            (
                "iForegroundColor",
                offset_of!(ShadertoyUniform, foreground_color),
            ),
            ("iCursorColor", offset_of!(ShadertoyUniform, cursor_color)),
            ("iCursorText", offset_of!(ShadertoyUniform, cursor_text)),
            (
                "iSelectionForegroundColor",
                offset_of!(ShadertoyUniform, selection_foreground_color),
            ),
            (
                "iSelectionBackgroundColor",
                offset_of!(ShadertoyUniform, selection_background_color),
            ),
            (
                "wezterm_pane_origin",
                offset_of!(ShadertoyUniform, pane_origin),
            ),
            (
                "wezterm_time_composing",
                offset_of!(ShadertoyUniform, time_composing),
            ),
            ("wezterm_composing", offset_of!(ShadertoyUniform, composing)),
            (
                "wezterm_composing_rect",
                offset_of!(ShadertoyUniform, composing_rect),
            ),
            (
                "wezterm_composing_color",
                offset_of!(ShadertoyUniform, composing_color),
            ),
        ];

        let theirs: Vec<(&str, usize)> = members
            .iter()
            .map(|m| (m.name.as_deref().unwrap_or(""), m.offset as usize))
            .collect();
        assert_eq!(theirs, ours.to_vec());
        assert_eq!(*span as usize, std::mem::size_of::<ShadertoyUniform>());
    }

    #[test]
    fn uniform_arrays_keep_their_stride_on_metal() {
        // naga's Metal output lays out an array in a uniform block with its
        // element's own Metal size as the stride; the block is read correctly
        // only where that equals the stride naga's std140 layout gave it.
        let module = parse("test.glsl", SHADER).unwrap();
        for (_, ty) in module.types.iter() {
            let naga::TypeInner::Struct { members, .. } = &ty.inner else {
                continue;
            };
            for member in members {
                if let naga::TypeInner::Array { base, stride, .. } = module.types[member.ty].inner {
                    let metal_size = match module.types[base].inner {
                        naga::TypeInner::Scalar(_) => 4,
                        naga::TypeInner::Vector {
                            size: naga::VectorSize::Bi,
                            ..
                        } => 8,
                        naga::TypeInner::Vector { .. } => 16,
                        ref other => panic!("{:?}: array of {other:?}", member.name),
                    };
                    assert_eq!(stride, metal_size, "{:?}", member.name);
                }
            }
        }
    }

    #[test]
    fn errors_count_lines_in_the_shader_file() {
        let shader = "void mainImage(out vec4 fragColor, in vec2 fragCoord) {\n\
                      fragColor = vec4(1.0);\n\
                      undefined_function();\n\
                      }\n";
        let err = parse("my.glsl", shader).err().unwrap();
        assert!(err.starts_with("my.glsl:3:"), "{}", err);
    }

    fn frame(id: PaneId, left: f32, focused: bool) -> PaneFrame {
        PaneFrame {
            pane_id: id,
            area: [100, 50, 400, 300],
            cursor: Some(DrawnCursor {
                left,
                top: 70.,
                width: 10.,
                height: 20.,
                style: CURSORSTYLE_BLOCK,
                color: LinearRgba::with_components(1., 0., 0., 1.),
                composing: false,
            }),
            focused,
            palette: ColorPalette::default(),
        }
    }

    /// A frame showing text being composed at `left`, `width` pixels wide.
    fn composing(id: PaneId, left: f32, width: f32) -> PaneFrame {
        let mut f = frame(id, left, true);
        f.cursor = Some(DrawnCursor {
            width,
            color: LinearRgba::with_components(0., 0., 1., 1.),
            composing: true,
            ..f.cursor.unwrap()
        });
        f
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn rebuilding_a_pipeline_does_not_restart_motion_or_composition() {
        let start = Instant::now();
        let mut original = ShadertoyInputs::new(start);
        original.frame_uniforms(
            &[frame(1, 100., true), frame(2, 120., false)],
            EFFECT,
            start,
        );
        let old = original.clone();
        original.frame_uniforms(
            &[frame(1, 160., true), composing(2, 200., 25.)],
            EFFECT,
            start + Duration::from_millis(95),
        );
        let snapshot = original.snapshot(start).unwrap();
        assert!(snapshot.covers([1, 2].iter().copied()));
        assert!(!snapshot.covers([1, 3].iter().copied()));
        let mut body = vec![];
        crate::engine_protocol::write_body(&mut body, &snapshot).unwrap();
        let state: ShadertoyInputs<Duration> =
            crate::engine_protocol::read_body(&mut &body[..]).unwrap();
        let next = start + Duration::from_secs(17);
        let mut resumed = state.restore(next).unwrap();
        let panes = [frame(1, 160., true), composing(2, 200., 25.)];
        let delta = Duration::from_millis(117);
        let a = original.frame_uniforms(&panes, EFFECT, start + delta);
        let b = resumed.frame_uniforms(&panes, EFFECT, next + delta);
        for (lhs, rhs) in a.iter().zip(&b) {
            assert_eq!(bytemuck::bytes_of(lhs), bytemuck::bytes_of(rhs));
        }
        let current = original.clone();
        original.accept(old);
        assert_eq!(original, current);
    }

    #[test]
    fn composed_text_is_not_the_cursor() {
        let start = Instant::now();
        let mut inputs = ShadertoyInputs::new(start);
        inputs.frame_uniforms(&[frame(1, 120., true)], EFFECT, start);
        let u = inputs.frame_uniforms(&[frame(1, 120., true)], EFFECT, start)[0];
        assert_eq!(u.composing, 0);
        assert_eq!(u.time_composing, u.time - NEVER);

        // Composing: the cursor is hidden where it was, and the box is given.
        let typed = start + Duration::from_millis(100);
        let u = inputs.frame_uniforms(&[composing(1, 120., 30.)], EFFECT, typed)[0];
        assert_eq!(u.cursor_visible, 0);
        assert_eq!(u.current_cursor, [20., 40., 10., 20.]);
        assert_eq!(u.time_cursor_change, u.time - NEVER);
        assert_eq!(u.composing, 1);
        assert_eq!(u.composing_rect, [20., 40., 30., 20.]);
        assert_eq!(
            u.composing_color,
            srgb(LinearRgba::with_components(0., 0., 1., 1.).to_srgb())
        );
        assert_eq!(u.time_composing, u.time);
        assert_eq!(inputs.last_change(), Some(typed));

        // The box grows as more is typed.
        let more = typed + Duration::from_millis(100);
        let u = inputs.frame_uniforms(&[composing(1, 120., 50.)], EFFECT, more)[0];
        assert_eq!(u.composing_rect[2], 50.);
        assert_eq!(u.time_composing, u.time);

        // Committed: the cursor moves past the text, the box is kept.
        let committed = more + Duration::from_millis(100);
        let u = inputs.frame_uniforms(&[frame(1, 160., true)], EFFECT, committed)[0];
        assert_eq!(u.cursor_visible, 1);
        assert_eq!(u.previous_cursor[0], 20.);
        assert_eq!(u.current_cursor[0], 60.);
        assert_eq!(u.composing, 0);
        assert_eq!(u.composing_rect, [20., 40., 50., 20.]);
        assert_eq!(u.time_composing, u.time);
    }

    #[test]
    fn a_new_pane_starts_still() {
        let start = Instant::now();
        let mut inputs = ShadertoyInputs::new(start);
        let u = inputs.frame_uniforms(&[frame(1, 120., false)], EFFECT, start)[0];
        // Relative to the pane's area, bottom-left corner.
        assert_eq!(u.current_cursor, [20., 40., 10., 20.]);
        assert_eq!(u.previous_cursor, u.current_cursor);
        assert_eq!(u.time_cursor_change, u.time - NEVER);
        assert_eq!(u.focus, 0);
        assert_eq!(u.cursor_visible, 1);
        assert_eq!(u.pane_origin, [100., 50.]);
    }

    #[test]
    fn a_move_keeps_where_the_cursor_was() {
        let start = Instant::now();
        let mut inputs = ShadertoyInputs::new(start);
        inputs.frame_uniforms(&[frame(1, 120., true)], EFFECT, start);
        let later = start + Duration::from_millis(500);
        let u = inputs.frame_uniforms(&[frame(1, 130., true)], EFFECT, later)[0];
        assert_eq!(u.previous_cursor[0], 20.);
        assert_eq!(u.current_cursor[0], 30.);
        assert_eq!(u.time_cursor_change, u.time);
        assert_eq!(inputs.last_change(), Some(later));

        // Drawn again in place: nothing changed.
        let still = later + Duration::from_millis(500);
        let u = inputs.frame_uniforms(&[frame(1, 130., true)], EFFECT, still)[0];
        assert_eq!(u.previous_cursor[0], 20.);
        assert!((u.time - u.time_cursor_change - 0.5).abs() < 1e-3);
    }

    #[test]
    fn a_hidden_cursor_keeps_its_place() {
        let start = Instant::now();
        let mut inputs = ShadertoyInputs::new(start);
        inputs.frame_uniforms(&[frame(1, 120., true)], EFFECT, start);
        let mut hidden = frame(1, 0., true);
        hidden.cursor = None;
        let u = inputs.frame_uniforms(&[hidden], EFFECT, start + Duration::from_millis(10))[0];
        assert_eq!(u.cursor_visible, 0);
        assert_eq!(u.current_cursor[0], 20.);
    }

    #[test]
    fn gaining_focus_is_timed() {
        let start = Instant::now();
        let mut inputs = ShadertoyInputs::new(start);
        let u = inputs.frame_uniforms(&[frame(1, 120., false)], EFFECT, start)[0];
        assert_eq!(u.time_focus, u.time - NEVER);
        let later = start + Duration::from_millis(200);
        let u = inputs.frame_uniforms(&[frame(1, 120., true)], EFFECT, later)[0];
        assert_eq!(u.focus, 1);
        assert_eq!(u.time_focus, u.time);
    }

    #[test]
    fn a_change_in_a_pane_without_focus_starts_no_frames() {
        let start = Instant::now();
        let mut inputs = ShadertoyInputs::new(start);
        inputs.frame_uniforms(
            &[frame(1, 120., true), frame(2, 120., false)],
            EFFECT,
            start,
        );
        let gained = inputs.last_change();
        // The pane without focus moves its cursor: its own inputs record the
        // move, but no frames are started for it.
        let later = start + Duration::from_millis(200);
        let u = inputs.frame_uniforms(
            &[frame(1, 120., true), frame(2, 140., false)],
            EFFECT,
            later,
        );
        assert_eq!(u[1].time_cursor_change, u[1].time);
        assert_eq!(inputs.last_change(), gained);
        // The same move in the focused pane starts them.
        let after = later + Duration::from_millis(200);
        inputs.frame_uniforms(
            &[frame(1, 140., true), frame(2, 140., false)],
            EFFECT,
            after,
        );
        assert_eq!(inputs.last_change(), Some(after));
    }

    #[test]
    fn a_shape_change_alone_is_a_change() {
        let start = Instant::now();
        let mut inputs = ShadertoyInputs::new(start);
        inputs.frame_uniforms(&[frame(1, 120., true)], EFFECT, start);
        let mut bar = frame(1, 120., true);
        bar.cursor.as_mut().unwrap().style = CURSORSTYLE_BAR;
        let later = start + Duration::from_millis(200);
        let u = inputs.frame_uniforms(&[bar], EFFECT, later)[0];
        assert_eq!(u.current_cursor_style, CURSORSTYLE_BAR);
        assert_eq!(u.previous_cursor_style, CURSORSTYLE_BLOCK);
        assert_eq!(u.time_cursor_change, u.time);
    }

    #[test]
    fn an_effect_ends_on_a_frame_drawn_after_its_time() {
        // Long enough ago that the clock alone would call the effect over.
        let start = Instant::now() - Duration::from_secs(10);
        let mut inputs = ShadertoyInputs::new(start);
        assert!(!inputs.animating(EFFECT));

        // The pane gains focus in a frame that shows the effect begun.
        inputs.frame_uniforms(&[frame(1, 120., true)], EFFECT, start);
        assert!(inputs.animating(EFFECT));

        // A frame drawn once the time is up shows its end.
        inputs.frame_uniforms(
            &[frame(1, 120., true)],
            EFFECT,
            start + Duration::from_millis(1950),
        );
        assert!(!inputs.animating(EFFECT));
    }

    #[test]
    fn the_clock_restarts_only_between_effects() {
        let start = Instant::now();
        let mut inputs = ShadertoyInputs::new(start);
        inputs.frame_uniforms(&[frame(1, 120., true)], EFFECT, start);

        // A move shortly before the clock is an hour old ...
        let moved = start + CLOCK_RESTART_AGE - Duration::from_secs(1);
        inputs.frame_uniforms(&[frame(1, 130., true)], EFFECT, moved);

        // ... keeps it going past the hour: the frame before this one showed
        // the move's effect unfinished.
        let busy = start + CLOCK_RESTART_AGE + Duration::from_secs(1);
        let u = inputs.frame_uniforms(&[frame(1, 130., true)], EFFECT, busy)[0];
        assert!(u.time > CLOCK_RESTART_AGE.as_secs_f32());

        // That frame showed its end, so the next one restarts the clock, and
        // the move stays in the past.
        let after = busy + Duration::from_secs(1);
        let u = inputs.frame_uniforms(&[frame(1, 130., true)], EFFECT, after)[0];
        assert_eq!(u.time, 0.);
        assert!(u.time_cursor_change < -2.);
    }

    #[test]
    fn the_clock_keeps_going_when_effects_have_no_end() {
        let start = Instant::now();
        let mut inputs = ShadertoyInputs::new(start);
        inputs.frame_uniforms(&[frame(1, 120., true)], None, start);

        // An hour old, and long after the last change.
        let later = start + CLOCK_RESTART_AGE + Duration::from_secs(1);
        let u = inputs.frame_uniforms(&[frame(1, 120., true)], None, later)[0];
        assert!(u.time > CLOCK_RESTART_AGE.as_secs_f32());
    }

    #[test]
    fn panes_not_drawn_are_forgotten() {
        let start = Instant::now();
        let mut inputs = ShadertoyInputs::new(start);
        inputs.frame_uniforms(
            &[frame(1, 120., true), frame(2, 120., false)],
            EFFECT,
            start,
        );
        let later = start + Duration::from_millis(100);
        inputs.frame_uniforms(&[frame(2, 120., false)], EFFECT, later);
        // Shown again somewhere else: no glide from where it was.
        let u = inputs.frame_uniforms(&[frame(1, 300., true)], EFFECT, later)[0];
        assert_eq!(u.previous_cursor, u.current_cursor);
    }
}
