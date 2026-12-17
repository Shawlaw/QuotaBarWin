use super::*;

use std::collections::HashMap;
use std::time::Duration;

use crate::config::RemoteProviderRegistrySource;

fn manifest_text(id: &str, permissions: &[&str], source: &str) -> String {
    serde_json::to_string_pretty(&serde_json::json!({
        "schemaVersion": 2,
        "id": id,
        "displayName": format!("{id} display"),
        "version": "1.0.0",
        "minAppVersion": "1.0.0",
        "runtime": "builtin-js",
        "entry": "provider.js",
        "requiredEnvVars": [],
        "output": "provider-snapshot-v1",
        "permissions": permissions,
        "checksums": { "source": compute_checksum(source) }
    }))
    .expect("manifest json")
}

fn origin_url(kind: &str, manifest_id: &str) -> ProviderInstallSource {
    ProviderInstallSource {
        kind: kind.to_string(),
        manifest_id: manifest_id.to_string(),
        registry_id: None,
        registry_name: None,
        registry_url: None,
    }
}

fn origin_registry(
    manifest_id: &str,
    registry_url: &str,
    registry_id: Option<&str>,
    registry_name: Option<&str>,
) -> ProviderInstallSource {
    ProviderInstallSource {
        kind: "registry".to_string(),
        manifest_id: manifest_id.to_string(),
        registry_id: registry_id.map(str::to_string),
        registry_name: registry_name.map(str::to_string),
        registry_url: Some(registry_url.to_string()),
    }
}

fn registry_source(id: &str, name: &str, url: &str, enabled: bool) -> RemoteProviderRegistrySource {
    RemoteProviderRegistrySource {
        id: id.to_string(),
        name: name.to_string(),
        url: url.to_string(),
        provider_proxy_url: None,
        auto_update: false,
        enabled,
    }
}

fn write_config(
    config_path: &Path,
    registry_url: Option<&str>,
    sources: Vec<RemoteProviderRegistrySource>,
    providers: Vec<ProviderConfig>,
) {
    let mut config = crate::config::default_config();
    config.remote_provider_registry = RemoteProviderRegistrySettings {
        registry_url: registry_url.map(str::to_string),
        provider_proxy_url: None,
        auto_update: false,
        sources,
    };
    config.providers = providers;
    save_config_to_path(config_path, &config).expect("save config");
}

fn stored_provider(
    id: &str,
    manifest_url: &str,
    install_source: Option<ProviderInstallSource>,
) -> ProviderConfig {
    let mut value = serde_json::json!({
        "kind": "remote",
        "id": id,
        "name": id,
        "enabled": true,
        "manifestUrl": manifest_url,
        "sourceUrl": manifest_url.replace("provider.json", "provider.js"),
        "runtime": "builtin-js",
        "setupState": "ready"
    });
    if let Some(source) = install_source {
        value["installSource"] = serde_json::to_value(source).expect("origin json");
    }
    serde_json::from_value(value).expect("provider config")
}

struct LocalCatalog {
    registry_url: String,
    provider_url: String,
    manifest_text: String,
}

fn write_local_catalog(dir: &Path, id: &str, permissions: &[&str], source: &str) -> LocalCatalog {
    fs::create_dir_all(dir).expect("create catalog dir");
    fs::write(dir.join("provider.js"), source).expect("write catalog source");
    let manifest_text = manifest_text(id, permissions, source);
    fs::write(dir.join("provider.json"), &manifest_text).expect("write catalog manifest");
    let registry = serde_json::json!({
        "schemaVersion": 1,
        "providers": [{ "id": id, "providerUrl": "provider.json" }]
    });
    let registry_path = dir.join("registry.json");
    fs::write(
        &registry_path,
        serde_json::to_string_pretty(&registry).expect("registry json"),
    )
    .expect("write registry");
    LocalCatalog {
        registry_url: registry_path.to_string_lossy().into_owned(),
        provider_url: dir.join("provider.json").to_string_lossy().into_owned(),
        manifest_text,
    }
}

