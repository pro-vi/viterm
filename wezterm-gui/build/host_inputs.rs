//! The resident executable and the renderer ship together but need not be
//! from the same checkout. Start with the resolved target graph, take all
//! local sources (including generated-code inputs and native libraries), and
//! separate only code reachable exclusively in the windowless process.
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const RENDERER_ONLY: &[&str] = &[
    "wezterm-gui/src/gui_engine/renderer.rs",
    "wezterm-gui/src/gui_engine/packing.rs",
];

fn output(cmd: &mut Command) -> Result<String> {
    let result = cmd.output()?;
    ensure!(
        result.status.success(),
        "cannot enumerate window host build inputs"
    );
    Ok(String::from_utf8(result.stdout)?)
}

fn add_tree(path: &Path, files: &mut BTreeSet<PathBuf>) -> Result<()> {
    ensure!(
        !path.is_symlink(),
        "unclassified source link: {}",
        path.display()
    );
    if path.is_file() {
        files.insert(path.to_owned());
        return Ok(());
    }
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_name() != ".git" {
            add_tree(&entry.path(), files)?;
        }
    }
    Ok(())
}

fn inventory(root: &Path, files: &mut BTreeSet<PathBuf>) -> Result<BTreeSet<String>> {
    let features: BTreeSet<_> = env::vars_os()
        .filter_map(|(k, _)| {
            k.to_str()?
                .strip_prefix("CARGO_FEATURE_")
                .map(|s| s.to_ascii_lowercase().replace('_', "-"))
        })
        .collect();
    let mut tree = Command::new(env::var_os("CARGO").context("cargo")?);
    tree.args([
        "tree",
        "--offline",
        "--locked",
        "-p",
        "wezterm-gui",
        "--prefix",
        "none",
        "--edges",
        "normal,build",
        "--format",
        "{p}#{f}",
        "--target",
        &env::var("TARGET")?,
        "--no-default-features",
    ]);
    if !features.is_empty() {
        tree.arg("--features")
            .arg(features.into_iter().collect::<Vec<_>>().join(","));
    }
    let mut graph = BTreeSet::new();
    let mut crates = BTreeSet::new();
    let prefix = root.to_str().context("non-UTF8 source directory")?;
    for line in output(&mut tree)?.lines() {
        let line = line.trim_end_matches(" (*)");
        if let Some((_, path)) = line.split_once(" (/") {
            let (path, _) = path.split_once(")#").context("unknown local package")?;
            let dir = Path::new("/").join(path);
            ensure!(
                dir.starts_with(root),
                "local dependency outside the checkout"
            );
            crates.insert(dir);
        }
        graph.insert(line.replace(prefix, "$WORKSPACE"));
    }
    ensure!(
        crates.contains(&root.join("wezterm-gui")),
        "incomplete host dependency graph"
    );
    let mut inputs = vec![
        "Cargo.toml",
        "Cargo.lock",
        "assets/fonts",
        "assets/icon/terminal.png",
        "assets/macos/WezTerm.app/Contents/Info.plist",
    ]
    .into_iter()
    .map(|s| root.join(s))
    .collect::<Vec<_>>();
    for dir in crates {
        if dir.starts_with(root.join("deps")) {
            // Hashing an empty submodule before its native build script
            // populates it would give two contracts for the same sources.
            match dir.file_name().and_then(|s| s.to_str()) {
                Some("freetype") => ensure!(
                    [
                        "libpng/png.c",
                        "zlib/zlib.h",
                        "freetype2/include/ft2build.h"
                    ]
                    .iter()
                    .all(|s| dir.join(s).is_file()),
                    "initialize the FreeType submodules before building the GUI"
                ),
                Some("harfbuzz") => ensure!(
                    dir.join("harfbuzz/src/harfbuzz.cc").is_file(),
                    "initialize the HarfBuzz submodule before building the GUI"
                ),
                _ => {}
            }
            inputs.push(dir);
            continue;
        }
        inputs.push(dir.join("Cargo.toml"));
        inputs.push(dir.join("src"));
        for name in ["build.rs", "build", "data"] {
            let path = dir.join(name);
            if path.exists() {
                inputs.push(path);
            }
        }
    }
    let config = root.join(".cargo/config.toml");
    if config.is_file() {
        inputs.push(config);
    }
    for path in inputs {
        println!("cargo:rerun-if-changed={}", path.display());
        add_tree(&path, files)?;
    }
    Ok(graph)
}

fn part(h: &mut Sha256, data: &[u8]) {
    h.update((data.len() as u64).to_be_bytes());
    h.update(data);
}

pub fn emit() -> Result<()> {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").context("manifest dir")?)
        .parent()
        .context("workspace")?
        .to_owned();
    let mut files = BTreeSet::new();
    let graph = inventory(&root, &mut files)?;
    let mut host = Sha256::new();
    for item in &graph {
        part(&mut host, item.as_bytes());
    }
    let rustc = output(Command::new(env::var_os("RUSTC").context("compiler")?).arg("-vV"))?;
    let cc = cc::Build::new().get_compiler();
    let compiler = output(cc.to_command().arg("--version"))?;
    part(&mut host, rustc.as_bytes());
    part(&mut host, compiler.as_bytes());
    for key in [
        "TARGET",
        "HOST",
        "PROFILE",
        "OPT_LEVEL",
        "DEBUG",
        "CARGO_CFG_TARGET_FEATURE",
        "CARGO_ENCODED_RUSTFLAGS",
        "MACOSX_DEPLOYMENT_TARGET",
        "CFLAGS",
        "SDKROOT",
    ] {
        part(&mut host, key.as_bytes());
        let value = env::var_os(key).unwrap_or_default();
        part(&mut host, value.as_encoded_bytes());
    }
    let mut renderer = Sha256::new();
    let mut manifest = String::new();
    for path in files {
        let name = path
            .strip_prefix(&root)?
            .to_str()
            .context("non-UTF8 input")?;
        let digest = Sha256::digest(fs::read(&path)?);
        let (role, hash) = if RENDERER_ONLY.contains(&name) {
            ("renderer", &mut renderer)
        } else {
            ("host", &mut host)
        };
        part(hash, name.as_bytes());
        part(hash, &digest);
        manifest.push_str(&format!("{role} {digest:x} {name}\n"));
    }
    let shared = host.finalize();
    part(&mut renderer, &shared);
    let out = PathBuf::from(env::var_os("OUT_DIR").context("build output")?);
    fs::write(out.join("window-host.inputs"), manifest)?;
    fs::write(
        out.join("window-host.packages"),
        graph.into_iter().collect::<Vec<_>>().join("\n"),
    )?;
    println!("cargo:rustc-env=WINDOW_HOST_FINGERPRINT={shared:x}");
    println!(
        "cargo:rustc-env=GUI_ENGINE_FINGERPRINT={:x}",
        renderer.finalize()
    );
    Ok(())
}
