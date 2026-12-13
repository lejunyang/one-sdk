use std::env;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use osdk_core::activate::{render_hook_env, EnvDelta, Shell};

const CYCLES: usize = 30;

pub(super) fn measure() {
    println!("== shell PATH refresh (ms per rendered hook) ==");
    let root = tempfile::tempdir().expect("shell benchmark directory");
    let script = root.path().join("refresh");
    let search_path = env::var_os("PATH").expect("PATH to find benchmark shells");
    for (shell, name, args, unique) in [
        (Shell::Bash, "bash", &["--noprofile", "--norc"][..], false),
        (Shell::Zsh, "zsh", &["-f"][..], false),
        (Shell::Zsh, "zsh", &["-f"][..], true),
        (Shell::Fish, "fish", &["--no-config"][..], false),
    ] {
        let label = if unique { "zsh -U" } else { name };
        let Some(executable) = env::split_paths(&search_path)
            .map(|dir| dir.join(name))
            .find(|file| file.is_file())
        else {
            println!("  {label}: skipped (interpreter unavailable)");
            continue;
        };
        for entries in [20, 60, 200, 500] {
            let mut samples = [0.0; 3];
            for sample in &mut samples {
                let run = |cycles| {
                    std::fs::write(&script, program(shell, entries, cycles, unique))
                        .expect("write shell benchmark");
                    let mut process = Command::new(&executable);
                    process
                        .args(args)
                        .arg(&script)
                        .env_clear()
                        .env("HOME", root.path())
                        .env("XDG_CONFIG_HOME", root.path())
                        .env("LC_ALL", "C.UTF-8");
                    elapsed(&mut process, &executable)
                };
                let startup = run(0);
                let elapsed = run(CYCLES);
                *sample = (elapsed - startup) / (2 * CYCLES) as f64;
            }
            samples.sort_by(f64::total_cmp);
            println!(
                "  {label:<6} {entries:>3} PATH entries  {:>8.3} ms",
                samples[1]
            );
        }
    }
    println!();
}

fn elapsed(process: &mut Command, executable: &Path) -> f64 {
    let started = Instant::now();
    let output = process.output().expect("start benchmark shell");
    let millis = started.elapsed().as_secs_f64() * 1000.0;
    assert!(
        output.status.success() && output.stdout == b"PATH_REFRESH_OK\n",
        "{}: {}\n{}\n{}",
        executable.display(),
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    millis
}

fn program(shell: Shell, entries: usize, cycles: usize, unique: bool) -> String {
    let shim = "/osdk/shims";
    let tool_a = "/osdk/project-a/bin";
    let tool_b = "/osdk/project-b/bin";
    let mut original = (0..entries - 2)
        .map(|index| format!("/existing/tool-{index}/bin"))
        .collect::<Vec<_>>();
    // Start with a second complete A segment, so the hook must count its
    // matches and keep the original in place through A/B refreshes.
    original.extend([shim.into(), tool_a.into()]);
    let unmanaged = original[..original.len() - 2].join(":");
    let original = original.join(":");
    let mut script = String::new();
    for (name, tool) in [("refresh_a", tool_a), ("refresh_b", tool_b)] {
        let hook = render_hook_env(
            shell,
            &EnvDelta {
                path_prepend: vec![shim.into(), tool.into()],
                set_vars: Default::default(),
                unset_vars: Vec::new(),
            },
        );
        script.push_str(&if shell == Shell::Fish {
            format!("function {name}\n{hook}\nend\n")
        } else {
            format!("{name}() {{\n{hook}\n}}\n")
        });
    }
    if unique {
        script.push_str("typeset -U PATH path\n");
    }
    if shell == Shell::Fish {
        script.push_str(&format!("set -gx PATH '{original}'\n"));
    } else {
        script.push_str(&format!("export PATH='{original}'\n"));
    }
    // Both process runs warm up and check the same code. The difference
    // measures only additional hooks, with no CLI calls or shell profiles.
    let (on_failure, marker) = if shell == Shell::Fish {
        ("; or", "$OSDK_ADDED_PATH_MATCH")
    } else {
        (" ||", "${OSDK_ADDED_PATH_MATCH-}")
    };
    let check = |tool, match_count| {
        let (tail, match_count) = if unique {
            let tail = if tool == tool_a {
                unmanaged.clone()
            } else {
                format!("{unmanaged}:{tool_a}")
            };
            (tail, 1)
        } else {
            (original.clone(), match_count)
        };
        let mut check = format!(
            "test \"$PATH\" = '{shim}:{tool}:{tail}'{on_failure} exit 1\n\
             test \"{marker}\" = '1/{match_count}'{on_failure} exit 1\n"
        );
        if unique {
            check.push_str(
                r#"test -n "$OSDK_ZSH_PATH_MOVED" || exit 1
"#,
            );
        }
        check
    };
    script.push_str("refresh_a\n");
    script.push_str(&check(tool_a, 2));
    script.push_str(&"refresh_b\nrefresh_a\n".repeat(cycles));
    script.push_str("refresh_b\n");
    script.push_str(&check(tool_b, 1));
    script.push_str("printf 'PATH_REFRESH_OK\\n'\n");
    script
}
