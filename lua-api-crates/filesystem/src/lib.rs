use anyhow::anyhow;
use config::lua::get_or_create_module;
use config::lua::mlua::{self, Lua};

pub fn register(lua: &Lua) -> anyhow::Result<()> {
    let wezterm_mod = get_or_create_module(lua, "wezterm")?;
    wezterm_mod.set("read_dir", lua.create_function(read_dir)?)?;
    wezterm_mod.set("glob", lua.create_async_function(glob)?)?;
    Ok(())
}

fn read_dir(_: &Lua, path: String) -> mlua::Result<Vec<String>> {
    let mut entries = vec![];
    for entry in std::fs::read_dir(path).map_err(mlua::Error::external)? {
        let entry = entry.map_err(mlua::Error::external)?;
        if let Some(utf8) = entry.path().to_str() {
            entries.push(utf8.to_string());
        } else {
            return Err(mlua::Error::external(anyhow!(
                "path entry {} is not representable as utf8",
                entry.path().display()
            )));
        }
    }
    Ok(entries)
}

async fn glob<'lua>(
    _: &'lua Lua,
    (pattern, path): (String, Option<String>),
) -> mlua::Result<Vec<String>> {
    let entries = smol::unblock(move || {
        let mut entries = vec![];
        let glob = filenamegen::Glob::new(&pattern)?;
        for path in glob.walk(path.as_deref().unwrap_or(".")) {
            if let Some(utf8) = path.to_str() {
                entries.push(utf8.to_string());
            } else {
                return Err(anyhow!(
                    "path entry {} is not representable as utf8",
                    path.display()
                ));
            }
        }
        Ok(entries)
    })
    .await
    .map_err(mlua::Error::external)?;
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "wezterm-fs-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn read_dir_lists_entries_and_empty_dirs_synchronously() {
        let dir = temp_dir("lists");
        let a = dir.join("a.json");
        let b = dir.join("b.json");
        std::fs::write(&a, "{}").unwrap();
        std::fs::write(&b, "{}").unwrap();
        let empty = temp_dir("empty");

        let lua = Lua::new();
        register(&lua).unwrap();
        let read_dir_fn: mlua::Function = lua
            .load("return require('wezterm').read_dir")
            .eval()
            .unwrap();

        let mut got: Vec<String> = read_dir_fn.call(dir.to_str().unwrap().to_string()).unwrap();
        got.sort();
        let mut expected = vec![
            a.to_str().unwrap().to_string(),
            b.to_str().unwrap().to_string(),
        ];
        expected.sort();
        assert_eq!(got, expected);

        let empty_got: Vec<String> = read_dir_fn
            .call(empty.to_str().unwrap().to_string())
            .unwrap();
        assert!(empty_got.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&empty);
    }

    #[test]
    fn read_dir_missing_path_returns_error() {
        let missing =
            std::env::temp_dir().join(format!("wezterm-fs-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&missing);

        let lua = Lua::new();
        register(&lua).unwrap();
        let read_dir_fn: mlua::Function = lua
            .load("return require('wezterm').read_dir")
            .eval()
            .unwrap();
        let err = read_dir_fn
            .call::<_, Vec<String>>(missing.to_str().unwrap().to_string())
            .unwrap_err();
        let msg = err.to_string().to_lowercase();
        assert!(
            msg.contains("no such file") || msg.contains("not found"),
            "unexpected error: {msg}"
        );
    }
}
