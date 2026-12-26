//! GuiWin represents a Gui TermWindow (as opposed to a Mux window) in lua code
use super::luaerr;
use crate::termwindow::TermWindowNotif;
use crate::TermWindow;
use config::keyassignment::{ClipboardCopyDestination, KeyAssignment};
use config::lua::{ActionOwner, BindingOwners};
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
use wezterm_client::domain::ClientDomain;
use wezterm_dynamic::{FromDynamic, ToDynamic};
use wezterm_toast_notification::ToastNotification;
use window::{Connection, ConnectionOps, DeadKeyStatus, WindowOps, WindowState};

#[derive(Clone)]
pub struct GuiWin {
    pub mux_window_id: MuxWindowId,
    pub(crate) modal_revision: Option<u64>,
    pub window: ::window::Window,
    pub(crate) triggering_event: Option<wezterm_dynamic::Value>,
}

impl GuiWin {
    pub fn new(term_window: &TermWindow) -> Self {
        let window = term_window.window.clone().unwrap();
        let mux_window_id = term_window.mux_window_id;
        Self {
            window,
            mux_window_id,
            modal_revision: None,
            triggering_event: None,
        }
    }

    pub(crate) fn for_action(term_window: &TermWindow) -> Self {
        // Several wheel events may be dispatched before the first callback
        // gets to run. Capture the actual delta before that async boundary.
        Self {
            triggering_event: term_window.current_event.clone(),
            ..Self::new(term_window)
        }
    }

    pub(crate) fn for_modal(term: &TermWindow) -> Self {
        let mut win = Self::new(term);
        win.modal_revision = Some(term.modal_revision.get());
        win
    }

    fn open_panel(
        &self,
        lua: &mlua::Lua,
        open: impl FnOnce(&mut TermWindow, crate::termwindow::interaction::InteractionToken)
            + Send
            + Sync
            + 'static,
    ) -> mlua::Result<()> {
        use crate::termwindow::interaction::InteractionToken;
        use std::sync::Arc;
        let owner = ActionOwner::for_caller(lua)?;
        let window_id = self.mux_window_id;
        let revision = self.modal_revision;
        let source = mux::Mux::try_get()
            .and_then(|mux| mux.get_active_tab_for_window(window_id))
            .and_then(|tab| tab.get_active_pane())
            .ok_or_else(|| mlua::Error::external("no source pane for this panel"))?;
        let source = Arc::downgrade(&source);
        let pending = wezterm_client::pane::begin_input();
        self.window
            .notify(TermWindowNotif::Apply(Box::new(move |term| {
                let _pending = pending;
                if term.mux_window_id != window_id
                    || revision.is_some_and(|id| id != term.modal_revision.get())
                {
                    return;
                }
                if !mux::Mux::get()
                    .get_active_tab_for_window(window_id)
                    .and_then(|tab| tab.get_active_pane())
                    .is_some_and(|pane| std::sync::Weak::ptr_eq(&source, &Arc::downgrade(&pane)))
                {
                    log::error!("The panel's source pane changed before opening");
                    return;
                }
                if let Some(pane) = term.get_active_pane_or_overlay() {
                    let mut token = InteractionToken::new(term, &pane);
                    token.owner = owner;
                    open(term, token);
                }
            })));
        Ok(())
    }

    fn close_panel(&self, close: fn(&TermWindow)) {
        let revision = self.modal_revision;
        let id = self.mux_window_id;
        self.window
            .notify(TermWindowNotif::Apply(Box::new(move |term| {
                if term.mux_window_id == id
                    && revision.is_none_or(|r| r == term.modal_revision.get())
                {
                    close(term);
                }
            })));
    }

