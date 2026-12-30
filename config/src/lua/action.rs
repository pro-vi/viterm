//! Bind each event to the registry that created it before normalizing
//! shortcuts or handing the action to a selector. Only a lease crosses threads.
use crate::keyassignment::{EventName, KeyAssignment};
use crate::{Config, ConfigHandle};
use anyhow::{ensure, Context};
use luahelper::enumctor::value_tags as returned_actions;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use wezterm_dynamic::ToDynamic;

thread_local! {
    static OWNERS: RefCell<HashMap<usize, Registry>> = RefCell::new(HashMap::new());
}

// Lua userdata must be Send, but the interpreter and its weak references
// must stay on the GUI thread. Both use the same thread-local directory.
enum Registry {
    Pinned(Rc<mlua::Lua>),
    Saved(Weak<mlua::Lua>),
}

struct Lease {
    id: usize,
    thread: std::thread::ThreadId,
    registry: usize,
}

fn release(id: usize) {
    // Dropping a Lua state can run userdata destructors. Release the
    // registry borrow before that happens.
    let _ = OWNERS.try_with(|entries| entries.borrow_mut().remove(&id));
}

impl Drop for Lease {
    fn drop(&mut self) {
        let id = self.id;
        if self.thread == std::thread::current().id() {
            release(id);
        } else {
            promise::spawn::spawn_into_main_thread(async move { release(id) }).detach();
        }
    }
}

impl Lease {
    fn new(entry: Registry) -> Arc<Self> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let registry = match &entry {
            Registry::Pinned(lua) => Rc::as_ptr(lua),
            Registry::Saved(lua) => lua.as_ptr(),
        } as usize;
        OWNERS.with(|entries| entries.borrow_mut().insert(id, entry));
        Arc::new(Self {
            id,
            thread: std::thread::current().id(),
            registry,
        })
    }

    fn lua(&self) -> Option<Rc<mlua::Lua>> {
        OWNERS.with(|entries| match entries.borrow().get(&self.id)? {
            Registry::Pinned(lua) => Some(Rc::clone(lua)),
            Registry::Saved(lua) => lua.upgrade(),
        })
    }
}

#[derive(Default, Clone)]
pub struct ActionOwner(Option<Arc<Lease>>);

impl ActionOwner {
    pub fn pin(lua: Rc<mlua::Lua>) -> Self {
        Self(Some(Lease::new(Registry::Pinned(lua))))
    }

    pub fn for_config(config: &ConfigHandle) -> Self {
        crate::lua_for_config(config)
            .map(Self::pin)
            .unwrap_or_default()
    }

    pub fn for_caller(lua: &mlua::Lua) -> mlua::Result<Self> {
        // The debug console can issue native commands from its own Lua
        // state. Keep that caller unbound so it cannot resolve an event
        // in the input map's registry.
        Ok(crate::lua_for_caller(lua)?
            .map(Self::pin)
            .unwrap_or_default())
    }

    pub fn lua(&self) -> Option<Rc<mlua::Lua>> {
        self.0.as_ref()?.lua()
    }

    pub fn emit<A>(&self, event: impl Into<EventName>, args: A) -> anyhow::Result<()>
    where
        A: for<'lua> mlua::IntoLuaMulti<'lua> + 'static,
    {
        let EventName { name, owner } = event.into();
        let lua = owner
            .as_ref()
            .unwrap_or(self)
            .lua()
            .context("the opening Lua state is unavailable")?;
        promise::spawn::spawn(async move {
            let call = async {
                let params = lua.pack_multi(args)?;
                super::emit_action(&lua, &name, params).await
            };
            if call.await.is_err() {
                log::error!("The action callback could not be delivered to its original handler");
            }
        })
        .detach();
        Ok(())
    }
}

// A supplied binding and a binding created while re-evaluating the
// configuration can use identical event names in different Lua states.
#[derive(Clone, Default, PartialEq)]
pub struct BindingOwners {
    keys: Vec<KeyAssignment>,
    tables: HashMap<String, Vec<KeyAssignment>>,
    mouse: Vec<KeyAssignment>,
}

