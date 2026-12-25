//! Runtime localization of the clap command tree.
//!
//! The derive macros bake English `///` docs in at compile time. To translate
//! help output we take the generated `Command`, then walk it applying
//! catalog-backed `about`/`long_about`/arg-help for the active language before
//! parsing. English strings in the derive stay as the developer-facing fallback.

use clap::Command;
use osdk_core::i18n::tr;

/// Apply localized help text to the whole command tree.
pub fn localize(cmd: Command) -> Command {
    let cmd = cmd
        .about(tr("help.about"))
        .long_about(tr("help.long_about"));
    let cmd = localize_global_args(cmd);
    localize_subcommands(cmd)
}

fn h(key: &str) -> String {
    tr(key)
}

fn localize_global_args(cmd: Command) -> Command {
    cmd.mut_arg("verbose", |a| a.help(h("help.flag.verbose")))
        .mut_arg("quiet", |a| a.help(h("help.flag.quiet")))
        .mut_arg("jobs", |a| a.help(h("help.flag.jobs")))
        .mut_arg("yes", |a| a.help(h("help.flag.yes")))
        .mut_arg("source", |a| a.help(h("help.flag.source")))
        .mut_arg("refresh_sources", |a| {
            a.help(h("help.flag.refresh_sources"))
        })
        .mut_arg("offline", |a| a.help(h("help.flag.offline")))
        .mut_arg("require_checksums", |a| {
            a.help(h("help.flag.require_checksums"))
        })
        .mut_arg("attestations", |a| a.help(h("help.flag.attestations")))
        .mut_arg("prerelease", |a| a.help(h("help.flag.prerelease")))
        .mut_arg("lang", |a| a.help(h("help.flag.lang")))
}

