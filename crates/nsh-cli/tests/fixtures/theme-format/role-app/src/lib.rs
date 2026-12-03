//! A UI set that registers a component look schema (`Banner`).

use nsh_core::{
    element::{ComponentLookSchema, LookFieldSchema, LookFieldType},
    prelude::*,
};

/// The crate's UI set (`nsh.json` `"rust"`): its look schemas.
#[native_module("theme-format-role-app/native")]
fn native(registry: &mut Registry) {
    registry.look_schemas([ComponentLookSchema {
        library: "theme-format-role-app/native".into(),
        component: "Banner".into(),
        axes: Vec::new(),
        fields: vec![LookFieldSchema::new("background", LookFieldType::Color)],
    }]);
}