impl PartialEq for ActionOwner {
    fn eq(&self, other: &Self) -> bool {
        // Both leases keep the registry alive, even when a launcher
        // compares commands away from the owning thread.
        self.0.as_ref().map(|v| v.registry) == other.0.as_ref().map(|v| v.registry)
    }
}

// Tag only the returned event table. An enclosing action can be edited.
// Settings can replace a binding while its interpreter is still live.
// Keep the interpreter identity without keeping it alive from its own table.
struct ReturnedAction(String, Option<Arc<Lease>>);
impl mlua::UserData for ReturnedAction {}

// Walk the parsed action and its Lua representation together. A table
// retained by a script can contain a mix of new and returned callbacks.
fn events<'lua>(
    action: &mut KeyAssignment,
    value: mlua::Value<'lua>,
    visit: &mut impl FnMut(mlua::Table<'lua>, &mut EventName) -> mlua::Result<()>,
) -> mlua::Result<()> {
    use KeyAssignment::*;
    let mlua::Value::Table(table) = value else {
        return Ok(());
    };
    let child = |kind, field| {
        table
            .raw_get::<_, mlua::Table>(kind)?
            .raw_get::<_, mlua::Value>(field)
    };
    match action {
        EmitEvent(name) => visit(table, name)?,
        Multiple(items) => {
            let values: mlua::Table = table.raw_get("Multiple")?;
            for (i, item) in items.iter_mut().enumerate() {
                events(item, values.raw_get(i + 1)?, visit)?;
            }
        }
        InputSelector(args) => events(&mut args.action, child("InputSelector", "action")?, visit)?,
        PromptInputLine(args) => {
            events(&mut args.action, child("PromptInputLine", "action")?, visit)?
        }
        QuickSelectArgs(args) => {
            if let Some(action) = &mut args.action {
                events(action, child("QuickSelectArgs", "action")?, visit)?;
            }
        }
        Confirmation(args) => {
            events(&mut args.action, child("Confirmation", "action")?, visit)?;
            if let Some(cancel) = &mut args.cancel {
                events(cancel, child("Confirmation", "cancel")?, visit)?;
            }
        }
        _ => {}
    }
    Ok(())
}

// The same nested actions as `events`, without a Lua value beside them.
fn parsed_events(action: &mut KeyAssignment, visit: &mut impl FnMut(&mut EventName)) {
    use KeyAssignment::*;
    match action {
        EmitEvent(name) => visit(name),
        Multiple(items) => {
            for item in items {
                parsed_events(item, visit);
            }
        }
        InputSelector(args) => parsed_events(&mut args.action, visit),
        PromptInputLine(args) => parsed_events(&mut args.action, visit),
        QuickSelectArgs(args) => {
            if let Some(action) = &mut args.action {
                parsed_events(action, visit);
            }
        }
        Confirmation(args) => {
            parsed_events(&mut args.action, visit);
            if let Some(cancel) = &mut args.cancel {
                parsed_events(cancel, visit);
            }
        }
        _ => {}
    }
}

fn owner_for(
    returned: &mlua::Table,
    table: mlua::Table,
    name: &str,
    caller: &ActionOwner,
) -> mlua::Result<ActionOwner> {
    let Some(tag) = returned.raw_get::<_, Option<mlua::AnyUserData>>(table)? else {
        return Ok(caller.clone());
    };
    let tag = tag.borrow::<ReturnedAction>()?;
    if tag.0 != name {
        return Ok(caller.clone());
    }
    match &tag.1 {
        Some(saved) => saved
            .lua()
            .map(ActionOwner::pin)
            .ok_or_else(|| mlua::Error::external("the original binding no longer exists")),
        None => Ok(ActionOwner::default()),
    }
}

