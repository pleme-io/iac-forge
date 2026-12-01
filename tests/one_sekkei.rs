fn floor(req: &str) -> (u64, u64, u64) {
    let mut parts = req
        .trim_start_matches(['^', '=', '~', ' '])
        .split('.')
        .map(|p| p.parse::<u64>().expect("numeric version part"));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

fn requirement(deps: &toml::Table, key: &str) -> String {
    match &deps[key] {
        toml::Value::String(s) => s.clone(),
        toml::Value::Table(t) => t["version"].as_str().expect("version").to_owned(),
        other => panic!("unexpected requirement for {key}: {other:?}"),
    }
}

#[test]
fn every_admitted_openapi_forge_and_takumi_share_one_sekkei() {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("read Cargo.toml");
    let manifest: toml::Table = text.parse().expect("parse Cargo.toml");
    let deps = manifest["dependencies"].as_table().expect("dependencies");
    assert!(
        floor(&requirement(deps, "openapi-forge")) >= (0, 1, 10),
        "openapi-forge below 0.1.10 admits a takumi or sekkei 0.1, a second Schema type"
    );
    assert!(
        floor(&requirement(deps, "takumi")) >= (0, 1, 6),
        "pleme-io-takumi below 0.1.6 links sekkei 0.1, a second Schema type"
    );
}

#[test]
fn openapi_forge_schema_resolves_through_takumi_into_iac_type() {
    let schema: openapi_forge::SchemaObject =
        serde_json::from_value(serde_json::json!({ "type": "string" })).expect("schema");
    let field = takumi::schema_to_field_type(&schema);
    assert_eq!(field, openapi_forge::TypeInfo::String);
    assert_eq!(
        iac_forge::type_map::openapi_to_iac(&field, None),
        iac_forge::ir::IacType::String
    );
}
