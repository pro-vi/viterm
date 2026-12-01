//! GuiWin represents a Gui TermWindow (as opposed to a Mux window) in lua code
use super::luaerr;
use crate::termwindow::TermWindowNotif;
use crate::TermWindow;
use config::keyassignment::{ClipboardCopyDestination, KeyAssignment};
use luahelper::*;
use mlua::{FromLuaMulti, IntoLuaMulti, Lua, UserData, UserDataMethods, UserDataRef};
use mux::pane::PaneId;
use mux::window::WindowId as MuxWindowId;
use mux::Mux;
use mux_lua::MuxPane;
use std::cell::RefCell;
use std::collections::HashSet;
use std::future::Future;
use termwiz_funcs::lines_to_escapes;
use wezterm_dynamic::{FromDynamic, ToDynamic};
use wezterm_toast_notification::ToastNotification;
use window::{Connection, ConnectionOps, DeadKeyStatus, WindowOps, WindowState};

#[derive(Clone)]
pub struct GuiWin {
    pub mux_window_id: MuxWindowId,
    pub window: ::window::Window,
}

impl GuiWin {
    pub fn new(term_window: &TermWindow) -> Self {
        let window = term_window.window.clone().unwrap();
        let mux_window_id = term_window.mux_window_id;
        Self {
            window,
            mux_window_id,
        }
    }
}

/// A sync method's closure is called straight from the lua that called it.
const SYNC_CALLER_LEVEL: usize = 1;
/// An async method's closure runs in a coroutine of mlua's own, whose stack
/// holds no frame of the caller (mlua 0.9.9), so its calls are labelled this.
const ASYNC_CALLER: &str = "async";
/// A label is printed raw in the stats table, so it is kept to one short line
/// of characters that cannot end or split a key.
const CALLER_MAX_CHARS: usize = 80;
/// Each distinct label is its own stats row; past this many, the rest share
/// one row labelled `other`.
const CALLERS_MAX: usize = 64;

thread_local! {
    static CALLERS_SEEN: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

/// The file name and line of the lua that called a method, `level` frames up,
/// or `-` when no lua frame is there.
fn caller_label(lua: &Lua, level: usize) -> String {
    let Some(debug) = lua.inspect_stack(level) else {
        return "-".to_string();
    };
    let source = debug.source().source.unwrap_or_default().into_owned();
    let file = source
        .trim_start_matches('@')
        .rsplit('/')
        .next()
        .unwrap_or("");
    clean_label(&format!("{}:{}", file, debug.curr_line()))
}

/// What `perform_action` was asked to do: the assignment's variant, and for
/// `EmitEvent` the event's name. An async method has no caller line, so this
/// names the config code behind the most common one instead.
fn action_label(assignment: &KeyAssignment) -> String {
    match assignment {
        KeyAssignment::EmitEvent(name) => clean_label(&format!("EmitEvent:{}", name)),
        other => {
            let debug = format!("{:?}", other);
            let variant = debug
                .split(|c: char| !c.is_ascii_alphanumeric())
                .next()
                .unwrap_or("");
            clean_label(variant)
        }
    }
}

/// One short line of characters that cannot end or split a stats key, or
/// `other` once `CALLERS_MAX` distinct labels have been seen.
fn clean_label(raw: &str) -> String {
    let label: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-:/".contains(c) {
                c
            } else {
                '_'
            }
        })
        .take(CALLER_MAX_CHARS)
        .collect();
    CALLERS_SEEN.with(|seen| {
        let mut seen = seen.borrow_mut();
        if seen.contains(&label) || seen.len() < CALLERS_MAX {
            seen.insert(label.clone());
            label
        } else {
            "other".to_string()
        }
    })
}

/// Counts a lua call to a window method by the method and the line of lua
/// that made it, so a notification the window acts on can be traced to the
/// config code that sent it.
fn count_call(method: &'static str, caller: String) {
    metrics::counter!("gui.lua.window_call", "method" => method, "caller" => caller).increment(1);
}

/// Registers the window's lua methods through `M`, counting each call to a
/// method (not the meta methods). Methods added by other code in
/// `add_methods` are counted the same way.
struct CountedMethods<'a, M>(&'a mut M);

