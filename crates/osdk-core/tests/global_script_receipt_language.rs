use std::collections::BTreeMap;

use osdk_core::global_scripts::{
    inspect_osdk_global_packages, render_diagnostic, GlobalDiagnosticContext, GlobalInvocation,
    GlobalInvocationKind, GlobalManagerIdentity, GlobalManagerKind, GlobalPackageLayout,
    GlobalPackageScope, GlobalRequestedPolicy, GlobalScriptPolicy, OsdkInstallPolicy,
};
use osdk_core::i18n::{set_lang, Lang};

// A separate test binary keeps the process-global language out of the parallel
// core unit tests. Inspect the same receipt policy in both languages.
#[test]
fn unknown_receipt_policy_is_localized_without_changing_its_fingerprint() {
    let temp = tempfile::tempdir().unwrap();
    let prefix = temp.path().join("prefix");
    let modules = if cfg!(windows) {
        prefix.join("node_modules")
    } else {
        prefix.join("lib/node_modules")
    };
    let root = modules.join("fixture");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("package.json"),
        r#"{"name":"fixture","version":"1.0.0","scripts":{"postinstall":"node build.js"}}"#,
    )
    .unwrap();
    let context = GlobalDiagnosticContext {
        manager: GlobalManagerIdentity {
            kind: GlobalManagerKind::Npm,
            version: Some("12.1.0".into()),
            executable: temp.path().join("npm"),
        },
        invocation: GlobalInvocation {
            kind: GlobalInvocationKind::Other,
            global: true,
            packages: Vec::new(),
            dry_run: false,
            config_args: Vec::new(),
        },
        cwd: temp.path().to_path_buf(),
        child_env: BTreeMap::new(),
        layout: GlobalPackageLayout::NpmPrefix { prefix },
    };
    let raw = "future-policy:{内测}";
    let reason = format!("unrecognized build policy `{raw}`");
    let policy = OsdkInstallPolicy {
        tool: "npm:fixture".into(),
        requested: GlobalRequestedPolicy::Unknown(reason.clone()),
    };
    set_lang(Lang::En);
    let english = inspect_osdk_global_packages(&context, &policy, &GlobalPackageScope::all());
    let text = render_diagnostic(&english.packages[0]).join("\n");
    assert_eq!(text.matches(&reason).count(), 2, "{text}");

    set_lang(Lang::Zh);
    let chinese = inspect_osdk_global_packages(&context, &policy, &GlobalPackageScope::all());
    let diagnostic = &chinese.packages[0];
    let text = render_diagnostic(diagnostic).join("\n");
    set_lang(Lang::En);
    assert_eq!(
        text.matches(&format!("无法识别构建策略 `{raw}`")).count(),
        2,
        "{text}"
    );
    assert!(!text.contains("unrecognized build policy"), "{text}");
    assert!(matches!(
        &diagnostic.policy,
        GlobalScriptPolicy::Unknown { reason: stored, .. } if stored == &reason
    ));
    assert_eq!(
        english.packages[0].observation_key,
        diagnostic.observation_key
    );
}
