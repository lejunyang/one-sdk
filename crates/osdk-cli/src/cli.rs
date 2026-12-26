//! Clap command tree for the `osdk` binary.

use clap::{Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(
    name = "osdk",
    version,
    about = "One SDK manager: unified version, dependency, and cache management for many SDKs",
    long_about = None,
    propagate_version = true,
)]
pub struct Cli {
    #[command(flatten)]
    pub global: GlobalArgs,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, clap::Args)]
pub struct GlobalArgs {
    /// Increase verbosity (repeatable).
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    pub verbose: u8,

    /// Suppress progress output.
    #[arg(short, long, global = true)]
    pub quiet: bool,

    /// Max concurrent downloads/installs.
    #[arg(short = 'j', long, global = true, env = "OSDK_JOBS")]
    pub jobs: Option<usize>,

    /// How many models `model sync` downloads at once (default 2). Independent
    /// of `--jobs`, which parallelizes files within one model.
    #[arg(long = "model-jobs", global = true, env = "OSDK_MODEL_JOBS")]
    pub model_jobs: Option<usize>,

    /// Assume yes for prompts.
    #[arg(short = 'y', long, global = true)]
    pub yes: bool,

    /// Prefer this source ID for this invocation. Other eligible sources may still be used.
    #[arg(long, global = true, value_name = "ID")]
    pub source: Option<String>,

    /// Re-probe sources, ignoring cached speed results.
    #[arg(long, global = true)]
    pub refresh_sources: bool,

    /// How to treat a mirror set in the environment: auto|env.
    ///
    /// `auto` (the default) validates it and ranks it against osdk's built-in
    /// mirrors. `env` uses it as-is and fails if it is missing or unusable.
    #[arg(long, global = true, value_name = "MODE", env = "OSDK_SOURCE_MODE")]
    pub source_mode: Option<osdk_core::source::SourceMode>,

    /// Disable network access and use cached metadata/artifacts only.
    #[arg(long, global = true, env = "OSDK_OFFLINE")]
    pub offline: bool,