fn registry_json(entries: &[(&str, &str)]) -> String {
    serde_json::to_string(&serde_json::json!({
        "schemaVersion": 1,
        "providers": entries
            .iter()
            .map(|(id, provider_url)| serde_json::json!({ "id": id, "providerUrl": provider_url }))
            .collect::<Vec<_>>()
    }))
    .expect("registry json")
}

fn spawn_http(
    routes: HashMap<&'static str, String>,
    requests: usize,
) -> (String, std::thread::JoinHandle<()>) {
    let server = tiny_http::Server::http("127.0.0.1:0").expect("test http server");
    let base = format!("http://{}", server.server_addr());
    let worker = std::thread::spawn(move || {
        for _ in 0..requests {
            let Ok(Some(request)) = server.recv_timeout(Duration::from_secs(5)) else {
                break;
            };
            let path = request
                .url()
                .split('?')
                .next()
                .unwrap_or_default()
                .to_string();
            match routes.get(path.as_str()).cloned() {
                Some(body) => {
                    let _ = request.respond(tiny_http::Response::from_string(body));
                }
                None => {
                    let _ = request
                        .respond(tiny_http::Response::from_string("missing").with_status_code(404));
                }
            }
        }
    });
    (base, worker)
}

#[test]
fn catalog_reports_permissions_and_computed_checksum_and_installs_offline_with_origin() {
    let temp = tempfile::tempdir().expect("temp dir");
    let upstream_dir = temp.path().join("upstream");
    let source = "// catalog source";
    let fixture = write_local_catalog(&upstream_dir, "cached", &["net:https", "env:TOKEN"], source);
    let config_path = temp.path().join("config.json");
    write_config(
        &config_path,
        Some(fixture.registry_url.as_str()),
        vec![registry_source(
            "team",
            "Team registry",
            &fixture.registry_url,
            true,
        )],
        Vec::new(),
    );

    let preview =
        preview_remote_provider_registry_inner(&config_path, &fixture.registry_url, None, false)
            .expect("initial preview");
    let expected_checksum = compute_checksum(&fixture.manifest_text);
    let entry = &preview.entries[0];
    assert_eq!(
        entry.permissions,
        vec!["net:https".to_string(), "env:TOKEN".to_string()]
    );
    assert_eq!(entry.checksum.as_deref(), Some(expected_checksum.as_str()));

    // The registry entry omitted its checksum; the cache entry keeps that
    // omission even though the renderer-facing value is computed.
    let cache = load_remote_provider_catalog_cache(&config_path, &fixture.registry_url)
        .expect("load cache")
        .expect("cache exists");
    assert!(cache.entries[0].checksum.is_none());

    let cached =
        preview_remote_provider_registry_inner(&config_path, &fixture.registry_url, None, false)
            .expect("cached preview");
    assert!(cached.from_cache);
    assert_eq!(cached.entries[0].permissions, entry.permissions);
    assert_eq!(cached.entries[0].checksum, entry.checksum);

    // Upstream is gone: the displayed checksum token must still match the
    // checksum-less cached entry and install offline with a registry origin.
    fs::remove_dir_all(&upstream_dir).expect("remove upstream");
    let installed = install_remote_provider_manifest_inner(
        &config_path,
        &fixture.provider_url,
        Some(expected_checksum.as_str()),
        None,
        false,
        Some(fixture.registry_url.as_str()),
        preview.cached_at.as_deref(),
    )
    .expect("offline install with computed checksum");
    let ProviderConfig::Remote {
        install_source,
        manifest_url,
        ..
    } = &installed;
    assert_eq!(manifest_url, &fixture.provider_url);
    assert_eq!(
        install_source,
        &Some(origin_registry(
            "cached",
            &fixture.registry_url,
            Some("team"),
            Some("Team registry"),
        ))
    );

    // A different checksum is not accepted from the cache and, with the
    // upstream gone, the install fails rather than silently using it.
    let error = install_remote_provider_manifest_inner(
        &config_path,
        &fixture.provider_url,
        Some("sha256:0000"),
        None,
        false,
        Some(fixture.registry_url.as_str()),
        preview.cached_at.as_deref(),
    )
    .expect_err("wrong checksum must not install from cache");
    assert!(error.contains("Network error"), "{error}");
}

