use std::collections::{BTreeMap, HashSet};

use openapi_forge::{Field, SchemaObject, Spec};

use crate::error::IacForgeError;
use crate::ir::{
    AuthInfo, CrudInfo, IacAction, IacAttribute, IacDataSource, IacProvider, IacResource,
    IdentityInfo, NoopMarker,
};
use crate::naming::to_snake_case;
use crate::spec::{DataSourceSpec, FieldOverride, ProviderDefaults, ProviderSpec, ResourceSpec};
use crate::type_map::{apply_enum_constraint, openapi_to_iac};

/// Build a single `IacAttribute` from an `OpenAPI` field with optional overrides.
///
/// Returns `None` if the field should be skipped (via override or global skip list).
///
/// Parameters:
/// - `field`: the `OpenAPI` field definition
/// - `override_cfg`: optional per-field override from the TOML spec
/// - `force_new_fields`: list of field names that force resource replacement
/// - `reverse_mapping`: maps canonical name -> API response read path
/// - `is_resource`: `true` for resources, `false` for data sources
/// - `update_only`: whether this field is update-only (only meaningful for resources)
#[derive(Debug, Clone, Default)]
struct PropertyMarks {
    noop: Option<NoopMarker>,
    deprecated_enum: Vec<String>,
}

fn ref_target<'a>(api: &'a Spec, schema: &SchemaObject) -> Option<&'a SchemaObject> {
    schema
        .ref_path
        .as_deref()
        .and_then(|r| r.rsplit('/').next())
        .and_then(|name| api.schema(name).ok())
}

fn noop_of(schema: &SchemaObject) -> Option<NoopMarker> {
    schema
        .extensions
        .get(NoopMarker::EXTENSION)
        .and_then(NoopMarker::from_extension)
}