    /// Retained download-cache bytes (0 keeps none; unlimited removes the size limit).
    #[arg(
        long,
        global = true,
        env = "OSDK_DOWNLOAD_CACHE_MAX_SIZE",
        value_name = "BYTES|unlimited"
    )]
    pub download_cache_max_size: Option<osdk_core::config::DownloadCacheLimit>,

    /// Reject artifacts that have no verifiable checksum.
    #[arg(long, global = true, env = "OSDK_REQUIRE_CHECKSUMS")]
    pub require_checksums: bool,

    /// GitHub artifact attestation policy: off|if-available|required.
    #[arg(long, global = true, env = "OSDK_ATTESTATIONS")]
    pub attestations: Option<osdk_core::config::AttestationPolicy>,

    /// Pre-release policy: never|if-explicit|allow.
    #[arg(long, global = true, env = "OSDK_PRERELEASE")]
    pub prerelease: Option<osdk_core::config::PrereleasePolicy>,

    /// Output language (en|zh); overrides locale and OSDK_LANG.
    #[arg(long, global = true, value_name = "LANG")]
    pub lang: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Install tools; a project config fallback records its exact resolution.
    #[command(alias = "i")]
    Install {
        /// e.g. `node@20`, `go@1.22`, `python@3.12`. Empty = install from config.
        tools: Vec<String>,
        /// Backend-specific option as key=value (repeatable), e.g.
        /// `-o profile=minimal -o components=clippy,rustfmt` (rust),
        /// `-o distribution=zulu` (java). Applied to all listed tools.
        #[arg(short = 'o', long = "opt", value_name = "KEY=VALUE")]
        opts: Vec<String>,
        /// Reinstall even when the version is already present.
        ///
        /// A plain install treats an existing install as done and skips it, so
        /// it will not repair one whose files changed after installation. Use
        /// this after `osdk doctor --verify` reports drift, or to force a clean
        /// copy over a tool that updated itself in place.
        #[arg(long)]
        force: bool,
        /// Include `[tools]` entries marked `lazy = true` in a bare install.
        ///
        /// Explicit operands are always installed, so this flag only changes
        /// the no-argument project/config installation batch.
        #[arg(long = "include-lazy")]
        include_lazy: bool,
        /// Skip materializing declared `[deps]` for this command.
        ///
        /// A bare `osdk install` brings declared application dependencies up to
        /// date first. This is the single-command way out; to turn it off for a
        /// provider, set `auto = false` in `[deps.<provider>]`.
        ///
        /// No effect with explicit operands: `osdk install node` installs one tool
        /// and never touches the project's dependencies.
        #[arg(long = "no-deps")]
        no_deps: bool,
    },

    /// Resolve project tools and write exact versions to osdk.lock.
    Lock {
        /// Optional tool requests; empty resolves the current project config.
        tools: Vec<String>,
        /// Backend-specific option as key=value (repeatable).
        #[arg(short = 'o', long = "opt", value_name = "KEY=VALUE")]
        opts: Vec<String>,
    },

    /// Show installed versions that differ from the current remote resolution.
    Outdated {
        /// Optional tool requests; empty checks the current project config.
        tools: Vec<String>,
    },

    /// Install the latest versions matching project or explicit requests.
    Upgrade {
        /// Optional tool requests; with --global, unique installed command names also work.
        /// Empty upgrades the current project config (or global selections with --global).
        tools: Vec<String>,
        /// Upgrade user-global selections and their lock, ignoring the project.
        /// Pass tool names, configured aliases or unique managed commands.
        /// Use `use -g TOOL@VERSION` to change constraints.
        #[arg(short, long, conflicts_with = "opts")]
        global: bool,
        /// Backend-specific option as key=value (repeatable).
        #[arg(short = 'o', long = "opt", value_name = "KEY=VALUE")]
        opts: Vec<String>,
    },

    /// Install tools if needed and run a command with their exact environment.
    ///
    /// Without `--tool`, run it with the environment an activated shell would
    /// have in this directory, for callers that have no shell hook.
    Exec {
        /// Tool request to expose, repeatable (e.g. --tool node@20). Omit to use the directory's own selection.
        #[arg(short = 't', long = "tool")]
        tools: Vec<String>,
        /// Skip materializing declared `[deps]` for this command.
        #[arg(long = "no-deps")]
        no_deps: bool,
        /// Command and arguments after `--`.
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },

    /// Run a project task defined in `[tasks]`.
    ///
    /// Only `osdk run <name>` is offered, never a bare `osdk <name>`: the bare
    /// form gets shadowed by any subcommand added later, a problem mise hit and
    /// now warns about for scripts.
    Run {
        /// Task name or alias.
        task: String,
        /// Print what would run instead of running it.
        #[arg(long)]
        dry_run: bool,
        /// Skip materializing declared `[deps]` for this command.
        #[arg(long = "no-deps")]
        no_deps: bool,
        /// Arguments for the task, after `--`.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },

    /// Inspect project tasks.
    Task {
        #[command(subcommand)]
        command: TaskCommand,
    },

    /// Generate shell completion code.
    Completions {
        /// Target shell.
        shell: CompletionShell,
    },

    /// Manage user-defined version aliases.
    Alias {
        #[command(subcommand)]
        command: AliasCommand,
    },

    /// List installed versions.
    #[command(alias = "ls")]
    List {
        /// Restrict to a single tool.
        tool: Option<String>,
    },

    /// List installable versions from the remote index.
    #[command(alias = "lsr", name = "list-remote")]
    ListRemote {
        tool: String,
        /// Only show versions matching this prefix (e.g. `20`).
        filter: Option<String>,
    },

    /// Install a tool, make it active, and update the project lock.
    #[command(alias = "u")]
    Use {
        /// Tool and version, e.g. `node@20`, `npm:prettier@3`, or `go:golang.org/x/tools/gopls@0.20.0`.
        tool: String,
        /// Use global selection; npm packages use a controlled global prefix, while Go tools use the user config/lock.
        #[arg(short, long)]
        global: bool,
        /// Backend option as key=value (repeatable); npm supports installer/allow_builds, Go tools support tags/env, and conda supports channels/with.
        #[arg(short = 'o', long = "opt", value_name = "KEY=VALUE")]
        opts: Vec<String>,
    },

    /// Uninstall a tool version.
    #[command(alias = "rm")]
    Uninstall {
        /// e.g. `node@20.11.1`.
        tool: String,
        /// Remove a user-global npm package installation and its selection state; other backends are not supported.
        #[arg(short, long)]
        global: bool,
    },

    /// Show the active version of each tool for the current directory.
    Current {
        tool: Option<String>,
        /// Inspect applicable sources, effective ordering and discovery evidence.
        #[arg(long, requires = "tool")]
        sources: bool,
        /// Emit one diagnostic JSON object (requires --sources).
        #[arg(long, requires = "sources")]
        json: bool,
        /// Inspect this project directory (requires --sources).
        #[arg(long, requires = "sources")]
        project: Option<std::path::PathBuf>,
        /// Run bounded native version probes; never install missing runtimes.
        #[arg(long, requires = "sources")]
        probe: bool,
    },

    /// Print the install directory of a tool version.
    Where {
        /// e.g. `node` or `node@20.11.1`.
        tool: String,
        /// Resolve an npm package from global scope, ignoring project selection; other backends are not supported.
        #[arg(short, long)]
        global: bool,
        /// Also list published commands, and any the install holds back.
        #[arg(long)]
        bins: bool,
    },

    /// Print the executable selected for a command in the current directory.
    Which {
        /// Command name, e.g. node or prettier.
        command: String,
        /// Emit machine-readable resolution and runtime information.
        #[arg(long)]
        json: bool,
    },

    /// Regenerate shim launchers for all installed tools.
    Reshim,

    /// Print shell integration to eval, e.g. `eval "$(osdk activate bash)"`.
    Activate {
        /// Target shell.
        shell: String,
    },

    /// Print shell code that removes osdk integration and restores the environment.
    Deactivate {
        /// Target shell.
        shell: String,
    },

    /// Print the environment an activated shell would have in this directory.
    ///
    /// For IDEs, CI, containers and scripts that run without a shell hook.
    Env {
        /// Output format.
        #[arg(short, long, value_enum, default_value_t = EnvFormat::Dotenv)]
        format: EnvFormat,
    },

    /// Internal: emit env changes for the current directory (used by activate).
    #[command(hide = true)]
    HookEnv {
        #[arg(long, default_value = "bash")]
        shell: String,
    },

    /// Manage download sources.
    Source {
        #[command(subcommand)]
        command: SourceCommand,
    },

    /// Inspect project dependency registry selection.
    Registry {
        #[command(subcommand)]
        command: RegistryCommand,
    },

    /// Inspect or edit configuration.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },

    /// Trust project configuration that can affect execution or download sources.
    Trust {
        /// Project config file or directory; defaults to the nearest project config.
        path: Option<std::path::PathBuf>,
        #[command(subcommand)]
        command: Option<TrustCommand>,
    },

    /// Remove trust for a project configuration.
    Untrust {
        /// Project config file or directory; defaults to the nearest project config.
        path: Option<std::path::PathBuf>,
    },

    /// Manage Node-specific workflows.
    Node {
        #[command(subcommand)]
        command: NodeCommand,
    },

    /// Manage Python-specific workflows.
    Python {
        #[command(subcommand)]
        command: PythonCommand,
    },

    /// Manage Android SDK-specific workflows.
    Android {
        #[command(subcommand)]
        command: AndroidCommand,
    },

    /// Manage local large-model snapshots.
    Model {
        #[command(subcommand)]
        command: ModelCommand,
    },

    /// Manage agent skills: install SKILL.md packages and link them into agents.
    Skills {
        #[command(subcommand)]
        command: SkillsCommand,
    },

    /// Install a project's application dependencies from its own manifests.
    ///
    /// Distinct from `install`, which installs *tools*: `[tools]` brings the
    /// package manager, `deps` runs it over `package.json` and friends so the
    /// project's whole dependency closure lands inside the project. Adding or
    /// removing a single dependency stays with `osdk install <npm:pkg>`.
    Deps {
        /// Limit to these providers or rooted ids (repeatable).
        ///
        /// A bare name selects the nearest project root. Use `//:name` for the
        /// config root or `//path:name` for a declared sub-project. With no
        /// operand, every enabled provider in every declared root is selected.
        providers: Vec<String>,
        /// List detected providers and their freshness without installing.
        ///
        /// Lists this config root only. In a monorepo, add `--all` to include the
        /// sub-projects `[deps].roots` expands to.
        #[arg(long)]
        list: bool,
        /// With `--list`, also list every sub-project from `[deps].roots`.
        ///
        /// Listing defaults to the current config root because a large monorepo's
        /// full provider set scrolls the useful part off screen. Materializing is
        /// unaffected: a bare `osdk deps` has always covered every declared root,
        /// and narrowing that would silently skip work.
        #[arg(long)]
        all: bool,
        /// Report what would run, and why, without running it.
        #[arg(long = "dry-run")]
        dry_run: bool,
        /// Run even when freshness says nothing changed.
        #[arg(long)]
        force: bool,
        /// Explain each freshness decision.
        #[arg(long)]
        explain: bool,
        /// Skip these providers (repeatable).
        #[arg(long = "skip", value_name = "PROVIDER")]
        skip: Vec<String>,
        /// Restrict to sub-projects whose path matches (repeatable).
        ///
        /// Selects by **location**, where a provider name selects by kind:
        /// `--filter 'apps/*'` is every declared sub-project under `apps/`,
        /// whichever package manager each one uses.
        ///
        /// Patterns mean exactly what they mean in `[deps].roots` -- one `*` never
        /// crosses a `/`, and `**` is not supported. Matching nothing is an error,
        /// not a quiet success.
        #[arg(long = "filter", short = 'F', value_name = "PATTERN")]
        filter: Vec<String>,
        /// Fail instead of installing a missing package manager.
        ///
        /// For CI, where tools should come from an explicit `osdk install` so a
        /// run cannot quietly acquire a different version.
        #[arg(long = "no-install-tools")]
        no_install_tools: bool,
        /// Require a native lockfile; fail rather than falling back to a
        /// non-frozen install.
        #[arg(long)]
        frozen: bool,
        /// Check the installed environment against the package manager's own
        /// receipt, instead of only checking whether the inputs changed.
        ///
        /// Freshness cannot see that something else edited `node_modules` or
        /// `site-packages`: the hash is over the inputs. This reads the receipts
        /// (`dist-info/RECORD`, `node_modules/.package-lock.json`) and reports
        /// files that are missing, resized, or a different version than what was
        /// installed.
        #[arg(long)]
        verify: bool,
    },

    /// Manage Rust components, targets, status, overrides, and linked toolchains.
    Rust {
        #[command(subcommand)]
        command: RustCommand,
    },

    /// Manage the shared caches (SDK store + downstream package caches).
    Cache {
        #[command(subcommand)]
        command: CacheCommand,
    },

    /// Inspect native container runtimes, builders, and their caches.
    Container {
        #[command(subcommand)]
        command: ContainerCommand,
    },

    /// Inspect the host's own package managers (winget, Homebrew).
    ///
    /// These manage the host, not osdk's store, so osdk only reports on them.
    Pkg {
        #[command(subcommand)]
        command: PkgCommand,
    },

    /// Garbage-collect unreferenced store objects.
    Prune {
        #[arg(long)]
        dry_run: bool,
    },

    /// Manage the osdk installation itself.
    ///
    /// `Self` is a reserved word, so the variant is spelled differently from
    /// the `self` the user types; `command(name)` carries the real spelling.
    #[command(name = "self")]
    SelfCmd {
        #[command(subcommand)]
        command: SelfCommand,
    },

    /// Manage external project configuration bindings.
    ///
    /// A checked-in project carries its own `osdk.toml`. When the tree must stay
    /// clean or lives somewhere osdk cannot write, bind it here: the config and
    /// its lock live under the osdk config directory while the project root
    /// stays exactly where it is.
    Project {
        #[command(subcommand)]
        command: ProjectCommand,
    },

    /// Diagnostics: dirs, mirrors, same-fs, link mode.
    Doctor {
        /// Check each manifest's tool and version against the install, then
        /// re-hash the listed files and report changes.
        ///
        /// osdk verifies downloads, but nothing re-checks them afterwards, so a
        /// tool that updates itself in place, a manual edit, or a partially
        /// restored backup leaves osdk reporting a version that is no longer on
        /// disk. This reads every file, so it is opt-in rather than part of the
        /// default diagnostics.
        #[arg(long)]
        verify: bool,
        /// Limit `--verify` to one tool, e.g. `--tool node`.
        ///
        /// Verification is bound by disk read speed, so a full pass over large
        /// SDKs takes minutes. Naming the tool you actually suspect keeps the
        /// check usable.
        #[arg(long, value_name = "TOOL", requires = "verify")]
        tool: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum SelfCommand {
    /// Download the latest osdk release and replace this installation.
    ///
    /// Both `osdk` and `osdk-shim` are replaced together, from the release
    /// asset for this platform. Download sources are speed-probed exactly as
    /// tool downloads are, so a configured or built-in GitHub mirror is used
    /// when it is the faster route; `osdk source test self` shows the ranking.
    ///
    /// The root command sets `propagate_version`, which would give this
    /// subcommand an inherited `--version` that prints osdk's version and
    /// collides with the release selector below. Here `--version` can only
    /// sensibly mean "which release to install", so the inherited flag is
    /// turned off rather than renaming the selector.
    #[command(disable_version_flag = true)]
    Upgrade {
        /// Install this release instead of the latest one, e.g. `0.0.5`.
        #[arg(long, value_name = "VERSION")]
        version: Option<String>,
        /// Report the available version without downloading or replacing it.
        #[arg(long)]
        dry_run: bool,
        /// Reinstall even when the running version is already the target.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum SourceCommand {
    /// List sources for a tool (with last-probe results if available).
    List { tool: String },
    /// Probe sources for a tool or model provider now and print the speed ranking.
    Test {
        tool: String,
        /// Target model repository for huggingface/modelscope probes.
        #[arg(long)]
        model: Option<String>,
    },
    /// Add a custom source for a tool.
    Add {
        tool: String,
        /// Unique source id.
        #[arg(long)]
        id: String,
        /// Base HTTP URL used by the backend for downloads or metadata.
        #[arg(long = "download-url")]
        download_url: String,
        /// Version-index / metadata URL (if different from downloads).
        #[arg(long = "index-url")]
        index_url: Option<String>,
        /// Allow this custom endpoint to receive provider credentials.
        #[arg(long)]
        forward_credentials: bool,
    },
    /// Remove a custom source from a tool.
    Remove { tool: String, id: String },
    /// Pin a tool to a specific source id.
    Pin { tool: String, id: String },
    /// Remove a tool's source pin.
    Unpin { tool: String },
}

#[derive(Debug, Subcommand)]
pub enum RegistryCommand {
    /// Probe dependency registries and show the selection plan.
    Test {
        /// Package manager to test; omit to test all supported managers.
        manager: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum TaskCommand {
    /// List available tasks.
    #[command(alias = "ls")]
    List {
        /// Include tasks marked `hide = true`.
        #[arg(long)]
        hidden: bool,
    },
    /// Show one task's resolved definition.
    Info {
        /// Task name or alias.
        task: String,
    },
    /// Print the execution order for a task.
    Deps {
        /// Task name or alias.
        task: String,
    },
    /// Add or update a task in the project config.
    Add {
        /// Task name.
        name: String,
        /// Replace the `run` field. Repeat for ordered steps. Edit `run_windows`
        /// in TOML to change Windows-specific commands.
        #[arg(short = 'r', long = "run", required = true)]
        run: Vec<String>,
        /// Replace the description shown by `osdk task list`.
        #[arg(short = 'd', long = "desc")]
        description: Option<String>,
        /// Replace the prerequisite list; repeat to include multiple tasks.
        #[arg(long = "depends")]
        depends: Vec<String>,
    },
    /// Remove a task from the project config.
    Rm {
        /// Task name.
        name: String,
    },
    /// Open the project config at this task in $EDITOR.
    Edit {
        /// Task name.
        name: String,
    },
}
#[derive(Debug, Subcommand)]
pub enum AliasCommand {
    /// Set an alias for a tool, e.g. `node default 20`.
    Set {
        tool: String,
        name: String,
        target: String,
    },
    /// List aliases, optionally for one tool.
    List { tool: Option<String> },
    /// Remove an alias.
    Unset { tool: String, name: String },
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Print the resolved config directory / file path.
    Path,
    /// Print resolved settings.
    List,
    /// Print one resolved setting.
    Get {
        /// Setting name, e.g. `jobs` or `shims.include`.
        key: String,
        /// Read the user-global config instead of the project config.
        #[arg(short, long)]
        global: bool,
    },
    /// Write one setting to the project config (or the user config with `-g`).
    Set {
        /// Setting name, e.g. `jobs` or `shims.include`.
        key: String,
        /// New value. List settings accept a comma-separated value.
        value: String,
        /// Write to the user-global config instead of the project config.
        #[arg(short, long)]
        global: bool,
    },
    /// Remove one setting, restoring its default.
    Unset {
        /// Setting name, e.g. `jobs` or `shims.include`.
        key: String,
        /// Remove from the user-global config instead of the project config.
        #[arg(short, long)]
        global: bool,
    },
    /// Rewrite legacy section names to the canonical configuration layout.
    Migrate {
        /// Show the section moves without writing the file.
        #[arg(long)]
        dry_run: bool,
        /// Migrate the user-global config instead of the nearest project config.
        #[arg(short, long)]
        global: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum TrustCommand {
    /// List content-bound trusted project configurations.
    List,

    /// Drop records whose config file no longer exists.
    ///
    /// Only removes entries whose file is gone while its directory is still
    /// readable. A config that merely changed keeps its record -- that project is
    /// still there and only needs trusting again -- and an unreachable path is
    /// left alone, since that is what a detached drive looks like.
    Prune {
        /// Report what would be removed without writing anything.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ProjectCommand {
    /// Bind a project directory to an external osdk configuration.
    ///
    /// The directory is bound exactly as given -- no git-root discovery, no
    /// installation. A binding already recorded for this root is left as-is:
    /// adding twice never overwrites the existing config or lock.
    Add {
        /// Project directory to bind; defaults to the current directory.
        path: Option<std::path::PathBuf>,
        /// Report what would be written without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Emit a schema-versioned JSON document.
        #[arg(long)]
        json: bool,
    },

    /// Show the project configuration that applies to a directory.
    ///
    /// Reports the selected source, the physical paths in use, whether a same
    /// root is shadowed, and when a recorded binding no longer points at an
    /// existing directory.
    Show {
        /// Project directory; defaults to the current directory.
        path: Option<std::path::PathBuf>,
        /// Emit a schema-versioned JSON document.
        #[arg(long)]
        json: bool,
    },

    /// List every external project binding on record.
    ///
    /// The only command that enumerates the binding store; discovery hashes one
    /// root per ancestor and never walks it.
    List {
        /// Emit a schema-versioned JSON document.
        #[arg(long)]
        json: bool,
    },

    /// Move a binding from its old project root to a new one.
    ///
    /// The config and the lock travel with the binding; nothing in the project
    /// tree is touched. A binding whose old directory has gone missing can still
    /// be relocated -- it is not auto-deleted, it just needs a new home.
    Relocate {
        /// Project directory this binding currently points at.
        old: std::path::PathBuf,
        /// Project directory the binding should point at instead.
        new: std::path::PathBuf,
        /// Report what would change without changing anything.
        #[arg(long)]
        dry_run: bool,
        /// Emit a schema-versioned JSON document.
        #[arg(long)]
        json: bool,
    },

    /// Remove the external binding for a project directory.
    ///
    /// Deletes only the binding directory under the osdk config directory. The
    /// project itself and any installed tools are left alone.
    Remove {
        /// Project directory whose binding should be removed.
        path: std::path::PathBuf,
        /// Report what would be deleted without deleting anything.
        #[arg(long)]
        dry_run: bool,
        /// Emit a schema-versioned JSON document.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum NodeCommand {
    /// Plan or apply migration of global npm packages between Nodes or into the shared prefix.
    MigratePackages {
        /// Source managed Node version.
        #[arg(long)]
        from: String,
        /// Target managed Node version.
        #[arg(
            long,
            required_unless_present = "to_global",
            conflicts_with = "to_global"
        )]
        to: Option<String>,
        /// Move packages into osdk's shared npm prefix instead of another Node.
        #[arg(long)]
        to_global: bool,
        /// Select source packages. Replaces shared versions unless --keep-shared is set.
        #[arg(long, value_name = "NAME", requires = "to_global")]
        package: Vec<String>,
        /// Keep selected shared packages and remove only their old Node-local copies.
        #[arg(long, requires_all = ["to_global", "package"], conflicts_with = "allow_scripts")]
        keep_shared: bool,
        /// Allow npm lifecycle scripts, including dependencies, for selected shared migrations.
        #[arg(long, requires_all = ["to_global", "package"])]
        allow_scripts: bool,
        /// Apply the plan. Without this flag, no packages are changed.
        #[arg(long)]
        apply: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum PythonCommand {
    /// Find managed, PATH, and system Python interpreters.
    Find {
        /// Optional Python request, e.g. `pypy-3.11` or `3.14+freethreaded`.
        request: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum AndroidCommand {
    /// Inspect and record Android SDK license acceptance.
    Licenses {
        #[command(subcommand)]
        command: AndroidLicensesCommand,
    },
    /// Inspect and repair the shared SDK root Google's tools read.
    SdkRoot {
        #[command(subcommand)]
        command: AndroidSdkRootCommand,
    },
    /// Manage Android virtual devices without going through avdmanager.
    Avd {
        #[command(subcommand)]
        command: AndroidAvdCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum AndroidSdkRootCommand {
    /// Print the shared SDK root and what each expected entry resolves to.
    Show,
    /// Rewrite the `package.xml` index for every installed package.
    ///
    /// Google's tools discover packages by parsing that file rather than by
    /// asking a manager, so a package installed before osdk wrote it stays
    /// invisible to `avdmanager` until this runs.
    Repair,
}

#[derive(Debug, Subcommand)]
pub enum AndroidAvdCommand {
    /// List the virtual devices osdk manages.
    List,
    /// Create a virtual device from an installed system image.
    Create {
        /// Name for the new device, e.g. `pixel-35`.
        name: String,
        /// Installed system image, e.g. `android-35;google_apis;x86_64`.
        #[arg(long, value_name = "IMAGE")]
        image: String,
        /// Replace an existing device of the same name.
        #[arg(long)]
        force: bool,
        /// Size of the userdata partition, e.g. `8G`.
        #[arg(long, value_name = "SIZE")]
        data_size: Option<String>,
        /// Size of the emulated SD card, e.g. `512M`.
        #[arg(long, value_name = "SIZE")]
        sdcard_size: Option<String>,
    },
    /// Delete a virtual device.
    Delete {
        /// Name of the device to remove.
        name: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum AndroidLicensesCommand {
    /// Print the full agreement text a package requires, without installing.
    Show {
        /// Tool request, e.g. `android-ndk@29.0.14206865`.
        tool: String,
        /// Print only the license id and digest instead of the full text.
        #[arg(long)]
        digest_only: bool,
    },
    /// List which licenses are currently recorded as accepted.
    Status,
    /// Merge recorded acceptances into an SDK root for Gradle to reuse.
    Export {
        /// Destination SDK root whose `licenses/` directory receives the records.
        #[arg(long, value_name = "DIR")]
        sdk_root: std::path::PathBuf,
    },
}

#[derive(Debug, Subcommand)]
pub enum ModelCommand {
    /// Declare a project model without downloading it; add --sync to materialize it now.
    Use {
        /// Local logical name for the model.
        name: String,
        /// Provider reference, e.g. hf:Qwen/Qwen2.5-7B-Instruct@main.
        reference: String,
        /// Override the provider endpoint.
        #[arg(long)]
        endpoint: Option<String>,
        /// Include files matching a glob (repeatable).
        #[arg(long)]
        include: Vec<String>,
        /// Exclude files matching a glob (repeatable).
        #[arg(long)]
        exclude: Vec<String>,
        /// Optional format or quantization label.
        #[arg(long)]
        variant: Option<String>,
        /// Semantic role of the model bytes.
        #[arg(long)]
        kind: Option<osdk_core::model::ModelKind>,
        /// Architecture/ecosystem family, e.g. sdxl or flux.
        #[arg(long)]
        family: Option<String>,
        /// Upstream/base-model lineage chosen by the caller.
        #[arg(long)]
        derived_from: Option<String>,
        /// Declare one consumer view for this model.
        #[arg(long)]
        view: Option<osdk_core::model::view::ViewKind>,
        /// View profile used with --view.
        #[arg(long, default_value = "default")]
        profile: String,
        /// Repo-prefix to category mapping used with --view (repeatable).
        #[arg(long, requires = "view")]
        map: Vec<String>,
        /// Materialize only this model after updating osdk.toml.
        #[arg(long)]
        sync: bool,
    },
    /// Import a local file or directory into an immutable snapshot without declaring or locking it.
    Import {
        /// Local logical name for the imported model.
        name: String,
        /// Existing local file or directory to import.
        path: std::path::PathBuf,
        /// Snapshot-relative destination for a single file.
        #[arg(long, value_name = "PATH")]
        target_path: Option<String>,
        /// Optional format or quantization label.
        #[arg(long)]
        variant: Option<String>,
        /// Semantic role of the model bytes.
        #[arg(long)]
        kind: Option<osdk_core::model::ModelKind>,
        /// Architecture/ecosystem family, e.g. sdxl or flux.
        #[arg(long)]
        family: Option<String>,
        /// Upstream/base-model lineage chosen by the caller.
        #[arg(long)]
        derived_from: Option<String>,
        /// Render one consumer view after import.
        #[arg(long)]
        view: Option<osdk_core::model::view::ViewKind>,
        /// View profile used with --view.
        #[arg(long, default_value = "default")]
        profile: String,
        /// Snapshot-prefix to category mapping used with --view (repeatable).
        #[arg(long, requires = "view")]
        map: Vec<String>,
        /// Emit a schema-versioned JSON document.
        #[arg(long)]
        json: bool,
    },
    /// Remove this project's model declaration and references, and clean up unused snapshots.
    Unuse {
        /// Local logical name to stop declaring.
        name: String,
        /// Keep local snapshot bytes after removing project intent and lock state.
        #[arg(long)]
        keep_snapshot: bool,
    },
    /// Materialize declared models: resolve declarations, update the lock, and replay it.
    ///
    /// The no-argument way to fetch a whole project's models. Each `[models]`
    /// declaration applicable to this platform is compared against the lock: one
    /// the lock does not describe is pulled and locked, and one whose `source` or
    /// `variant` no longer matches the lock is re-pulled and its entry rewritten.
    /// Everything the lock already describes is then replayed, and a snapshot
    /// already present and verifying is skipped rather than re-downloaded. So a
    /// `[models]` entry added or edited by hand is picked up here without a
    /// separate the old direct pull path.
    ///
    /// This is the counterpart to `install` for tools, but a separate verb:
    /// `install` deliberately does not fetch models, because weights are far too
    /// large to download as a side effect of installing tools.
    Sync {
        /// Limit synchronization to one logical model name.
        name: Option<String>,
        /// Remove unused snapshots previously synced by this project.
        ///
        /// Off by default: pruning deletes materialized weights, which are large
        /// and slow to re-fetch, so it is opt-in rather than a side effect of
        /// syncing.
        #[arg(long, conflicts_with = "name")]
        prune: bool,
        /// Report what would change without downloading or deleting anything.
        #[arg(long)]
        dry_run: bool,
        /// Emit one schema-versioned JSON object per line on stdout.
        #[arg(long)]
        jsonl: bool,
    },
    /// List locally materialized model snapshots.
    List {
        /// Emit a schema-versioned JSON document.
        #[arg(long)]
        json: bool,
    },
    /// Show one locally materialized model snapshot.
    Show {
        name: String,
        /// Emit a schema-versioned JSON document.
        #[arg(long)]
        json: bool,
    },
    /// Print the current local snapshot path.
    Path {
        name: String,
        /// Print the stable `current` path instead of the hashed snapshot path.
        ///
        /// The snapshot directory name embeds a content hash that covers the file
        /// selection, so it changes whenever `--include`/`--exclude` or the
        /// revision changes. Use this when the path is going into something that
        /// keeps it: a ComfyUI `extra_model_paths.yaml`, a llama.cpp `-m`, a
        /// script.
        #[arg(long)]
        stable: bool,
        /// Emit a schema-versioned JSON document.
        #[arg(long)]
        json: bool,
    },
    /// Verify all files in a local snapshot.
    Verify {
        name: String,
        /// Emit a schema-versioned JSON document.
        #[arg(long)]
        json: bool,
    },
    /// Delete all local snapshots by name and report projects still referencing them.
    Remove { name: String },
    /// Manage provider environment exported by shell activation.
    Env {
        #[command(subcommand)]
        command: ModelEnvCommand,
    },
    /// Render and manage consumer-shaped views over materialized models.
    View {
        #[command(subcommand)]
        command: ModelViewCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum ModelViewCommand {
    /// Add a materialized model to a consumer view and (re)render it.
    Add {
        /// Consumer shape: comfyui | hf-cache.
        kind: osdk_core::model::view::ViewKind,
        /// Logical model name (materialized by `model sync` or `model import`).
        model: String,
        /// View profile; defaults to `default`.
        #[arg(long, default_value = "default")]
        profile: String,
        /// Explicit repo-prefix -> category mapping (repeatable), e.g.
        /// `--map unet/=diffusion_models`.
        #[arg(long)]
        map: Vec<String>,
    },
    /// List views and the models rendered into them.
    List {
        /// Emit a schema-versioned JSON document.
        #[arg(long)]
        json: bool,
    },
    /// Print a view root path (stable across pulls) for a consumer config.
    Path {
        kind: osdk_core::model::view::ViewKind,
        #[arg(long, default_value = "default")]
        profile: String,
        /// Emit a schema-versioned JSON document.
        #[arg(long)]
        json: bool,
    },
    /// Re-render views from current memberships and current snapshots.
    Rebuild {
        /// Limit to one consumer shape.
        kind: Option<osdk_core::model::view::ViewKind>,
    },
    /// Remove a model from a view, or the whole view profile.
    Remove {
        kind: osdk_core::model::view::ViewKind,
        #[arg(long, default_value = "default")]
        profile: String,
        /// Remove only this model; omit to remove the whole profile.
        #[arg(long)]
        model: Option<String>,
    },
    /// Write or print the consumer config fragment for a rendered view.
    ///
    /// For ComfyUI this is an `extra_model_paths.yaml` section with a unique
    /// key and no `is_default`. With `--to` it is merged into a source-edition
    /// yaml; without it the fragment is printed (for Desktop, add the printed
    /// root once in its Storage UI -- osdk never writes Desktop settings.json).
    Export {
        kind: osdk_core::model::view::ViewKind,
        #[arg(long, default_value = "default")]
        profile: String,
        /// Merge the fragment into this yaml file (source-edition ComfyUI).
        #[arg(long)]
        to: Option<String>,
    },
    /// Report unclassified files and the link modes a view used.
    Doctor {
        kind: osdk_core::model::view::ViewKind,
        #[arg(long, default_value = "default")]
        profile: String,
        /// Emit a schema-versioned JSON document.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ModelEnvCommand {
    /// Persistently export provider endpoint/cache variables.
    Enable {
        /// Provider to enable; omit to enable both.
        provider: Option<osdk_core::model::ProviderId>,
        /// Override provider variables already set by the user.
        #[arg(long)]
        force: bool,
    },
    /// Stop exporting provider variables and restore original values.
    Disable {
        /// Provider to disable; omit to disable both.
        provider: Option<osdk_core::model::ProviderId>,
    },
    /// Show persisted adapter state and the variables it would export.
    List,
}

#[derive(Debug, Subcommand)]
pub enum SkillsCommand {
    /// Install a skill from a source into one or more agents.
    Add {
        /// Source: `github:owner/repo`, `owner/repo`, a github.com URL, or a
        /// local path. P0 resolves GitHub and local sources.
        source: String,
        /// When the repository holds several skills, install these by name
        /// (repeatable). Omit to install the single skill a repo/dir root holds.
        #[arg(short = 's', long = "skill", value_name = "NAME")]
        skills: Vec<String>,
        /// Target agents (repeatable). Defaults to `[skills].default_agents`, or
        /// prompts when none is configured.
        #[arg(short = 'a', long = "agent", value_name = "ID")]
        agents: Vec<String>,
        /// Use the user-level scope, overriding `[skills].scope`.
        #[arg(short, long)]
        global: bool,
        /// Copy the skill into each agent directory instead of linking it.
        #[arg(long)]
        copy: bool,
        /// Version selector for a GitHub source, e.g. `branch:main` or a commit.
        #[arg(long, value_name = "REF")]
        r#ref: Option<String>,
        /// List the skills a source offers without installing anything.
        #[arg(short, long)]
        list: bool,
        /// Do not record the install in osdk.lock.
        #[arg(long = "no-lock")]
        no_lock: bool,
    },
    /// List locked skills. Project scope also shows unlocked installation paths.
    #[command(alias = "ls")]
    List {
        /// Use the user-level scope, overriding `[skills].scope`.
        #[arg(short, long)]
        global: bool,
    },
    /// Remove an installed skill from its agents.
    #[command(alias = "rm")]
    Remove {
        /// Skill name to remove.
        name: String,
        /// Use the user-level scope, overriding `[skills].scope`.
        #[arg(short, long)]
        global: bool,
        /// Limit removal to these agents (repeatable). Default: every agent that
        /// has it.
        #[arg(short = 'a', long = "agent", value_name = "ID")]
        agents: Vec<String>,
    },
    /// Reproduce locked skills and install missing declarations from osdk.toml.
    ///
    /// New installs are recorded in the lock. A declaration's `when` filter
    /// also applies to locked skills, whose entries stay available to other platforms.
    /// Confirm before replacing an existing unlocked skill directory. In CI
    /// or without a terminal, pass `--yes` to approve the replacement.
    Sync {
        /// Use the user-level scope, overriding `[skills].scope`.
        #[arg(short, long)]
        global: bool,
    },
    /// Print the staged store path of an installed skill.
    ///
    /// Uses the configured scope, or checks the project then the user lock
    /// when `[skills].scope` is unset.
    Path {
        /// Skill name.
        name: String,
    },
    /// Search GitHub for installable skills (repos containing a SKILL.md).
    ///
    /// Mirrors `npx skills find`: it queries GitHub's public search API
    /// anonymously and only falls back to `GITHUB_TOKEN`/`GH_TOKEN` when it hits
    /// the anonymous rate limit. It never contacts skills.sh. Hits print as
    /// `owner/repo` you can pass straight to `osdk skills add`.
    #[command(alias = "search")]
    Find {
        /// Keywords to search for; omit (with `--owner`) to list an owner's skills.
        query: Vec<String>,
        /// Restrict the search to one GitHub owner (org or user).
        #[arg(long, value_name = "OWNER")]
        owner: Option<String>,
        /// Maximum number of results to show (1-50).
        #[arg(long, default_value_t = 20, value_name = "N")]
        limit: u8,
    },
    /// Update installed skills to the latest resolution of their source.
    ///
    /// For an already locked skill, `sync` reproduces the commit the lock records,
    /// while `update` re-resolves the configured branch/tag (or the default
    /// branch) and rewrites the lock. Set `rev:<commit>` to pin a skill, or
    /// change it to select another commit at the next update. A bare commit
    /// stored as an installation snapshot follows the default branch.
    /// Bulk updates skip skills whose `when` excludes the current platform.
    /// Naming an excluded skill returns an error that describes the filter.
    Update {
        /// Skills to update by name; omit to update all.
        skills: Vec<String>,
        /// Use the user-level scope, overriding `[skills].scope`.
        #[arg(short, long)]
        global: bool,
    },
    /// Use one skill without installing it: print its prompt, or start an agent.
    ///
    /// With no `--agent`, the generated prompt is written to stdout (pipe it,
    /// e.g. `osdk skills use owner/repo | claude`). With `--agent`, that agent is
    /// started interactively with the prompt.
    Use {
        /// Source: `github:owner/repo`, `owner/repo`, a github.com URL, or a local path.
        source: String,
        /// When the repo holds several skills, pick one by name.
        #[arg(short = 's', long = "skill", value_name = "NAME")]
        skill: Option<String>,
        /// Start this agent interactively with the generated prompt.
        #[arg(short = 'a', long = "agent", value_name = "ID")]
        agent: Option<String>,
        /// Version selector for a GitHub source, e.g. `branch:main` or a commit.
        #[arg(long, value_name = "REF")]
        r#ref: Option<String>,
    },
    /// Create a SKILL.md template to start authoring a skill.
    Init {
        /// Directory to create the skill in; defaults to the current directory.
        name: Option<String>,
    },
    /// List the agents osdk can install skills into, and their directories.
    Agents,
}

#[derive(Debug, Subcommand)]
pub enum RustCommand {
    /// Manage installed rustup components.
    Component {
        #[command(subcommand)]
        command: RustItemCommand,
    },
    /// Manage installed rustup targets.
    Target {
        #[command(subcommand)]
        command: RustItemCommand,
    },
    /// Check updates and repair osdk markers from isolated rustup state.
    Check {
        /// Repair stale or missing osdk marker directories.
        #[arg(long)]
        repair: bool,
    },
    /// Explicitly import or export rustup directory overrides.
    Override {
        #[command(subcommand)]
        command: RustOverrideCommand,
    },
    /// Manage linked/custom Rust toolchains.
    Toolchain {
        #[command(subcommand)]
        command: RustToolchainCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum RustItemCommand {
    /// Install a component or target.
    Add {
        name: String,
        #[arg(long, default_value = "stable")]
        toolchain: String,
    },
    /// Uninstall a component or target.
    Remove {
        name: String,
        #[arg(long, default_value = "stable")]
        toolchain: String,
    },
    /// List installed and available components or targets.
    List {
        #[arg(long, default_value = "stable")]
        toolchain: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum RustOverrideCommand {
    /// Import a rustup directory override into the nearest osdk project config at or above PATH.
    ///
    /// PATH defaults to the current directory. The command can write to an externally bound
    /// project config. It fails if no project config is found.
    Import { path: Option<std::path::PathBuf> },
    /// Export the active osdk Rust pin as an explicit rustup override.
    Export { path: Option<std::path::PathBuf> },
}

#[derive(Debug, Subcommand)]
pub enum RustToolchainCommand {
    /// Link a local toolchain path under an osdk/rustup name.
    Link {
        name: String,
        path: std::path::PathBuf,
    },
}

#[derive(Debug, Subcommand)]
pub enum CacheCommand {
    /// Fetch a SHA-256 pinned HTTPS data file without installing or executing it.
    Fetch {
        /// Public HTTPS URL, including GitHub release download links.
        url: String,
        /// Expected SHA-256 (64 hex digits).
        #[arg(long)]
        sha256: String,
        /// File to keep outside the cache. Existing files must already match.
        #[arg(short, long)]
        output: std::path::PathBuf,
    },
    /// Report download-cache usage and its effective retention policy.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Reclaim registered download copies by policy; active/recent entries are protected.
    Trim {
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    /// Print the shared cache directories.
    Dir,
    /// Print the downstream package-manager cache redirections.
    Env,
    /// Remove downloaded archives and the uv/pip caches (keeps the CAS store + installs).
    Clean,
    /// Drop only the cache entries nothing references any more.
    ///
    /// Unlike `clean`, this keeps whatever the installed environments still
    /// point at: uv hardlinks its unpacked wheels into every venv, so those
    /// objects are live even though they sit in the cache. Measured on a
    /// populated cache, `prune` reported "no unused entries" and left
    /// `archive-v0` byte-for-byte intact, while `clean` deletes it and forces
    /// every environment to download again.
    ///
    /// No preview mode: `uv cache prune` has none, and osdk will not approximate
    /// one by guessing at what uv would consider dangling.
    Prune,
}

#[derive(Debug, Subcommand)]
pub enum PkgCommand {
    /// Report which system package managers this host has, and their state.
    ///
    /// Read-only: it runs a couple of query commands and installs nothing.
    Doctor {
        /// Emit the report as JSON.
        ///
        /// The schema is versioned and locale-independent, unlike the
        /// managers' own output.
        #[arg(long)]
        json: bool,
    },

    /// Report the host against package entries in `[sys.pkg]`.
    ///
    /// Read-only: it queries what is installed and compares, installing nothing.
    /// Invalid package keys are reported and cause exit 1.
    Status {
        /// Exit non-zero when a requested package is absent. For CI.
        #[arg(long)]
        missing: bool,
        /// Emit the report as JSON.
        #[arg(long)]
        json: bool,
    },

    /// Show which packages would be installed, without installing them.
    ///
    /// Invalid package keys cause exit 1 before any package manager is queried.
    Plan {
        /// Emit the plan as JSON.
        #[arg(long)]
        json: bool,
        /// Exit 2 when the plan would change something, 0 when it would not, or 1 on error.
        ///
        /// For pipelines that branch on whether work is pending.
        #[arg(long)]
        detailed_exitcode: bool,
    },

    /// Install the packages `[sys.pkg]` asks for and the host lacks.
    ///
    /// The only package command that changes the system. Packages already
    /// present are left exactly as they are -- including at another version,
    /// since the configured version is a wish for install time, not a lock.
    /// Invalid package keys cause exit 1 before any package manager is queried.
    Apply {
        /// Print what would be installed and exit.
        #[arg(long)]
        dry_run: bool,
        /// Proceed without the confirmation prompt.
        #[arg(long)]
        yes: bool,
        /// Emit the outcome as JSON.
        #[arg(long)]
        json: bool,
    },

    /// Inspect mirrors for a system package manager's sources.
    Mirrors {
        #[command(subcommand)]
        command: PkgMirrorsCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum PkgMirrorsCommand {
    /// Measure each known mirror and rank them, fastest first.
    ///
    /// Only measures. Nothing is configured, and the host's package manager is
    /// not touched.
    Test {
        /// Which manager's mirrors to measure.
        #[arg(long, value_enum, value_name = "MANAGER", default_value = "winget")]
        manager: PkgManagerArg,
        /// Emit the measurements as JSON.
        #[arg(long)]
        json: bool,
    },

    /// Register the fastest mirror into the package manager's configuration.
    ///
    /// Unlike the rest of `osdk pkg`, this changes machine-wide state and needs
    /// administrator rights. A winget mirror cannot be added alongside the
    /// built-in source, so applying replaces the source named `winget` and the
    /// official endpoint is no longer registered; `--dry-run` shows the exact
    /// commands, the costs, and the rollback before anything runs.
    Apply {
        /// Which manager to configure.
        #[arg(long, value_enum, value_name = "MANAGER", default_value = "winget")]
        manager: PkgManagerArg,
        /// Print the plan and exit without changing anything.
        #[arg(long)]
        dry_run: bool,
        /// Confirm the plan whose fingerprint this is.
        ///
        /// Required for a first apply. The fingerprint covers the sources
        /// registered when the plan was built, so a plan is refused once that
        /// state has changed underneath it.
        #[arg(long, value_name = "FINGERPRINT")]
        accept_plan: Option<String>,
        /// Emit the plan or the outcome as JSON.
        #[arg(long)]
        json: bool,
    },
}

/// How `osdk env` writes the environment.
///
/// `dotenv` and `json` carry the complete `PATH`, since their consumers cannot
/// reference the existing one; the shell formats prepend to it instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum EnvFormat {
    Dotenv,
    Json,
    Bash,
    Zsh,
    Fish,
    Powershell,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "kebab-case")]
pub enum PkgManagerArg {
    Winget,
}

#[derive(Debug, Subcommand)]
pub enum ContainerCommand {
    /// Pull an image through one selected native runtime.
    Pull {
        /// Canonical OCI image reference to pull.
        #[arg(value_name = "IMAGE")]
        image: osdk_core::container::ImageReference,
        /// Runtime selector; defaults to the effective container configuration.
        #[arg(long, value_enum, value_name = "RUNTIME")]
        runtime: Option<ContainerRuntimeArg>,
        /// Optional OCI platform: OS/ARCH[/VARIANT].
        #[arg(long, value_name = "PLATFORM")]
        platform: Option<osdk_core::container::OciPlatform>,
        /// Explicit containerd daemon address; must be paired with --namespace.
        #[arg(long, value_name = "ADDRESS", requires = "namespace")]
        address: Option<String>,
        /// Explicit containerd namespace; must be paired with --address.
        #[arg(long, value_name = "NAMESPACE", requires = "address")]
        namespace: Option<String>,
    },
    /// Preview or execute one narrowly scoped native prune.
    Prune {
        /// Native cache owner to target.
        #[arg(long, value_enum, value_name = "RUNTIME", required = true)]
        runtime: ContainerPruneRuntimeArg,
        /// Exact native state category to prune.
        #[arg(long, value_enum, value_name = "SCOPE", required = true)]
        scope: ContainerPruneScopeArg,
        /// Docker context to discover and bind into the preview.
        #[arg(long, value_name = "NAME")]
        context: Option<String>,
        /// Buildx builder to discover and bind into the preview.
        #[arg(long, value_name = "NAME")]
        builder: Option<osdk_core::container::BuildxBuilderSelector>,
        /// Execute the displayed preview after confirmation.
        #[arg(long, requires = "accept_preview")]
        execute: bool,
        /// Accept exactly this previously displayed preview identity.
        #[arg(long, value_name = "SHA256_ID", requires = "execute")]
        accept_preview: Option<String>,
        /// Emit the preview as deterministic, schema-versioned JSON.
        #[arg(long, conflicts_with = "execute")]
        json: bool,
    },
    /// Diagnose the selected native runtime and Buildx builder.
    Doctor {
        /// Runtime selector; defaults to the effective container configuration.
        #[arg(long, value_enum, value_name = "RUNTIME")]
        runtime: Option<ContainerRuntimeArg>,
        /// Buildx builder name; defaults to the effective container configuration.
        #[arg(long, value_name = "NAME")]
        builder: Option<osdk_core::container::BuildxBuilderSelector>,
        /// Emit deterministic, schema-versioned JSON.
        #[arg(long)]
        json: bool,
        /// Exit nonzero unless every inspected component is healthy.
        #[arg(long)]
        check: bool,
    },
    /// Inspect caches owned by native container components.
    Cache {
        #[command(subcommand)]
        command: ContainerCacheCommand,
    },
    /// Test an OCI registry and its configured or built-in mirrors anonymously.
    Registry {
        #[command(subcommand)]
        command: ContainerRegistryCommand,
    },
    /// Benchmark, plan, and apply native mirror configuration changes.
    Mirrors {
        #[command(subcommand)]
        command: ContainerMirrorsCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum ContainerCacheCommand {
    /// Report aggregate native cache usage without scanning private stores.
    Status {
        /// Runtime/cache owner; defaults to the effective container configuration.
        #[arg(long, value_enum, value_name = "RUNTIME")]
        runtime: Option<ContainerCacheRuntimeArg>,
        /// Buildx builder name; defaults to the effective container configuration.
        #[arg(long, value_name = "NAME")]
        builder: Option<osdk_core::container::BuildxBuilderSelector>,
        /// Emit deterministic, schema-versioned JSON.
        #[arg(long)]
        json: bool,
        /// Exit nonzero unless cache status is available.
        #[arg(long)]
        check: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ContainerRegistryCommand {
    /// Test registry API access, an optional image, and configured mirrors.
    Test {
        /// Upstream registry host with an optional port.
        #[arg(value_name = "REGISTRY")]
        registry: String,
        /// Optional OCI image reference for manifest and bounded blob checks.
        #[arg(long, value_name = "IMAGE")]
        image: Option<osdk_core::container::ImageReference>,
        /// Optional OCI platform: OS/ARCH[/VARIANT].
        #[arg(long, value_name = "PLATFORM")]
        platform: Option<osdk_core::container::OciPlatform>,
        /// Emit schema-versioned JSON; live timing fields vary between runs.
        #[arg(long)]
        json: bool,
        /// Exit nonzero unless the aggregate Registry diagnostic is healthy.
        #[arg(long)]
        check: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ContainerMirrorsCommand {
    /// Plan one registry's native mirror configuration without writing it.
    Plan {
        /// Registry whose configured mirror policy should be planned.
        #[arg(value_name = "REGISTRY")]
        registry: String,
        /// Native control plane to inspect and plan for.
        #[arg(long, value_enum, value_name = "RUNTIME", required = true)]
        runtime: ContainerMirrorRuntimeArg,
        /// Buildx builder name; defaults to the effective container configuration.
        #[arg(long, value_name = "NAME")]
        builder: Option<osdk_core::container::BuildxBuilderSelector>,
        /// Explicit Docker daemon JSON or BuildKit TOML input path.
        #[arg(long, value_name = "PATH")]
        native_config: Option<std::path::PathBuf>,
        /// Explicit main containerd TOML input path when config_path is absent.
        #[arg(long, value_name = "PATH")]
        containerd_main_config: Option<std::path::PathBuf>,
        /// Emit deterministic, schema-versioned JSON.
        #[arg(long)]
        json: bool,
    },
    /// Benchmark mirrors, confirm the resulting plan, and atomically write it.
    Apply {
        /// Registry whose configured or built-in mirror policy should be applied.
        #[arg(value_name = "REGISTRY")]
        registry: String,
        /// Native control plane to inspect and configure.
        #[arg(long, value_enum, value_name = "RUNTIME", required = true)]
        runtime: ContainerMirrorRuntimeArg,
        /// Buildx builder name; defaults to the effective container configuration.
        #[arg(long, value_name = "NAME")]
        builder: Option<osdk_core::container::BuildxBuilderSelector>,
        /// Exact Docker daemon JSON, containerd hosts.toml, or BuildKit TOML path.
        #[arg(long, value_name = "PATH", required = true)]
        native_config: std::path::PathBuf,
        /// Explicit main containerd TOML input path when config_path is absent.
        #[arg(long, value_name = "PATH")]
        containerd_main_config: Option<std::path::PathBuf>,
        /// OCI image used for manifest-equivalence and bounded layer benchmarking.
        #[arg(long, value_name = "IMAGE")]
        image: Option<osdk_core::container::ImageReference>,
        /// Optional OCI platform: OS/ARCH[/VARIANT].
        #[arg(long, value_name = "PLATFORM")]
        platform: Option<osdk_core::container::OciPlatform>,
        /// Required with --yes; must equal the plan generated in this invocation.
        #[arg(long, value_name = "SHA256", conflicts_with = "dry_run")]
        accept_plan: Option<String>,
        /// Benchmark and emit the resulting plan without prompting or writing.
        #[arg(long)]
        dry_run: bool,
        /// Emit schema-versioned JSON; live benchmark timing fields vary.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ContainerRuntimeArg {
    Auto,
    Docker,
    Containerd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ContainerCacheRuntimeArg {
    Auto,
    Docker,
    Containerd,
    Buildkit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ContainerMirrorRuntimeArg {
    Docker,
    Containerd,
    Buildkit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ContainerPruneRuntimeArg {
    Docker,
    Buildkit,
    Containerd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ContainerPruneScopeArg {
    Images,
    BuildCache,
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[test]
    fn parses_config_migration_scope_and_preview() {
        let cli =
            Cli::try_parse_from(["osdk", "config", "migrate", "--dry-run", "--global"]).unwrap();
        let Command::Config {
            command: ConfigCommand::Migrate { dry_run, global },
        } = cli.command
        else {
            panic!("expected config migrate");
        };
        assert!(dry_run);
        assert!(global);
    }

    #[test]
    fn cache_fetch_requires_digest_and_destination() {
        let base = ["osdk", "cache", "fetch", "https://example.org/data.img"];
        let digest = "a".repeat(64);
        assert!(Cli::try_parse_from(base).is_err());
        assert!(Cli::try_parse_from(base.into_iter().chain(["--sha256", &digest])).is_err());
        assert!(Cli::try_parse_from(base.into_iter().chain(["--output", "data.img"])).is_err());
        let cli = Cli::try_parse_from(base.into_iter().chain([
            "--sha256",
            &digest,
            "--output",
            "data.img",
            "--offline",
        ]))
        .unwrap();
        assert!(cli.global.offline);
        assert!(matches!(
            cli.command,
            Command::Cache {
                command: CacheCommand::Fetch { .. }
            }
        ));
    }

    #[test]
    fn parses_container_registry_test_arguments() {
        let cli = Cli::try_parse_from([
            "osdk",
            "container",
            "registry",
            "test",
            "docker.io",
            "--image",
            "ubuntu:24.04",
            "--platform",
            "linux/x86_64",
            "--json",
            "--check",
        ])
        .unwrap();
        let Command::Container {
            command:
                ContainerCommand::Registry {
                    command:
                        ContainerRegistryCommand::Test {
                            registry,
                            image,
                            platform,
                            json,
                            check,
                        },
                },
        } = cli.command
        else {
            panic!("unexpected command");
        };
        assert_eq!(registry, "docker.io");
        assert_eq!(image.unwrap().to_string(), "docker.io/library/ubuntu:24.04");
        assert_eq!(platform.unwrap().to_string(), "linux/amd64");
        assert!(json);
        assert!(check);
    }

    #[test]
    fn parses_native_pull_and_narrow_prune_arguments() {
        let pull = Cli::try_parse_from([
            "osdk",
            "container",
            "pull",
            "ubuntu:24.04",
            "--runtime",
            "auto",
            "--platform",
            "Linux/X64",
        ])
        .unwrap();
        let Command::Container {
            command:
                ContainerCommand::Pull {
                    image,
                    runtime,
                    platform,
                    address,
                    namespace,
                },
        } = pull.command
        else {
            panic!("unexpected command");
        };
        assert_eq!(image.to_string(), "docker.io/library/ubuntu:24.04");
        assert_eq!(runtime, Some(ContainerRuntimeArg::Auto));
        assert_eq!(platform.unwrap().to_string(), "linux/amd64");
        assert!(address.is_none());
        assert!(namespace.is_none());

        let prune = Cli::try_parse_from([
            "osdk",
            "container",
            "prune",
            "--runtime",
            "docker",
            "--scope",
            "images",
            "--context",
            "team",
        ])
        .unwrap();
        let Command::Container {
            command:
                ContainerCommand::Prune {
                    runtime,
                    scope,
                    context,
                    builder: _,
                    execute,
                    accept_preview,
                    json,
                },
        } = prune.command
        else {
            panic!("unexpected command");
        };
        assert_eq!(runtime, ContainerPruneRuntimeArg::Docker);
        assert_eq!(scope, ContainerPruneScopeArg::Images);
        assert_eq!(context.as_deref(), Some("team"));
        assert!(!execute);
        assert!(accept_preview.is_none());
        assert!(!json);

        assert!(Cli::try_parse_from([
            "osdk",
            "container",
            "prune",
            "--runtime",
            "docker",
            "--scope",
            "images",
            "--execute",
            "--accept-preview",
            "sha256:preview",
            "--json",
        ])
        .is_err());
    }

    #[test]
    fn containerd_pull_selectors_are_paired() {
        for arguments in [
            vec![
                "osdk",
                "container",
                "pull",
                "alpine:3",
                "--runtime",
                "containerd",
                "--address",
                "unix:///run/containerd/containerd.sock",
            ],
            vec![
                "osdk",
                "container",
                "pull",
                "alpine:3",
                "--runtime",
                "containerd",
                "--namespace",
                "default",
            ],
        ] {
            assert!(Cli::try_parse_from(arguments).is_err());
        }
    }

    #[test]
    fn native_prune_execution_requires_an_accepted_preview_id() {
        let missing = Cli::try_parse_from([
            "osdk",
            "container",
            "prune",
            "--runtime",
            "docker",
            "--scope",
            "images",
            "--execute",
        ])
        .unwrap_err();
        assert!(missing.to_string().contains("--accept-preview"));

        let detached = Cli::try_parse_from([
            "osdk",
            "container",
            "prune",
            "--runtime",
            "buildkit",
            "--scope",
            "build-cache",
            "--accept-preview",
            "sha256:abc",
        ])
        .unwrap_err();
        assert!(detached.to_string().contains("--execute"));
    }

    #[test]
    fn mirror_plan_requires_an_explicit_runtime() {
        let error =
            Cli::try_parse_from(["osdk", "container", "mirrors", "plan", "docker.io"]).unwrap_err();
        assert!(error.to_string().contains("--runtime"));

        let cli = Cli::try_parse_from([
            "osdk",
            "container",
            "mirrors",
            "plan",
            "docker.io",
            "--runtime",
            "buildkit",
            "--builder",
            "team-builder",
            "--native-config",
            "buildkitd.toml",
            "--json",
        ])
        .unwrap();
        let Command::Container {
            command:
                ContainerCommand::Mirrors {
                    command:
                        ContainerMirrorsCommand::Plan {
                            registry,
                            runtime,
                            builder,
                            native_config,
                            json,
                            ..
                        },
                },
        } = cli.command
        else {
            panic!("unexpected command");
        };
        assert_eq!(registry, "docker.io");
        assert_eq!(runtime, ContainerMirrorRuntimeArg::Buildkit);
        assert_eq!(builder.unwrap().to_string(), "team-builder");
        assert_eq!(
            native_config.unwrap(),
            std::path::PathBuf::from("buildkitd.toml")
        );
        assert!(json);
    }

    #[test]
    fn parses_unattended_mirror_apply_arguments_and_allows_interactive_apply() {
        let cli = Cli::try_parse_from([
            "osdk",
            "--yes",
            "container",
            "mirrors",
            "apply",
            "docker.io",
            "--runtime",
            "docker",
            "--native-config",
            "daemon.json",
            "--accept-plan",
            "sha256:example",
            "--json",
        ])
        .unwrap();
        let Command::Container {
            command:
                ContainerCommand::Mirrors {
                    command:
                        ContainerMirrorsCommand::Apply {
                            registry,
                            runtime,
                            native_config,
                            accept_plan,
                            dry_run,
                            json,
                            ..
                        },
                },
        } = cli.command
        else {
            panic!("unexpected command");
        };
        assert_eq!(registry, "docker.io");
        assert_eq!(runtime, ContainerMirrorRuntimeArg::Docker);
        assert_eq!(native_config, std::path::PathBuf::from("daemon.json"));
        assert_eq!(accept_plan.as_deref(), Some("sha256:example"));
        assert!(!dry_run);
        assert!(json);

        let cli = Cli::try_parse_from([
            "osdk",
            "container",
            "mirrors",
            "apply",
            "docker.io",
            "--runtime",
            "docker",
            "--native-config",
            "daemon.json",
        ])
        .unwrap();
        assert!(!cli.global.yes);
        let Command::Container {
            command:
                ContainerCommand::Mirrors {
                    command: ContainerMirrorsCommand::Apply { accept_plan, .. },
                },
        } = cli.command
        else {
            panic!("unexpected command");
        };
        assert!(accept_plan.is_none());
    }
}

/// Shells `osdk completions` can generate for.
///
/// Mirrors `clap_complete::Shell`, plus the `pwsh` spelling that
/// `osdk activate pwsh` already accepts: the two commands are set up side by
/// side in one profile, and `completions pwsh` used to be rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum CompletionShell {
    Bash,
    Elvish,
    Fish,
    #[value(alias = "pwsh")]
    Powershell,
    Zsh,
}

impl From<CompletionShell> for clap_complete::Shell {
    fn from(shell: CompletionShell) -> Self {
        match shell {
            CompletionShell::Bash => Self::Bash,
            CompletionShell::Elvish => Self::Elvish,
            CompletionShell::Fish => Self::Fish,
            CompletionShell::Powershell => Self::PowerShell,
            CompletionShell::Zsh => Self::Zsh,
        }
    }
}
