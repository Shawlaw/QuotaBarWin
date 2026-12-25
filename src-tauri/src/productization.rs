use std::fs;

#[test]
fn tauri_config_is_portable_only() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let config = fs::read_to_string(root.join("tauri.conf.json")).expect("tauri config");
    let value: serde_json::Value = serde_json::from_str(&config).expect("json config");

    assert_eq!(
        value.pointer("/bundle/active"),
        Some(&serde_json::json!(false))
    );
    assert!(value.pointer("/bundle/createUpdaterArtifacts").is_none());
    assert!(value.pointer("/bundle/targets").is_none());
    assert!(value.pointer("/plugins/updater").is_none());
}

#[test]
fn release_identifier_is_pinned() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let config = fs::read_to_string(root.join("tauri.conf.json")).expect("tauri config");
    let value: serde_json::Value = serde_json::from_str(&config).expect("json config");

    // The release build path never passes --config, so this file is the only
    // identifier source for shipped builds; it must stay pinned to the
    // constant the runtime release/dev feature gates rely on.
    let identifier = value
        .get("identifier")
        .and_then(serde_json::Value::as_str)
        .expect("identifier");
    assert_eq!(identifier, crate::app_identity::RELEASE_APP_IDENTIFIER);
}

#[test]
fn dev_config_swaps_identity_with_a_complete_window() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let dev_config = fs::read_to_string(root.join("tauri.dev.conf.json")).expect("dev config");
    let value: serde_json::Value = serde_json::from_str(&dev_config).expect("json dev config");

    let identifier = value
        .get("identifier")
        .and_then(serde_json::Value::as_str)
        .expect("dev identifier");
    assert_eq!(identifier, crate::app_identity::DEV_APP_IDENTIFIER);

    // Tauri merges --config overrides by replacing arrays wholesale, so the
    // dev window entry must stay complete; a partial copy would shrink the
    // dev window settings.
    let window = value
        .pointer("/app/windows/0")
        .and_then(serde_json::Value::as_object)
        .expect("dev window");
    for field in ["title", "label", "width", "height", "minWidth", "minHeight"] {
        assert!(window.contains_key(field), "dev window is missing {field}");
    }
}

#[test]
fn dev_e2e_channel_has_a_dedicated_non_release_identity() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let e2e_config =
        fs::read_to_string(root.join("tauri.e2e.dev.conf.json")).expect("dev E2E config");
    let value: serde_json::Value = serde_json::from_str(&e2e_config).expect("json dev E2E config");
    let identifier = value
        .get("identifier")
        .and_then(serde_json::Value::as_str)
        .expect("dev E2E identifier");
    assert_eq!(identifier, "com.quotabarwin.app.dev.e2e");
    assert!(crate::app_identity::is_dev_build_identifier(identifier));
    assert_ne!(identifier, crate::app_identity::DEV_APP_IDENTIFIER);

    let package = fs::read_to_string(root.join("../package.json")).expect("package.json");
    let package: serde_json::Value = serde_json::from_str(&package).expect("json package");
    assert_eq!(
        package.pointer("/scripts/e2e:dev"),
        Some(&serde_json::json!("node e2e/tauri.e2e.mjs --dev"))
    );
}

#[test]
fn tauri_csp_is_enabled() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let config = fs::read_to_string(root.join("tauri.conf.json")).expect("tauri config");
    let value: serde_json::Value = serde_json::from_str(&config).expect("json config");

    let csp = value
        .pointer("/app/security/csp")
        .and_then(serde_json::Value::as_object)
        .expect("release CSP should be configured");
    assert_eq!(csp.get("default-src"), Some(&serde_json::json!("'self'")));
    assert_eq!(
        csp.get("connect-src"),
        Some(&serde_json::json!("ipc: http://ipc.localhost"))
    );
    assert!(
        value
            .pointer("/app/security/dangerousDisableAssetCspModification")
            .is_none(),
        "Tauri CSP source injection should stay enabled"
    );

    let dev_csp = value
        .pointer("/app/security/devCsp")
        .and_then(serde_json::Value::as_object)
        .expect("dev CSP should be configured explicitly");
    assert!(dev_csp
        .get("connect-src")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|sources| sources.contains("ws://localhost:1420")));
}

#[test]
fn release_version_is_consistent() {
    let tauri_root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = tauri_root.parent().expect("repo root").to_path_buf();
    let release_version = env!("CARGO_PKG_VERSION");

    let tauri_config =
        fs::read_to_string(tauri_root.join("tauri.conf.json")).expect("tauri config");
    let tauri_value: serde_json::Value =
        serde_json::from_str(&tauri_config).expect("json tauri config");
    assert_eq!(tauri_value["version"], release_version);
    assert_eq!(
        tauri_value["app"]["windows"][0]["title"],
        format!("QuotaBarWin V{release_version}")
    );

    let package = fs::read_to_string(repo_root.join("package.json")).expect("package json");
    let package_value: serde_json::Value = serde_json::from_str(&package).expect("json package");
    assert_eq!(package_value["version"], release_version);

    let lockfile = fs::read_to_string(repo_root.join("package-lock.json")).expect("package lock");
    let lockfile_value: serde_json::Value =
        serde_json::from_str(&lockfile).expect("json package lock");
    assert_eq!(lockfile_value["version"], release_version);
    assert_eq!(lockfile_value["packages"][""]["version"], release_version);
}

