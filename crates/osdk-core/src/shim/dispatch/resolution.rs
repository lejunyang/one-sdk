//! Read-only projection of the shim's selected execution, for hosts that
//! need to use the same installed program without exposing the manager state.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::backend::Ctx;

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':', '\0'])
        && !name.chars().any(|c| c.is_control() || c.is_whitespace())
}

pub use crate::shim::global_install_roots as global_roots;

fn add_roots(ctx: &Ctx, bins: &[PathBuf], roots: &mut Vec<PathBuf>) {
    for bin in bins {
        if let Some(root) = bin
            .ancestors()
            .find(|p| p.starts_with(&ctx.dirs.installs) && p.join(".osdk-complete").is_file())
        {
            roots.push(root.to_path_buf());
        } else if bin.starts_with(ctx.dirs.rustup_home().join("toolchains")) {
            if let Some(root) = bin.parent() {
                roots.push(root.to_path_buf());
            }
        } else {
            roots.extend(global_roots(ctx, bin));
        }
    }
    roots.retain(|p| p.is_dir());
}

#[allow(clippy::too_many_arguments)]
pub fn emit(
    json: bool,
    ctx: &Ctx,
    name: &str,
    backend: &str,
    selection: &str,
    version: Option<&str>,
    executable: &Path,
    prefix: Vec<OsString>,
    mut bins: Vec<PathBuf>,
    mut roots: Vec<PathBuf>,
    overrides: Option<(usize, Vec<PathBuf>)>,
    env: &BTreeMap<String, String>,
    requires_verification: bool,
) -> i32 {
    if !json {
        println!("{}", executable.display());
        return 0;
    }
    if let Some(bin) = executable.parent() {
        if !bins.iter().any(|p| p == bin) {
            bins.push(bin.to_path_buf());
        }
    }
    add_roots(ctx, &bins, &mut roots);
    let mut seen = BTreeSet::new();
    roots.retain(|p| p.is_absolute() && seen.insert(p.clone()));
    // Never export the inherited environment or manager registry credentials.
    // These runtime settings describe installation selection only. The caller
    // still decides which paths to expose and supplies its own credentials.
    let runtime_env: BTreeMap<_, _> = env
        .iter()
        .filter(|(key, _)| {
            matches!(
                key.as_str(),
                "GOROOT"
                    | "JAVA_HOME"
                    | "ANDROID_HOME"
                    | "ANDROID_SDK_ROOT"
                    | "RUSTUP_HOME"
                    | "RUSTUP_TOOLCHAIN"
                    | "VIRTUAL_ENV"
                    | "PYTHONHOME"
                    | "DOTNET_ROOT"
                    | "ZIG_LIB_DIR"
            )
        })
        .collect();
    let Some(prefix) = prefix
        .iter()
        .map(|arg| arg.to_str())
        .collect::<Option<Vec<_>>>()
    else {
        eprintln!("osdk which: resolution has a non-Unicode argument");
        return 1;
    };
    let real = match dunce::canonicalize(executable) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("osdk which: cannot resolve executable: {error}");
            return 1;
        }
    };
    let (insert_at, launchers) = overrides.unwrap_or_default();
    let Some(bin_dirs) = bins.iter().map(|p| p.to_str()).collect::<Option<Vec<_>>>() else {
        eprintln!("osdk which: non-Unicode runtime path");
        return 1;
    };
    let Some(install_roots) = roots.iter().map(|p| p.to_str()).collect::<Option<Vec<_>>>() else {
        eprintln!("osdk which: non-Unicode installation path");
        return 1;
    };
    let Some(executable) = executable.to_str() else {
        eprintln!("osdk which: non-Unicode executable");
        return 1;
    };
    let Some(real) = real.to_str() else {
        eprintln!("osdk which: non-Unicode executable");
        return 1;
    };
    let Some(overrides) = launchers
        .iter()
        .map(|p| {
            Some(serde_json::json!({
                "name": p.file_name()?.to_str()?, "executable": p.to_str()?
            }))
        })
        .collect::<Option<Vec<_>>>()
    else {
        eprintln!("osdk which: non-Unicode launcher");
        return 1;
    };
    let result = serde_json::json!({
        "schema_version": 1,
        "command": name,
        "backend": backend,
        "selection": selection,
        "version": version,
        "executable": executable,
        "real_executable": real,
        "argv_prefix": prefix,
        "bin_dirs": bin_dirs,
        "install_roots": install_roots,
        "launcher_overrides": overrides,
        "override_insert_at": insert_at,
        "runtime_env": runtime_env,
        "requires_verification": requires_verification,
    });
    println!("{result}");
    0
}
