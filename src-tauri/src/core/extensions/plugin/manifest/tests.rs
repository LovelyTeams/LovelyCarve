use serde_json::json;

use super::*;

fn manifest(body: serde_json::Value) -> Result<PluginManifest> {
    PluginManifest::parse(&test_descriptor(body))
}

/// A descriptor that `test_descriptor` would complete, edited after its
/// hash was computed (as a hand edit of `plugin.json` would be).
fn edited(
    body: serde_json::Value,
    edit: impl FnOnce(&mut serde_json::Value),
) -> Result<PluginManifest> {
    let mut value: serde_json::Value =
        serde_json::from_str(&test_descriptor(body)).expect("descriptor");
    edit(&mut value);
    PluginManifest::parse(&value.to_string())
}

#[test]
fn versions_are_semantic_and_attribution_is_one_line() {
    let described = manifest(json!({
        "version": "1.2.0-rc.1",
        "description": "分析 Linux 系统",
        "publisher": "LovelyTeams",
        "license": "GPL-3.0-only",
    }))
    .expect("described package");
    assert_eq!(
        described.semantic_version().expect("version"),
        semver::Version::parse("1.2.0-rc.1").expect("version")
    );
    assert_eq!(described.description.as_deref(), Some("分析 Linux 系统"));
    assert_eq!(described.publisher.as_deref(), Some("LovelyTeams"));
    assert_eq!(described.license.as_deref(), Some("GPL-3.0-only"));
    for body in [
        json!({"version": "1"}),
        json!({"version": "1.0"}),
        json!({"version": "v1.0.0"}),
        json!({"description": ""}),
        json!({"description": "两行\n说明"}),
        json!({"publisher": "   "}),
    ] {
        assert!(
            matches!(manifest(body.clone()), Err(PluginError::Manifest(_))),
            "{body} must be rejected"
        );
    }
}

#[test]
fn repository_packages_stay_valid() {
    let plugins = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("plugins");
    let path = plugins.join("linuxinfo").join(MANIFEST_FILE);
    if !path.is_file() {
        // plugin.json is written by `just build-plugins`.
        return;
    }
    let linuxinfo = PluginManifest::load(&path).expect("linuxinfo descriptor");
    assert_eq!(linuxinfo.id, "org.lovelycarve.linuxinfo");
    let users = linuxinfo.analyzer("users").expect("users analyzer");
    assert_eq!(users.scope, AnalyzerScope::Target);
    assert!(users.applies_to("os.linux"));
    assert!(!users.applies_to("os.windows"));
    assert_eq!(users.provides, vec!["users"]);
    assert_eq!(users.result_types().collect::<Vec<_>>(), vec!["linux.user"]);
    assert_eq!(linuxinfo.memory_limit().expect("memory"), 1 << 30);
    assert_eq!(linuxinfo.emitted_schemas(users).len(), 2);
}

#[test]
fn older_and_newer_formats_explain_themselves() {
    let Err(PluginError::Manifest(message)) = edited(json!({}), |value| value["format"] = json!(2))
    else {
        panic!("format 2 must be rejected");
    };
    assert!(message.contains("SDK 0.4"), "{message}");
    let Err(PluginError::Manifest(message)) = edited(json!({}), |value| {
        value["format"] = json!(4);
        value["future"] = json!(true);
    }) else {
        panic!("format 4 must be rejected");
    };
    assert!(message.contains("newer LovelyCarve"), "{message}");
    let Err(PluginError::Manifest(message)) = manifest(json!({"requires": {"host": ">=99.0.0"}}))
    else {
        panic!("an unmet host requirement must be rejected");
    };
    assert!(message.contains(">=99.0.0"), "{message}");
    assert!(manifest(json!({"requires": {"host": ">=1.0.0"}})).is_ok());
}

#[test]
fn hand_edits_and_unknown_members_are_refused() {
    let Err(PluginError::Manifest(message)) =
        edited(json!({}), |value| value["name"] = json!("改过"))
    else {
        panic!("an edit after the build must be rejected");
    };
    assert!(message.contains("hash"), "{message}");
    assert!(edited(json!({}), |value| value["typo"] = json!(1)).is_err());
    assert!(edited(json!({}), |value| {
        value.as_object_mut().expect("object").remove("hash");
    })
    .is_err());
}

#[test]
fn analyzer_fields_must_fit_their_target() {
    for body in [
        // Not a target.
        json!({"analyzers": [{"id": "a", "target": "linux"}]}),
        json!({"analyzers": [{"id": "a", "target": "os.Linux"}]}),
        // File runs take no inputs and never start on their own.
        json!({"analyzers": [{"id": "a", "target": "file", "inputs": ["etc/passwd"]}]}),
        json!({"analyzers": [{"id": "a", "target": "file", "trigger": "auto"}]}),
        // Extensions are for file runs.
        json!({"analyzers": [{"id": "a", "target": "os.linux", "extensions": ["db"]}]}),
        // Inputs must be valid patterns.
        json!({"analyzers": [{"id": "a", "target": "os.linux", "inputs": ["../etc"]}]}),
        // Analyzer ids follow the SDK rule.
        json!({"analyzers": [{"id": "Bad-Id", "target": "os.linux"}]}),
        // Duplicate analyzers.
        json!({"analyzers": [{"id": "a", "target": "os.linux"}, {"id": "a", "target": "os.linux"}]}),
        // Options need choices that match their defaults.
        json!({"analyzers": [{"id": "a", "target": "os.linux", "options": [
            {"id": "items", "type": "multi", "label": "子项"}
        ]}]}),
        json!({"analyzers": [{"id": "a", "target": "os.linux", "options": [
            {"id": "mode", "type": "choice", "label": "模式", "choices": [{"id": "fast", "label": "快"}], "default": "slow"}
        ]}]}),
        // Typos are errors.
        json!({"analyzers": [{"id": "a", "target": "os.linux", "triger": "auto"}]}),
        json!({"memory": "1TiB"}),
        json!({"permissions": ["network", "network"]}),
    ] {
        let parsed = try_test_descriptor(body.clone())
            .ok()
            .and_then(|text| PluginManifest::parse(&text).ok());
        assert!(parsed.is_none(), "{body} must be rejected");
    }
}