fn localize_subcommands(cmd: Command) -> Command {
    cmd.mut_subcommand("install", |c| {
        c.about(h("help.install.about"))
            .long_about(h("help.install.long"))
            .mut_arg("tools", |a| a.help(h("help.install.arg.tools")))
            .mut_arg("include_lazy", |a| {
                a.help(h("help.install.flag.include_lazy"))
            })
            .mut_arg("opts", |a| a.help(h("help.opt")))
    })
    .mut_subcommand("lock", |c| {
        c.about(h("help.lock.about"))
            .mut_arg("tools", |a| a.help(h("help.install.arg.tools")))
            .mut_arg("opts", |a| a.help(h("help.opt")))
    })
    .mut_subcommand("outdated", |c| c.about(h("help.outdated.about")))
    .mut_subcommand("upgrade", |c| {
        c.about(h("help.upgrade.about"))
            .mut_arg("global", |a| a.help(h("help.upgrade.flag.global")))
            .mut_arg("tools", |a| a.help(h("help.install.arg.tools")))
            .mut_arg("opts", |a| a.help(h("help.opt")))
    })
    .mut_subcommand("exec", |c| {
        c.about(h("help.exec.about"))
            .long_about(h("help.exec.long"))
            .mut_arg("tools", |a| a.help(h("help.exec.flag.tool")))
    })
    .mut_subcommand("env", |c| {
        c.about(h("help.env.about"))
            .long_about(h("help.env.long"))
            .mut_arg("format", |a| a.help(h("help.env.flag.format")))
    })
    .mut_subcommand("completions", |c| c.about(h("help.completions.about")))
    .mut_subcommand("alias", |c| c.about(h("help.alias.about")))
    .mut_subcommand("list", |c| {
        c.about(h("help.list.about"))
            .mut_arg("tool", |a| a.help(h("help.list.arg.tool")))
    })
    .mut_subcommand("list-remote", |c| {
        c.about(h("help.list_remote.about"))
            .mut_arg("tool", |a| a.help(h("help.list_remote.arg.tool")))
            .mut_arg("filter", |a| a.help(h("help.list_remote.arg.filter")))
    })
    .mut_subcommand("use", |c| {
        c.about(h("help.use.about"))
            .long_about(h("help.use.long"))
            .mut_arg("tool", |a| a.help(h("help.use.arg.tool")))
            .mut_arg("global", |a| a.help(h("help.use.flag.global")))
            .mut_arg("opts", |a| a.help(h("help.use.flag.opt")))
    })
    .mut_subcommand("uninstall", |c| {
        c.about(h("help.uninstall.about"))
            .mut_arg("tool", |a| a.help(h("help.uninstall.arg.tool")))
            .mut_arg("global", |a| a.help(h("help.uninstall.flag.global")))
    })
    .mut_subcommand("current", |c| {
        c.about(h("help.current.about"))
            .mut_arg("sources", |a| a.help(h("help.current.sources")))
            .mut_arg("json", |a| a.help(h("help.current.json")))
            .mut_arg("project", |a| a.help(h("help.current.project")))
            .mut_arg("probe", |a| a.help(h("help.current.probe")))
    })
    .mut_subcommand("where", |c| {
        c.about(h("help.where.about"))
            .mut_arg("global", |a| a.help(h("help.where.flag.global")))
    })
    .mut_subcommand("which", |c| {
        c.about(h("help.which.about"))
            .mut_arg("command", |a| a.help(h("help.which.arg.command")))
            .mut_arg("json", |a| a.help(h("help.which.flag.json")))
    })
    .mut_subcommand("reshim", |c| c.about(h("help.reshim.about")))
    .mut_subcommand("activate", |c| {
        c.about(h("help.activate.about"))
            .long_about(h("help.activate.long"))
            .mut_arg("shell", |a| a.help(h("help.activate.arg.shell")))
    })
    .mut_subcommand("deactivate", |c| {
        c.about(h("help.deactivate.about"))
            .mut_arg("shell", |a| a.help(h("help.activate.arg.shell")))
    })
    .mut_subcommand("source", |c| {
        c.about(h("help.source.about"))
            .long_about(h("help.source.long"))
            .mut_subcommand("list", |s| s.about(h("help.source.list.about")))
            .mut_subcommand("test", |s| {
                s.about(h("help.source.test.about"))
                    .mut_arg("model", |a| a.help(h("help.source.test.flag.model")))
            })
            .mut_subcommand("add", |s| {
                s.about(h("help.source.add.about"))
                    .mut_arg("forward_credentials", |a| {
                        a.help(h("help.source.add.flag.forward_credentials"))
                    })
            })
            .mut_subcommand("remove", |s| s.about(h("help.source.remove.about")))
            .mut_subcommand("pin", |s| s.about(h("help.source.pin.about")))
            .mut_subcommand("unpin", |s| s.about(h("help.source.unpin.about")))
    })
    .mut_subcommand("registry", |c| {
        c.about(h("help.registry.about"))
            .mut_subcommand("test", |s| {
                s.about(h("help.registry.test.about"))
                    .mut_arg("manager", |a| a.help(h("help.registry.test.arg.manager")))
            })
    })
    .mut_subcommand("config", |c| {
        c.about(h("help.config.about"))
            .mut_subcommand("path", |s| s.about(h("help.config.path.about")))
            .mut_subcommand("list", |s| s.about(h("help.config.list.about")))
            .mut_subcommand("migrate", |s| {
                s.about(h("help.config.migrate.about"))
                    .mut_arg("dry_run", |a| a.help(h("help.config.migrate.flag.dry_run")))
                    .mut_arg("global", |a| a.help(h("help.config.migrate.flag.global")))
            })
    })
    .mut_subcommand("trust", |c| {
        c.about(h("help.trust.about"))
            .mut_arg("path", |a| a.help(h("help.trust.arg.path")))
            .mut_subcommand("list", |s| s.about(h("help.trust.list.about")))
    })
    .mut_subcommand("untrust", |c| {
        c.about(h("help.untrust.about"))
            .mut_arg("path", |a| a.help(h("help.trust.arg.path")))
    })
    .mut_subcommand("node", |c| {
        c.about(h("help.node.about"))
            .mut_subcommand("migrate-packages", |s| {
                s.about(h("help.node.migrate.about"))
                    .mut_arg("from", |a| a.help(h("help.node.migrate.arg.from")))
                    .mut_arg("to", |a| a.help(h("help.node.migrate.arg.to")))
                    .mut_arg("to_global", |a| {
                        a.help(h("help.node.migrate.flag.to_global"))
                    })
                    .mut_arg("package", |a| a.help(h("help.node.migrate.arg.package")))
                    .mut_arg("keep_shared", |a| {
                        a.help(h("help.node.migrate.flag.keep_shared"))
                    })
                    .mut_arg("apply", |a| a.help(h("help.node.migrate.flag.apply")))
            })
    })
    .mut_subcommand("python", |c| {
        c.about(h("help.python.about")).mut_subcommand("find", |s| {
            s.about(h("help.python.find.about"))
                .mut_arg("request", |a| a.help(h("help.python.find.arg.request")))
        })
    })
    .mut_subcommand("model", |c| {
        c.about(h("help.model.about"))
            .mut_subcommand("use", |s| {
                s.about(h("help.model.use.about"))
                    .mut_arg("name", |a| a.help(h("help.model.use.arg.name")))
                    .mut_arg("reference", |a| a.help(h("help.model.use.arg.reference")))
                    .mut_arg("endpoint", |a| a.help(h("help.model.use.flag.endpoint")))
                    .mut_arg("include", |a| a.help(h("help.model.use.flag.include")))
                    .mut_arg("exclude", |a| a.help(h("help.model.use.flag.exclude")))
                    .mut_arg("variant", |a| a.help(h("help.model.use.flag.variant")))
                    .mut_arg("kind", |a| a.help(h("help.model.use.flag.kind")))
                    .mut_arg("family", |a| a.help(h("help.model.use.flag.family")))
                    .mut_arg("derived_from", |a| {
                        a.help(h("help.model.use.flag.derived_from"))
                    })
                    .mut_arg("view", |a| a.help(h("help.model.use.flag.view")))
                    .mut_arg("profile", |a| a.help(h("help.model.use.flag.profile")))
                    .mut_arg("map", |a| a.help(h("help.model.use.flag.map")))
                    .mut_arg("sync", |a| a.help(h("help.model.use.flag.sync")))
            })
            .mut_subcommand("import", |s| {
                s.about(h("help.model.import.about"))
                    .mut_arg("name", |a| a.help(h("help.model.import.arg.name")))
                    .mut_arg("path", |a| a.help(h("help.model.import.arg.path")))
                    .mut_arg("target_path", |a| {
                        a.help(h("help.model.import.flag.target_path"))
                    })
                    .mut_arg("variant", |a| a.help(h("help.model.use.flag.variant")))
                    .mut_arg("kind", |a| a.help(h("help.model.use.flag.kind")))
                    .mut_arg("family", |a| a.help(h("help.model.use.flag.family")))
                    .mut_arg("derived_from", |a| {
                        a.help(h("help.model.use.flag.derived_from"))
                    })
                    .mut_arg("view", |a| a.help(h("help.model.import.flag.view")))
                    .mut_arg("profile", |a| a.help(h("help.model.use.flag.profile")))
                    .mut_arg("map", |a| a.help(h("help.model.use.flag.map")))
                    .mut_arg("json", |a| a.help(h("help.model.flag.json")))
            })
            .mut_subcommand("unuse", |s| {
                s.about(h("help.model.unuse.about"))
                    .mut_arg("name", |a| a.help(h("help.model.unuse.arg.name")))
                    .mut_arg("keep_snapshot", |a| {
                        a.help(h("help.model.unuse.flag.keep_snapshot"))
                    })
            })
            .mut_subcommand("sync", |s| {
                s.about(h("help.model.sync.about"))
                    .mut_arg("name", |a| a.help(h("help.model.sync.arg.name")))
                    .mut_arg("prune", |a| a.help(h("help.model.sync.flag.prune")))
                    .mut_arg("dry_run", |a| a.help(h("help.model.sync.flag.dry_run")))
                    .mut_arg("jsonl", |a| a.help(h("help.model.flag.jsonl")))
            })
            .mut_subcommand("list", |s| {
                s.about(h("help.model.list.about"))
                    .mut_arg("json", |a| a.help(h("help.model.flag.json")))
            })
            .mut_subcommand("show", |s| {
                s.about(h("help.model.show.about"))
                    .mut_arg("json", |a| a.help(h("help.model.flag.json")))
            })
            .mut_subcommand("path", |s| {
                s.about(h("help.model.path.about"))
                    .mut_arg("json", |a| a.help(h("help.model.flag.json")))
            })
            .mut_subcommand("verify", |s| {
                s.about(h("help.model.verify.about"))
                    .mut_arg("json", |a| a.help(h("help.model.flag.json")))
            })
            .mut_subcommand("remove", |s| s.about(h("help.model.remove.about")))
            .mut_subcommand("view", |s| {
                s.mut_subcommand("list", |v| {
                    v.mut_arg("json", |a| a.help(h("help.model.flag.json")))
                })
                .mut_subcommand("path", |v| {
                    v.mut_arg("json", |a| a.help(h("help.model.flag.json")))
                })
                .mut_subcommand("doctor", |v| {
                    v.mut_arg("json", |a| a.help(h("help.model.flag.json")))
                })
            })
            .mut_subcommand("env", |s| {
                s.about(h("help.model.env.about"))
                    .mut_subcommand("enable", |e| {
                        e.about(h("help.model.env.enable.about"))
                            .mut_arg("provider", |a| {
                                a.help(h("help.model.env.enable.arg.provider"))
                            })
                            .mut_arg("force", |a| a.help(h("help.model.env.enable.flag.force")))
                    })
                    .mut_subcommand("disable", |e| {
                        e.about(h("help.model.env.disable.about"))
                            .mut_arg("provider", |a| {
                                a.help(h("help.model.env.enable.arg.provider"))
                            })
                    })
                    .mut_subcommand("list", |e| e.about(h("help.model.env.list.about")))
            })
    })
    .mut_subcommand("rust", |c| c.about(h("help.rust.about")))
    .mut_subcommand("cache", |c| {
        c.about(h("help.cache.about"))
            .mut_subcommand("dir", |s| s.about(h("help.cache.dir.about")))
            .mut_subcommand("env", |s| s.about(h("help.cache.env.about")))
            .mut_subcommand("clean", |s| s.about(h("help.cache.clean.about")))
    })
    .mut_subcommand("container", |c| {
        c.about(h("help.container.about"))
            .mut_subcommand("pull", |s| {
                s.about(h("help.container.pull.about"))
                    .mut_arg("image", |a| a.help(h("help.container.pull.arg.image")))
                    .mut_arg("runtime", |a| a.help(h("help.container.pull.flag.runtime")))
                    .mut_arg("platform", |a| {
                        a.help(h("help.container.pull.flag.platform"))
                    })
                    .mut_arg("address", |a| a.help(h("help.container.pull.flag.address")))
                    .mut_arg("namespace", |a| {
                        a.help(h("help.container.pull.flag.namespace"))
                    })
            })
            .mut_subcommand("prune", |s| {
                s.about(h("help.container.prune.about"))
                    .mut_arg("runtime", |a| {
                        a.help(h("help.container.prune.flag.runtime"))
                    })
                    .mut_arg("scope", |a| a.help(h("help.container.prune.flag.scope")))
                    .mut_arg("context", |a| {
                        a.help(h("help.container.prune.flag.context"))
                    })
                    .mut_arg("builder", |a| {
                        a.help(h("help.container.prune.flag.builder"))
                    })
                    .mut_arg("execute", |a| {
                        a.help(h("help.container.prune.flag.execute"))
                    })
                    .mut_arg("accept_preview", |a| {
                        a.help(h("help.container.prune.flag.accept_preview"))
                    })
                    .mut_arg("json", |a| a.help(h("help.container.flag.json")))
            })
            .mut_subcommand("doctor", |s| {
                s.about(h("help.container.doctor.about"))
                    .mut_arg("runtime", |a| {
                        a.help(h("help.container.doctor.flag.runtime"))
                    })
                    .mut_arg("builder", |a| a.help(h("help.container.flag.builder")))
                    .mut_arg("json", |a| a.help(h("help.container.flag.json")))
                    .mut_arg("check", |a| a.help(h("help.container.flag.check")))
            })
            .mut_subcommand("cache", |s| {
                s.about(h("help.container.cache.about"))
                    .mut_subcommand("status", |status| {
                        status
                            .about(h("help.container.cache.status.about"))
                            .mut_arg("runtime", |a| {
                                a.help(h("help.container.cache.status.flag.runtime"))
                            })
                            .mut_arg("builder", |a| a.help(h("help.container.flag.builder")))
                            .mut_arg("json", |a| a.help(h("help.container.flag.json")))
                            .mut_arg("check", |a| a.help(h("help.container.flag.check")))
                    })
            })
            .mut_subcommand("registry", |s| {
                s.about(h("help.container.registry.about"))
                    .mut_subcommand("test", |test| {
                        test.about(h("help.container.registry.test.about"))
                            .mut_arg("registry", |a| {
                                a.help(h("help.container.registry.arg.registry"))
                            })
                            .mut_arg("image", |a| {
                                a.help(h("help.container.registry.test.flag.image"))
                            })
                            .mut_arg("platform", |a| {
                                a.help(h("help.container.registry.test.flag.platform"))
                            })
                            .mut_arg("json", |a| {
                                a.help(h("help.container.registry.test.flag.json"))
                            })
                            .mut_arg("check", |a| a.help(h("help.container.flag.check")))
                    })
            })
            .mut_subcommand("mirrors", |s| {
                s.about(h("help.container.mirrors.about"))
                    .mut_subcommand("plan", |plan| {
                        plan.about(h("help.container.mirrors.plan.about"))
                            .mut_arg("registry", |a| {
                                a.help(h("help.container.registry.arg.registry"))
                            })
                            .mut_arg("runtime", |a| {
                                a.help(h("help.container.mirrors.plan.flag.runtime"))
                            })
                            .mut_arg("builder", |a| a.help(h("help.container.flag.builder")))
                            .mut_arg("native_config", |a| {
                                a.help(h("help.container.mirrors.plan.flag.native_config"))
                            })
                            .mut_arg("containerd_main_config", |a| {
                                a.help(h("help.container.mirrors.plan.flag.containerd_main_config"))
                            })
                            .mut_arg("json", |a| a.help(h("help.container.flag.json")))
                    })
                    .mut_subcommand("apply", |apply| {
                        apply
                            .about(h("help.container.mirrors.apply.about"))
                            .mut_arg("registry", |a| {
                                a.help(h("help.container.registry.arg.registry"))
                            })
                            .mut_arg("runtime", |a| {
                                a.help(h("help.container.mirrors.plan.flag.runtime"))
                            })
                            .mut_arg("builder", |a| a.help(h("help.container.flag.builder")))
                            .mut_arg("native_config", |a| {
                                a.help(h("help.container.mirrors.apply.flag.native_config"))
                            })
                            .mut_arg("containerd_main_config", |a| {
                                a.help(h("help.container.mirrors.plan.flag.containerd_main_config"))
                            })
                            .mut_arg("image", |a| {
                                a.help(h("help.container.mirrors.apply.flag.image"))
                            })
                            .mut_arg("platform", |a| {
                                a.help(h("help.container.registry.test.flag.platform"))
                            })
                            .mut_arg("accept_plan", |a| {
                                a.help(h("help.container.mirrors.apply.flag.accept_plan"))
                            })
                            .mut_arg("dry_run", |a| {
                                a.help(h("help.container.mirrors.apply.flag.dry_run"))
                            })
                            .mut_arg("json", |a| {
                                a.help(h("help.container.mirrors.apply.flag.json"))
                            })
                    })
            })
    })
    .mut_subcommand("self", |c| {
        c.about(h("help.self.about"))
            .mut_subcommand("upgrade", |s| {
                s.about(h("help.self.upgrade.about"))
                    .long_about(h("help.self.upgrade.long"))
                    .mut_arg("version", |a| a.help(h("help.self.upgrade.flag.version")))
                    .mut_arg("dry_run", |a| a.help(h("help.self.upgrade.flag.dry_run")))
                    .mut_arg("force", |a| a.help(h("help.self.upgrade.flag.force")))
            })
    })
    .mut_subcommand("prune", |c| {
        c.about(h("help.prune.about"))
            .mut_arg("dry_run", |a| a.help(h("help.prune.flag.dry_run")))
    })
    .mut_subcommand("doctor", |c| c.about(h("help.doctor.about")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn use_help_maps_to_npm_scope_specific_text() {
        let command = localize(crate::cli::Cli::command());
        let use_command = command.find_subcommand("use").unwrap();
        let long_help = use_command.get_long_about().unwrap().to_string();
        for expected in [
            "package.json",
            "osdk.toml",
            "osdk.lock",
            "--global",
            "packageManager",
        ] {
            assert!(long_help.contains(expected), "use help misses {expected}");
        }

        let option_help = use_command
            .get_arguments()
            .find(|argument| argument.get_id() == "opts")
            .and_then(|argument| argument.get_help())
            .unwrap()
            .to_string();
        assert!(option_help.contains("installer=auto|npm|pnpm"));
        assert!(option_help.contains("allow_builds"));

        let install_command = command.find_subcommand("install").unwrap();
        let install_option_help = install_command
            .get_arguments()
            .find(|argument| argument.get_id() == "opts")
            .and_then(|argument| argument.get_help())
            .unwrap()
            .to_string();
        assert!(!install_option_help.contains("allow_builds"));
    }

    #[test]
    fn npm_lifecycle_global_flags_are_localized() {
        let command = localize(crate::cli::Cli::command());
        for subcommand in ["uninstall", "where"] {
            let help = command
                .find_subcommand(subcommand)
                .unwrap()
                .get_arguments()
                .find(|argument| argument.get_id() == "global")
                .and_then(|argument| argument.get_help())
                .unwrap()
                .to_string();
            assert!(help.contains("global"), "{subcommand}: {help}");
            assert!(help.contains("npm"), "{subcommand}: {help}");
        }
    }

    #[test]
    fn container_help_is_localized_through_nested_status() {
        let command = localize(crate::cli::Cli::command());
        let container = command.find_subcommand("container").unwrap();
        assert!(container
            .get_about()
            .unwrap()
            .to_string()
            .contains("container"));

        let doctor = container.find_subcommand("doctor").unwrap();
        for argument in ["runtime", "builder", "json"] {
            let help = doctor
                .get_arguments()
                .find(|candidate| candidate.get_id() == argument)
                .and_then(|candidate| candidate.get_help())
                .unwrap()
                .to_string();
            assert!(!help.contains("help.container"), "{argument}: {help}");
        }

        let status = container
            .find_subcommand("cache")
            .unwrap()
            .find_subcommand("status")
            .unwrap();
        assert!(status.get_about().unwrap().to_string().contains("cache"));
        let builder_help = status
            .get_arguments()
            .find(|argument| argument.get_id() == "builder")
            .and_then(|argument| argument.get_help())
            .unwrap()
            .to_string();
        assert!(builder_help.contains("Buildx"));
        assert!(!builder_help.contains("help.container"));

        let registry_test = container
            .find_subcommand("registry")
            .unwrap()
            .find_subcommand("test")
            .unwrap();
        assert!(registry_test
            .get_about()
            .unwrap()
            .to_string()
            .contains("anonymous"));
        for argument in ["registry", "image", "platform", "json"] {
            let help = registry_test
                .get_arguments()
                .find(|candidate| candidate.get_id() == argument)
                .and_then(|candidate| candidate.get_help())
                .unwrap()
                .to_string();
            assert!(!help.contains("help.container"), "{argument}: {help}");
        }

        let mirror_plan = container
            .find_subcommand("mirrors")
            .unwrap()
            .find_subcommand("plan")
            .unwrap();
        assert!(mirror_plan
            .get_about()
            .unwrap()
            .to_string()
            .contains("without writing"));
        for argument in [
            "registry",
            "runtime",
            "builder",
            "native_config",
            "containerd_main_config",
            "json",
        ] {
            let help = mirror_plan
                .get_arguments()
                .find(|candidate| candidate.get_id() == argument)
                .and_then(|candidate| candidate.get_help())
                .unwrap()
                .to_string();
            assert!(!help.contains("help.container"), "{argument}: {help}");
        }
    }
}
