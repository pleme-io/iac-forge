use std::str::FromStr;

use openapi_forge::Spec;

use crate::ir::{IacDataSource, IacResource, NoopMarker};
use crate::resolve::{resolve_data_source, resolve_resource};
use crate::spec::{DataSourceSpec, ProviderDefaults, ResourceSpec};

pub const RESOURCE: &str = "acme_widget";
pub const DATA_SOURCE: &str = "acme_widget_info";
pub const NOOP_API: &str = "legacy-mode";
pub const NOOP_CANONICAL: &str = "legacy_mode";
pub const NOOP_READ_PATH: &str = "item_legacy_mode";
pub const NOOP_DS_API: &str = "legacy-filter";
pub const NOOP_DS_CANONICAL: &str = "legacy_filter";
pub const KEPT_API: &str = "name";
pub const DEPRECATED_ONLY_API: &str = "old-flag";
pub const DEPRECATED_ONLY_CANONICAL: &str = "old_flag";
pub const ENUM_API: &str = "protocol";
pub const DEPRECATED_ENUM_VALUE: &str = "v1";
pub const REMOVED_IN: &str = "4.2.0";
pub const SINCE: &str = "2026-12-01";
pub const NOTE: &str = "the API ignores legacy mode";

pub const RESOURCE_TOML: &str = r#"
[resource]
name = "acme_widget"
description = "Widget"
category = "widget"

[crud]
create_endpoint = "/create-widget"
create_schema = "CreateWidget"
update_endpoint = "/update-widget"
update_schema = "UpdateWidget"
read_endpoint = "/get-widget"
read_schema = "GetWidget"
delete_endpoint = "/delete-widget"
delete_schema = "DeleteWidget"

[identity]
id_field = "name"
force_new_fields = ["name", "legacy-mode"]

[read_mapping]
"item_name" = "name"
"item_legacy_mode" = "legacy_mode"
"#;

pub const DATA_SOURCE_TOML: &str = r#"
[data_source]
name = "acme_widget_info"
description = "Widget info"

[read]
endpoint = "/get-widget"
schema = "GetWidget"
"#;

const PATHS: &str = r"
openapi: '3.0.0'
info:
  title: acme
  version: '1.0'
paths:
  /create-widget:
    post:
      operationId: createWidget
      requestBody:
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/CreateWidget'
      responses:
        '200':
          description: ok
  /update-widget:
    post:
      operationId: updateWidget
      requestBody:
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/UpdateWidget'
      responses:
        '200':
          description: ok
  /get-widget:
    post:
      operationId: getWidget
      requestBody:
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/GetWidget'
      responses:
        '200':
          description: ok
  /delete-widget:
    post:
      operationId: deleteWidget
      requestBody:
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/DeleteWidget'
      responses:
        '200':
          description: ok
";

const OLD_SCHEMAS: &str = r"
components:
  schemas:
    CreateWidget:
      type: object
      required: [name]
      properties:
        name:
          type: string
          description: Widget name
        legacy-mode:
          type: string
          description: Legacy mode
        old-flag:
          type: boolean
          description: Old flag
        protocol:
          type: string
          enum: [v1, v2]
    UpdateWidget:
      type: object
      required: [name]
      properties:
        name:
          type: string
        legacy-mode:
          type: string
    GetWidget:
      type: object
      required: [name]
      properties:
        name:
          type: string
        legacy-filter:
          type: string
    DeleteWidget:
      type: object
      properties:
        name:
          type: string
";

const CARRIED_SCHEMAS: &str = r"
components:
  schemas:
    CreateWidget:
      type: object
      required: [name]
      properties:
        name:
          type: string
          description: Widget name
        legacy-mode:
          type: string
          description: Legacy mode
          deprecated: true
          x-pleme-noop:
            removed_in: '4.2.0'
            since: '2026-12-01'
            note: the API ignores legacy mode
        old-flag:
          type: boolean
          description: Old flag
          deprecated: true
        protocol:
          type: string
          enum: [v2]
          x-pleme-deprecated-enum: [v1]
    UpdateWidget:
      type: object
      required: [name]
      properties:
        name:
          type: string
        legacy-mode:
          type: string
          deprecated: true
          x-pleme-noop:
            removed_in: '4.2.0'
            since: '2026-12-01'
            note: the API ignores legacy mode
    GetWidget:
      type: object
      required: [name]
      properties:
        name:
          type: string
        legacy-filter:
          type: string
          deprecated: true
          x-pleme-noop:
            removed_in: '4.2.0'
            since: '2026-12-01'
            note: the API ignores legacy mode
    DeleteWidget:
      type: object
      properties:
        name:
          type: string
";

#[must_use]
pub fn marker() -> NoopMarker {
    NoopMarker {
        removed_in: REMOVED_IN.to_string(),
        since: SINCE.to_string(),
        note: NOTE.to_string(),
    }
}

#[must_use]
pub fn message() -> String {
    marker().message()
}

#[must_use]
pub fn resource_spec() -> ResourceSpec {
    toml::from_str(RESOURCE_TOML).expect("noop fixture resource toml")
}

#[must_use]
pub fn data_source_spec() -> DataSourceSpec {
    toml::from_str(DATA_SOURCE_TOML).expect("noop fixture data source toml")
}

#[must_use]
pub fn old_spec_text() -> String {
    format!("{PATHS}{OLD_SCHEMAS}")
}

#[must_use]
pub fn carried_spec_text() -> String {
    format!("{PATHS}{CARRIED_SCHEMAS}")
}

#[must_use]
pub fn old_spec() -> Spec {
    Spec::from_str(&old_spec_text()).expect("noop fixture old spec")
}

#[must_use]
pub fn carried_spec() -> Spec {
    Spec::from_str(&carried_spec_text()).expect("noop fixture carried spec")
}

#[must_use]
pub fn old_resource() -> IacResource {
    resolve_resource(&resource_spec(), &old_spec(), &ProviderDefaults::default())
        .expect("noop fixture old resource")
}

#[must_use]
pub fn carried_resource() -> IacResource {
    resolve_resource(&resource_spec(), &carried_spec(), &ProviderDefaults::default())
        .expect("noop fixture carried resource")
}

#[must_use]
pub fn carried_data_source() -> IacDataSource {
    resolve_data_source(&data_source_spec(), &carried_spec(), &ProviderDefaults::default())
        .expect("noop fixture carried data source")
}