#[test]
fn open_source_metadata_is_present() {
    let tauri_root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = tauri_root.parent().expect("repo root").to_path_buf();

    for file_name in [
        "LICENSE",
        "CHANGELOG.md",
        "CONTRIBUTING.md",
        "SECURITY.md",
        "CODE_OF_CONDUCT.md",
        ".github/workflows/ci.yml",
    ] {
        assert!(
            repo_root.join(file_name).is_file(),
            "{file_name} should exist before opening the repository"
        );
    }

    let package = fs::read_to_string(repo_root.join("package.json")).expect("package json");
    let package_value: serde_json::Value = serde_json::from_str(&package).expect("json package");
    assert_eq!(package_value["license"], "MIT");
    assert_eq!(
        package_value["repository"]["url"],
        "git+https://github.com/Shawlaw/QuotaBarWin.git"
    );
    assert_eq!(package_value["engines"]["node"], ">=22");

    let manifest = fs::read_to_string(tauri_root.join("Cargo.toml")).expect("cargo manifest");
    assert!(manifest.contains("license = \"MIT\""));
    assert!(manifest.contains("repository = \"https://github.com/Shawlaw/QuotaBarWin\""));
    assert!(manifest.contains("default-run = \"quotabarwin\""));

    let readme = fs::read_to_string(repo_root.join("README.md")).expect("readme");
    assert!(readme.contains("E2E 当前是维护者可选检查"));
}

#[test]
fn release_workflow_yaml_is_valid() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .to_path_buf();
    let workflow =
        fs::read_to_string(root.join(".github/workflows/release.yml")).expect("release workflow");
    let value: serde_yaml::Value = serde_yaml::from_str(&workflow).expect("valid yaml");

    assert!(value.get("jobs").is_some());
    assert_eq!(
        value
            .get("permissions")
            .and_then(|permissions| permissions.get("contents"))
            .and_then(serde_yaml::Value::as_str),
        Some("write")
    );
    assert!(workflow.contains("tauri -- build --no-bundle"));
    assert!(workflow.contains("providers:bundle:check"));
    assert!(root
        .join("src-tauri")
        .join("src")
        .join("provider_bundle.json")
        .is_file());
    assert!(workflow.contains("Build CLI companion"));
    assert!(workflow.contains("--bin quotabarwin-cli"));
    assert!(workflow.contains("QuotaBarWin.Cli.exe"));
    assert!(workflow.contains("Build update helper"));
    assert!(workflow.contains("--bin quotabarwin-updater"));
    assert!(workflow.contains("QuotaBarWin.Updater.exe"));
    assert!(workflow.contains("QUOTABARWIN_UPDATE_PUBLIC_KEY"));
    assert!(workflow.contains("publish-portable-update@v0.1.4"));
    assert!(workflow.contains("DESKTOP_UPDATE_PRIVATE_KEY"));
    assert!(workflow.contains("public-key: ${{ vars.QUOTABARWIN_UPDATE_PUBLIC_KEY }}"));
    assert!(workflow.contains("portable"));
    assert!(workflow.contains("quotabarwin.portable"));
    assert!(workflow.contains("Compute release metadata"));
    assert!(workflow.contains("Generate release notes"));
    assert!(workflow.contains("does not contain release notes for $versionName"));
    assert!(workflow
        .contains("zip_name=QuotaBarWin_$($versionName)_windows_x64_portable_$commitId.zip"));
    assert!(workflow.contains("softprops/action-gh-release@v2"));
    assert!(!workflow.contains("TAURI_SIGNING_PRIVATE_KEY"));
    assert!(!workflow.contains("Collect installer artifacts"));
    assert!(workflow.contains("artifact_name=quotabarwin-release($($versionName)_$commitId)"));
    assert!(workflow.contains("steps.release_meta.outputs.artifact_name"));
    assert!(workflow.contains("steps.release_meta.outputs.zip_name"));
    assert!(workflow.contains("body_path: artifacts/release-notes.md"));
    // Release notes are also published as raw Markdown files so the in-app
    // update view can fetch them from the update manifest's notesUrl.
    assert!(workflow.contains("Publish release notes file"));
    assert!(workflow.contains("updates/notes/${version}.md"));
    assert!(workflow.contains("updates/notes/${version}.en.md"));
    // The release-notes audit needs the history back to the previous tag and
    // runs before anything is built or published, so that a user-visible
    // commit with no recorded decision in the CHANGELOG section fails the
    // release instead of shipping without a note (v1.11.0 shipped without
    // the WebView2 recovery and the Command Code Provider).
    assert!(workflow.contains("fetch-depth: 0"));
    assert!(workflow.contains("Audit release notes"));
    assert!(workflow.contains("node scripts/release-notes-audit.mjs"));
    let audit_step = workflow
        .find("node scripts/release-notes-audit.mjs")
        .expect("audit step");
    let build_step = workflow
        .find("run: npm run tauri -- build --no-bundle")
        .expect("build step");
    assert!(
        audit_step < build_step,
        "audit must run before the release build"
    );
    // Commit references in the CHANGELOG section are stripped from the
    // published notes, the same way the audit's normalizePublishedNotes does.
    assert!(workflow.contains("'(?s)<!--.*?-->'"));
    assert!(workflow.contains("\"\\n{3,}\""));
    assert!(workflow.contains("git push origin HEAD:main"));
    assert!(workflow.contains(
        "notes-url: https://raw.githubusercontent.com/${{ github.repository }}/main/updates/notes/"
    ));
}