    fn client_domain_arc(&self, mux: &Mux) -> Option<std::sync::Arc<dyn mux::domain::Domain>> {
        let window = mux.get_window(self.mux_window_id)?;
        for tab in window.iter_tabs() {
            for pos in tab.iter_panes_ignoring_zoom() {
                if let Some(domain) = mux.get_domain(pos.pane.domain_id()) {
                    if domain.downcast_ref::<ClientDomain>().is_some() {
                        return Some(domain);
                    }
                }
            }
        }
        None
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
        methods.add_method("remote_window_id", |_, this, _: ()| {
            let mux = Mux::try_get().ok_or_else(|| mlua::Error::external("cannot get Mux!?"))?;
            let domain = this.client_domain_arc(&mux);
            Ok(domain
                .as_ref()
                .and_then(|d| d.downcast_ref::<ClientDomain>())
                .and_then(|d| d.local_to_remote_window_id(this.mux_window_id)))
        });
        methods.add_method("remote_tab_ids", |_, this, _: ()| {
            let mux = Mux::try_get().ok_or_else(|| mlua::Error::external("cannot get Mux!?"))?;
            let window = mux.get_window(this.mux_window_id).ok_or_else(|| {
                mlua::Error::external(format!("invalid window {}", this.mux_window_id))
            })?;
            let domain = this.client_domain_arc(&mux);
            let client_domain = domain
                .as_ref()
                .and_then(|d| d.downcast_ref::<ClientDomain>());
            let ids: Vec<Option<usize>> = window
                .iter_tabs()
                .map(|tab| client_domain.and_then(|d| d.local_to_remote_tab_id(tab.tab_id())))
                .collect();
            Ok(ids)
        });
        methods.add_method("is_passive_attach", |_, _, _: ()| {
            Ok(wezterm_client::passive::is_passive())
        });
        methods.add_method("arm_passive_commit", |_, _, _: ()| {
            Ok(wezterm_client::passive::arm_commit())
        });
        methods.add_method("promote_passive_attach", |_, this, _: ()| {
            let mux = Mux::try_get().ok_or_else(|| mlua::Error::external("cannot get Mux!?"))?;
            if let Some(domain) = this.client_domain_arc(&mux) {
                if let Some(client_domain) = domain.downcast_ref::<ClientDomain>() {
                    let promoted = client_domain.promote_from_passive();
                    if promoted {
                        if let Some(conn) = Connection::get() {
                            conn.promote_to_regular_application();
                        }
                        // Painting a focused window announces its pane.
                        for win in crate::frontend::front_end().gui_windows() {
                            win.window.invalidate();
                        }
                    }
                    return Ok(promoted);
                }
            }
            Ok(false)
        });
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
        methods.add_method(
            "set_right_status",
            |_, this, (status, row): (String, Option<usize>)| {
                // `row` counts from 1 to match tab_bar_rows; it is the row the
                // status belongs to and defaults to the first.
                let row = row.unwrap_or(1).saturating_sub(1);
                this.window
                    .notify(TermWindowNotif::SetRightStatus { status, row });
                Ok(())
            },
        );
        methods.add_async_method("toggle_tab_group_popup", |_, this, _: ()| async move {
            let (tx, rx) = smol::channel::bounded(1);
            this.window.notify(TermWindowNotif::ToggleTabGroupPopup(tx));
            rx.recv()
                .await
                .map_err(|e| anyhow::anyhow!("{:#}", e))
                .map_err(luaerr)
        });
        methods.add_async_method("show_tab_group_hints", |_, this, _: ()| async move {
            let (tx, rx) = smol::channel::bounded(1);
            this.window.notify(TermWindowNotif::ShowTabGroupHints(tx));
            rx.recv()
                .await
                .map_err(|e| anyhow::anyhow!("{:#}", e))
                .map_err(luaerr)
        });
        methods.add_async_method(
            "open_tab_group_popup",
            |_, this, tab_index: mlua::Value| async move {
                let tab_index = parse_tab_index("open_tab_group_popup", tab_index)?;
                let (tx, rx) = smol::channel::bounded(1);
                this.window
                    .notify(TermWindowNotif::OpenTabGroupPopup(tab_index, tx));
                rx.recv()
                    .await
                    .map_err(|e| anyhow::anyhow!("{:#}", e))
                    .map_err(luaerr)
            },
        );
        methods.add_async_method(
            "tab_group_last_active",
            |_, this, tab_index: mlua::Value| async move {
                let tab_index = parse_tab_index("tab_group_last_active", tab_index)?;
                let (tx, rx) = smol::channel::bounded(1);
                this.window
                    .notify(TermWindowNotif::TabGroupLastActive(tab_index, tx));
                rx.recv()
                    .await
                    .map_err(|e| anyhow::anyhow!("{:#}", e))
                    .map_err(luaerr)
            },
        );
        methods.add_method("set_tab_groups", |_, this, groups: mlua::Value| {
            let groups = parse_tab_groups(groups)?;
            this.window.notify(TermWindowNotif::SetTabGroups {
                mux_window_id: this.mux_window_id,
                groups,
            });
            Ok(())
        });
        methods.add_method(
            "set_left_status",
            |_, this, (status, row): (String, Option<usize>)| {
                let row = row.unwrap_or(1).saturating_sub(1);
                this.window
                    .notify(TermWindowNotif::SetLeftStatus { status, row });
                Ok(())
            },
        );
        methods.add_method("redraw_tab_bar", |_, this, _: ()| {
            this.window.notify(TermWindowNotif::RedrawTabBar);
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
            if let Some(value) = &this.triggering_event {
                return luahelper::dynamic_to_lua_value(lua, value.clone());
            }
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
            |lua, this, (value, pane): (mlua::Value, UserDataRef<MuxPane>)| async move {
                let _pending = wezterm_client::pane::begin_input();
                let owner = ActionOwner::for_caller(lua)?;
                let assignment = BindingOwners::assignment(lua, value, &owner)?;
                metrics::counter!("gui.lua.perform_action", "action" => action_label(&assignment))
                    .increment(1);
                let (tx, rx) = smol::channel::bounded(1);
                this.window.notify(TermWindowNotif::PerformAssignment {
                    pane_id: pane.0,
                    owner: Some(owner),
                    assignment,
                    tx: Some(tx),
                });
                let result = rx.recv().await.map_err(mlua::Error::external)?;
                result.map_err(mlua::Error::external)
            },
        );
        methods.add_async_method("effective_config", |lua, this, _: ()| async move {
            let (tx, rx) = smol::channel::bounded(1);
            this.window.notify(TermWindowNotif::GetEffectiveConfig(tx));
            let (config, owner) = rx
                .recv()
                .await
                .map_err(|e| anyhow::anyhow!("{:#}", e))
                .map_err(luaerr)?;

            BindingOwners::effective(lua, &config, &owner)
        });
        methods.add_async_method("get_config_overrides", |lua, this, _: ()| async move {
            let (tx, rx) = smol::channel::bounded(1);
            this.window.notify(TermWindowNotif::GetConfigOverrides(tx));
            let (overrides, owners) = rx
                .recv()
                .await
                .map_err(|e| anyhow::anyhow!("{:#}", e))
                .map_err(luaerr)?;

            let value = dynamic_to_lua_value(lua, overrides)?;
            owners.remember(lua, &value)?;
            Ok(value)
        });
        methods.add_method("set_config_overrides", |lua, this, value: mlua::Value| {
            let owners = BindingOwners::capture(lua, &value)?;
            let value = lua_value_to_dynamic(value)?;
            this.window
                .notify(TermWindowNotif::SetConfigOverrides(value, owners));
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
        methods.add_async_method("is_command_drawer_shown", |_, this, _: ()| async move {
            let (tx, rx) = smol::channel::bounded(1);
            this.window
                .notify(TermWindowNotif::Apply(Box::new(move |term_window| {
                    tx.try_send(term_window.is_command_drawer_shown()).ok();
                })));
            let result = rx.recv().await.map_err(mlua::Error::external)?;

            Ok(result)
        });
        methods.add_async_method("is_command_overlay_shown", |_, this, _: ()| async move {
            let (tx, rx) = smol::channel::bounded(1);
            this.window
                .notify(TermWindowNotif::Apply(Box::new(move |term_window| {
                    tx.try_send(term_window.is_command_overlay_shown()).ok();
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
        methods.add_async_method("tab_bar_fit", |_, this, _: ()| async move {
            let (tx, rx) = smol::channel::bounded(1);
            let mux_window_id = this.mux_window_id;
            this.window
                .notify(TermWindowNotif::Apply(Box::new(move |term_window| {
                    let fit = if term_window.mux_window_id == mux_window_id
                        && term_window.tab_bar_fit_is_current()
                    {
                        term_window.tab_bar_fit.clone()
                    } else {
                        None
                    };
                    tx.try_send(fit).ok();
                })));
            let fit = rx
                .recv()
                .await
                .map_err(|e| anyhow::anyhow!("{:#}", e))
                .map_err(luaerr)?;

            #[derive(FromDynamic, ToDynamic)]
            struct Fit {
                rows: usize,
                rows_min: Option<usize>,
                rows_full: Option<usize>,
                title_width: usize,
                tabs_per_row: Vec<usize>,
            }
            impl_lua_conversion_dynamic!(Fit);

            Ok(fit.map(|fit| Fit {
                rows: fit.rows,
                rows_min: fit.rows_min,
                rows_full: fit.rows_full,
                title_width: fit.title_width,
                tabs_per_row: fit.tabs_per_row,
            }))
        });
        methods.add_method("set_tab_bar_rows", |_, this, rows: mlua::Value| {
            let rows = parse_tab_bar_rows(rows)?;
            this.window.notify(TermWindowNotif::SetTabBarRows {
                mux_window_id: this.mux_window_id,
                rows,
            });
            Ok(())
        });
        methods.add_async_method("get_tab_bar_rows", |_, this, _: ()| async move {
            let (tx, rx) = smol::channel::bounded(1);
            let mux_window_id = this.mux_window_id;
            this.window
                .notify(TermWindowNotif::Apply(Box::new(move |term_window| {
                    tx.try_send(term_window.tab_bar_rows_for(mux_window_id))
                        .ok();
                })));
            let rows = rx
                .recv()
                .await
                .map_err(|e| anyhow::anyhow!("{:#}", e))
                .map_err(luaerr)?;
            Ok(rows)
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
        // Decode callbacks with KeyAssignment's own Lua conversion so
        // returned actions can retain their original registry.
        methods.add_method("show_picker", |lua, this, value: mlua::Value| {
            let mut opts: crate::termwindow::picker::PickerOptions =
                from_lua_value_dynamic(value.clone())?;
            if let mlua::Value::Table(table) = value {
                opts.action = table.raw_get("action")?;
            }
            this.open_panel(lua, move |term, token| term.show_picker(opts, token))
        });
        methods.add_method("close_picker", |_, this, _: ()| {
            this.close_panel(TermWindow::close_picker);
            Ok(())
        });
        methods.add_method("show_card_grid", |lua, this, value: mlua::Value| {
            let mut opts: crate::termwindow::card_grid::CardGridOptions =
                from_lua_value_dynamic(value.clone())?;
            if let mlua::Value::Table(table) = value {
                opts.action = table.raw_get("action")?;
            }
            this.open_panel(lua, move |term, token| term.show_card_grid(opts, token))
        });
        methods.add_method("close_card_grid", |_, this, _: ()| {
            this.close_panel(TermWindow::close_card_grid);
            Ok(())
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

/// A 0-based tab index, as `ActivateTab` takes it. Anything that is not a
/// non-negative whole number is an error that names the method.
fn parse_tab_index(method: &str, value: mlua::Value) -> mlua::Result<usize> {
    match value {
        mlua::Value::Integer(i) if i >= 0 => Ok(i as usize),
        mlua::Value::Number(n) if n >= 0. && n.fract() == 0. => Ok(n as usize),
        _ => Err(mlua::Error::external(format!(
            "{method}: tab_index must be a whole number, 0 or more"
        ))),
    }
}

/// The groups `window:set_tab_groups` was given: a list of
/// `{ tabs = {tab_id, ...}, label = "..." }`, each with optional `marks`
/// and `busy`. Anything else is an error that names the entry, so a
/// mistake shows in the log instead of as a tab bar
/// that silently stays as it was.
fn parse_tab_groups(groups: mlua::Value) -> mlua::Result<Vec<crate::tabbar::TabGroupSpec>> {
    let fail = |msg: String| mlua::Error::external(format!("set_tab_groups: {msg}"));
    let groups = match groups {
        mlua::Value::Table(t) => t,
        _ => return Err(fail("expected a list of groups".to_string())),
    };
    let mut specs = vec![];
    for (i, entry) in groups.sequence_values::<mlua::Value>().enumerate() {
        let n = i + 1;
        let entry = match entry? {
            mlua::Value::Table(t) => t,
            _ => return Err(fail(format!("entry {n} is not a table"))),
        };
        let label = match entry.get::<_, mlua::Value>("label")? {
            mlua::Value::String(s) => s.to_str()?.to_string(),
            _ => return Err(fail(format!("entry {n}: label must be a string"))),
        };
        let ids = match entry.get::<_, mlua::Value>("tabs")? {
            mlua::Value::Table(t) => t,
            _ => return Err(fail(format!("entry {n}: tabs must be a list of tab ids"))),
        };
        let mut tabs = vec![];
        for id in ids.sequence_values::<mlua::Value>() {
            match id? {
                mlua::Value::Integer(id) if id >= 0 => tabs.push(id as mux::tab::TabId),
                mlua::Value::Number(id) if id >= 0. && id.fract() == 0. => {
                    tabs.push(id as mux::tab::TabId)
                }
                _ => return Err(fail(format!("entry {n}: tabs must be a list of tab ids"))),
            }
        }
        let marks = match entry.get::<_, mlua::Value>("marks")? {
            mlua::Value::Nil => vec![],
            mlua::Value::Table(list) => {
                let bad = || {
                    fail(format!(
                        "entry {n}: marks must be a list of {{ tab = tab_id, glyph = text }} for tabs of the group"
                    ))
                };
                let mut marks = vec![];
                for mark in list.sequence_values::<mlua::Value>() {
                    let mark = match mark? {
                        mlua::Value::Table(m) => m,
                        _ => return Err(bad()),
                    };
                    let tab = match mark.get::<_, mlua::Value>("tab")? {
                        mlua::Value::Integer(id) if id >= 0 => id as mux::tab::TabId,
                        mlua::Value::Number(id) if id >= 0. && id.fract() == 0. => {
                            id as mux::tab::TabId
                        }
                        _ => return Err(bad()),
                    };
                    let glyph = match mark.get::<_, mlua::Value>("glyph")? {
                        mlua::Value::String(g) if !g.as_bytes().is_empty() => g.to_str()?.to_string(),
                        _ => return Err(bad()),
                    };
                    if !tabs.contains(&tab) {
                        return Err(bad());
                    }
                    marks.push(crate::tabbar::TabGroupMark { tab, glyph });
                }
                marks
            }
            _ => {
                return Err(fail(format!(
                    "entry {n}: marks must be a list of {{ tab = tab_id, glyph = text }} for tabs of the group"
                )))
            }
        };
        let busy = match entry.get::<_, mlua::Value>("busy")? {
            mlua::Value::Nil => None,
            mlua::Value::String(b) => Some(b.to_str()?.to_string()),
            _ => return Err(fail(format!("entry {n}: busy must be a string"))),
        };
        let background = match entry.get::<_, mlua::Value>("background")? {
            mlua::Value::Nil => None,
            mlua::Value::String(s) => {
                let text = s.to_str()?;
                let color = text
                    .parse::<termwiz::color::SrgbaTuple>()
                    .map_err(|_| fail(format!("entry {n}: background must be a color string")))?;
                Some(color)
            }
            _ => {
                return Err(fail(format!(
                    "entry {n}: background must be a color string"
                )))
            }
        };
        let strips = match entry.get::<_, mlua::Value>("strips")? {
            mlua::Value::Nil => vec![],
            mlua::Value::Table(list) => {
                let mut colors = vec![];
                for (j, item) in list.sequence_values::<mlua::Value>().enumerate() {
                    let m = j + 1;
                    let bad = || fail(format!("entry {n}: strips[{m}] must be a color string"));
                    match item? {
                        mlua::Value::String(s) => {
                            let text = s.to_str()?;
                            let color = text
                                .parse::<termwiz::color::SrgbaTuple>()
                                .map_err(|_| bad())?;
                            colors.push(color);
                        }
                        _ => return Err(bad()),
                    }
                }
                colors
            }
            _ => {
                return Err(fail(format!(
                    "entry {n}: strips must be a list of color strings"
                )))
            }
        };
        specs.push(crate::tabbar::TabGroupSpec {
            tabs,
            label,
            marks,
            busy,
            background,
            strips,
        });
    }
    Ok(specs)
}

#[cfg(test)]
mod test {
    use super::*;

    fn parse(src: &str) -> mlua::Result<Vec<crate::tabbar::TabGroupSpec>> {
        let lua = mlua::Lua::new();
        let value: mlua::Value = lua.load(src).eval().unwrap();
        parse_tab_groups(value)
    }

    fn index(src: &str) -> mlua::Result<usize> {
        let lua = mlua::Lua::new();
        let value: mlua::Value = lua.load(src).eval().unwrap();
        parse_tab_index("open_tab_group_popup", value)
    }

    #[test]
    fn a_tab_index_is_a_whole_number_from_zero() {
        assert_eq!(index("0").unwrap(), 0);
        assert_eq!(index("7").unwrap(), 7);
        assert_eq!(index("7.0").unwrap(), 7);
    }

    #[test]
    fn a_tab_index_that_is_negative_fractional_or_not_a_number_is_refused() {
        for src in ["-1", "1.5", "'3'", "nil", "{}"] {
            let err = index(src).unwrap_err().to_string();
            assert!(err.contains("open_tab_group_popup"), "{src}: {err}");
        }
    }

    #[test]
    fn groups_parse_in_order_with_their_tabs_and_labels() {
        let groups =
            parse(r#"{ { tabs = { 3, 4 }, label = "p" }, { tabs = {}, label = "q" } }"#).unwrap();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].tabs, vec![3, 4]);
        assert_eq!(groups[0].label, "p");
        assert!(groups[1].tabs.is_empty());
    }

    #[test]
    fn marks_and_busy_parse_with_their_group() {
        let groups = parse(
            r##"{ { tabs = { 3, 4 }, label = "p", marks = { { tab = 4, glyph = "!" } }, busy = "o", background = "#241b3d", strips = { "#289171", "#8552D6" } } }"##,
        )
        .unwrap();
        assert_eq!(groups[0].marks.len(), 1);
        assert_eq!(groups[0].marks[0].tab, 4);
        assert_eq!(groups[0].marks[0].glyph, "!");
        assert_eq!(groups[0].busy.as_deref(), Some("o"));
        assert_eq!(
            groups[0].background,
            Some("#241b3d".parse::<termwiz::color::SrgbaTuple>().unwrap())
        );
        assert_eq!(
            groups[0].strips,
            vec![
                "#289171".parse::<termwiz::color::SrgbaTuple>().unwrap(),
                "#8552D6".parse::<termwiz::color::SrgbaTuple>().unwrap(),
            ]
        );
        let empty_strips = parse(r#"{ { tabs = { 3, 4 }, label = "p", strips = {} } }"#).unwrap();
        assert!(empty_strips[0].strips.is_empty());
    }

    #[test]
    fn a_mark_outside_its_group_or_without_a_glyph_is_an_error() {
        for src in [
            r#"{ { tabs = { 3, 4 }, label = "p", marks = { { tab = 9, glyph = "!" } } } }"#,
            r#"{ { tabs = { 3, 4 }, label = "p", marks = { { tab = 4 } } } }"#,
            r#"{ { tabs = { 3, 4 }, label = "p", marks = { { tab = 4, glyph = "" } } } }"#,
            r#"{ { tabs = { 3, 4 }, label = "p", marks = "!" } }"#,
            r#"{ { tabs = { 3, 4 }, label = "p", busy = 1 } }"#,
            r#"{ { tabs = { 3, 4 }, label = "p", background = "not-a-color" } }"#,
            r#"{ { tabs = { 3, 4 }, label = "p", background = 42 } }"#,
            r##"{ { tabs = { 3, 4 }, label = "p", strips = "#289171" } }"##,
            r##"{ { tabs = { 3, 4 }, label = "p", strips = { "#289171", "not-a-color" } } }"##,
            r##"{ { tabs = { 3, 4 }, label = "p", strips = { 42 } } }"##,
        ] {
            let err = parse(src).unwrap_err().to_string();
            assert!(err.contains("entry 1"), "{src}: {err}");
        }
        let item_err = parse(
            r##"{ { tabs = { 3, 4 }, label = "p", strips = { "#289171", "not-a-color" } } }"##,
        )
        .unwrap_err()
        .to_string();
        assert!(item_err.contains("strips[2]"), "{}", item_err);
        let type_err = parse(r##"{ { tabs = { 3, 4 }, label = "p", strips = "#289171" } }"##)
            .unwrap_err()
            .to_string();
        assert!(
            type_err.contains("strips must be a list of color strings"),
            "{}",
            type_err
        );
    }

    #[test]
    fn an_empty_list_clears_the_groups() {
        assert!(parse("{}").unwrap().is_empty());
    }

    #[test]
    fn a_bad_entry_is_an_error_that_names_it() {
        let err = |src: &str| parse(src).unwrap_err().to_string();
        assert!(
            err(r#"{ { tabs = { 1 }, label = 3 } }"#).contains("entry 1: label must be a string")
        );
        assert!(
            err(r#"{ { tabs = { 1 }, label = "a" }, { tabs = "x", label = "b" } }"#)
                .contains("entry 2: tabs must be a list of tab ids")
        );
        assert!(
            err(r#"{ { tabs = { 1.5 }, label = "a" } }"#).contains("entry 1: tabs must be a list")
        );
        assert!(err(r#"{ 7 }"#).contains("entry 1 is not a table"));
        assert!(err(r#""groups""#).contains("expected a list of groups"));
    }

    #[test]
    fn tab_group_last_active_index_accepts_non_negative_whole_numbers() {
        let lua = mlua::Lua::new();
        let idx = |src: &str| {
            let v: mlua::Value = lua.load(src).eval().unwrap();
            parse_tab_index("tab_group_last_active", v)
        };
        assert_eq!(idx("0").unwrap(), 0);
        assert_eq!(idx("4").unwrap(), 4);
        assert_eq!(idx("4.0").unwrap(), 4);
        assert!(idx("-1").is_err());
        assert!(idx("1.5").is_err());
        assert!(idx(r#""4""#).is_err());
    }
}

fn parse_tab_bar_rows(value: mlua::Value) -> mlua::Result<Option<usize>> {
    match value {
        mlua::Value::Nil => Ok(None),
        mlua::Value::Integer(n) if n >= 1 => Ok(Some(n as usize)),
        mlua::Value::Number(f)
            if f.is_finite() && f >= 1.0 && f.fract() == 0.0 && f <= usize::MAX as f64 =>
        {
            Ok(Some(f as usize))
        }
        _ => Err(mlua::Error::external(
            "set_tab_bar_rows: expected a positive integer or nil",
        )),
    }
}

#[cfg(test)]
mod window_call_tests {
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
            action_label(&KeyAssignment::EmitEvent("update folders".into())),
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

#[cfg(test)]
mod tab_bar_rows_tests {
    use super::*;

    #[test]
    fn parse_tab_bar_rows_accepts_nil_and_positive_whole_numbers() {
        let lua = mlua::Lua::new();
        assert_eq!(parse_tab_bar_rows(mlua::Value::Nil).unwrap(), None);
        assert_eq!(
            parse_tab_bar_rows(mlua::Value::Integer(1)).unwrap(),
            Some(1)
        );
        assert_eq!(
            parse_tab_bar_rows(mlua::Value::Integer(4)).unwrap(),
            Some(4)
        );
        assert_eq!(
            parse_tab_bar_rows(mlua::Value::Number(3.0)).unwrap(),
            Some(3)
        );
        assert!(parse_tab_bar_rows(mlua::Value::Integer(0)).is_err());
        assert!(parse_tab_bar_rows(mlua::Value::Integer(-2)).is_err());
        assert!(parse_tab_bar_rows(mlua::Value::Number(1.5)).is_err());
        assert!(parse_tab_bar_rows(mlua::Value::Number(f64::NAN)).is_err());
        assert!(parse_tab_bar_rows(mlua::Value::String(lua.create_string("2").unwrap())).is_err());
    }
}