impl BindingOwners {
    fn visit<'lua>(
        &mut self,
        value: &mlua::Value<'lua>,
        mut visit: impl FnMut(mlua::Table<'lua>, &mut EventName) -> mlua::Result<()>,
    ) -> mlua::Result<()> {
        let mlua::Value::Table(fields) = value else {
            return Ok(());
        };
        let mut list =
            |field: mlua::Value<'lua>, actions: &mut Vec<KeyAssignment>| -> mlua::Result<()> {
                if let mlua::Value::Table(bindings) = field {
                    for (index, binding) in bindings.sequence_values::<mlua::Table>().enumerate() {
                        let action = binding?.raw_get::<_, mlua::Value>("action")?;
                        if actions.len() == index {
                            actions.push(luahelper::from_lua(action.clone())?);
                        }
                        events(&mut actions[index], action, &mut visit)?;
                    }
                }
                Ok(())
            };
        list(fields.raw_get("keys")?, &mut self.keys)?;
        list(fields.raw_get("mouse_bindings")?, &mut self.mouse)?;
        if let mlua::Value::Table(tables) = fields.raw_get("key_tables")? {
            for pair in tables.pairs::<String, mlua::Value>() {
                let (name, table) = pair?;
                list(table, self.tables.entry(name).or_default())?;
            }
        }
        Ok(())
    }

    pub fn capture<'lua>(lua: &'lua mlua::Lua, value: &mlua::Value<'lua>) -> mlua::Result<Self> {
        Self::from_caller(lua, value, ActionOwner::for_caller(lua)?)
    }

    fn from_caller<'lua>(
        lua: &'lua mlua::Lua,
        value: &mlua::Value<'lua>,
        caller: ActionOwner,
    ) -> mlua::Result<Self> {
        let mut owners = Self::default();
        let returned = returned_actions(lua)?;
        owners.visit(value, |table, event| {
            event.owner = Some(owner_for(&returned, table, &event.name, &caller)?);
            Ok(())
        })?;
        Ok(owners)
    }

    pub fn assignment<'lua>(
        lua: &'lua mlua::Lua,
        value: mlua::Value<'lua>,
        caller: &ActionOwner,
    ) -> mlua::Result<KeyAssignment> {
        let mut action: KeyAssignment = luahelper::from_lua(value.clone())?;
        let returned = returned_actions(lua)?;
        events(&mut action, value, &mut |table, event| {
            event.owner = Some(owner_for(&returned, table, &event.name, caller)?);
            Ok(())
        })?;
        Ok(action)
    }

    pub fn remember<'lua>(
        self,
        lua: &'lua mlua::Lua,
        value: &mlua::Value<'lua>,
    ) -> mlua::Result<()> {
        self.tag(lua, value, &ActionOwner::default())
    }

    fn tag<'lua>(
        mut self,
        lua: &'lua mlua::Lua,
        value: &mlua::Value<'lua>,
        fallback: &ActionOwner,
    ) -> mlua::Result<()> {
        let returned = returned_actions(lua)?;
        self.visit(value, |table, event| {
            let owner = event.owner.as_ref().unwrap_or(fallback);
            let saved = owner
                .lua()
                .map(|state| Lease::new(Registry::Saved(Rc::downgrade(&state))));
            returned.raw_set(table, ReturnedAction(event.name.clone(), saved))
        })
    }

    pub fn effective<'lua>(
        lua: &'lua mlua::Lua,
        config: &Config,
        fallback: &ActionOwner,
    ) -> mlua::Result<mlua::Value<'lua>> {
        let value = luahelper::dynamic_to_lua_value(lua, config.to_dynamic())?;
        let bindings = Self {
            keys: config.keys.iter().map(|k| k.action.clone()).collect(),
            tables: config
                .key_tables
                .iter()
                .map(|(name, list)| {
                    (
                        name.clone(),
                        list.iter().map(|k| k.action.clone()).collect(),
                    )
                })
                .collect(),
            mouse: config
                .mouse_bindings
                .iter()
                .map(|b| b.action.clone())
                .collect(),
        };
        bindings.tag(lua, &value, fallback)?;
        Ok(value)
    }

    // Apply identities to the parsed bindings once. The real input map
    // then decides which shortcuts survive normalization and conflicts.
    pub(crate) fn apply(&self, config: &mut ConfigHandle) -> anyhow::Result<()> {
        fn bind<'a>(
            actions: &[KeyAssignment],
            mut effective: impl ExactSizeIterator<Item = &'a mut KeyAssignment>,
        ) -> anyhow::Result<()> {
            if !actions.is_empty() {
                ensure!(
                    actions.len() == effective.len(),
                    "overridden binding count changed"
                );
                for (source, dest) in actions.iter().zip(&mut effective) {
                    ensure!(
                        source.to_dynamic() == dest.to_dynamic(),
                        "overridden action changed"
                    );
                    *dest = source.clone();
                }
            }
            Ok(())
        }
        let cfg = Arc::make_mut(&mut config.config);
        bind(&self.keys, cfg.keys.iter_mut().map(|k| &mut k.action))?;
        bind(
            &self.mouse,
            cfg.mouse_bindings.iter_mut().map(|m| &mut m.action),
        )?;
        for (name, actions) in &self.tables {
            let list = cfg
                .key_tables
                .get_mut(name)
                .context("missing overridden key table")?;
            bind(actions, list.iter_mut().map(|k| &mut k.action))?;
        }
        Ok(())
    }

    // Applying overrides evaluates the configuration file again, in an
    // interpreter where no event such as `update-status` ever runs. Leave a
    // binding that `base` also has without an owner: the caller runs it in
    // the interpreter of `base`, with the state those events keep there.
    // Only a binding that differs can hold a callback `base` does not know,
    // so that one is bound to `owner`, the interpreter that created it.
    pub(crate) fn bind_changed(config: &mut ConfigHandle, base: &Config, owner: &ActionOwner) {
        fn bind<T: ToDynamic>(
            base: &[T],
            list: &mut [T],
            action: impl Fn(&mut T) -> &mut KeyAssignment,
            owner: &ActionOwner,
        ) {
            let known: HashSet<_> = base.iter().map(ToDynamic::to_dynamic).collect();
            for binding in list {
                if !known.contains(&binding.to_dynamic()) {
                    parsed_events(action(binding), &mut |event| {
                        event.owner.get_or_insert_with(|| owner.clone());
                    });
                }
            }
        }
        let cfg = Arc::make_mut(&mut config.config);
        bind(&base.keys, &mut cfg.keys, |k| &mut k.action, owner);
        bind(
            &base.mouse_bindings,
            &mut cfg.mouse_bindings,
            |m| &mut m.action,
            owner,
        );
        for (name, list) in &mut cfg.key_tables {
            let base = base.key_tables.get(name).map_or(&[][..], |list| list);
            bind(base, list, |k| &mut k.action, owner);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner(action: &KeyAssignment) -> &ActionOwner {
        let KeyAssignment::EmitEvent(event) = action else {
            panic!()
        };
        event.owner.as_ref().unwrap()
    }

    #[test]
    fn read_back_overrides_keep_individual_callbacks_in_their_original_registries() {
        let old = ActionOwner::pin(Rc::new(mlua::Lua::new()));
        let current = ActionOwner::pin(Rc::new(mlua::Lua::new()));
        let lua = current.lua().unwrap();
        let bindings = lua
            .load(
                r#"
            return {
              keys={{action={EmitEvent="same"}}},
              key_tables={extra={{action={EmitEvent="same"}}}},
              mouse_bindings={{action={EmitEvent="same"}}},
            }
        "#,
            )
            .eval::<mlua::Value>()
            .unwrap();
        let original = BindingOwners::from_caller(&lua, &bindings, old.clone()).unwrap();
        original.clone().remember(&lua, &bindings).unwrap();
        let mlua::Value::Table(ref fields) = bindings else {
            panic!()
        };
        let keys: mlua::Table = fields.raw_get("keys").unwrap();
        keys.raw_push(
            lua.load(r#"return {action={EmitEvent="same"}}"#)
                .eval::<mlua::Table>()
                .unwrap(),
        )
        .unwrap();
        let changed = BindingOwners::from_caller(&lua, &bindings, current.clone()).unwrap();
        assert!(owner(&changed.keys[0]) == &old);
        assert!(owner(&changed.keys[1]) == &current);
        assert!(owner(&changed.tables["extra"][0]) == &old);
        assert!(owner(&changed.mouse[0]) == &old);
        assert!(old != current);
        assert!(old == ActionOwner::pin(old.lua().unwrap()));
        drop(changed);
        drop(original);
        drop(old);
        assert!(BindingOwners::from_caller(&lua, &bindings, current).is_err());
    }

    #[test]
    fn nested_callbacks_are_independent_in_a_returned_binding() -> mlua::Result<()> {
        let old = ActionOwner::pin(Rc::new(mlua::Lua::new()));
        let current = ActionOwner::pin(Rc::new(mlua::Lua::new()));
        let lua = current.lua().unwrap();
        let value = lua
            .load(
                r#"
            return {keys={{key="a",action={Multiple={
                {EmitEvent="same"},
                {Confirmation={action={EmitEvent="same"},cancel={EmitEvent="same"}}}
            }}}}}
        "#,
            )
            .eval::<mlua::Value>()?;
        let original = BindingOwners::from_caller(&lua, &value, old.clone())?;
        original.clone().remember(&lua, &value)?;
        let outer: mlua::Table = lua
            .load(
                r#"
            local a = (...).keys[1].action
            a.Multiple[2].Confirmation.cancel = {EmitEvent="same"}
            return a
        "#,
            )
            .call(value)?;
        let result = BindingOwners::assignment(&lua, mlua::Value::Table(outer), &current)?;
        let KeyAssignment::Multiple(items) = result else {
            panic!()
        };
        let KeyAssignment::Confirmation(confirm) = &items[1] else {
            panic!()
        };
        let cancel = confirm.cancel.as_deref().unwrap();
        assert!(owner(&items[0]) == &old);
        assert!(owner(&confirm.action) == &old);
        assert!(owner(cancel) == &current);
        assert_ne!(&items[0], cancel);
        assert_eq!(items[0].to_dynamic(), cancel.to_dynamic());
        let action = items[0].clone();
        let cancel = cancel.clone();
        assert!(std::thread::spawn(move || action != cancel).join().unwrap());
        Ok(())
    }

    #[test]
    fn constructors_copy_the_binding_identity_with_each_action() -> mlua::Result<()> {
        let original = ActionOwner::pin(Rc::new(mlua::Lua::new()));
        let caller = ActionOwner::pin(Rc::new(mlua::Lua::new()));
        let lua = caller.lua().unwrap();
        lua.globals()
            .set("act", luahelper::enumctor::Enum::<KeyAssignment>::new())?;
        let source = lua
            .load(r#"return {keys={{action={EmitEvent="same"}}}}"#)
            .eval::<mlua::Value>()?;
        BindingOwners::from_caller(&lua, &source, original.clone())?.remember(&lua, &source)?;
        let value: mlua::Value = lua
            .load(
                r#"
            local saved=(...).keys[1].action
            local raw=act{Multiple={saved}}
            local wrapped=act.Multiple{raw,saved,{EmitEvent="same"}}
            saved.EmitEvent="changed"
            return wrapped
        "#,
            )
            .call(source)?;
        let KeyAssignment::Multiple(items) = BindingOwners::assignment(&lua, value, &caller)?
        else {
            panic!()
        };
        let KeyAssignment::Multiple(inner) = &items[0] else {
            panic!()
        };
        assert!(owner(&inner[0]) == &original);
        assert!(owner(&items[1]) == &original);
        assert!(owner(&items[2]) == &caller);
        Ok(())
    }

    #[test]
    fn a_saved_action_outlives_a_binding_but_not_its_lua_state() -> mlua::Result<()> {
        let registry = Rc::new(mlua::Lua::new());
        let original = ActionOwner::pin(registry.clone());
        let receiver = mlua::Lua::new();
        let value = receiver
            .load(r#"return {keys={{action={EmitEvent="same"}}}}"#)
            .eval::<mlua::Value>()?;
        BindingOwners::from_caller(&receiver, &value, original)?.remember(&receiver, &value)?;
        let saved: mlua::Table = receiver.load("return (...).keys[1]").call(value)?;

        let action: KeyAssignment = saved.raw_get("action")?;
        assert!(Rc::ptr_eq(&owner(&action).lua().unwrap(), &registry));
        drop(action);
        drop(registry);
        assert!(saved.raw_get::<_, KeyAssignment>("action").is_err());
        Ok(())
    }

    #[test]
    fn a_typed_lua_action_keeps_a_returned_event_and_refuses_an_expired_one() -> mlua::Result<()> {
        let original = ActionOwner::pin(Rc::new(mlua::Lua::new()));
        let lua = mlua::Lua::new();
        let value = lua
            .load(r#"return {keys={{action={EmitEvent="same"}}}}"#)
            .eval::<mlua::Value>()?;
        BindingOwners::from_caller(&lua, &value, original.clone())?.remember(&lua, &value)?;
        let binding: mlua::Table = lua.load("return (...).keys[1]").call(value)?;
        let selected: KeyAssignment = binding.raw_get("action")?;
        assert!(owner(&selected) == &original);
        drop(selected);
        drop(original);
        assert!(binding.raw_get::<_, KeyAssignment>("action").is_err());
        Ok(())
    }

    #[test]
    fn the_input_map_and_effective_config_share_the_bound_event() -> anyhow::Result<()> {
        let older = ActionOwner::pin(Rc::new(mlua::Lua::new()));
        let now = ActionOwner::pin(Rc::new(mlua::Lua::new()));
        let lua = now.lua().unwrap();
        let table = lua
            .load(r#"return {keys={{key="x", action={EmitEvent="same"}}}}"#)
            .eval::<mlua::Value>()?;
        let bindings = BindingOwners::from_caller(&lua, &table, older.clone())?;
        let mut config = ConfigHandle::default_config();
        let parsed: Config = luahelper::from_lua_value_dynamic(table)?;
        Arc::make_mut(&mut config.config).keys = parsed.keys;
        bindings.apply(&mut config)?;
        let map = config.key_bindings();
        let active = &map.default.values().next().unwrap().action;
        assert!(owner(active) == &older);
        let effective = BindingOwners::effective(&lua, &config, &now)?;
        let action: mlua::Value = lua.load("return (...).keys[1].action").call(effective)?;
        let from_lua = BindingOwners::assignment(&lua, action, &now)?;
        assert_eq!(active, &from_lua);
        Ok(())
    }

    #[test]
    fn a_binding_the_overrides_left_alone_stays_out_of_their_lua_state() -> anyhow::Result<()> {
        fn parse(source: &str) -> anyhow::Result<ConfigHandle> {
            let lua = mlua::Lua::new();
            let table = lua.load(source).eval::<mlua::Value>()?;
            let parsed: Config = luahelper::from_lua_value_dynamic(table)?;
            let mut config = ConfigHandle::default_config();
            let cfg = Arc::make_mut(&mut config.config);
            cfg.keys = parsed.keys;
            cfg.key_tables = parsed.key_tables;
            cfg.mouse_bindings = parsed.mouse_bindings;
            Ok(config)
        }
        let wheel = r#"{event={Down={streak=1,button={WheelUp=1}}},action={EmitEvent="wheel"}}"#;
        let base = parse(&format!(
            r#"return {{
              keys={{{{key="a",action={{EmitEvent="same"}}}},{{key="b",action={{EmitEvent="old"}}}}}},
              key_tables={{extra={{{{key="c",action={{EmitEvent="same"}}}}}}}},
              mouse_bindings={{{wheel}}},
            }}"#
        ))?;
        // Another order, a changed event, one key on another trigger, one
        // nested action and one table that the base does not have.
        let mut config = parse(&format!(
            r#"return {{
              keys={{
                {{key="b",action={{EmitEvent="new"}}}},
                {{key="a",action={{EmitEvent="same"}}}},
                {{key="d",action={{EmitEvent="same"}}}},
                {{key="e",action={{Multiple={{
                  {{EmitEvent="same"}},
                  {{Confirmation={{action={{EmitEvent="yes"}},cancel={{EmitEvent="no"}}}}}}
                }}}}}},
                {{key="f",action={{EmitEvent="supplied"}}}},
              }},
              key_tables={{
                extra={{{{key="c",action={{EmitEvent="same"}}}}}},
                more={{{{key="c",action={{EmitEvent="same"}}}}}},
              }},
              mouse_bindings={{{wheel}}},
            }}"#
        ))?;
        let supplied = ActionOwner::pin(Rc::new(mlua::Lua::new()));
        let private = ActionOwner::pin(Rc::new(mlua::Lua::new()));
        let cfg = Arc::make_mut(&mut config.config);
        parsed_events(&mut cfg.keys[4].action, &mut |event| {
            event.owner = Some(supplied.clone())
        });

        BindingOwners::bind_changed(&mut config, &base, &private);

        let mut seen = vec![];
        let cfg = Arc::make_mut(&mut config.config);
        let more = cfg.key_tables.get_mut("more").unwrap();
        let mut more = more.clone();
        let extra = cfg.key_tables.get_mut("extra").unwrap();
        for action in cfg
            .keys
            .iter_mut()
            .map(|k| &mut k.action)
            .chain(extra.iter_mut().map(|k| &mut k.action))
            .chain(more.iter_mut().map(|k| &mut k.action))
            .chain(cfg.mouse_bindings.iter_mut().map(|m| &mut m.action))
        {
            parsed_events(action, &mut |event| {
                let owner = match &event.owner {
                    None => "base",
                    Some(o) if *o == private => "private",
                    Some(o) if *o == supplied => "supplied",
                    Some(_) => "other",
                };
                seen.push((event.name.clone(), owner));
            });
        }
        let seen: Vec<_> = seen.iter().map(|(n, o)| (n.as_str(), *o)).collect();
        assert_eq!(
            seen,
            [
                ("new", "private"),
                ("same", "base"),
                ("same", "private"),
                ("same", "private"),
                ("yes", "private"),
                ("no", "private"),
                ("supplied", "supplied"),
                ("same", "base"),
                ("same", "private"),
                ("wheel", "base"),
            ]
        );
        Ok(())
    }

    #[test]
    fn console_commands_do_not_borrow_an_unrelated_callback() {
        let owner = ActionOwner::for_caller(&mlua::Lua::new()).unwrap();
        assert!(owner.lua().is_none());
        assert!(owner.emit("user-defined-0".to_owned(), ()).is_err());
    }

    #[test]
    fn only_the_last_dialog_reference_releases_the_opening_lua_state() {
        let lua = Rc::new(mlua::Lua::new());
        let observer = Rc::downgrade(&lua);
        let first = ActionOwner::pin(lua);
        let queued = first.clone();
        let reloaded = ActionOwner::pin(Rc::new(mlua::Lua::new()));
        drop(first);
        assert!(Rc::ptr_eq(
            &queued.lua().unwrap(),
            &observer.upgrade().unwrap()
        ));
        assert!(!Rc::ptr_eq(
            &queued.lua().unwrap(),
            &reloaded.lua().unwrap()
        ));
        drop(queued);
        assert!(observer.upgrade().is_none());
        assert!(reloaded.lua().is_some());
        drop(reloaded);
        OWNERS.with(|entries| assert!(entries.borrow().is_empty()));
    }
}
