//! Keep a native manager's environment and global directory together. This
//! shares the script policy reader's CLI/env/npmrc precedence; it never probes
//! the manager or substitutes an osdk directory for an unknown native root.
use super::*;

impl GlobalInvocation {
    pub fn from_manager_args(
        owner: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
    ) -> Option<Self> {
        Some(classify_invocation(
            GlobalManagerKind::from_owner(owner)?,
            args,
            env,
        ))
    }
}

impl GlobalDiagnosticContext {
    pub fn native(
        owner: &str,
        executable: &Path,
        args: &[String],
        child_env: BTreeMap<String, String>,
        cwd: &Path,
    ) -> Result<Self, String> {
        let kind = GlobalManagerKind::from_owner(owner)
            .ok_or_else(|| format!("unsupported global manager {owner}"))?;
        let default = match kind {
            GlobalManagerKind::Npm => native_node_prefix(&child_env)
                .unwrap_or_else(|| executable.parent().unwrap_or(cwd).to_path_buf()),
            GlobalManagerKind::Pnpm => env_value(&child_env, "PNPM_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| cwd.to_path_buf()),
        };
        let (mut context, config) = Self::with_config(
            kind,
            executable,
            args,
            child_env,
            cwd,
            match kind {
                GlobalManagerKind::Npm => GlobalPackageLayout::NpmPrefix { prefix: default },
                GlobalManagerKind::Pnpm => GlobalPackageLayout::PnpmHome { home: default },
            },
        );
        let mut config = config.unwrap_or_else(|| config_layers(&context));
        if kind == GlobalManagerKind::Pnpm
            && manager_major(context.manager.version.as_deref()) == Some(11)
        {
            if let Some(path) = pnpm_global_yaml(&context.child_env) {
                match read_stable_regular_file(&path, MAX_CONFIG_BYTES) {
                    Ok(bytes) => {
                        let yaml: serde_yaml::Value =
                            serde_yaml::from_slice(&bytes).map_err(|_| {
                                format!("{}; pnpm config get global-dir", path.display())
                            })?;
                        if let Some(value) =
                            yaml.get("globalDir").and_then(serde_yaml::Value::as_str)
                        {
                            let value = expand_env(value, &context.child_env).ok_or_else(|| {
                                format!("{}; pnpm config get global-dir", path.display())
                            })?;
                            let index = config
                                .layers
                                .iter()
                                .take_while(|layer| {
                                    matches!(
                                        layer.source,
                                        GlobalPolicySource::Cli | GlobalPolicySource::Environment
                                    )
                                })
                                .count();
                            config.layers.insert(
                                index,
                                ConfigLayer {
                                    source: GlobalPolicySource::GlobalConfig(path),
                                    values: BTreeMap::from([("global-dir".into(), value)]),
                                },
                            );
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => {
                        return Err(format!("{}; pnpm config get global-dir", path.display()))
                    }
                }
            }
        }
        if !config.unreadable.is_empty() {
            return Err(format!(
                "{}; {} config get {}",
                config
                    .unreadable
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
                owner,
                if kind == GlobalManagerKind::Npm {
                    "prefix"
                } else {
                    "global-dir"
                }
            ));
        }
        let value = |key: &str| {
            config
                .layers
                .iter()
                .find_map(|layer| layer.values.get(key))
                .cloned()
        };
        context.layout = match kind {
            GlobalManagerKind::Npm => {
                let prefix = value("prefix")
                    .map(|v| resolve_config_path(&context, &v))
                    .or_else(|| native_node_prefix(&context.child_env))
                    .ok_or_else(|| format!("{}; npm config get prefix", executable.display()))?;
                GlobalPackageLayout::NpmPrefix { prefix }
            }
            GlobalManagerKind::Pnpm => {
                if let Some(directory) = value("global-dir") {
                    GlobalPackageLayout::PnpmGlobalDir {
                        directory: resolve_config_path(&context, &directory),
                    }
                } else {
                    let home = env_value(&context.child_env, "PNPM_HOME").ok_or_else(|| {
                        format!(
                            "{}; pnpm config get global-dir; PNPM_HOME",
                            executable.display()
                        )
                    })?;
                    GlobalPackageLayout::PnpmHome {
                        home: resolve_config_path(&context, &home),
                    }
                }
            }
        };
        Ok(context)
    }
}

fn pnpm_global_yaml(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    if let Some(dir) = env_value(env, "XDG_CONFIG_HOME") {
        return Some(PathBuf::from(dir).join("pnpm/config.yaml"));
    }
    let home = env_value(env, "HOME").or_else(|| env_value(env, "USERPROFILE"))?;
    if cfg!(target_os = "macos") {
        Some(PathBuf::from(home).join("Library/Preferences/pnpm/config.yaml"))
    } else if cfg!(windows) {
        Some(
            env_value(env, "LOCALAPPDATA")
                .map(|dir| PathBuf::from(dir).join("pnpm/config/config.yaml"))
                .unwrap_or_else(|| PathBuf::from(home).join(".config/pnpm/config.yaml")),
        )
    } else {
        Some(PathBuf::from(home).join(".config/pnpm/config.yaml"))
    }
}

fn native_node_prefix(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    let path = env_value(env, "PATH")?;
    let name = if cfg!(windows) { "node.exe" } else { "node" };
    let node = std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())?;
    let node = std::fs::canonicalize(node).ok()?;
    let bin = node.parent()?;
    Some(if cfg!(windows) {
        bin.to_path_buf()
    } else {
        bin.parent()?.to_path_buf()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_and_native_contexts_share_effective_global_mode() {
        for owner in ["npm", "pnpm"] {
            for (builtin, global, user, environment, flags, expected) in [
                ("", "", "", None, vec![], false),
                ("global=true\n", "", "", None, vec![], true),
                ("global=true\n", "global=false\n", "", None, vec![], false),
                ("", "global=true\n", "", None, vec![], true),
                ("", "global=false\n", "global=true\n", None, vec![], true),
                ("", "", "global=true\n", Some("false"), vec![], false),
                ("", "", "global=false\n", Some("false"), vec!["-g"], true),
                (
                    "",
                    "",
                    "global=true\n",
                    Some("true"),
                    vec!["--no-global"],
                    false,
                ),
                (
                    "",
                    "",
                    "global=true\n",
                    Some("true"),
                    vec!["--location=project"],
                    false,
                ),
            ] {
                let temp = tempfile::tempdir().unwrap();
                let root = temp.path();
                let tool = root.join("tools").join(owner);
                std::fs::create_dir_all(tool.join("bin")).unwrap();
                let executable = tool.join("bin").join(owner);
                std::fs::write(&executable, "").unwrap();
                std::fs::write(
                    tool.join("package.json"),
                    format!(r#"{{"name":"{owner}","version":"10.0.0"}}"#),
                )
                .unwrap();
                std::fs::write(tool.join("npmrc"), builtin).unwrap();
                std::fs::write(root.join(".npmrc"), user).unwrap();
                let global_config = root.join("global.npmrc");
                std::fs::write(&global_config, global).unwrap();
                let native_root = root.join("native");
                let mut env = BTreeMap::from([
                    ("HOME".into(), root.display().to_string()),
                    (
                        "npm_config_globalconfig".into(),
                        global_config.display().to_string(),
                    ),
                    (
                        "npm_config_prefix".into(),
                        native_root.display().to_string(),
                    ),
                    (
                        "npm_config_global_dir".into(),
                        native_root.display().to_string(),
                    ),
                ]);
                if let Some(value) = environment {
                    env.insert("npm_config_global".into(), value.into());
                }
                let args = std::iter::once("install")
                    .chain(flags)
                    .map(str::to_string)
                    .collect::<Vec<_>>();
                let managed_root = root.join("managed");
                let managed = GlobalDiagnosticContext::from_owner(
                    owner,
                    &executable,
                    &args,
                    env.clone(),
                    root,
                    match owner {
                        "npm" => GlobalPackageLayout::NpmPrefix {
                            prefix: managed_root.clone(),
                        },
                        _ => GlobalPackageLayout::PnpmHome {
                            home: managed_root.clone(),
                        },
                    },
                )
                .unwrap();
                let native =
                    GlobalDiagnosticContext::native(owner, &executable, &args, env, root).unwrap();
                assert_eq!(
                    managed.invocation.global, expected,
                    "{owner}: {args:?}, {user:?}"
                );
                assert_eq!(
                    native.invocation.global, expected,
                    "{owner}: {args:?}, {user:?}"
                );
                assert_eq!(managed.layout.root(), managed_root);
                assert_eq!(native.layout.root(), native_root);
            }
        }
    }

    #[test]
    fn native_prefix_keeps_user_config_and_cli_override_in_the_same_context() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let first = temp.path().join("native prefix");
        std::fs::write(
            home.join(".npmrc"),
            format!("prefix={}\nignore-scripts=true\n", first.display()),
        )
        .unwrap();
        let env = BTreeMap::from([("HOME".into(), home.display().to_string())]);
        let context = GlobalDiagnosticContext::native(
            "npm",
            &temp.path().join("bin/npm"),
            &[],
            env.clone(),
            temp.path(),
        )
        .unwrap();
        assert_eq!(context.layout.root(), first);
        assert_eq!(
            config_layers(&context)
                .layers
                .iter()
                .find_map(|layer| layer.values.get("ignore-scripts"))
                .map(String::as_str),
            Some("true")
        );
        let second = temp.path().join("CLI prefix");
        let context = GlobalDiagnosticContext::native(
            "npm",
            &temp.path().join("bin/npm"),
            &[format!("--prefix={}", second.display())],
            env,
            temp.path(),
        )
        .unwrap();
        assert_eq!(context.layout.root(), second);
    }

    #[test]
    fn pnpm_global_dir_does_not_scan_pnpm_home_or_osdk_home() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("pnpm home");
        let directory = temp.path().join("native global dir");
        let env = BTreeMap::from([
            ("PNPM_HOME".into(), home.display().to_string()),
            (
                "npm_config_global_dir".into(),
                directory.display().to_string(),
            ),
        ]);
        let context = GlobalDiagnosticContext::native(
            "pnpm",
            &temp.path().join("pnpm"),
            &[],
            env,
            temp.path(),
        )
        .unwrap();
        assert!(matches!(
            context.layout,
            GlobalPackageLayout::PnpmGlobalDir { .. }
        ));
        assert_eq!(context.layout.root(), directory);
    }

    #[test]
    fn unknown_native_root_is_a_query_not_an_osdk_fallback() {
        let temp = tempfile::tempdir().unwrap();
        let error = GlobalDiagnosticContext::native(
            "npm",
            &temp.path().join("npm"),
            &[],
            BTreeMap::new(),
            temp.path(),
        )
        .unwrap_err();
        assert!(error.contains("npm config get prefix"));
    }
}