#[test]
fn manifest_installs_record_local_url_and_registry_hint_origins() {
    let temp = tempfile::tempdir().expect("temp dir");
    let config_path = temp.path().join("config.json");
    let upstream = temp.path().join("upstream");
    fs::create_dir_all(&upstream).expect("create upstream");
    let source = "// direct source";
    fs::write(upstream.join("provider.js"), source).expect("write source");
    let manifest_path = upstream.join("provider.json");
    fs::write(&manifest_path, manifest_text("direct", &[], source)).expect("write manifest");
    let manifest_path = manifest_path.to_string_lossy().into_owned();
    write_config(&config_path, None, Vec::new(), Vec::new());

    // Local manifest path.
    let local = install_remote_provider_manifest_inner(
        &config_path,
        &manifest_path,
        None,
        None,
        false,
        None,
        None,
    )
    .expect("local install");
    let ProviderConfig::Remote {
        install_source,
        manifest_url,
        ..
    } = &local;
    assert_eq!(manifest_url, &manifest_path);
    assert_eq!(install_source, &Some(origin_url("local", "direct")));

    // HTTP manifest install with no registry hint is a direct URL install;
    // passing the registry URL with an empty snapshot token is a registry
    // install even though it fetches online.
    let mut routes = HashMap::new();
    routes.insert("/provider.json", manifest_text("direct", &[], source));
    routes.insert("/provider.js", source.to_string());
    let (base, worker) = spawn_http(routes, 6);
    let registry_url = format!("{base}/registry.json");
    let manifest_url = format!("{base}/provider.json");
    write_config(
        &config_path,
        Some(registry_url.as_str()),
        vec![registry_source(
            "team",
            "Team registry",
            &registry_url,
            true,
        )],
        vec![local],
    );

    let direct = install_remote_provider_manifest_inner(
        &config_path,
        &manifest_url,
        None,
        None,
        false,
        None,
        None,
    )
    .expect("direct URL install");
    let ProviderConfig::Remote {
        id, install_source, ..
    } = &direct;
    assert_eq!(id, "direct-2");
    assert_eq!(install_source, &Some(origin_url("url", "direct")));

    let added = install_remote_provider_manifest_inner(
        &config_path,
        &manifest_url,
        None,
        None,
        false,
        Some(registry_url.as_str()),
        Some("  "),
    )
    .expect("account added with registry hint and empty timestamp");
    let ProviderConfig::Remote {
        id, install_source, ..
    } = &added;
    assert_eq!(id, "direct-3");
    assert_eq!(
        install_source,
        &Some(origin_registry(
            "direct",
            &registry_url,
            Some("team"),
            Some("Team registry"),
        ))
    );
    worker.join().expect("http worker");
}

#[test]
fn adding_an_account_inherits_labels_from_history_when_the_registry_hint_is_deleted() {
    let temp = tempfile::tempdir().expect("temp dir");
    let config_path = temp.path().join("config.json");
    let upstream = temp.path().join("upstream");
    fs::create_dir_all(&upstream).expect("create upstream");
    let source = "// deleted registry source";
    fs::write(upstream.join("provider.js"), source).expect("write source");
    let manifest_path = upstream.join("provider.json");
    fs::write(&manifest_path, manifest_text("direct", &[], source)).expect("write manifest");
    let manifest_path = manifest_path.to_string_lossy().into_owned();
    let deleted_registry = "https://deleted.example/registry.json";
    let existing = stored_provider(
        "direct",
        &manifest_path,
        Some(origin_registry(
            "direct",
            deleted_registry,
            Some("old-id"),
            Some("Old Registry"),
        )),
    );
    write_config(&config_path, None, Vec::new(), vec![existing]);

    let added = install_remote_provider_manifest_inner(
        &config_path,
        &manifest_path,
        None,
        None,
        false,
        Some(deleted_registry),
        Some("  "),
    )
    .expect("add account with deleted registry hint");
    let ProviderConfig::Remote {
        id, install_source, ..
    } = &added;
    assert_eq!(id, "direct-2");
    assert_eq!(
        install_source,
        &Some(origin_registry(
            "direct",
            deleted_registry,
            Some("old-id"),
            Some("Old Registry"),
        ))
    );
}

