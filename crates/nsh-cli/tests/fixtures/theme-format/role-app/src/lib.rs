//! A UI set that registers module default tokens.

use nsh_core::{element::ModuleTokens, prelude::*};

/// The crate's UI set (`nsh.json` `"rust"`): its module tokens.
#[native_module("theme-format-role-app/native")]
fn native(registry: &mut Registry) {
    registry.module_tokens(ModuleTokens::new(
        "theme-format-role-app",
        "Role App",
        r##"{ "tokens": { "banner.background": { "kind": "color", "value": "#ffffff" } } }"##,
    ));
}