impl<'a, 'lua, M: UserDataMethods<'lua, GuiWin>> CountedMethods<'a, M> {
    fn add_method<F, A, R>(&mut self, name: &'static str, method: F)
    where
        F: Fn(&'lua Lua, &GuiWin, A) -> mlua::Result<R> + Send + 'static,
        A: FromLuaMulti<'lua>,
        R: IntoLuaMulti<'lua>,
    {
        self.0.add_method(name, move |lua, this, args| {
            count_call(name, caller_label(lua, SYNC_CALLER_LEVEL));
            method(lua, this, args)
        });
    }

    fn add_async_method<'s, F, A, MR, R>(&mut self, name: &'static str, method: F)
    where
        'lua: 's,
        F: Fn(&'lua Lua, &'s GuiWin, A) -> MR + Send + 'static,
        A: FromLuaMulti<'lua>,
        MR: Future<Output = mlua::Result<R>> + 's,
        R: IntoLuaMulti<'lua>,
    {
        self.0.add_async_method(name, move |lua, this, args| {
            count_call(name, ASYNC_CALLER.to_string());
            method(lua, this, args)
        });
    }

    fn add_meta_method<F, A, R>(&mut self, name: mlua::MetaMethod, method: F)
    where
        F: Fn(&'lua Lua, &GuiWin, A) -> mlua::Result<R> + Send + 'static,
        A: FromLuaMulti<'lua>,
        R: IntoLuaMulti<'lua>,
    {
        self.0.add_meta_method(name, method);
    }
}

impl UserData for GuiWin {
    fn add_methods<'lua, M: UserDataMethods<'lua, Self>>(methods: &mut M) {
        let methods = &mut CountedMethods(methods);
        methods.add_meta_method(mlua::MetaMethod::ToString, |_, this, _: ()| {
            Ok(format!(
                "GuiWin(mux_window_id:{}, pid:{})",
                this.mux_window_id,
                unsafe { libc::getpid() }
            ))
        });

        methods.add_method("window_id", |_, this, _: ()| Ok(this.mux_window_id));
        methods.add_method("mux_window", |_, this, _: ()| {
            Ok(mux_lua::MuxWindow(this.mux_window_id))
        });
        methods.add_method("active_tab", |_, this, _: ()| {
            let mux = Mux::try_get().ok_or_else(|| mlua::Error::external("cannot get Mux!?"))?;
            let window = mux.get_window(this.mux_window_id).ok_or_else(|| {
                mlua::Error::external(format!("invalid window {}", this.mux_window_id))
            })?;
            Ok(window
                .get_active_tab()
                .map(|tab| mux_lua::MuxTab(tab.tab_id())))
        });

        methods.add_method(
            "set_inner_size",
            |_, this, (width, height): (usize, usize)| {
                this.window
                    .notify(TermWindowNotif::SetInnerSize { width, height });
                Ok(())
            },
        );
        methods.add_method("set_position", |_, this, (x, y): (isize, isize)| {
            this.window.set_window_position(euclid::point2(x, y));
            Ok(())
        });
        methods.add_method("maximize", |_, this, _: ()| {
            this.window.maximize();
            Ok(())
        });
        methods.add_method("restore", |_, this, _: ()| {
            this.window.restore();
            Ok(())
        });
        methods.add_method("toggle_fullscreen", |_, this, _: ()| {
            this.window.toggle_fullscreen();
            Ok(())
        });
        methods.add_method("focus", |_, this, _: ()| {
            this.window.focus();
            Ok(())
        });
        methods.add_method(
            "toast_notification",
            |_, _, (title, message, url, timeout): (String, String, Option<String>, Option<u64>)| {
                wezterm_toast_notification::show(ToastNotification {
                    title,
                    message,
                    url,
                    timeout: timeout.map(std::time::Duration::from_millis)
                });
                Ok(())
            },
        );
        methods.add_method("get_appearance", |_, _, _: ()| {
            Ok(Connection::get().unwrap().get_appearance().to_string())
        });
        methods.add_method("set_right_status", |_, this, status: String| {
            this.window.notify(TermWindowNotif::SetRightStatus(status));
            Ok(())
        });
        methods.add_method("set_left_status", |_, this, status: String| {
            this.window.notify(TermWindowNotif::SetLeftStatus(status));
            Ok(())
        });
        methods.add_async_method("get_dimensions", |_, this, _: ()| async move {
            let (tx, rx) = smol::channel::bounded(1);
            this.window.notify(TermWindowNotif::GetDimensions(tx));
            let (dims, window_state) = rx
                .recv()
                .await
                .map_err(|e| anyhow::anyhow!("{:#}", e))
                .map_err(luaerr)?;

            #[derive(FromDynamic, ToDynamic)]
            struct Dims {
                pixel_width: usize,
                pixel_height: usize,
                dpi: usize,
                is_full_screen: bool,
            }
            impl_lua_conversion_dynamic!(Dims);

            let dims = Dims {
                pixel_width: dims.pixel_width,
                pixel_height: dims.pixel_height,
                dpi: dims.dpi,
                is_full_screen: window_state.contains(WindowState::FULL_SCREEN),
                // FIXME: expose other states here
            };
            Ok(dims)
        });
        methods.add_async_method(
            "get_selection_text_for_pane",
            |_, this, pane: UserDataRef<MuxPane>| async move {
                let (tx, rx) = smol::channel::bounded(1);
                this.window.notify(TermWindowNotif::GetSelectionForPane {
                    pane_id: pane.0,
                    tx,
                });
                let text = rx
                    .recv()
                    .await
                    .map_err(|e| anyhow::anyhow!("{:#}", e))
                    .map_err(luaerr)?;

                Ok(text)
            },
        );
        methods.add_async_method("current_event", |lua, this, _: ()| async move {
            let (tx, rx) = smol::channel::bounded(1);
            this.window
                .notify(TermWindowNotif::Apply(Box::new(move |term_window| {
                    tx.try_send(term_window.current_event.to_dynamic()).ok();
                })));
            let result = rx.recv().await.map_err(mlua::Error::external)?;
            luahelper::dynamic_to_lua_value(lua, result)
        });
        methods.add_async_method(
            "perform_action",
            |_, this, (assignment, pane): (KeyAssignment, UserDataRef<MuxPane>)| async move {
                metrics::counter!("gui.lua.perform_action", "action" => action_label(&assignment))
                    .increment(1);
                let (tx, rx) = smol::channel::bounded(1);
                this.window.notify(TermWindowNotif::PerformAssignment {
                    pane_id: pane.0,
                    assignment,
                    tx: Some(tx),
                });
                let result = rx.recv().await.map_err(mlua::Error::external)?;
                result.map_err(mlua::Error::external)
            },
        );
        methods.add_async_method("effective_config", |_, this, _: ()| async move {
            let (tx, rx) = smol::channel::bounded(1);
            this.window.notify(TermWindowNotif::GetEffectiveConfig(tx));
            let config = rx
                .recv()
                .await
                .map_err(|e| anyhow::anyhow!("{:#}", e))
                .map_err(luaerr)?;

            Ok((*config).clone())
        });
        methods.add_async_method("get_config_overrides", |lua, this, _: ()| async move {
            let (tx, rx) = smol::channel::bounded(1);
            this.window.notify(TermWindowNotif::GetConfigOverrides(tx));
            let overrides = rx
                .recv()
                .await
                .map_err(|e| anyhow::anyhow!("{:#}", e))
                .map_err(luaerr)?;

            dynamic_to_lua_value(lua, overrides)
        });
        methods.add_method("set_config_overrides", |_, this, value: mlua::Value| {
            let value = lua_value_to_dynamic(value)?;
            this.window
                .notify(TermWindowNotif::SetConfigOverrides(value));
            Ok(())
        });
        methods.add_async_method("is_focused", |_, this, _: ()| async move {
            let (tx, rx) = smol::channel::bounded(1);
            this.window
                .notify(TermWindowNotif::Apply(Box::new(move |term_window| {
                    tx.try_send(term_window.focused.is_some()).ok();
                })));
            let result = rx
                .recv()
                .await
                .map_err(|e| anyhow::anyhow!("{:#}", e))
                .map_err(luaerr)?;

            Ok(result)
        });
        methods.add_async_method("leader_is_active", |_, this, _: ()| async move {
            let (tx, rx) = smol::channel::bounded(1);
            this.window
                .notify(TermWindowNotif::Apply(Box::new(move |term_window| {
                    tx.try_send(term_window.leader_is_active()).ok();
                })));
            let result = rx
                .recv()
                .await
                .map_err(|e| anyhow::anyhow!("{:#}", e))
                .map_err(luaerr)?;

            Ok(result)
        });
        methods.add_async_method("composition_status", |_, this, _: ()| async move {
            let (tx, rx) = smol::channel::bounded(1);
            this.window
                .notify(TermWindowNotif::Apply(Box::new(move |term_window| {
                    tx.try_send(match term_window.composition_status() {
                        DeadKeyStatus::None => None,
                        DeadKeyStatus::Composing(s) => Some(s.clone()),
                    })
                    .ok();
                })));
            let result = rx
                .recv()
                .await
                .map_err(|e| anyhow::anyhow!("{:#}", e))
                .map_err(luaerr)?;

            Ok(result)
        });
        methods.add_async_method("active_key_table", |_, this, _: ()| async move {
            let (tx, rx) = smol::channel::bounded(1);
            this.window
                .notify(TermWindowNotif::Apply(Box::new(move |term_window| {
                    tx.try_send(term_window.current_key_table_name()).ok();
                })));
            let result = rx
                .recv()
                .await
                .map_err(|e| anyhow::anyhow!("{:#}", e))
                .map_err(luaerr)?;

            Ok(result)
        });
        methods.add_async_method("keyboard_modifiers", |_, this, _: ()| async move {
            let (tx, rx) = smol::channel::bounded(1);
            this.window
                .notify(TermWindowNotif::Apply(Box::new(move |term_window| {
                    tx.try_send(term_window.current_modifier_and_led_state())
                        .ok();
                })));
            let (mods, leds) = rx
                .recv()
                .await
                .map_err(|e| anyhow::anyhow!("{:#}", e))
                .map_err(luaerr)?;

            Ok((mods.to_string(), leds.to_string()))
        });
        methods.add_async_method("active_pane", |_, this, _: ()| async move {
            let (tx, rx) = smol::channel::bounded(1);
            this.window
                .notify(TermWindowNotif::Apply(Box::new(move |term_window| {
                    tx.try_send(
                        term_window
                            .get_active_pane_or_overlay()
                            .map(|pane| MuxPane(pane.pane_id())),
                    )
                    .ok();
                })));
            let result = rx
                .recv()
                .await
                .map_err(|e| anyhow::anyhow!("{:#}", e))
                .map_err(luaerr)?;

            Ok(result)
        });
        methods.add_method("active_workspace", |_, _, _: ()| {
            let mux = Mux::try_get()
                .ok_or_else(|| anyhow::anyhow!("no mux?"))
                .map_err(luaerr)?;
            Ok(mux.active_workspace().to_string())
        });
        methods.add_method(
            "copy_to_clipboard",
            |_, this, (text, clipboard): (String, Option<ClipboardCopyDestination>)| {
                let clipboard = clipboard.unwrap_or_default();
                this.window
                    .notify(TermWindowNotif::Apply(Box::new(move |term_window| {
                        term_window.copy_to_clipboard(clipboard, text);
                    })));
                Ok(())
            },
        );
        methods.add_async_method(
            "get_selection_escapes_for_pane",
            |_, this, pane: UserDataRef<MuxPane>| async move {
                let (tx, rx) = smol::channel::bounded(1);
                let pane_id = pane.0;
                this.window
                    .notify(TermWindowNotif::Apply(Box::new(move |term_window| {
                        fn do_it(
                            pane_id: PaneId,
                            term_window: &mut TermWindow,
                        ) -> anyhow::Result<String> {
                            let mux = Mux::try_get().ok_or_else(|| anyhow::anyhow!("no mux"))?;
                            let pane = mux
                                .get_pane(pane_id)
                                .ok_or_else(|| anyhow::anyhow!("invalid pane {pane_id}"))?;
                            let lines = term_window.selection_lines(&pane);
                            lines_to_escapes(lines)
                        }
                        tx.try_send(do_it(pane_id, term_window).map_err(|err| format!("{err:#}")))
                            .ok();
                    })));
                let result = rx.recv().await.map_err(mlua::Error::external)?;

                Ok(result)
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lua_with_probes() -> Lua {
        let lua = Lua::new();
        let sync = lua
            .create_function(|lua, ()| Ok(caller_label(lua, SYNC_CALLER_LEVEL)))
            .unwrap();
        lua.globals().set("whereami", sync).unwrap();
        lua
    }

    fn run(lua: &Lua, chunk_name: &str, code: &str) -> String {
        let chunk = lua.load(code).set_name(chunk_name);
        futures::executor::block_on(chunk.call_async::<_, String>(())).unwrap()
    }

    #[test]
    fn a_method_is_charged_to_the_lua_line_that_called_it() {
        let lua = lua_with_probes();
        assert_eq!(
            run(&lua, "@/x/y/cfg.lua", "local a = 1\nreturn whereami()"),
            "cfg.lua:2"
        );
    }

    #[test]
    fn perform_action_is_labelled_by_its_assignment() {
        assert_eq!(
            action_label(&KeyAssignment::EmitEvent("update folders".to_string())),
            "EmitEvent:update_folders"
        );
        assert_eq!(action_label(&KeyAssignment::ActivateTab(3)), "ActivateTab");
        assert_eq!(action_label(&KeyAssignment::Nop), "Nop");
    }

    #[test]
    fn a_chunk_name_that_could_split_a_row_is_cleaned() {
        let lua = lua_with_probes();
        assert_eq!(
            run(&lua, "@/x/we ird]\n,name.lua", "return whereami()"),
            "we_ird___name.lua:1"
        );
    }

    #[test]
    fn callers_past_the_cap_share_one_label() {
        let lua = lua_with_probes();
        let labels: Vec<String> = (0..=CALLERS_MAX)
            .map(|i| run(&lua, &format!("@c{}.lua", i), "return whereami()"))
            .collect();
        assert_eq!(
            labels[CALLERS_MAX - 1],
            format!("c{}.lua:1", CALLERS_MAX - 1)
        );
        assert_eq!(labels[CALLERS_MAX], "other");
        assert_eq!(run(&lua, "@c0.lua", "return whereami()"), "c0.lua:1");
    }

    #[test]
    fn a_call_from_rust_has_no_lua_caller() {
        let lua = Lua::new();
        assert_eq!(caller_label(&lua, SYNC_CALLER_LEVEL), "-");
    }
}