fn deprecated_enum_of(schema: &SchemaObject) -> Vec<String> {
    schema
        .extensions
        .get(NoopMarker::DEPRECATED_ENUM_EXTENSION)
        .and_then(serde_json::Value::as_array)
        .map(|values| {
            values
                .iter()
                .map(|v| match v {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn property_marks_of(
    api: &Spec,
    prop: &SchemaObject,
    inherited: Option<&NoopMarker>,
) -> PropertyMarks {
    let target = ref_target(api, prop);
    let noop = noop_of(prop)
        .or_else(|| target.and_then(noop_of))
        .or_else(|| inherited.cloned());
    let mut deprecated_enum = deprecated_enum_of(prop);
    if let Some(t) = target {
        for v in deprecated_enum_of(t) {
            if !deprecated_enum.contains(&v) {
                deprecated_enum.push(v);
            }
        }
    }
    PropertyMarks {
        noop,
        deprecated_enum,
    }
}

fn collect_marks(
    api: &Spec,
    schema: &SchemaObject,
    inherited: Option<&NoopMarker>,
    visited: &mut Vec<String>,
    out: &mut BTreeMap<String, PropertyMarks>,
) {
    let own = noop_of(schema);
    let scope = own.as_ref().or(inherited);
    for item in &schema.all_of {
        match item.ref_path.as_deref().and_then(|r| r.rsplit('/').next()) {
            Some(name) => {
                if !visited.iter().any(|v| v == name) {
                    visited.push(name.to_string());
                    if let Ok(referenced) = api.schema(name) {
                        collect_marks(api, referenced, scope, visited, out);
                    }
                }
            }
            None => collect_marks(api, item, scope, visited, out),
        }
    }
    for (name, prop) in &schema.properties {
        out.insert(name.clone(), property_marks_of(api, prop, scope));
    }
}

fn schema_marks(api: &Spec, schema_name: &str) -> BTreeMap<String, PropertyMarks> {
    let mut out = BTreeMap::new();
    if let Ok(schema) = api.schema(schema_name) {
        let mut visited = vec![schema_name.to_string()];
        collect_marks(api, schema, None, &mut visited, &mut out);
    }
    out
}

#[must_use]
pub fn noop_markers(api: &Spec, schema_name: &str) -> BTreeMap<String, NoopMarker> {
    schema_marks(api, schema_name)
        .into_iter()
        .filter_map(|(name, marks)| marks.noop.map(|m| (name, m)))
        .collect()
}

#[must_use]
pub fn deprecated_enum_values(api: &Spec, schema_name: &str) -> BTreeMap<String, Vec<String>> {
    schema_marks(api, schema_name)
        .into_iter()
        .filter(|(_, marks)| !marks.deprecated_enum.is_empty())
        .map(|(name, marks)| (name, marks.deprecated_enum))
        .collect()
}

fn with_deprecated_enum(
    enum_values: Option<&Vec<String>>,
    deprecated: &[String],
) -> Option<Vec<String>> {
    if deprecated.is_empty() {
        return enum_values.cloned();
    }
    let mut values = enum_values.cloned().unwrap_or_default();
    for v in deprecated {
        if !values.contains(v) {
            values.push(v.clone());
        }
    }
    Some(values)
}

#[allow(clippy::fn_params_excessive_bools)]
fn build_attribute(
    field: &Field,
    marks: Option<&PropertyMarks>,
    override_cfg: Option<&FieldOverride>,
    force_new_fields: &[String],
    reverse_mapping: &BTreeMap<String, String>,
    is_resource: bool,
    update_only: bool,
) -> Option<IacAttribute> {
    if override_cfg.is_some_and(|o| o.skip) {
        return None;
    }

    let canonical = to_snake_case(&field.name);

    let computed = override_cfg.is_some_and(|o| o.computed);
    let sensitive = override_cfg.is_some_and(|o| o.sensitive);

    let immutable = if is_resource {
        override_cfg.is_some_and(|o| o.force_new) || force_new_fields.contains(&field.name)
    } else {
        false
    };

    let noop = marks.and_then(|m| m.noop.clone());
    let enum_values = with_deprecated_enum(
        field.enum_values.as_ref(),
        marks.map_or(&[][..], |m| m.deprecated_enum.as_slice()),
    );

    let type_override = override_cfg.and_then(|o| o.type_override.as_deref());
    let iac_type = openapi_to_iac(&field.type_info, type_override);
    let iac_type = apply_enum_constraint(iac_type, &enum_values);

    let (required, computed_final, update_only_final) = if is_resource {
        let req = if computed { false } else { field.required };
        (req, computed, update_only)
    } else {
        // Data sources: all fields are computed unless they're required inputs
        (false, computed || !field.required, false)
    };

    let description = override_cfg
        .and_then(|o| o.description.clone())
        .or_else(|| field.description.clone())
        .unwrap_or_default();

    let read_path = reverse_mapping.get(&canonical).cloned();

    if noop.is_some() {
        return Some(IacAttribute {
            api_name: field.name.clone(),
            canonical_name: canonical,
            description,
            iac_type,
            required: false,
            optional: true,
            computed: !is_resource,
            sensitive,
            json_encoded: false,
            immutable: false,
            default_value: None,
            enum_values,
            read_path: None,
            update_only: false,
            noop,
        });
    }

    Some(IacAttribute {
        api_name: field.name.clone(),
        canonical_name: canonical,
        description,
        iac_type,
        required,
        optional: !required,
        computed: computed_final,
        sensitive,
        json_encoded: false,
        immutable,
        default_value: field.default.clone(),
        enum_values,
        read_path,
        update_only: update_only_final,
        noop: None,
    })
}

/// Resolve a resource spec + `OpenAPI` spec into a platform-independent `IacResource`.
///
/// This is the core resolution step: it reads `OpenAPI` schema fields, applies
/// TOML overrides (skip, computed, sensitive, `type_override`, `force_new`), and
/// produces a fully resolved IR ready for any backend.
///
/// # Errors
///
/// Returns an error if referenced schemas are missing from the `OpenAPI` spec.
pub fn resolve_resource(
    resource: &ResourceSpec,
    api: &Spec,
    defaults: &ProviderDefaults,
) -> Result<IacResource, IacForgeError> {
    if resource.is_action() {
        return Err(IacForgeError::ValidationError(format!(
            "resource '{}' is kind = \"action\"; dispatch to resolve_action instead",
            resource.resource.name
        )));
    }
    let create_fields = api.fields(&resource.crud.create_schema)?;
    let create_marks = schema_marks(api, &resource.crud.create_schema);

    let update_required: HashSet<String> =
        if let Some(ref update_schema) = resource.crud.update_schema {
            api.fields(update_schema)
                .unwrap_or_default()
                .iter()
                .filter(|f| f.required)
                .map(|f| f.name.clone())
                .collect()
        } else {
            HashSet::new()
        };

    let skip_fields: HashSet<&str> = defaults.skip_fields.iter().map(String::as_str).collect();

    // Build reverse read_mapping: tf_name -> json_path
    let reverse_mapping: BTreeMap<String, String> = resource
        .read_mapping
        .iter()
        .map(|(json_path, tf_name)| (to_snake_case(tf_name), json_path.clone()))
        .collect();

    let mut attributes = Vec::new();

    for field in &create_fields {
        if skip_fields.contains(field.name.as_str()) {
            continue;
        }

        let override_cfg = resource.fields.get(&field.name);

        let is_update_required = update_required.contains(&field.name);
        let update_only = is_update_required && !field.required;

        if let Some(attr) = build_attribute(
            field,
            create_marks.get(&field.name),
            override_cfg,
            &resource.identity.force_new_fields,
            &reverse_mapping,
            true,
            update_only,
        ) {
            attributes.push(attr);
        }
    }

    Ok(IacResource {
        name: resource.resource.name.clone(),
        description: resource.resource.description.clone(),
        category: resource.resource.category.clone(),
        crud: CrudInfo::from(&resource.crud),
        attributes,
        identity: IdentityInfo::from(&resource.identity),
        read_mapping: resource.read_mapping.clone(),
    })
}

/// Resolve an action resource spec + `OpenAPI` spec into a platform-independent
/// [`IacAction`].
///
/// Mirrors [`resolve_resource`] but draws the input attributes from the request
/// body schema named in `spec.action.schema`. The `mutating` flag defaults to
/// `true` when the TOML leaves it unspecified — see the action TOML schema in
/// the project docs.
///
/// # Errors
///
/// Returns:
/// - [`IacForgeError::ValidationError`] if `spec.is_action()` is `false` or
///   the `[action]` table is missing.
/// - [`IacForgeError::SchemaNotFound`] / [`IacForgeError::OpenApiError`] when
///   the request schema can't be loaded from the `OpenAPI` spec.
pub fn resolve_action(
    spec: &ResourceSpec,
    api: &Spec,
    defaults: &ProviderDefaults,
) -> Result<IacAction, IacForgeError> {
    if !spec.is_action() {
        return Err(IacForgeError::ValidationError(format!(
            "resource '{}' has no kind = \"action\"; dispatch to resolve_resource instead",
            spec.resource.name
        )));
    }
    let action = spec.action.as_ref().ok_or_else(|| {
        IacForgeError::ValidationError(format!(
            "resource '{}' has kind = \"action\" but no [action] table",
            spec.resource.name
        ))
    })?;

    let request_fields = api.fields(&action.schema)?;
    let request_marks = schema_marks(api, &action.schema);

    let skip_fields: HashSet<&str> = defaults.skip_fields.iter().map(String::as_str).collect();

    // Action inputs aren't keyed by a TOML read_mapping — actions don't have
    // a read step. Pass an empty map so build_attribute keeps read_path = None.
    let reverse_mapping: BTreeMap<String, String> = BTreeMap::new();

    let mut attributes = Vec::new();
    for field in &request_fields {
        if skip_fields.contains(field.name.as_str()) {
            continue;
        }
        let override_cfg = spec.fields.get(&field.name);

        if let Some(attr) = build_attribute(
            field,
            request_marks.get(&field.name),
            override_cfg,
            // Actions have no force-replace semantics; the field has no
            // longer-term identity for the runner to track.
            &[],
            &reverse_mapping,
            // Treat each attribute as a resource input (required/optional
            // honoured from OpenAPI), but never compute immutability.
            true,
            false,
        ) {
            attributes.push(attr);
        }
    }

    Ok(IacAction {
        name: spec.resource.name.clone(),
        description: spec.resource.description.clone(),
        category: spec.resource.category.clone(),
        endpoint: action.endpoint.clone(),
        schema: action.schema.clone(),
        response_schema: action.response_schema.clone(),
        mutating: action.mutating.unwrap_or(true),
        sensitive_response_fields: action.sensitive_response_fields.clone(),
        attributes,
        sdk_method: action.sdk_method.clone(),
    })
}

/// Resolve a data source spec + `OpenAPI` spec into a platform-independent `IacDataSource`.
///
/// # Errors
///
/// Returns an error if referenced schemas are missing from the `OpenAPI` spec.
pub fn resolve_data_source(
    ds: &DataSourceSpec,
    api: &Spec,
    defaults: &ProviderDefaults,
) -> Result<IacDataSource, IacForgeError> {
    let read_fields = api.fields(&ds.read.schema)?;
    let read_marks = schema_marks(api, &ds.read.schema);

    let skip_fields: HashSet<&str> = defaults.skip_fields.iter().map(String::as_str).collect();

    let reverse_mapping: BTreeMap<String, String> = ds
        .read_mapping
        .iter()
        .map(|(json_path, tf_name)| (to_snake_case(tf_name), json_path.clone()))
        .collect();

    let mut attributes = Vec::new();

    for field in &read_fields {
        if skip_fields.contains(field.name.as_str()) {
            continue;
        }

        let override_cfg = ds.fields.get(&field.name);

        if let Some(attr) = build_attribute(
            field,
            read_marks.get(&field.name),
            override_cfg,
            &[],
            &reverse_mapping,
            false,
            false,
        ) {
            attributes.push(attr);
        }
    }

    Ok(IacDataSource {
        name: ds.data_source.name.clone(),
        description: ds.data_source.description.clone(),
        read_endpoint: ds.read.endpoint.clone(),
        read_schema: ds.read.schema.clone(),
        read_response_schema: ds.read.response_schema.clone(),
        attributes,
        read_mapping: ds.read_mapping.clone(),
    })
}

/// Resolve a provider spec into a platform-independent `IacProvider`.
#[must_use]
pub fn resolve_provider(provider: &ProviderSpec) -> IacProvider {
    IacProvider {
        name: provider.provider.name.clone(),
        description: provider.provider.description.clone(),
        version: provider.provider.version.clone(),
        auth: AuthInfo::from(&provider.auth),
        skip_fields: provider.defaults.skip_fields.clone(),
        platform_config: provider.platforms.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `Spec::from_str` is `impl FromStr for Spec`, not an inherent method, so
    // the trait has to be in scope. This built while openapi-forge came from
    // git and broke the moment it came from the registry — not an API change,
    // just a different edition/prelude reach at the call site.
    use std::str::FromStr;

    fn make_test_spec() -> (ResourceSpec, Spec) {
        let toml_str = r#"
[resource]
name = "akeyless_static_secret"
description = "Static secret"
category = "secret"

[crud]
create_endpoint = "/create-secret"
create_schema = "CreateSecret"
read_endpoint = "/get-secret-value"
read_schema = "GetSecretValue"
delete_endpoint = "/delete-item"
delete_schema = "DeleteItem"

[identity]
id_field = "name"
force_new_fields = ["name"]

[fields]
token = { skip = true }
delete_protection = { type_override = "bool" }

[read_mapping]
"item_name" = "name"
"item_tags" = "tags"
"#;
        let resource: ResourceSpec = toml::from_str(toml_str).expect("parse resource");

        let api_str = r#"
openapi: "3.0.0"
info:
  title: Test
  version: "1.0"
paths:
  /create-secret:
    post:
      operationId: createSecret
      requestBody:
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/CreateSecret'
      responses:
        "200":
          description: ok
  /get-secret-value:
    post:
      operationId: getSecretValue
      responses:
        "200":
          description: ok
  /delete-item:
    post:
      operationId: deleteItem
      responses:
        "200":
          description: ok
components:
  schemas:
    CreateSecret:
      type: object
      required:
        - name
        - value
      properties:
        name:
          type: string
          description: Secret name
        value:
          type: string
          description: Secret value
        tags:
          type: array
          items:
            type: string
        token:
          type: string
        delete_protection:
          type: string
    GetSecretValue:
      type: object
      properties:
        names:
          type: array
          items:
            type: string
    DeleteItem:
      type: object
      properties:
        name:
          type: string
"#;
        let api = Spec::from_str(api_str).expect("parse api");
        (resource, api)
    }

    #[test]
    fn resolve_resource_basic() {
        let (resource, api) = make_test_spec();
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        assert_eq!(iac.name, "akeyless_static_secret");
        assert_eq!(iac.category, "secret");
        assert_eq!(iac.identity.id_field, "name");
        assert_eq!(iac.identity.force_replace_fields, vec!["name"]);
    }

    #[test]
    fn resolve_resource_skips_token() {
        let (resource, api) = make_test_spec();
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        assert!(iac.attributes.iter().all(|a| a.api_name != "token"));
    }

    #[test]
    fn resolve_resource_type_override() {
        let (resource, api) = make_test_spec();
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        let dp = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "delete_protection")
            .expect("dp");
        assert_eq!(dp.iac_type, crate::ir::IacType::Boolean);
    }

    #[test]
    fn resolve_resource_required_fields() {
        let (resource, api) = make_test_spec();
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        let name = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "name")
            .expect("name");
        assert!(name.required);
        assert!(name.immutable);
    }

    #[test]
    fn resolve_resource_read_mapping() {
        let (resource, api) = make_test_spec();
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        let name = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "name")
            .expect("name");
        assert_eq!(name.read_path, Some("item_name".to_string()));

        let tags = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "tags")
            .expect("tags");
        assert_eq!(tags.read_path, Some("item_tags".to_string()));
    }

    #[test]
    fn resolve_resource_read_mapping_populates_field() {
        let (resource, api) = make_test_spec();
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        // The TOML stores json_response_key -> canonical_param_name.
        assert_eq!(iac.read_mapping.get("item_name"), Some(&"name".to_string()));
        assert_eq!(iac.read_mapping.get("item_tags"), Some(&"tags".to_string()));
        assert_eq!(iac.read_mapping.len(), 2);
    }

    #[test]
    fn resolve_data_source_read_mapping_populates_field() {
        let toml_str = r#"
[data_source]
name = "mapped_ds"
description = "DS with read mapping"

[read]
endpoint = "/read"
schema = "ReadSchema"

[read_mapping]
"resp_name" = "name"
"#;
        let ds: DataSourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    ReadSchema:
      type: object
      required: [name]
      properties:
        name: { type: string }
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_data_source(&ds, &api, &defaults).expect("resolve");

        assert_eq!(iac.read_mapping.get("resp_name"), Some(&"name".to_string()));
        assert_eq!(iac.read_mapping.len(), 1);
    }

    #[test]
    fn resolve_resource_list_type() {
        let (resource, api) = make_test_spec();
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        let tags = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "tags")
            .expect("tags");
        assert_eq!(
            tags.iac_type,
            crate::ir::IacType::List(Box::new(crate::ir::IacType::String))
        );
    }

    #[test]
    fn resolve_resource_global_skip() {
        let (resource, api) = make_test_spec();
        let defaults = ProviderDefaults {
            skip_fields: vec!["value".to_string()],
        };
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        assert!(iac.attributes.iter().all(|a| a.api_name != "value"));
    }

    #[test]
    fn resolve_resource_update_only() {
        let (resource, api) = make_test_spec();
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        // Without an update schema, all fields should have update_only = false
        for attr in &iac.attributes {
            assert!(
                !attr.update_only,
                "field {} should not be update_only",
                attr.canonical_name
            );
        }
    }

    #[test]
    fn resolve_provider_basic() {
        let toml_str = r#"
[provider]
name = "akeyless"
description = "Akeyless Vault Provider"
version = "1.0.0"
sdk_import = "github.com/akeylesslabs/akeyless-go/v5"

[auth]
token_field = "token"
env_var = "AKEYLESS_ACCESS_TOKEN"
gateway_url_field = "api_gateway_address"
gateway_env_var = "AKEYLESS_GATEWAY"

[defaults]
skip_fields = ["token", "uid-token"]
"#;
        let provider: ProviderSpec = toml::from_str(toml_str).expect("parse");
        let iac = resolve_provider(&provider);

        assert_eq!(iac.name, "akeyless");
        assert_eq!(iac.auth.env_var, "AKEYLESS_ACCESS_TOKEN");
        assert_eq!(iac.skip_fields.len(), 2);
    }

    #[test]
    fn resolve_data_source_basic() {
        let toml_str = r#"
[data_source]
name = "akeyless_auth_method"
description = "Read an auth method"

[read]
endpoint = "/get-auth-method"
schema = "GetAuthMethod"

[fields]
token = { skip = true }

[read_mapping]
"auth_method_access_id" = "access_id"
"#;
        let ds: DataSourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths:
  /get-auth-method:
    post:
      operationId: getAuthMethod
      requestBody:
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/GetAuthMethod'
      responses:
        "200": { description: ok }
components:
  schemas:
    GetAuthMethod:
      type: object
      required: [name]
      properties:
        name: { type: string, description: "Auth method name" }
        access_id: { type: string, description: "Access ID" }
        token: { type: string }
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_data_source(&ds, &api, &defaults).expect("resolve");

        assert_eq!(iac.name, "akeyless_auth_method");
        assert!(iac.attributes.iter().all(|a| a.api_name != "token"));

        let access = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "access_id")
            .expect("access_id");
        assert!(access.computed);
        assert_eq!(access.read_path, Some("auth_method_access_id".to_string()));
    }

    #[test]
    fn resolve_data_source_update_only_always_false() {
        let toml_str = r#"
[data_source]
name = "test_ds"
description = "Test"

[read]
endpoint = "/read"
schema = "ReadSchema"
"#;
        let ds: DataSourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths:
  /read:
    post:
      operationId: read
      responses:
        "200": { description: ok }
components:
  schemas:
    ReadSchema:
      type: object
      properties:
        name: { type: string }
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_data_source(&ds, &api, &defaults).expect("resolve");

        for attr in &iac.attributes {
            assert!(!attr.update_only);
        }
    }

    #[test]
    fn resolve_resource_missing_schema() {
        let toml_str = r#"
[resource]
name = "test"
description = "Test"
category = "test"

[crud]
create_endpoint = "/create"
create_schema = "NonExistentSchema"
read_endpoint = "/read"
read_schema = "Read"
delete_endpoint = "/delete"
delete_schema = "Delete"

[identity]
id_field = "id"
"#;
        let resource: ResourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    Read:
      type: object
      properties:
        id: { type: string }
    Delete:
      type: object
      properties:
        id: { type: string }
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let result = resolve_resource(&resource, &api, &defaults);

        assert!(result.is_err(), "should fail when create_schema is missing");
    }

    #[test]
    fn resolve_resource_empty_fields() {
        let toml_str = r#"
[resource]
name = "empty_resource"
description = "Has no fields"
category = "test"

[crud]
create_endpoint = "/create"
create_schema = "EmptySchema"
read_endpoint = "/read"
read_schema = "Read"
delete_endpoint = "/delete"
delete_schema = "Delete"

[identity]
id_field = "id"
"#;
        let resource: ResourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    EmptySchema:
      type: object
      properties: {}
    Read:
      type: object
      properties: {}
    Delete:
      type: object
      properties: {}
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        assert!(
            iac.attributes.is_empty(),
            "empty schema should produce zero attributes"
        );
    }

    #[test]
    fn resolve_data_source_missing_schema() {
        let toml_str = r#"
[data_source]
name = "test_ds"
description = "Test"

[read]
endpoint = "/read"
schema = "NonExistentSchema"
"#;
        let ds: DataSourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas: {}
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let result = resolve_data_source(&ds, &api, &defaults);

        assert!(result.is_err(), "should fail when read schema is missing");
    }

    #[test]
    fn resolve_resource_update_schema_different_required_fields() {
        let toml_str = r#"
[resource]
name = "test_update"
description = "Test update_only"
category = "test"

[crud]
create_endpoint = "/create"
create_schema = "CreateSchema"
update_endpoint = "/update"
update_schema = "UpdateSchema"
read_endpoint = "/read"
read_schema = "ReadSchema"
delete_endpoint = "/delete"
delete_schema = "DeleteSchema"

[identity]
id_field = "id"
"#;
        let resource: ResourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    CreateSchema:
      type: object
      required: [name]
      properties:
        name: { type: string }
        extra_field: { type: string }
    UpdateSchema:
      type: object
      required: [extra_field]
      properties:
        name: { type: string }
        extra_field: { type: string }
    ReadSchema:
      type: object
      properties:
        name: { type: string }
    DeleteSchema:
      type: object
      properties:
        name: { type: string }
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        // extra_field: required in UpdateSchema but not required in CreateSchema
        // => update_only = true
        let extra = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "extra_field")
            .expect("extra_field");
        assert!(extra.update_only, "extra_field should be update_only");

        // name: required in CreateSchema and NOT required in UpdateSchema
        // => update_only = false
        let name = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "name")
            .expect("name");
        assert!(!name.update_only, "name should NOT be update_only");
    }

    #[test]
    fn resolve_resource_computed_and_required_makes_required_false() {
        let toml_str = r#"
[resource]
name = "test_computed_req"
description = "Test computed+required"
category = "test"

[crud]
create_endpoint = "/create"
create_schema = "Schema"
read_endpoint = "/read"
read_schema = "ReadSchema"
delete_endpoint = "/delete"
delete_schema = "DeleteSchema"

[identity]
id_field = "id"

[fields]
server_id = { computed = true }
"#;
        let resource: ResourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    Schema:
      type: object
      required: [server_id]
      properties:
        server_id: { type: string }
    ReadSchema:
      type: object
      properties:
        server_id: { type: string }
    DeleteSchema:
      type: object
      properties:
        server_id: { type: string }
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        let field = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "server_id")
            .expect("server_id");
        // When computed=true, required is forced to false
        assert!(!field.required, "computed field should have required=false");
        assert!(field.computed, "field should still be computed");
    }

    #[test]
    fn resolve_resource_all_fields_skipped_by_provider_defaults() {
        let toml_str = r#"
[resource]
name = "all_skipped"
description = "All fields skipped"
category = "test"

[crud]
create_endpoint = "/create"
create_schema = "Schema"
read_endpoint = "/read"
read_schema = "ReadSchema"
delete_endpoint = "/delete"
delete_schema = "DeleteSchema"

[identity]
id_field = "id"
"#;
        let resource: ResourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    Schema:
      type: object
      properties:
        token: { type: string }
        uid_token: { type: string }
    ReadSchema:
      type: object
      properties: {}
    DeleteSchema:
      type: object
      properties: {}
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults {
            skip_fields: vec!["token".to_string(), "uid_token".to_string()],
        };
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        assert!(
            iac.attributes.is_empty(),
            "all fields should be skipped by provider defaults"
        );
    }

    #[test]
    fn resolve_resource_per_field_and_provider_skip_overlap() {
        let toml_str = r#"
[resource]
name = "double_skip"
description = "Both skip mechanisms"
category = "test"

[crud]
create_endpoint = "/create"
create_schema = "Schema"
read_endpoint = "/read"
read_schema = "ReadSchema"
delete_endpoint = "/delete"
delete_schema = "DeleteSchema"

[identity]
id_field = "id"

[fields]
token = { skip = true }
"#;
        let resource: ResourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    Schema:
      type: object
      properties:
        token: { type: string }
        name: { type: string }
    ReadSchema:
      type: object
      properties: {}
    DeleteSchema:
      type: object
      properties: {}
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults {
            skip_fields: vec!["token".to_string()],
        };
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        // token is skipped by both mechanisms; only name remains
        assert_eq!(iac.attributes.len(), 1);
        assert_eq!(iac.attributes[0].canonical_name, "name");
    }

    #[test]
    fn resolve_data_source_all_fields_computed() {
        let toml_str = r#"
[data_source]
name = "all_computed_ds"
description = "All computed"

[read]
endpoint = "/read"
schema = "ReadSchema"
"#;
        let ds: DataSourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    ReadSchema:
      type: object
      properties:
        value: { type: string }
        count: { type: integer }
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_data_source(&ds, &api, &defaults).expect("resolve");

        // No fields are required, so all should be computed
        for attr in &iac.attributes {
            assert!(
                attr.computed,
                "field {} should be computed",
                attr.canonical_name
            );
            assert!(
                !attr.required,
                "field {} should not be required",
                attr.canonical_name
            );
            assert!(
                !attr.update_only,
                "data source field should never be update_only"
            );
        }
    }

    #[test]
    fn resolve_provider_empty_auth() {
        let toml_str = r#"
[provider]
name = "minimal"
description = "Minimal provider"
version = "0.1.0"
"#;
        let provider: ProviderSpec = toml::from_str(toml_str).expect("parse");
        let iac = resolve_provider(&provider);

        assert_eq!(iac.name, "minimal");
        assert!(iac.auth.token_field.is_empty());
        assert!(iac.auth.env_var.is_empty());
        assert!(iac.auth.gateway_url_field.is_empty());
        assert!(iac.auth.gateway_env_var.is_empty());
        assert!(!iac.auth.has_token());
        assert!(!iac.auth.has_gateway());
        assert!(iac.skip_fields.is_empty());
        assert!(iac.platform_config.is_empty());
    }

    #[test]
    fn resolve_provider_with_platform_config() {
        let toml_str = r#"
[provider]
name = "platformed"
description = "With platforms"
version = "1.0.0"

[auth]
token_field = "token"
env_var = "TOKEN"

[defaults]
skip_fields = []

[platforms.terraform]
sdk_import = "github.com/example/sdk"

[platforms.pulumi]
module = "index"
"#;
        let provider: ProviderSpec = toml::from_str(toml_str).expect("parse");
        let iac = resolve_provider(&provider);

        assert_eq!(iac.platform_config.len(), 2);
        assert!(iac.platform_config.contains_key("terraform"));
        assert!(iac.platform_config.contains_key("pulumi"));
    }

    #[test]
    fn resolve_resource_import_field_defaults_to_id_field() {
        let toml_str = r#"
[resource]
name = "no_import_field"
description = "No import_field set"
category = "test"

[crud]
create_endpoint = "/create"
create_schema = "Schema"
read_endpoint = "/read"
read_schema = "ReadSchema"
delete_endpoint = "/delete"
delete_schema = "DeleteSchema"

[identity]
id_field = "my_id"
"#;
        let resource: ResourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    Schema:
      type: object
      properties:
        my_id: { type: string }
    ReadSchema:
      type: object
      properties: {}
    DeleteSchema:
      type: object
      properties: {}
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        assert_eq!(iac.identity.id_field, "my_id");
        assert_eq!(iac.identity.import_field, "my_id");
    }

    #[test]
    fn resolve_resource_explicit_import_field() {
        let toml_str = r#"
[resource]
name = "with_import_field"
description = "Explicit import_field"
category = "test"

[crud]
create_endpoint = "/create"
create_schema = "Schema"
read_endpoint = "/read"
read_schema = "ReadSchema"
delete_endpoint = "/delete"
delete_schema = "DeleteSchema"

[identity]
id_field = "name"
import_field = "path"
"#;
        let resource: ResourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    Schema:
      type: object
      properties:
        name: { type: string }
    ReadSchema:
      type: object
      properties: {}
    DeleteSchema:
      type: object
      properties: {}
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        assert_eq!(iac.identity.id_field, "name");
        assert_eq!(iac.identity.import_field, "path");
    }

    #[test]
    fn resolve_resource_sensitive_field() {
        let toml_str = r#"
[resource]
name = "with_sensitive"
description = "Has sensitive field"
category = "test"

[crud]
create_endpoint = "/create"
create_schema = "Schema"
read_endpoint = "/read"
read_schema = "ReadSchema"
delete_endpoint = "/delete"
delete_schema = "DeleteSchema"

[identity]
id_field = "name"

[fields]
password = { sensitive = true }
"#;
        let resource: ResourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    Schema:
      type: object
      properties:
        name: { type: string }
        password: { type: string }
    ReadSchema:
      type: object
      properties: {}
    DeleteSchema:
      type: object
      properties: {}
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        let pw = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "password")
            .expect("password");
        assert!(pw.sensitive);
    }

    #[test]
    fn resolve_resource_force_new_via_field_override() {
        let toml_str = r#"
[resource]
name = "force_new_override"
description = "Force new via field override"
category = "test"

[crud]
create_endpoint = "/create"
create_schema = "Schema"
read_endpoint = "/read"
read_schema = "ReadSchema"
delete_endpoint = "/delete"
delete_schema = "DeleteSchema"

[identity]
id_field = "name"

[fields]
region = { force_new = true }
"#;
        let resource: ResourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    Schema:
      type: object
      properties:
        name: { type: string }
        region: { type: string }
    ReadSchema:
      type: object
      properties: {}
    DeleteSchema:
      type: object
      properties: {}
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        let region = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "region")
            .expect("region");
        assert!(
            region.immutable,
            "region should be immutable via force_new override"
        );
    }

    #[test]
    fn resolve_resource_description_override() {
        let toml_str = r#"
[resource]
name = "desc_override"
description = "Test description override"
category = "test"

[crud]
create_endpoint = "/create"
create_schema = "Schema"
read_endpoint = "/read"
read_schema = "ReadSchema"
delete_endpoint = "/delete"
delete_schema = "DeleteSchema"

[identity]
id_field = "name"

[fields]
name = { description = "Custom description" }
"#;
        let resource: ResourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    Schema:
      type: object
      properties:
        name: { type: string, description: "Original description" }
    ReadSchema:
      type: object
      properties: {}
    DeleteSchema:
      type: object
      properties: {}
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        let name = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "name")
            .expect("name");
        assert_eq!(name.description, "Custom description");
    }

    #[test]
    fn resolve_data_source_immutable_always_false() {
        let toml_str = r#"
[data_source]
name = "ds_no_immutable"
description = "Data sources never have immutable fields"

[read]
endpoint = "/read"
schema = "ReadSchema"

[fields]
name = { force_new = true }
"#;
        let ds: DataSourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    ReadSchema:
      type: object
      required: [name]
      properties:
        name: { type: string }
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_data_source(&ds, &api, &defaults).expect("resolve");

        for attr in &iac.attributes {
            assert!(
                !attr.immutable,
                "data source field should never be immutable"
            );
        }
    }

    #[test]
    fn resolve_data_source_required_input_not_computed() {
        let toml_str = r#"
[data_source]
name = "ds_input"
description = "Data source with required input"

[read]
endpoint = "/read"
schema = "ReadSchema"
"#;
        let ds: DataSourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    ReadSchema:
      type: object
      required: [name]
      properties:
        name: { type: string, description: "Lookup key" }
        result: { type: string, description: "Computed result" }
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_data_source(&ds, &api, &defaults).expect("resolve");

        let name = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "name")
            .expect("name");
        // required field in data source: required=false but computed=false (it's an input)
        assert!(!name.computed, "required input should not be computed");

        let result = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "result")
            .expect("result");
        assert!(
            result.computed,
            "optional non-required field should be computed in data source"
        );
    }

    #[test]
    fn resolve_data_source_global_skip_fields() {
        let toml_str = r#"
[data_source]
name = "ds_skip"
description = "DS with global skip"

[read]
endpoint = "/read"
schema = "ReadSchema"
"#;
        let ds: DataSourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    ReadSchema:
      type: object
      required: [name]
      properties:
        name: { type: string }
        token: { type: string }
        uid_token: { type: string }
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults {
            skip_fields: vec!["token".to_string(), "uid_token".to_string()],
        };
        let iac = resolve_data_source(&ds, &api, &defaults).expect("resolve");
        assert_eq!(iac.attributes.len(), 1);
        assert_eq!(iac.attributes[0].canonical_name, "name");
    }

    #[test]
    fn resolve_resource_enum_field_from_openapi() {
        let toml_str = r#"
[resource]
name = "enum_res"
description = "Resource with enum field"
category = "test"

[crud]
create_endpoint = "/create"
create_schema = "CreateSchema"
read_endpoint = "/read"
read_schema = "ReadSchema"
delete_endpoint = "/delete"
delete_schema = "DeleteSchema"

[identity]
id_field = "name"
"#;
        let resource: ResourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    CreateSchema:
      type: object
      required: [name]
      properties:
        name: { type: string }
        mode:
          type: string
          enum: [active, passive, disabled]
    ReadSchema:
      type: object
      properties: {}
    DeleteSchema:
      type: object
      properties: {}
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        let mode = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "mode")
            .expect("mode field");
        assert!(
            matches!(&mode.iac_type, crate::ir::IacType::Enum { values, .. } if values.len() == 3),
            "mode should be an Enum with 3 values, got {:?}",
            mode.iac_type
        );
        assert_eq!(
            mode.enum_values,
            Some(vec![
                "active".to_string(),
                "passive".to_string(),
                "disabled".to_string()
            ])
        );
    }

    #[test]
    fn resolve_resource_field_with_default_value() {
        let toml_str = r#"
[resource]
name = "default_val"
description = "Resource with default"
category = "test"

[crud]
create_endpoint = "/create"
create_schema = "CreateSchema"
read_endpoint = "/read"
read_schema = "ReadSchema"
delete_endpoint = "/delete"
delete_schema = "DeleteSchema"

[identity]
id_field = "name"
"#;
        let resource: ResourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    CreateSchema:
      type: object
      required: [name]
      properties:
        name: { type: string }
        count: { type: integer, default: 5 }
    ReadSchema:
      type: object
      properties: {}
    DeleteSchema:
      type: object
      properties: {}
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        let count = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "count")
            .expect("count field");
        assert_eq!(count.default_value, Some(serde_json::json!(5)));
        assert!(!count.required, "field with default should not be required");
    }

    #[test]
    fn resolve_resource_hyphenated_field_name_becomes_snake_case() {
        let toml_str = r#"
[resource]
name = "hyphen_res"
description = "Hyphenated names"
category = "test"

[crud]
create_endpoint = "/create"
create_schema = "CreateSchema"
read_endpoint = "/read"
read_schema = "ReadSchema"
delete_endpoint = "/delete"
delete_schema = "DeleteSchema"

[identity]
id_field = "name"
"#;
        let resource: ResourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    CreateSchema:
      type: object
      properties:
        my-field-name: { type: string }
    ReadSchema:
      type: object
      properties: {}
    DeleteSchema:
      type: object
      properties: {}
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        let field = iac
            .attributes
            .iter()
            .find(|a| a.api_name == "my-field-name")
            .expect("hyphenated field");
        assert_eq!(field.canonical_name, "my_field_name");
        assert_eq!(field.api_name, "my-field-name");
    }

    #[test]
    fn resolve_resource_optional_flag_set_correctly() {
        let (resource, api) = make_test_spec();
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        let name = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "name")
            .expect("name");
        assert!(name.required);
        assert!(!name.optional, "required field should have optional=false");

        let tags = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "tags")
            .expect("tags");
        assert!(!tags.required);
        assert!(
            tags.optional,
            "non-required field should have optional=true"
        );
    }

    #[test]
    fn resolve_resource_json_encoded_is_false_for_openapi_fields() {
        let (resource, api) = make_test_spec();
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        for attr in &iac.attributes {
            assert!(
                !attr.json_encoded,
                "OpenAPI-resolved fields should have json_encoded=false, but {} was true",
                attr.canonical_name
            );
        }
    }

    #[test]
    fn resolve_data_source_with_computed_override() {
        let toml_str = r#"
[data_source]
name = "comp_override"
description = "DS with computed override"

[read]
endpoint = "/read"
schema = "ReadSchema"

[fields]
extra = { computed = true }
"#;
        let ds: DataSourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    ReadSchema:
      type: object
      required: [name, extra]
      properties:
        name: { type: string }
        extra: { type: string }
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_data_source(&ds, &api, &defaults).expect("resolve");

        let extra = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "extra")
            .expect("extra");
        assert!(
            extra.computed,
            "explicitly computed field should be computed"
        );
    }

    #[test]
    fn resolve_data_source_read_mapping() {
        let toml_str = r#"
[data_source]
name = "mapped_ds"
description = "DS with read mapping"

[read]
endpoint = "/read"
schema = "ReadSchema"

[read_mapping]
"resp_name" = "name"
"#;
        let ds: DataSourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    ReadSchema:
      type: object
      required: [name]
      properties:
        name: { type: string }
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_data_source(&ds, &api, &defaults).expect("resolve");

        let name = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "name")
            .expect("name");
        assert_eq!(name.read_path, Some("resp_name".to_string()));
    }

    #[test]
    fn resolve_resource_array_of_integers() {
        let toml_str = r#"
[resource]
name = "int_array"
description = "Array of int"
category = "test"

[crud]
create_endpoint = "/create"
create_schema = "CreateSchema"
read_endpoint = "/read"
read_schema = "ReadSchema"
delete_endpoint = "/delete"
delete_schema = "DeleteSchema"

[identity]
id_field = "name"
"#;
        let resource: ResourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    CreateSchema:
      type: object
      properties:
        name: { type: string }
        ports:
          type: array
          items:
            type: integer
    ReadSchema:
      type: object
      properties: {}
    DeleteSchema:
      type: object
      properties: {}
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        let ports = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "ports")
            .expect("ports");
        assert_eq!(
            ports.iac_type,
            crate::ir::IacType::List(Box::new(crate::ir::IacType::Integer))
        );
    }

    #[test]
    fn resolve_resource_description_from_openapi_when_no_override() {
        let toml_str = r#"
[resource]
name = "desc_api"
description = "Test"
category = "test"

[crud]
create_endpoint = "/create"
create_schema = "Schema"
read_endpoint = "/read"
read_schema = "ReadSchema"
delete_endpoint = "/delete"
delete_schema = "DeleteSchema"

[identity]
id_field = "name"
"#;
        let resource: ResourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    Schema:
      type: object
      properties:
        name: { type: string, description: "API description for name" }
    ReadSchema:
      type: object
      properties: {}
    DeleteSchema:
      type: object
      properties: {}
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        let name = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "name")
            .expect("name");
        assert_eq!(name.description, "API description for name");
    }

    #[test]
    fn resolve_resource_no_description_defaults_to_empty() {
        let toml_str = r#"
[resource]
name = "no_desc"
description = "Test"
category = "test"

[crud]
create_endpoint = "/create"
create_schema = "Schema"
read_endpoint = "/read"
read_schema = "ReadSchema"
delete_endpoint = "/delete"
delete_schema = "DeleteSchema"

[identity]
id_field = "name"
"#;
        let resource: ResourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    Schema:
      type: object
      properties:
        name: { type: string }
    ReadSchema:
      type: object
      properties: {}
    DeleteSchema:
      type: object
      properties: {}
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        let name = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "name")
            .expect("name");
        assert!(name.description.is_empty());
    }

    #[test]
    fn resolve_resource_update_schema_missing_gracefully_uses_empty_set() {
        let toml_str = r#"
[resource]
name = "missing_update_schema"
description = "Update schema is listed but not in API"
category = "test"

[crud]
create_endpoint = "/create"
create_schema = "CreateSchema"
update_endpoint = "/update"
update_schema = "NonExistentUpdateSchema"
read_endpoint = "/read"
read_schema = "ReadSchema"
delete_endpoint = "/delete"
delete_schema = "DeleteSchema"

[identity]
id_field = "name"
"#;
        let resource: ResourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    CreateSchema:
      type: object
      properties:
        name: { type: string }
    ReadSchema:
      type: object
      properties: {}
    DeleteSchema:
      type: object
      properties: {}
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_resource(&resource, &api, &defaults).expect("resolve");

        for attr in &iac.attributes {
            assert!(
                !attr.update_only,
                "with missing update schema, nothing should be update_only"
            );
        }
    }

    #[test]
    fn resolve_data_source_response_schema_passthrough() {
        let toml_str = r#"
[data_source]
name = "resp_schema_ds"
description = "DS with response schema"

[read]
endpoint = "/read"
schema = "ReadSchema"
response_schema = "ReadResponse"
"#;
        let ds: DataSourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    ReadSchema:
      type: object
      properties:
        name: { type: string }
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_data_source(&ds, &api, &defaults).expect("resolve");

        assert_eq!(iac.read_response_schema, Some("ReadResponse".to_string()));
    }

    #[test]
    fn resolve_data_source_skip_field_via_override() {
        let toml_str = r#"
[data_source]
name = "skip_ds"
description = "DS field skip"

[read]
endpoint = "/read"
schema = "ReadSchema"

[fields]
internal = { skip = true }
"#;
        let ds: DataSourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    ReadSchema:
      type: object
      required: [name]
      properties:
        name: { type: string }
        internal: { type: string }
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_data_source(&ds, &api, &defaults).expect("resolve");

        assert_eq!(iac.attributes.len(), 1);
        assert_eq!(iac.attributes[0].canonical_name, "name");
    }

    #[test]
    fn resolve_data_source_sensitive_override() {
        let toml_str = r#"
[data_source]
name = "sens_ds"
description = "DS with sensitive"

[read]
endpoint = "/read"
schema = "ReadSchema"

[fields]
secret = { sensitive = true }
"#;
        let ds: DataSourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    ReadSchema:
      type: object
      properties:
        secret: { type: string }
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_data_source(&ds, &api, &defaults).expect("resolve");

        let secret = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "secret")
            .expect("secret");
        assert!(secret.sensitive);
    }

    #[test]
    fn resolve_data_source_type_override() {
        let toml_str = r#"
[data_source]
name = "type_ds"
description = "DS with type override"

[read]
endpoint = "/read"
schema = "ReadSchema"

[fields]
flag = { type_override = "bool" }
"#;
        let ds: DataSourceSpec = toml::from_str(toml_str).expect("parse");

        let api_str = r#"
openapi: "3.0.0"
info: { title: Test, version: "1.0" }
paths: {}
components:
  schemas:
    ReadSchema:
      type: object
      properties:
        flag: { type: string }
"#;
        let api = Spec::from_str(api_str).expect("parse");
        let defaults = ProviderDefaults::default();
        let iac = resolve_data_source(&ds, &api, &defaults).expect("resolve");

        let flag = iac
            .attributes
            .iter()
            .find(|a| a.canonical_name == "flag")
            .expect("flag");
        assert_eq!(flag.iac_type, crate::ir::IacType::Boolean);
    }

    #[test]
    fn resolve_provider_skip_fields_passthrough() {
        let toml_str = r#"
[provider]
name = "skip_test"
description = "Provider with skip fields"
version = "1.0.0"

[auth]
token_field = "token"
env_var = "TOK"

[defaults]
skip_fields = ["token", "uid-token", "json"]
"#;
        let provider: ProviderSpec = toml::from_str(toml_str).expect("parse");
        let iac = resolve_provider(&provider);
        assert_eq!(iac.skip_fields, vec!["token", "uid-token", "json"]);
    }

    // ── resolve_action ──────────────────────────────────────────────

    fn make_action_test_pair() -> (ResourceSpec, Spec) {
        let toml_str = r#"
[resource]
name = "akeyless_uid_generate_token"
description = "Generate a Universal Identity token"
category = "uid"
kind = "action"

[action]
endpoint = "/uid-generate-token"
schema = "uidGenerateToken"
response_schema = "uidGenerateTokenOutput"
mutating = true
sensitive_response_fields = ["token"]

[fields]
"auth-method-name" = { required = true }
"#;
        let spec: ResourceSpec = toml::from_str(toml_str).expect("parse spec");

        let api_str = r#"
openapi: "3.0.0"
info:
  title: Test
  version: "1.0"
paths:
  /uid-generate-token:
    post:
      operationId: uidGenerateToken
      requestBody:
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/uidGenerateToken'
      responses:
        "200":
          description: ok
components:
  schemas:
    uidGenerateToken:
      type: object
      required:
        - auth-method-name
      properties:
        auth-method-name:
          type: string
          description: The universal identity auth method name
        uid-token:
          type: string
          description: The universal identity token
        token:
          type: string
    uidGenerateTokenOutput:
      type: object
      properties:
        token:
          type: string
"#;
        let api = Spec::from_str(api_str).expect("parse api");
        (spec, api)
    }

    #[test]
    fn resolve_action_basic() {
        let (spec, api) = make_action_test_pair();
        let defaults = ProviderDefaults {
            skip_fields: vec!["token".into(), "json".into()],
        };
        let action = resolve_action(&spec, &api, &defaults).expect("resolve_action");
        assert_eq!(action.name, "akeyless_uid_generate_token");
        assert_eq!(action.endpoint, "/uid-generate-token");
        assert_eq!(action.schema, "uidGenerateToken");
        assert_eq!(
            action.response_schema.as_deref(),
            Some("uidGenerateTokenOutput")
        );
        assert!(action.mutating);
        assert_eq!(action.sensitive_response_fields, vec!["token".to_string()]);
        // Skip filter dropped `token`; field overrides marked auth-method-name required.
        let names: Vec<&str> = action
            .attributes
            .iter()
            .map(|a| a.canonical_name.as_str())
            .collect();
        assert!(names.contains(&"auth_method_name"));
        assert!(names.contains(&"uid_token"));
        assert!(!names.contains(&"token"));
        let amn = action
            .attributes
            .iter()
            .find(|a| a.canonical_name == "auth_method_name")
            .expect("auth_method_name attr");
        assert!(amn.required);
    }

    #[test]
    fn resolve_action_defaults_mutating_to_true() {
        let toml_str = r#"
[resource]
name = "akeyless_uid_list_children"
description = "List UID children"
category = "uid"
kind = "action"

[action]
endpoint = "/uid-list-children"
schema = "uidListChildren"
"#;
        let spec: ResourceSpec = toml::from_str(toml_str).expect("parse spec");
        let api_str = r#"
openapi: "3.0.0"
info: { title: t, version: "1.0" }
paths:
  /uid-list-children:
    post:
      operationId: uidListChildren
      responses:
        "200": { description: ok }
components:
  schemas:
    uidListChildren:
      type: object
      properties:
        auth-method-name:
          type: string
"#;
        let api = Spec::from_str(api_str).expect("parse api");
        let defaults = ProviderDefaults::default();
        let action = resolve_action(&spec, &api, &defaults).expect("resolve");
        // mutating defaults to true when the TOML leaves it unspecified.
        assert!(action.mutating);
        assert!(action.sensitive_response_fields.is_empty());
        assert!(action.response_schema.is_none());
    }

    #[test]
    fn resolve_action_rejects_crud_spec() {
        let toml_str = r#"
[resource]
name = "akeyless_static_secret"
description = "Static secret"
category = "secret"

[crud]
create_endpoint = "/create-secret"
create_schema = "CreateSecret"
read_endpoint = "/get-secret-value"
read_schema = "GetSecretValue"
delete_endpoint = "/delete-item"
delete_schema = "DeleteItem"

[identity]
id_field = "name"
"#;
        let spec: ResourceSpec = toml::from_str(toml_str).expect("parse");
        let api_str = r#"
openapi: "3.0.0"
info: { title: t, version: "1.0" }
paths:
  /noop:
    post:
      operationId: noop
      responses:
        "200": { description: ok }
components:
  schemas:
    Stub:
      type: object
"#;
        let api = Spec::from_str(api_str).expect("parse api");
        let err = resolve_action(&spec, &api, &ProviderDefaults::default()).unwrap_err();
        assert!(format!("{err}").contains("no kind = \"action\""));
    }

    #[test]
    fn resolve_resource_rejects_action_spec() {
        let toml_str = r#"
[resource]
name = "akeyless_uid_generate_token"
description = "Generate UID token"
category = "uid"
kind = "action"

[action]
endpoint = "/uid-generate-token"
schema = "uidGenerateToken"
"#;
        let spec: ResourceSpec = toml::from_str(toml_str).expect("parse");
        let api_str = r#"
openapi: "3.0.0"
info: { title: t, version: "1.0" }
paths:
  /noop:
    post:
      operationId: noop
      responses:
        "200": { description: ok }
components:
  schemas:
    Stub:
      type: object
"#;
        let api = Spec::from_str(api_str).expect("parse api");
        let err = resolve_resource(&spec, &api, &ProviderDefaults::default()).unwrap_err();
        assert!(format!("{err}").contains("kind = \"action\""));
    }
}
