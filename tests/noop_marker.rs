use iac_forge::sexpr::{FromSExpr, ToSExpr};
use iac_forge::testing::noop;
use iac_forge::{IacAttribute, IacType};

fn attr<'a>(attrs: &'a [IacAttribute], canonical: &str) -> &'a IacAttribute {
    attrs
        .iter()
        .find(|a| a.canonical_name == canonical)
        .unwrap_or_else(|| panic!("attribute {canonical} missing"))
}

#[test]
fn old_spec_field_is_live() {
    let r = noop::old_resource();
    let a = attr(&r.attributes, noop::NOOP_CANONICAL);
    assert!(a.noop.is_none());
    assert!(a.immutable);
    assert_eq!(a.read_path.as_deref(), Some(noop::NOOP_READ_PATH));
}

#[test]
fn reinstated_field_is_kept_as_noop() {
    let r = noop::carried_resource();
    let a = attr(&r.attributes, noop::NOOP_CANONICAL);
    assert_eq!(a.noop.as_ref(), Some(&noop::marker()));
    assert!(a.is_noop());
    assert!(!a.is_sent());
    assert!(!a.required);
    assert!(a.optional);
    assert!(!a.immutable);
    assert!(!a.update_only);
    assert!(a.read_path.is_none());
    assert!(a.default_value.is_none());
}

#[test]
fn noop_message_carries_note_release_and_date() {
    let msg = noop::message();
    assert!(msg.starts_with("deprecated, has no effect"));
    assert!(msg.contains(noop::NOTE));
    assert!(msg.contains(noop::REMOVED_IN));
    assert!(msg.contains(noop::SINCE));
    let r = noop::carried_resource();
    assert_eq!(
        attr(&r.attributes, noop::NOOP_CANONICAL).deprecation_message(),
        Some(msg)
    );
}

#[test]
fn deprecated_only_field_keeps_todays_behaviour() {
    let r = noop::carried_resource();
    let a = attr(&r.attributes, noop::DEPRECATED_ONLY_CANONICAL);
    assert!(a.noop.is_none());
    assert!(a.is_sent());
}

#[test]
fn deprecated_enum_value_stays_accepted() {
    let r = noop::carried_resource();
    let a = attr(&r.attributes, noop::ENUM_API);
    let values = a.enum_values.clone().expect("enum values");
    assert!(values.iter().any(|v| v == noop::DEPRECATED_ENUM_VALUE));
    assert!(values.iter().any(|v| v == "v2"));
    match &a.iac_type {
        IacType::Enum { values, .. } => {
            assert!(values.iter().any(|v| v == noop::DEPRECATED_ENUM_VALUE));
        }
        other => panic!("expected enum, got {other:?}"),
    }
}

#[test]
fn data_source_input_is_kept_as_noop() {
    let ds = noop::carried_data_source();
    let a = attr(&ds.attributes, noop::NOOP_DS_CANONICAL);
    assert_eq!(a.noop.as_ref(), Some(&noop::marker()));
    assert!(a.optional);
    assert!(a.computed);
    assert!(a.read_path.is_none());
}

#[test]
fn noop_round_trips_through_sexpr() {
    let r = noop::carried_resource();
    let a = attr(&r.attributes, noop::NOOP_CANONICAL).clone();
    let back = IacAttribute::from_sexpr(&a.to_sexpr()).expect("round trip");
    assert_eq!(back, a);
}

#[test]
fn unmarked_attribute_emission_is_unchanged() {
    let r = noop::carried_resource();
    let a = attr(&r.attributes, "name");
    assert!(!a.to_sexpr().emit().contains(":noop"));
    assert!(!serde_json::to_string(a).expect("json").contains("noop"));
}

#[test]
fn noop_markers_lookup_names_the_marked_properties() {
    let markers = iac_forge::noop_markers(&noop::carried_spec(), "CreateWidget");
    assert_eq!(markers.get(noop::NOOP_API), Some(&noop::marker()));
    assert!(!markers.contains_key(noop::DEPRECATED_ONLY_API));
    assert!(!markers.contains_key(noop::KEPT_API));
    assert!(iac_forge::noop_markers(&noop::old_spec(), "CreateWidget").is_empty());
    let enums = iac_forge::deprecated_enum_values(&noop::carried_spec(), "CreateWidget");
    assert_eq!(
        enums.get(noop::ENUM_API),
        Some(&vec![noop::DEPRECATED_ENUM_VALUE.to_string()])
    );
}