#[test]
fn targets_are_kinds_without_an_allowlist() {
    let plugin = manifest(json!({
        "analyzers": [
            {"id": "flight", "target": "os.dji"},
            {"id": "backup", "target": "os.ios"},
            {"id": "any", "target": "os.*"},
            // No system reports this family yet: accepted, and never runs.
            {"id": "future", "target": "os.beos"},
            {"id": "profiles", "target": "app.chrome"},
        ],
        "detectors": [{
            "kind": "app.chrome",
            "on": "os.windows",
            "roots": ["Users/*/AppData/Local/Google/Chrome/User Data/*"],
            "markers": ["History"],
            "label": "Chrome {1}/{2}",
        }],
    }))
    .expect("analyzers");
    let flight = plugin.analyzer("flight").expect("flight analyzer");
    assert!(flight.applies_to("os.dji"));
    assert!(!flight.applies_to("os.linux"));
    assert!(plugin
        .analyzer("backup")
        .expect("ios analyzer")
        .applies_to("os.ios"));
    let any = plugin.analyzer("any").expect("any analyzer");
    assert_eq!(any.scope, AnalyzerScope::Target);
    assert!(any.applies_to("os.mikrotik"));
    assert!(!any.applies_to("app.chrome"));
    assert!(plugin.analyzer("future").is_some());
    let profiles = plugin.analyzer("profiles").expect("app analyzer");
    assert_eq!(profiles.scope, AnalyzerScope::Target);
    assert!(profiles.applies_to("app.chrome"));
    assert_eq!(plugin.detectors.len(), 1);
    assert!(plugin.detectors[0].looks_in("os.windows"));

    // Detectors follow the SDK's rules.
    let invalid = try_test_descriptor(json!({"detectors": [{
        "kind": "os.android", "on": "evidence", "roots": ["*"], "label": "x",
    }]}))
    .ok()
    .and_then(|text| PluginManifest::parse(&text).ok());
    assert!(invalid.is_none(), "a detector cannot produce systems");
}

#[test]
fn files_analyzers_match_by_extension_or_mime() {
    let manifest = manifest(json!({"analyzers": [{
        "id": "sqlite",
        "target": "file",
        "extensions": ["db", "sqlite"],
        "mime_types": ["application/vnd.sqlite3"],
    }]}))
    .expect("manifest");
    let analyzer = manifest.analyzer("sqlite").expect("analyzer");
    assert_eq!(analyzer.scope, AnalyzerScope::Files);
    assert!(analyzer.accepts_file("History.DB", None));
    assert!(analyzer.accepts_file("blob", Some("application/vnd.sqlite3")));
    assert!(!analyzer.accepts_file("notes.txt", Some("text/plain")));
    assert_eq!(analyzer.trigger, TaskTrigger::Manually);
}

#[test]
fn option_values_are_checked_against_their_kind() {
    let manifest = manifest(
        json!({"analyzers": [{"id": "a", "target": "os.linux", "options": [{
            "id": "items",
            "type": "multi",
            "label": "子项",
            "choices": [{"id": "users", "label": "用户"}, {"id": "groups", "label": "组"}],
        }]}]}),
    )
    .expect("manifest");
    let option = &manifest.analyzer("a").expect("analyzer").options[0];
    assert!(option.check(&json!(["users"])).is_ok());
    assert!(option.check(&json!([])).is_ok());
    assert!(option.check(&json!(["shadow"])).is_err());
    assert!(option.check(&json!("users")).is_err());
    assert_eq!(option.default_json(), json!([]));
}

#[test]
fn library_paths_resolve_to_platform_file_names() {
    let library = |path: &str| manifest(json!({"library": path}));
    let directory = Path::new("plugins").join("demo");
    assert_eq!(
        library("demo").expect("demo").library_path(&directory),
        directory.join(format!("{DLL_PREFIX}demo{DLL_SUFFIX}"))
    );
    assert_eq!(
        library("bin/demo").expect("bin").library_path(&directory),
        directory
            .join("bin")
            .join(format!("{DLL_PREFIX}demo{DLL_SUFFIX}"))
    );
    assert_eq!(
        library("custom.DLL").expect("dll").library_path(&directory),
        directory.join("custom.DLL")
    );
    for escaping in ["../demo", "", "/abs/demo"] {
        assert!(library(escaping).is_err(), "{escaping:?} must be rejected");
    }
}

#[test]
fn a_leading_byte_order_mark_is_ignored() {
    let text = test_descriptor(json!({"id": "org.test.bom"}));
    assert_eq!(
        PluginManifest::parse(&format!("\u{feff}{text}")).expect("manifest with a BOM"),
        PluginManifest::parse(&text).expect("manifest")
    );
}