#[test]
fn registry_install_records_each_origin_and_keeps_same_id_instances_from_different_sources() {
    let temp = tempfile::tempdir().expect("temp dir");
    let source = "// shared source";
    let mut routes = HashMap::new();
    routes.insert(
        "/registry-one.json",
        registry_json(&[("shared", "one/provider.json")]),
    );
    routes.insert(
        "/registry-two.json",
        registry_json(&[("shared", "two/provider.json")]),
    );
    routes.insert("/one/provider.json", manifest_text("shared", &[], source));
    routes.insert("/one/provider.js", source.to_string());
    routes.insert("/two/provider.json", manifest_text("shared", &[], source));
    routes.insert("/two/provider.js", source.to_string());
    let (base, worker) = spawn_http(routes, 9);
    let first_registry = format!("{base}/registry-one.json");
    let second_registry = format!("{base}/registry-two.json");
    let config_path = temp.path().join("config.json");
    write_config(
        &config_path,
        None,
        vec![
            registry_source("reg-one", "Registry one", &first_registry, true),
            registry_source("reg-two", "Registry two", &second_registry, true),
        ],
        Vec::new(),
    );

    let first = install_remote_provider_registry_inner(&config_path, &first_registry, None, false)
        .expect("first registry install");
    assert_eq!(first.installed.len(), 1);
    assert!(first.failed.is_empty(), "{:?}", first.failed);
    let ProviderConfig::Remote {
        id, install_source, ..
    } = &first.installed[0];
    assert_eq!(id, "shared");
    assert_eq!(
        install_source,
        &Some(origin_registry(
            "shared",
            &first_registry,
            Some("reg-one"),
            Some("Registry one"),
        ))
    );

    // The same manifest id at a different manifest address is a new instance,
    // not an already-installed entry.
    let second =
        install_remote_provider_registry_inner(&config_path, &second_registry, None, false)
            .expect("second registry install");
    assert_eq!(second.installed.len(), 1);
    assert!(second.failed.is_empty(), "{:?}", second.failed);
    let ProviderConfig::Remote {
        id, install_source, ..
    } = &second.installed[0];
    assert_eq!(id, "shared-2");
    assert_eq!(
        install_source,
        &Some(origin_registry(
            "shared",
            &second_registry,
            Some("reg-two"),
            Some("Registry two"),
        ))
    );

    // Reinstalling the first registry skips the account at its own manifest
    // address only.
    let repeat = install_remote_provider_registry_inner(&config_path, &first_registry, None, false)
        .expect("repeat registry install");
    assert!(repeat.installed.is_empty());
    assert_eq!(repeat.skipped, vec!["shared".to_string()]);
    worker.join().expect("http worker");

    let loaded = load_or_create_config(&config_path).expect("reload config");
    assert_eq!(loaded.config.providers.len(), 2);
}

#[test]
fn manifest_address_not_manifest_id_decides_instance_membership() {
    let first = stored_provider("shared", "https://one.example/provider.json", None);
    let second = stored_provider("shared", "https://two.example/provider.json", None);
    assert!(!provider_matches_manifest(
        &first,
        "shared",
        "https://two.example/provider.json"
    ));
    assert!(provider_matches_manifest(
        &first,
        "other-id",
        " https://one.example/provider.json "
    ));
    let mut config = crate::config::default_config();
    config.providers = vec![first, second];
    assert_eq!(
        installed_provider_instance_count(&config, "shared", "https://one.example/provider.json",),
        1
    );
}
