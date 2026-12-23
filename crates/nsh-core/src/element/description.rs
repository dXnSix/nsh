//! UI sets as data: what the toolchain needs to know of a set without
//! linking it. The bundler, the bytecode compiler and `.nsh/types` see a
//! set through its [`SetDescription`]: its specifier, its exports and their
//! kinds, its TypeScript declarations, the runtime values it re-exports
//! and the files it ships. Nothing in it runs a component.
//!
//! The prebuilt `nsh` describes the sets it links itself (the mobile UI).
//! An app's own crates (`nsh.json` `"rust"`) are described by a small
//! program `nsh` generates for the app (`nsh-cli` `rust_app.rs`): it links
//! only the app's crates and nsh-core, calls each crate's
//! `#[native_module]` entry and prints a [`Description`] as JSON
//! ([`Description::to_json`]), which `nsh` reads back
//! ([`Description::from_json`]). It lists every set the entries serve
//! ([`Registry::served_sets`]: their submodules and the libraries' sets
//! they serve), each with the entry that serves it
//! ([`SetDescription::entry`]). The document carries its format
//! ([`FORMAT`]) and the version of nsh-core that wrote it ([`VERSION`]):
//! `nsh` takes only its own.
//!
//! A set `#[native_module]` splits into parts, one per component its
//! function registers on its own, has its parts described too, under a key
//! of their own that only nsh's tools read: the describe program, on the
//! machine that builds the app, makes the set both ways and keeps them
//! only when they register the same.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use super::{PrimitiveKind, PrimitiveSpec, PropInspectorMeta, Registry};

/// The version of the JSON format of a [`Description`]: bumped when a
/// reader of the previous format would misread it. What such a reader
/// can skip, an optional key, does not bump it.
pub const FORMAT: u32 = 10;

/// The version of nsh-core that writes descriptions: the version of nsh
/// the app's crates were built with.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What kind of value an export of a set is: how JS reaches it, as the
/// bundler (hints about JSX tags) and the bytecode compiler (the names a
/// module exports) see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportKind {
    /// A Rust component (`registry.register::<C>()`), with the functions of
    /// a module of the same name if the set has one.
    Component,
    /// A module object (`registry.module::<M>()`).
    Module,
    /// One function of a flat module.
    Function,
    /// A Rust class (`#[class]`).
    Class,
    /// A runtime value the set exports as it is
    /// ([`Registry::reexport`], [`Registry::native_values`]), or a constant
    /// of a flat module.
    Value,
}

impl ExportKind {
    /// Its name in the JSON format.
    pub fn as_str(self) -> &'static str {
        match self {
            ExportKind::Component => "component",
            ExportKind::Module => "module",
            ExportKind::Function => "function",
            ExportKind::Class => "class",
            ExportKind::Value => "value",
        }
    }

    /// The kind named `name` in the JSON format.
    pub fn parse(name: &str) -> Option<ExportKind> {
        Some(match name {
            "component" => ExportKind::Component,
            "module" => ExportKind::Module,
            "function" => ExportKind::Function,
            "class" => ExportKind::Class,
            "value" => ExportKind::Value,
            _ => return None,
        })
    }
}

/// One export of a set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportDescription {
    /// The name JS imports it by.
    pub name: String,
    /// What it is.
    pub kind: ExportKind,
}

/// A file a set ships ([`Registry::assets`], [`Registry::assets_for`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetDescription {
    /// Its path among the app's assets (`@gallery-native/logo@2x.png`).
    pub path: String,
    /// The file, where the set's crate was built.
    pub source: String,
    /// The targets it is for; none: every target.
    pub targets: Vec<crate::platform::Os>,
}

/// A UI set as data: everything the toolchain reads from a [`Registry`].
#[derive(Debug, Clone, PartialEq)]
pub struct SetDescription {
    /// The specifier apps import it by (`nsh/base`, `gallery/native`).
    pub specifier: String,
    /// The index, in the list of registries [`Description::of`] was given,
    /// of the one that serves it (the first, when two do): an app's crate,
    /// whose entry's own set is the first set of that index, then its
    /// submodules and the sets it serves ([`Registry::serve`]). 0 for a set
    /// described on its own ([`SetDescription::of`]).
    pub entry: usize,
    /// Its exports, each name once, in the order a module declares them.
    pub exports: Vec<ExportDescription>,
    /// The TypeScript declarations of its components, modules and classes
    /// ([`super::declarations`]); the values it re-exports are declared by
    /// the runtime that makes them.
    pub declarations: String,
    /// The runtime values it exports as they are ([`Registry::reexport`]).
    pub reexported_values: Vec<String>,
    /// The runtime types it exports as they are ([`Registry::reexport`]).
    pub reexported_types: Vec<String>,
    /// The values the runtime makes for it ([`Registry::native_values`]).
    pub native_values: Vec<String>,
    /// The files it ships.
    pub assets: Vec<AssetDescription>,
    /// The exports TS sees without a doc comment ([`Registry::undocumented`]),
    /// which the toolchain warns of.
    pub undocumented: Vec<String>,
    /// The class extensions it registers ([`Registry::class_extension`]):
    /// the methods `.nsh/types` adds to its classes' other declarations.
    pub class_extensions: Vec<ClassExtensionDescription>,
    /// The Rust type of each class it exports, by the class's JS name:
    /// what tells an extension's class from another of the same name.
    pub class_types: Vec<ClassTypeDescription>,
    /// The Rust type of each component it registers, by its export: what
    /// tells the toolchain two sets register one component
    /// ([`component_clash`]).
    pub component_types: Vec<ComponentTypeDescription>,
    /// Compiled JSX primitives declared by this set (`Registry::primitive_*`).
    pub primitives: Vec<PrimitiveSpec>,
}

/// A component a set registers, by its export and its Rust type.
#[non_exhaustive]
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ComponentTypeDescription {
    /// The name JS imports it by.
    pub name: String,
    /// Its Rust type, the name the core makes it by
    /// ([`super::ComponentSpec::name`]: `app::chart::Chart`).
    pub rust_type: String,
    /// Optional per-prop Studio Inspector metadata (`#[inspector(...)]`), keyed by JS prop name.
    pub inspector: BTreeMap<String, PropInspectorMeta>,
}

impl ComponentTypeDescription {
    /// Component `name` (its export) of Rust type `rust_type`.
    pub fn new(name: impl Into<String>, rust_type: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            rust_type: rust_type.into(),
            inspector: BTreeMap::new(),
        }
    }

    /// Component `name` (its export) of Rust type `rust_type` with per-prop Inspector metadata.
    pub fn with_inspector(
        name: impl Into<String>,
        rust_type: impl Into<String>,
        inspector: BTreeMap<String, PropInspectorMeta>,
    ) -> Self {
        Self {
            name: name.into(),
            rust_type: rust_type.into(),
            inspector,
        }
    }
}

/// A class a set exports, by its JS name and its Rust type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassTypeDescription {
    /// Its JS name.
    pub name: String,
    /// Its Rust type (`app::AppBuilder`).
    pub rust_type: String,
}

/// A class extension a set registers ([`Registry::class_extension`]), as
/// data: what `.nsh/types` declares of it where another set declares its
/// class (`export interface <class><generics> { <members> }`, which
/// TypeScript merges with the class).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassExtensionDescription {
    /// The JS name of the class it adds methods to.
    pub class: String,
    /// That class's Rust type ([`ClassTypeDescription::rust_type`]).
    pub class_type: String,
    /// The class's type parameters as its declaration writes them
    /// (`<T>`), or nothing.
    pub generics: String,
    /// The methods it adds, as lines of a class body with their doc
    /// comments.
    pub members: String,
    /// Its Rust type, telling two extensions apart.
    pub extension: String,
}

impl ClassExtensionDescription {
    /// The class extensions `registry` registers, by their class's name,
    /// then their type's ([`Registry::class_extensions`]).
    pub fn of(registry: &Registry) -> Vec<ClassExtensionDescription> {
        registry
            .class_extensions()
            .into_iter()
            .map(|def| ClassExtensionDescription {
                class: def.class.name.to_owned(),
                class_type: (def.class.type_name)().to_owned(),
                generics: super::component::class_generics(def.class),
                members: super::component::extension_lines(def),
                extension: (def.type_name)().to_owned(),
            })
            .collect()
    }
}

/// The first component two of `sets` register, by its Rust type
/// ([`SetDescription::component_types`]): the message an engine serving
/// them would panic with as it starts ([`Registry::merged`]), which the
/// toolchain reports before building anything. `None`: no component is
/// registered twice.
pub fn component_clash(sets: &[SetDescription]) -> Option<String> {
    let mut seen: Vec<(&str, &str)> = Vec::new();
    for (i, set) in sets.iter().enumerate() {
        // A set listed twice is one set.
        if sets[..i].iter().any(|s| s.specifier == set.specifier) {
            continue;
        }
        for component in &set.component_types {
            let rust_type = component.rust_type.as_str();
            if let Some((_, first)) = seen.iter().find(|(t, _)| *t == rust_type) {
                return Some(super::component::in_two_sets(
                    rust_type,
                    true,
                    Some(first),
                    Some(&set.specifier),
                ));
            }
            seen.push((rust_type, &set.specifier));
        }
    }
    None
}

impl SetDescription {
    /// The description of `registry`, if it is a set apps import (it has a
    /// specifier). A file whose path the build did not keep is left out;
    /// the description to ship files from is `SetDescription::from`, which
    /// refuses one.
    pub fn of(registry: &Registry) -> Option<SetDescription> {
        let specifier = registry.specifier()?;
        let specs = registry.specs();
        let modules = registry.module_specs();
        let mut exports: Vec<ExportDescription> = Vec::new();
        let mut add = |name: &str, kind: ExportKind| {
            if !exports.iter().any(|e| e.name == name) {
                exports.push(ExportDescription {
                    name: name.to_owned(),
                    kind,
                });
            }
        };
        for spec in &specs {
            add(&spec.export, ExportKind::Component);
        }
        for m in &modules {
            if specs.iter().any(|s| s.export == m.name)
                || (!m.flat && registry.function_members(m.name).is_some())
            {
                continue;
            }
            if m.flat {
                for f in &m.functions {
                    add(f.name, ExportKind::Function);
                }
                for constant in &m.constants {
                    add(constant.name, ExportKind::Value);
                }
            } else {
                add(m.name, ExportKind::Module);
            }
        }
        for class in registry.class_specs() {
            add(class.name, ExportKind::Class);
        }
        let (values, types) = registry.reexports();
        for value in values.iter().chain(registry.native_value_names()) {
            add(value, ExportKind::Value);
        }
        for primitive in registry.primitives() {
            add(&primitive.export, ExportKind::Value);
        }
        let strings = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect();
        Some(SetDescription {
            specifier: specifier.to_owned(),
            entry: 0,
            exports,
            declarations: super::declarations(registry, &[]),
            reexported_values: strings(values),
            reexported_types: strings(types),
            native_values: strings(registry.native_value_names()),
            // The JSX compiler of the web runtime describes sets in a
            // release build that keeps no paths and ships no files: what
            // it reads are the exports, so a file without a path is left
            // out here. What the toolchain ships files from,
            // `From<&Registry>` and so `Description::of`, refuses one.
            assets: registry
                .scoped_asset_files()
                .filter_map(|(targets, file)| {
                    Some(AssetDescription {
                        path: file.path().to_owned(),
                        source: file.source?.to_owned(),
                        targets: targets.to_vec(),
                    })
                })
                .collect(),
            undocumented: registry.undocumented(),
            class_extensions: ClassExtensionDescription::of(registry),
            class_types: registry
                .class_specs()
                .iter()
                .map(|c| ClassTypeDescription {
                    name: c.name.to_owned(),
                    rust_type: (c.def.type_name)().to_owned(),
                })
                .collect(),
            component_types: specs
                .iter()
                .map(|c| {
                    let inspector: BTreeMap<String, PropInspectorMeta> = c
                        .props
                        .iter()
                        .filter_map(|p| {
                            let meta = p.inspector.as_ref().filter(|m| !m.is_empty())?;
                            Some((p.name.to_owned(), meta.clone()))
                        })
                        .collect();
                    ComponentTypeDescription::with_inspector(c.export.clone(), c.name, inspector)
                })
                .collect(),
            primitives: registry.primitives().to_vec(),
        })
    }

    /// The names of the exports of `kind`.
    pub fn exports_of(&self, kind: ExportKind) -> impl Iterator<Item = &str> {
        self.exports
            .iter()
            .filter(move |e| e.kind == kind)
            .map(|e| e.name.as_str())
    }

    fn to_value(&self) -> Value {
        json!({
            "specifier": self.specifier,
            "entry": self.entry,
            "exports": self.exports.iter().map(|e| json!({
                "name": e.name,
                "kind": e.kind.as_str(),
            })).collect::<Vec<_>>(),
            "declarations": self.declarations,
            "reexports": {
                "values": self.reexported_values,
                "types": self.reexported_types,
            },
            "native_values": self.native_values,
            "assets": self.assets.iter().map(|a| json!({
                "path": a.path,
                "source": a.source,
                "targets": a.targets.iter().map(|t| t.name()).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
            "undocumented": self.undocumented,
            "classExtensions": self.class_extensions.iter().map(|e| json!({
                "class": e.class,
                "classType": e.class_type,
                "generics": e.generics,
                "members": e.members,
                "extension": e.extension,
            })).collect::<Vec<_>>(),
            "classTypes": self.class_types.iter().map(|c| json!({
                "name": c.name,
                "type": c.rust_type,
            })).collect::<Vec<_>>(),
            "componentTypes": self.component_types.iter().map(|c| {
                let mut obj = Map::new();
                obj.insert("name".into(), json!(c.name));
                obj.insert("type".into(), json!(c.rust_type));
                if !c.inspector.is_empty()
                    && let Ok(val) = serde_json::to_value(&c.inspector)
                {
                    obj.insert("inspector".into(), val);
                }
                Value::Object(obj)
            }).collect::<Vec<_>>(),
            "primitives": self.primitives.iter().map(|p| match &p.kind {
                PrimitiveKind::Host { tag, default_class } => json!({
                    "export": p.export,
                    "kind": "host",
                    "tag": tag,
                    "defaultClass": default_class,
                }),
                PrimitiveKind::List => json!({
                    "export": p.export,
                    "kind": "list",
                }),
                PrimitiveKind::Component(tag) => json!({
                    "export": p.export,
                    "kind": "component",
                    "tag": tag,
                }),
                PrimitiveKind::If => json!({
                    "export": p.export,
                    "kind": "if",
                }),
                PrimitiveKind::Each => json!({
                    "export": p.export,
                    "kind": "each",
                }),
            }).collect::<Vec<_>>(),
        })
    }

    fn from_value(value: &Value, at: &str) -> Result<SetDescription, String> {
        let set = object(value, at)?;
        let specifier = string(set, "specifier", at)?;
        if specifier.is_empty() {
            return Err(format!("{at}.specifier is empty"));
        }
        let at = format!("{at} ({specifier})");
        let exports = array(set, "exports", &at)?
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let at = format!("{at}.exports[{i}]");
                let e = object(e, &at)?;
                let kind = string(e, "kind", &at)?;
                Ok(ExportDescription {
                    name: string(e, "name", &at)?,
                    kind: ExportKind::parse(&kind)
                        .ok_or_else(|| format!("{at}.kind: unknown kind {kind:?}"))?,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let reexports = object(
            set.get("reexports")
                .ok_or_else(|| format!("{at}: no reexports"))?,
            &format!("{at}.reexports"),
        )?;
        let assets = array(set, "assets", &at)?
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let at = format!("{at}.assets[{i}]");
                let a = object(a, &at)?;
                // A description from before `assets_for` has no targets:
                // every target.
                let targets = match a.get("targets") {
                    None => Vec::new(),
                    Some(_) => strings(a, "targets", &at)?
                        .iter()
                        .map(|name| {
                            crate::platform::Os::from_name(name)
                                .ok_or_else(|| format!("{at}: unknown target {name}"))
                        })
                        .collect::<Result<Vec<_>, String>>()?,
                };
                Ok(AssetDescription {
                    path: string(a, "path", &at)?,
                    source: string(a, "source", &at)?,
                    targets,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let entry = set
            .get("entry")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| format!("{at}: no index entry"))?;
        Ok(SetDescription {
            specifier,
            entry,
            exports,
            declarations: string(set, "declarations", &at)?,
            reexported_values: strings(reexports, "values", &format!("{at}.reexports"))?,
            reexported_types: strings(reexports, "types", &format!("{at}.reexports"))?,
            native_values: strings(set, "native_values", &at)?,
            assets,
            undocumented: strings(set, "undocumented", &at)?,
            class_extensions: array(set, "classExtensions", &at)?
                .iter()
                .enumerate()
                .map(|(i, e)| {
                    let at = format!("{at}.classExtensions[{i}]");
                    let e = object(e, &at)?;
                    Ok(ClassExtensionDescription {
                        class: string(e, "class", &at)?,
                        class_type: string(e, "classType", &at)?,
                        generics: string(e, "generics", &at)?,
                        members: string(e, "members", &at)?,
                        extension: string(e, "extension", &at)?,
                    })
                })
                .collect::<Result<Vec<_>, String>>()?,
            class_types: array(set, "classTypes", &at)?
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let at = format!("{at}.classTypes[{i}]");
                    let c = object(c, &at)?;
                    Ok(ClassTypeDescription {
                        name: string(c, "name", &at)?,
                        rust_type: string(c, "type", &at)?,
                    })
                })
                .collect::<Result<Vec<_>, String>>()?,
            component_types: array(set, "componentTypes", &at)?
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let at = format!("{at}.componentTypes[{i}]");
                    let c = object(c, &at)?;
                    let inspector = match c.get("inspector") {
                        None | Some(Value::Null) => BTreeMap::new(),
                        Some(val) => serde_json::from_value::<BTreeMap<String, PropInspectorMeta>>(
                            val.clone(),
                        )
                        .map_err(|e| format!("{at}.inspector: {e}"))?,
                    };
                    Ok(ComponentTypeDescription::with_inspector(
                        string(c, "name", &at)?,
                        string(c, "type", &at)?,
                        inspector,
                    ))
                })
                .collect::<Result<Vec<_>, String>>()?,
            primitives: match set.get("primitives") {
                None => Vec::new(),
                Some(_) => array(set, "primitives", &at)?
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        let at = format!("{at}.primitives[{i}]");
                        let p = object(p, &at)?;
                        let export = string(p, "export", &at)?;
                        let kind = match string(p, "kind", &at)?.as_str() {
                            "host" => PrimitiveKind::Host {
                                tag: string(p, "tag", &at)?,
                                default_class: match p.get("defaultClass") {
                                    Some(_) => string(p, "defaultClass", &at)?,
                                    None => String::new(),
                                },
                            },
                            "list" => PrimitiveKind::List,
                            "component" => PrimitiveKind::Component(string(p, "tag", &at)?),
                            "if" => PrimitiveKind::If,
                            "each" => PrimitiveKind::Each,
                            other => {
                                return Err(format!("{at}.kind: unknown primitive kind {other:?}"));
                            }
                        };
                        Ok(PrimitiveSpec { export, kind })
                    })
                    .collect::<Result<Vec<_>, String>>()?,
            },
        })
    }
}

impl From<&Registry> for SetDescription {
    /// [`SetDescription::of`] a UI set, with every file it ships: the
    /// description `nsh` serves and packages the files from.
    ///
    /// # Panics
    ///
    /// When `registry` has no specifier: it is no set apps import. When
    /// the build kept no path of one of its files ([`AssetFile::source`]
    /// is `None`, a release build without nsh-core's `declarations`): the
    /// apps would ship without the file.
    ///
    /// [`AssetFile::source`]: super::AssetFile::source
    #[track_caller]
    fn from(registry: &Registry) -> Self {
        let set = SetDescription::of(registry).expect("a UI set: a registry with a specifier");
        let unknown: Vec<&str> = registry
            .asset_files()
            .filter(|file| file.source.is_none())
            .map(|file| file.uri)
            .collect();
        assert!(
            unknown.is_empty(),
            "{}: this build of UI set {} kept no path of {}; describe UI sets in a \
             development build or with nsh-core's `declarations` feature",
            unknown.join(", "),
            set.specifier,
            if unknown.len() == 1 {
                "the file"
            } else {
                "these files"
            },
        );
        set
    }
}

impl From<Registry> for SetDescription {
    /// [`SetDescription::of`] a UI set, as [`From<&Registry>`].
    #[track_caller]
    fn from(registry: Registry) -> Self {
        SetDescription::from(&registry)
    }
}

/// A named design-time variant of a Rust ViewModel (`description.json`
/// `view_models[].design_variants`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ViewModelVariantDescription {
    /// Stable variant identifier (e.g. `"Empty"`, `"Filled"`).
    pub id: String,
    /// Human-readable label (e.g. `"Empty"`, `"Filled"`).
    pub label: String,
}

/// Additive metadata for a Rust ViewModel exported by a UI set
/// (`description.json` `view_models[]`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ViewModelDescription {
    /// Exported JS/TS class name (e.g. `"OrdersVm"`).
    pub class_name: String,
    /// Module specifier exporting the class (e.g. `"app/native"`).
    pub module: String,
    /// Optional contract / interface name implemented by this ViewModel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract: Option<String>,
    /// Named design-time variants registered for this ViewModel.
    #[serde(default)]
    pub design_variants: Vec<ViewModelVariantDescription>,
}

impl ViewModelDescription {
    fn to_value(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("class_name".into(), json!(self.class_name));
        obj.insert("module".into(), json!(self.module));
        if let Some(contract) = &self.contract {
            obj.insert("contract".into(), json!(contract));
        }
        obj.insert(
            "design_variants".into(),
            Value::Array(
                self.design_variants
                    .iter()
                    .map(|v| json!({ "id": v.id, "label": v.label }))
                    .collect(),
            ),
        );
        Value::Object(obj)
    }

    fn from_value(value: &Value, at: &str) -> Result<Self, String> {
        let vm = object(value, at)?;
        let contract = match vm.get("contract") {
            None | Some(Value::Null) => None,
            Some(_) => Some(string(vm, "contract", at)?),
        };
        let design_variants = match vm.get("design_variants") {
            None => Vec::new(),
            Some(_) => array(vm, "design_variants", at)?
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    let at = format!("{at}.design_variants[{i}]");
                    let v = object(v, &at)?;
                    Ok(ViewModelVariantDescription {
                        id: string(v, "id", &at)?,
                        label: string(v, "label", &at)?,
                    })
                })
                .collect::<Result<Vec<_>, String>>()?,
        };
        Ok(Self {
            class_name: string(vm, "class_name", at)?,
            module: string(vm, "module", at)?,
            contract,
            design_variants,
        })
    }
}

/// Additive metadata for a Rust service or ViewModel contract
/// (`description.json` `contracts[]`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ContractDescription {
    /// Rust trait name (e.g. `"UserService"`).
    pub trait_name: String,
    /// Exported JS/TS token identifier (e.g. `"UserService"`).
    pub token_export: String,
    /// TypeScript interface name (e.g. `"UserService"`).
    pub ts_interface: String,
    /// Module specifier exporting the contract (e.g. `"app/native"`).
    pub module: String,
    /// Whether this contract is a ViewModel contract (`true`) or service contract (`false`).
    pub is_view_model: bool,
}

impl ContractDescription {
    fn to_value(&self) -> Value {
        json!({
            "trait_name": self.trait_name,
            "token_export": self.token_export,
            "ts_interface": self.ts_interface,
            "module": self.module,
            "is_view_model": self.is_view_model,
        })
    }

    fn from_value(value: &Value, at: &str) -> Result<Self, String> {
        let c = object(value, at)?;
        let is_view_model = c
            .get("is_view_model")
            .and_then(Value::as_bool)
            .ok_or_else(|| format!("{at}: no boolean is_view_model"))?;
        Ok(Self {
            trait_name: string(c, "trait_name", at)?,
            token_export: string(c, "token_export", at)?,
            ts_interface: string(c, "ts_interface", at)?,
            module: string(c, "module", at)?,
            is_view_model,
        })
    }
}

pub(crate) fn merge_view_model(list: &mut Vec<ViewModelDescription>, desc: ViewModelDescription) {
    if let Some(existing) = list
        .iter_mut()
        .find(|v| v.class_name == desc.class_name && v.module == desc.module)
    {
        if desc.contract.is_some() {
            existing.contract = desc.contract;
        }
        for variant in desc.design_variants {
            if let Some(ev) = existing
                .design_variants
                .iter_mut()
                .find(|v| v.id == variant.id)
            {
                ev.label = variant.label;
            } else {
                existing.design_variants.push(variant);
            }
        }
    } else {
        list.push(desc);
    }
}

pub(crate) fn merge_contract(list: &mut Vec<ContractDescription>, desc: ContractDescription) {
    if let Some(existing) = list
        .iter_mut()
        .find(|c| c.trait_name == desc.trait_name && c.module == desc.module)
    {
        existing.token_export = desc.token_export;
        existing.ts_interface = desc.ts_interface;
        existing.is_view_model |= desc.is_view_model;
    } else {
        list.push(desc);
    }
}

/// The document an app's describe program prints: its crates' sets, in the
/// order `nsh.json` `"rust"` lists the crates, each crate's own set, then
/// its submodules and the sets it serves ([`SetDescription::entry`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Description {
    /// The version of nsh-core that wrote it ([`VERSION`]).
    pub nsh: String,
    /// The sets.
    pub sets: Vec<SetDescription>,
    /// Additive ViewModel metadata across the described sets (omitted in JSON when empty).
    pub view_models: Vec<ViewModelDescription>,
    /// Additive service/ViewModel contract metadata across the described sets (omitted in JSON when empty).
    pub contracts: Vec<ContractDescription>,
}

impl Description {
    /// The description of `sets` and every set they serve, each once
    /// ([`Registry::served_sets`]), with the index in `sets` of the one
    /// serving it ([`SetDescription::entry`]); written by this nsh-core.
    ///
    /// # Panics
    ///
    /// When one of those sets has no specifier (it is no UI set), two
    /// different ones have one specifier, or the build kept no path of one
    /// of their files (`SetDescription::from`).
    #[track_caller]
    pub fn of(sets: &[Registry]) -> Description {
        let mut view_models = Vec::new();
        let mut contracts = Vec::new();
        let sets: Vec<SetDescription> = Registry::served_sets_by_entry(sets)
            .into_iter()
            .map(|(entry, set)| {
                let spec = set.specifier().unwrap_or_default();
                for vm in set.view_model_descriptions() {
                    let mut vm = vm.clone();
                    if vm.module.is_empty() {
                        vm.module = spec.to_owned();
                    }
                    merge_view_model(&mut view_models, vm);
                }
                for contract in set.contract_descriptions() {
                    let mut contract = contract.clone();
                    if contract.module.is_empty() {
                        contract.module = spec.to_owned();
                    }
                    merge_contract(&mut contracts, contract);
                }
                SetDescription {
                    entry,
                    ..SetDescription::from(set)
                }
            })
            .collect();
        Description {
            nsh: VERSION.to_owned(),
            sets,
            view_models,
            contracts,
        }
    }

    fn to_doc_value(&self, written_sets: Vec<Value>) -> Value {
        let mut doc = Map::new();
        doc.insert("format".into(), json!(FORMAT));
        doc.insert("nsh".into(), json!(self.nsh));
        doc.insert("sets".into(), Value::Array(written_sets));
        if !self.view_models.is_empty() {
            doc.insert(
                "view_models".into(),
                Value::Array(
                    self.view_models
                        .iter()
                        .map(ViewModelDescription::to_value)
                        .collect(),
                ),
            );
        }
        if !self.contracts.is_empty() {
            doc.insert(
                "contracts".into(),
                Value::Array(
                    self.contracts
                        .iter()
                        .map(ContractDescription::to_value)
                        .collect(),
                ),
            );
        }
        Value::Object(doc)
    }

    /// The document as JSON.
    pub fn to_json(&self) -> String {
        let written_sets = self.sets.iter().map(SetDescription::to_value).collect();
        self.to_doc_value(written_sets).to_string()
    }

    /// Reads a document [`Description::to_json`] wrote. A document of
    /// another [`FORMAT`] is refused, saying which; whether its
    /// [`Description::nsh`] is the reader's own is the reader's call.
    pub fn from_json(text: &str) -> Result<Description, String> {
        let value: Value = serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
        let doc = object(&value, "the description")?;
        let format = doc
            .get("format")
            .and_then(Value::as_u64)
            .ok_or("the description has no format")?;
        if format != u64::from(FORMAT) {
            return Err(format!(
                "the description is in format {format}, and this nsh reads format {FORMAT}"
            ));
        }
        let sets = array(doc, "sets", "the description")?
            .iter()
            .enumerate()
            .map(|(i, set)| SetDescription::from_value(set, &format!("sets[{i}]")))
            .collect::<Result<Vec<_>, String>>()?;
        let view_models = match doc.get("view_models") {
            None => Vec::new(),
            Some(_) => array(doc, "view_models", "the description")?
                .iter()
                .enumerate()
                .map(|(i, vm)| ViewModelDescription::from_value(vm, &format!("view_models[{i}]")))
                .collect::<Result<Vec<_>, String>>()?,
        };
        let contracts = match doc.get("contracts") {
            None => Vec::new(),
            Some(_) => array(doc, "contracts", "the description")?
                .iter()
                .enumerate()
                .map(|(i, c)| ContractDescription::from_value(c, &format!("contracts[{i}]")))
                .collect::<Result<Vec<_>, String>>()?,
        };
        Ok(Description {
            nsh: string(doc, "nsh", "the description")?,
            sets,
            view_models,
            contracts,
        })
    }
}

/// What `#[native_module]` lists of a set it split into parts
/// (`app::__nsh_native_module_split`): the set's specifier, and each
/// part's name and function, `__set` (the rest of the function, for the
/// set as a whole) first.
#[doc(hidden)]
pub type Split = (&'static str, &'static [(&'static str, fn(&mut Registry))]);

/// A part of a UI set `#[native_module]` split: one per component its
/// function registers directly, and `__set`, the rest of the function.
/// A web runtime made for an app links each on its own
/// ([`describe_split`]).
///
/// For nsh's tools; it may change.
#[doc(hidden)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct PartDescription {
    /// Its name: the component's type as registered, or `__set`.
    pub name: String,
    /// The names of the exports it registers.
    pub exports: Vec<String>,
    /// Whether it registers for the set as a whole (`__set`): an app that
    /// imports the set, or one of its submodules, in any way needs it.
    pub set_level: bool,
    /// The specifiers of the sets it serves under its set's
    /// ([`Registry::submodule`]): what an app imports from them is this
    /// part's.
    pub submodules: Vec<String>,
}

/// The parts of one of the sets of a description ([`describe_split`],
/// [`parts_from_json`]).
///
/// For nsh's tools; it may change.
#[doc(hidden)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SetParts {
    /// The set's specifier.
    pub specifier: String,
    /// Its parts, in order; none: the set is linked whole.
    pub parts: Vec<PartDescription>,
    /// Whether `#[native_module]` split the set's function, but its parts
    /// do not register what the function does as written: they are
    /// dropped, and the set is linked whole.
    pub split_changes: bool,
    /// For a split-capable served UI set ([`Registry::split_parts`]), the Cargo
    /// package name exposing `set_of` and `parts::<name>`. `None` for a crate's
    /// own `#[native_module]` split.
    pub split_package: Option<String>,
    /// For a split-capable served UI set, the specifier of the parent set that
    /// served it.
    pub served_by: Option<String>,
}

/// What an app's describe program prints: [`Description::to_json`] of the
/// sets `sets` make, with the parts of each one `split` (in the same
/// order) lists. The parts are kept only when the set they make, one after
/// the other as a web runtime that links them all makes it, describes as
/// the function's does, submodules and all, and has what the description
/// leaves out (`Registry::undescribed`); otherwise the set is written
/// with `"split_changes"`, and linked whole. The program makes the set of
/// parts again in a process of its own (`--split <index>`), so each way of
/// making a set runs once in its process.
///
/// For nsh's tools; it may change.
#[doc(hidden)]
pub fn describe_split(sets: &[fn() -> Registry], split: &[fn() -> Option<Split>]) -> String {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some("--split") {
        let split = args
            .next()
            .and_then(|i| split.get(i.parse::<usize>().ok()?)?());
        let made = split.map(|split| compared(&made_of_parts(split)));
        return made.unwrap_or_default().to_string();
    }
    describe_with(sets, split, |i| {
        let out = std::process::Command::new(std::env::current_exe().ok()?)
            .args(["--split", &i.to_string()])
            .stderr(std::process::Stdio::inherit())
            .output()
            .ok()?;
        out.status.success().then_some(())?;
        serde_json::from_slice(&out.stdout).ok()
    })
}

/// [`describe_split`], `parted(i)` [`compared`] of the set the parts of
/// `split[i]` make (none when making it fails).
fn describe_with(
    sets: &[fn() -> Registry],
    split: &[fn() -> Option<Split>],
    parted: impl Fn(usize) -> Option<Value>,
) -> String {
    let built: Vec<Registry> = sets.iter().map(|set| set()).collect();
    let description = Description::of(&built);
    let mut written: Vec<Value> = description
        .sets
        .iter()
        .map(SetDescription::to_value)
        .collect();
    // The crate each set comes from, as a host reports it; a submodule
    // that records none counts as its parent's.
    for (value, (entry, registry)) in written
        .iter_mut()
        .zip(Registry::served_sets_by_entry(&built))
    {
        if let Some(krate) = registry.defining_crate().or(built[entry].defining_crate()) {
            value["crate"] = json!({ "name": krate.name, "version": krate.version });
        }
        // A set served as a submodule under `built[entry]` says which set
        // serves it (`submodules_from_json`).
        if !std::ptr::eq(registry, &built[entry])
            && let Some(parent) = built[entry].specifier()
        {
            value["submodule_of"] = json!(parent);
        }
    }
    let mut own_parts: Vec<Option<Vec<PartDescription>>> = vec![None; built.len()];
    for (i, set) in built.iter().enumerate() {
        let Some(split) = split.get(i).and_then(|split| split()) else {
            continue;
        };
        let Some(first) = description.sets.iter().position(|s| s.entry == i) else {
            continue;
        };
        let own_described = Description::of(std::slice::from_ref(set)).sets;
        if parted(i).is_some_and(|parted| parted == compared(set)) {
            let parts = parts_of(split, &own_described);
            written[first]["parts"] = parts.iter().map(PartDescription::to_value).collect();
            own_parts[i] = Some(parts);
        } else {
            written[first]["split_changes"] = Value::Bool(true);
        }
    }
    // Split-capable served/submodule sets (`Registry::split_parts`): promote
    // each one whose serving call is isolated in its own non-set-level part in
    // every crate entry that serves it.
    let mut described_served: Vec<&str> = Vec::new();
    for (entry, root) in built.iter().enumerate() {
        for sub in root.sets().into_iter().skip(1) {
            let Some((package, sub_parts)) = sub.split_parts_info() else {
                continue;
            };
            let Some(sub_specifier) = sub.specifier() else {
                continue;
            };
            if sub_parts.is_empty() || described_served.contains(&sub_specifier) {
                continue;
            }
            described_served.push(sub_specifier);
            let isolated_everywhere = built.iter().enumerate().all(|(j, other)| {
                let serves_it = other
                    .sets()
                    .iter()
                    .skip(1)
                    .any(|s| s.specifier() == Some(sub_specifier));
                if !serves_it {
                    return true;
                }
                let Some(parts_j) = own_parts[j].as_deref() else {
                    return false;
                };
                let has_isolated = parts_j.iter().any(|p| {
                    !p.set_level
                        && p.exports.is_empty()
                        && p.submodules.len() == 1
                        && p.submodules[0] == sub_specifier
                });
                let leaks_elsewhere = parts_j.iter().any(|p| {
                    (p.set_level || !p.exports.is_empty() || p.submodules.len() != 1)
                        && p.submodules.iter().any(|s| s == sub_specifier)
                });
                has_isolated && !leaks_elsewhere
            });
            if !isolated_everywhere {
                continue;
            }
            let Some(sub_idx) = description
                .sets
                .iter()
                .position(|s| s.specifier == sub_specifier)
            else {
                continue;
            };
            let sub_described = Description::of(std::slice::from_ref(sub)).sets;
            let Some((sub_desc, nested_subs)) = sub_described.split_first() else {
                continue;
            };
            let parts = served_parts_of(sub_specifier, sub_parts, sub_desc, nested_subs);
            // Only promote if every nested set served by `sub` is accounted for
            // by one of its parts.
            let all_nested_covered = nested_subs
                .iter()
                .all(|ns| parts.iter().any(|p| p.submodules.contains(&ns.specifier)));
            if !all_nested_covered {
                continue;
            }
            let owner_specifier = built[description.sets[sub_idx].entry]
                .specifier()
                .or_else(|| built[entry].specifier())
                .unwrap_or_default();
            written[sub_idx]["parts"] = parts.iter().map(PartDescription::to_value).collect();
            written[sub_idx]["split_package"] = Value::String(package.to_owned());
            if !owner_specifier.is_empty() {
                written[sub_idx]["served_by"] = Value::String(owner_specifier.to_owned());
            }
        }
    }
    description.to_doc_value(written).to_string()
}

/// What the describe program compares of a set made two ways: its
/// description, submodules and all, and what the description leaves out
/// ([`Registry::undescribed`]).
fn compared(set: &Registry) -> Value {
    let described = Description::of(std::slice::from_ref(set));
    json!({
        "sets": described.sets.iter().map(SetDescription::to_value).collect::<Vec<_>>(),
        "view_models": described.view_models.iter().map(ViewModelDescription::to_value).collect::<Vec<_>>(),
        "contracts": described.contracts.iter().map(ContractDescription::to_value).collect::<Vec<_>>(),
        "undescribed": set.undescribed(),
    })
}

/// The set the parts of `split` make, one after the other.
fn made_of_parts((specifier, parts): Split) -> Registry {
    let mut set = Registry::ui_set(specifier);
    for (_, register) in parts {
        register(&mut set);
    }
    set
}

/// The parts `split` lists of the set `described` (its description, then
/// its submodules'): a component's part exports what it registers into a
/// set alone, and a served-set part records the sets it serves/submodules;
/// `__set` keeps the remaining exports and remaining submodules.
fn parts_of((specifier, parts): Split, described: &[SetDescription]) -> Vec<PartDescription> {
    let Some((set, submodules)) = described.split_first() else {
        return Vec::new();
    };
    let mut out: Vec<PartDescription> = parts
        .iter()
        .map(|&(name, register)| {
            let mut part = PartDescription {
                name: name.to_owned(),
                ..PartDescription::default()
            };
            if name == "__set" {
                part.set_level = true;
            } else {
                let mut alone = Registry::ui_set(specifier);
                register(&mut alone);
                part.exports = SetDescription::of(&alone)
                    .map(|s| s.exports.into_iter().map(|e| e.name).collect())
                    .unwrap_or_default();
                part.submodules = alone
                    .sets()
                    .into_iter()
                    .skip(1)
                    .filter_map(|s| s.specifier().map(str::to_owned))
                    .collect();
            }
            part
        })
        .collect();
    let taken: Vec<String> = out.iter().flat_map(|p| p.exports.clone()).collect();
    let taken_subs: Vec<String> = out.iter().flat_map(|p| p.submodules.clone()).collect();
    if let Some(rest) = out.iter_mut().find(|p| p.set_level) {
        rest.exports = set
            .exports
            .iter()
            .map(|e| e.name.clone())
            .filter(|e| !taken.contains(e))
            .collect();
        rest.submodules = submodules
            .iter()
            .map(|s| s.specifier.clone())
            .filter(|s| !taken_subs.contains(s))
            .collect();
    }
    out
}

/// The parts of a split-capable served UI set ([`Registry::split_parts`]):
/// each part records the exports and submodules it registers into a fresh set;
/// `"core"` or `"__set"` (when present) is marked `set_level` and absorbs any
/// remaining set-level exports and submodules.
fn served_parts_of(
    specifier: &'static str,
    parts: &[super::component::SplitPart],
    set: &SetDescription,
    submodules: &[SetDescription],
) -> Vec<PartDescription> {
    let mut out: Vec<PartDescription> = parts
        .iter()
        .map(|&(name, register)| {
            let mut alone = Registry::ui_set(specifier);
            register(&mut alone);
            let exports = SetDescription::of(&alone)
                .map(|s| s.exports.into_iter().map(|e| e.name).collect())
                .unwrap_or_default();
            let subs = alone
                .sets()
                .into_iter()
                .skip(1)
                .filter_map(|s| s.specifier().map(str::to_owned))
                .collect();
            PartDescription {
                name: name.to_owned(),
                exports,
                set_level: name == "core" || name == "__set",
                submodules: subs,
            }
        })
        .collect();
    let taken: Vec<String> = out
        .iter()
        .filter(|p| !p.set_level)
        .flat_map(|p| p.exports.clone())
        .collect();
    let taken_subs: Vec<String> = out
        .iter()
        .filter(|p| !p.set_level)
        .flat_map(|p| p.submodules.clone())
        .collect();
    if let Some(rest) = out.iter_mut().find(|p| p.set_level) {
        for e in &set.exports {
            if !taken.contains(&e.name) && !rest.exports.contains(&e.name) {
                rest.exports.push(e.name.clone());
            }
        }
        for s in submodules {
            if !taken_subs.contains(&s.specifier) && !rest.submodules.contains(&s.specifier) {
                rest.submodules.push(s.specifier.clone());
            }
        }
    }
    out
}

/// The parts of the sets of a description [`describe_split`] wrote, of
/// those that have parts or `"split_changes"`, in order.
///
/// For nsh's tools; it may change.
#[doc(hidden)]
pub fn parts_from_json(text: &str) -> Result<Vec<SetParts>, String> {
    let value: Value = serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
    let doc = object(&value, "the description")?;
    let mut out = Vec::new();
    for (i, set) in array(doc, "sets", "the description")?.iter().enumerate() {
        let at = format!("sets[{i}]");
        let set = object(set, &at)?;
        let split_changes = match set.get("split_changes") {
            None => false,
            Some(v) => v
                .as_bool()
                .ok_or_else(|| format!("{at}.split_changes is not a boolean"))?,
        };
        let parts = match set.get("parts") {
            None => Vec::new(),
            Some(_) => array(set, "parts", &at)?
                .iter()
                .enumerate()
                .map(|(i, p)| PartDescription::from_value(p, &format!("{at}.parts[{i}]")))
                .collect::<Result<Vec<_>, String>>()?,
        };
        let split_package = match set.get("split_package") {
            None => None,
            Some(v) => Some(
                v.as_str()
                    .ok_or_else(|| format!("{at}.split_package is not a string"))?
                    .to_owned(),
            ),
        };
        let served_by = match set.get("served_by") {
            None => None,
            Some(v) => Some(
                v.as_str()
                    .ok_or_else(|| format!("{at}.served_by is not a string"))?
                    .to_owned(),
            ),
        };
        if parts.is_empty() && !split_changes && split_package.is_none() {
            continue;
        }
        out.push(SetParts {
            specifier: string(set, "specifier", &at)?,
            parts,
            split_changes,
            split_package,
            served_by,
        });
    }
    Ok(out)
}

/// For each set of a description [`describe_split`] wrote, in order, the
/// specifier of the set of its list that serves it as a submodule
/// ([`Registry::submodule`], directly or under another submodule); `None`
/// for a set of the list itself.
///
/// For nsh's tools; it may change.
#[doc(hidden)]
pub fn submodules_from_json(text: &str) -> Result<Vec<Option<String>>, String> {
    let value: Value = serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
    let doc = object(&value, "the description")?;
    array(doc, "sets", "the description")?
        .iter()
        .enumerate()
        .map(|(i, set)| {
            let at = format!("sets[{i}]");
            let set = object(set, &at)?;
            match set.get("submodule_of") {
                None => Ok(None),
                Some(_) => string(set, "submodule_of", &at).map(Some),
            }
        })
        .collect()
}

/// The crate a set of a description comes from ([`describe_split`],
/// [`crates_from_json`]): its package name and version, as
/// `Registry::defining_crate` records them.
///
/// For nsh's tools; it may change.
#[doc(hidden)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SetCrateDescription {
    /// The set's specifier.
    pub specifier: String,
    /// The crate's package name (`acme-ui`).
    pub name: String,
    /// The crate's version (`0.3.1`).
    pub version: String,
}

/// The crates of the sets of a description [`describe_split`] wrote, of
/// those that record one, in order. A description written before sets
/// carried their crate has none.
///
/// For nsh's tools; it may change.
#[doc(hidden)]
pub fn crates_from_json(text: &str) -> Result<Vec<SetCrateDescription>, String> {
    let value: Value = serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
    let doc = object(&value, "the description")?;
    let mut out = Vec::new();
    for (i, set) in array(doc, "sets", "the description")?.iter().enumerate() {
        let at = format!("sets[{i}]");
        let set = object(set, &at)?;
        let Some(krate) = set.get("crate") else {
            continue;
        };
        let krate = object(krate, &format!("{at}.crate"))?;
        out.push(SetCrateDescription {
            specifier: string(set, "specifier", &at)?,
            name: string(krate, "name", &format!("{at}.crate"))?,
            version: string(krate, "version", &format!("{at}.crate"))?,
        });
    }
    Ok(out)
}

impl PartDescription {
    fn to_value(&self) -> Value {
        json!({
            "name": self.name,
            "exports": self.exports,
            "set_level": self.set_level,
            "submodules": self.submodules,
        })
    }

    fn from_value(value: &Value, at: &str) -> Result<PartDescription, String> {
        let p = object(value, at)?;
        Ok(PartDescription {
            name: string(p, "name", at)?,
            exports: strings(p, "exports", at)?,
            set_level: match p.get("set_level") {
                None => false,
                Some(v) => v
                    .as_bool()
                    .ok_or_else(|| format!("{at}.set_level is not a boolean"))?,
            },
            submodules: match p.get("submodules") {
                None => Vec::new(),
                Some(_) => strings(p, "submodules", at)?,
            },
        })
    }
}

fn object<'v>(value: &'v Value, at: &str) -> Result<&'v Map<String, Value>, String> {
    value
        .as_object()
        .ok_or_else(|| format!("{at} is not an object"))
}

fn string(object: &Map<String, Value>, key: &str, at: &str) -> Result<String, String> {
    object
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("{at}: no string {key}"))
}

fn array<'v>(object: &'v Map<String, Value>, key: &str, at: &str) -> Result<&'v [Value], String> {
    object
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| format!("{at}: no list {key}"))
}

fn strings(object: &Map<String, Value>, key: &str, at: &str) -> Result<Vec<String>, String> {
    array(object, key, at)?
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("{at}.{key}: not a list of strings"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prelude::*;

    /// A component of the test set.
    #[component]
    fn Badge() -> impl IntoElement {
        view()
    }

    #[component]
    fn Plain() -> impl IntoElement {
        view()
    }

    #[crate::element::module]
    struct FlatWithConstants;

    #[crate::element::module(flat)]
    impl FlatWithConstants {
        /// A documented constant exported flat.
        pub(crate) const ERROR_CODE: &'static str = "ERR_EXAMPLE";
        /// A documented function exported flat.
        pub(crate) fn ping() -> bool {
            true
        }
    }

    #[crate::element::module]
    struct FlatConstantsOnly;

    #[crate::element::module(flat)]
    impl FlatConstantsOnly {
        /// A documented constant from a constants-only flat module.
        pub(crate) const FLAG: bool = true;
    }

    fn set() -> Registry {
        let mut r = Registry::ui_set("test/description");
        r.register::<Badge>();
        r.reexport(&["safeArea"], &["Insets"]);
        r.native_values(&["Stack"]);
        r
    }

    #[test]
    fn a_set_is_described_by_its_exports_and_declarations() {
        let set = SetDescription::of(&set()).unwrap();
        assert_eq!(set.specifier, "test/description");
        let exports: Vec<(&str, ExportKind)> = set
            .exports
            .iter()
            .map(|e| (e.name.as_str(), e.kind))
            .collect();
        assert_eq!(
            exports,
            [
                ("Badge", ExportKind::Component),
                ("safeArea", ExportKind::Value),
                ("Stack", ExportKind::Value),
            ]
        );
        assert_eq!(
            set.exports_of(ExportKind::Component).collect::<Vec<_>>(),
            ["Badge"]
        );
        assert_eq!(
            set.declarations,
            crate::element::declarations(&self::set(), &[])
        );
        assert_eq!(set.reexported_values, ["safeArea"]);
        assert_eq!(set.reexported_types, ["Insets"]);
        assert_eq!(set.native_values, ["Stack"]);
        assert!(set.undocumented.is_empty());
        // What TS sees without a doc comment, which `nsh` warns of.
        let mut plain = Registry::ui_set("test/plain");
        plain.register::<Plain>();
        assert_eq!(SetDescription::of(&plain).unwrap().undocumented, ["Plain"]);
        // A registry of no set has no description.
        assert!(SetDescription::of(&Registry::new()).is_none());
    }

    #[test]
    fn a_flat_module_describes_its_constants() {
        let mut r = Registry::ui_set("test/flat");
        r.module::<FlatWithConstants>()
            .module::<FlatConstantsOnly>();
        let set = SetDescription::of(&r).unwrap();
        let exports: Vec<(&str, ExportKind)> = set
            .exports
            .iter()
            .map(|e| (e.name.as_str(), e.kind))
            .collect();
        assert_eq!(
            exports,
            [
                ("FLAG", ExportKind::Value),
                ("ping", ExportKind::Function),
                ("ERROR_CODE", ExportKind::Value),
            ]
        );
        assert!(
            set.declarations
                .contains("export declare const ERROR_CODE: string;"),
            "{}",
            set.declarations
        );
        assert!(
            set.declarations
                .contains("export declare const FLAG: boolean;"),
            "{}",
            set.declarations
        );
        let json = Description::of(&[r]).to_json();
        assert_eq!(Description::from_json(&json).unwrap().sets, [set]);
    }

    #[test]
    fn a_description_survives_json() {
        let mut description = Description::of(&[set()]);
        description.sets[0].assets.push(AssetDescription {
            path: "@app/logo@2x.png".into(),
            source: "C:\\app\\assets\\logo@2x.png".into(),
            targets: Vec::new(),
        });
        description.sets[0].assets.push(AssetDescription {
            path: "@app/zh-CN.json".into(),
            source: "C:\\app\\assets\\zh-CN.json".into(),
            targets: vec![crate::platform::Os::Web],
        });
        let json = description.to_json();
        assert_eq!(Description::from_json(&json).unwrap(), description);
        assert_eq!(description.nsh, VERSION);
    }

    /// A description from before `assets_for` has no `targets`: its files
    /// are for every target.
    #[test]
    fn an_asset_without_targets_is_for_every_target() {
        let mut description = Description::of(&[set()]);
        description.sets[0].assets.push(AssetDescription {
            path: "@app/logo@2x.png".into(),
            source: "/app/assets/logo@2x.png".into(),
            targets: Vec::new(),
        });
        let mut json: Value = serde_json::from_str(&description.to_json()).unwrap();
        let asset = json["sets"][0]["assets"][0].as_object_mut().unwrap();
        assert!(asset.remove("targets").is_some());
        let parsed = Description::from_json(&json.to_string()).unwrap();
        assert_eq!(parsed, description);
    }

    /// A set with a file whose path the build did not keep (a release
    /// build without `declarations`).
    fn set_with_a_file_without_a_path() -> Registry {
        use super::super::{AssetFile, AssetKind};
        static FILES: &[AssetFile] = &[
            AssetFile {
                uri: "asset:/@app/a.png",
                source: Some("/app/assets/a.png"),
                kind: AssetKind::Image,
            },
            AssetFile {
                uri: "asset:/@app/b.png",
                source: None,
                kind: AssetKind::Image,
            },
        ];
        let mut registry = Registry::ui_set("test/paths");
        registry.assets(FILES);
        registry
    }

    /// The description the toolchain ships a set's files from refuses a
    /// file without a path, naming it, rather than leaving it out of the
    /// app.
    #[test]
    fn a_file_without_a_path_fails_the_description() {
        let registry = set_with_a_file_without_a_path();
        for describe in [
            (|r: &Registry| drop(SetDescription::from(r))) as fn(&Registry),
            |r: &Registry| drop(Description::of(std::slice::from_ref(r))),
        ] {
            let panic =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| describe(&registry)))
                    .unwrap_err();
            let message = panic
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| panic.downcast_ref::<&str>().copied())
                .unwrap_or_default();
            assert!(message.contains("asset:/@app/b.png"), "{message}");
            assert!(!message.contains("asset:/@app/a.png"), "{message}");
            assert!(message.contains("`declarations`"), "{message}");
        }
    }

    /// Files with their paths are described with them.
    #[test]
    fn files_with_a_path_are_described() {
        use super::super::{AssetFile, AssetKind};
        static FILES: &[AssetFile] = &[AssetFile {
            uri: "asset:/@app/a.png",
            source: Some("/app/assets/a.png"),
            kind: AssetKind::Image,
        }];
        let mut registry = Registry::ui_set("test/paths");
        registry.assets(FILES);
        let set = SetDescription::from(&registry);
        let described: Vec<_> = set
            .assets
            .iter()
            .map(|a| (a.path.as_str(), a.source.as_str()))
            .collect();
        assert_eq!(described, [("@app/a.png", "/app/assets/a.png")]);
    }

    /// [`SetDescription::of`] serves the JSX compiler of the web runtime,
    /// a release build without paths that ships no files: it describes the
    /// exports and leaves such files out.
    #[test]
    fn the_compilers_description_leaves_out_files_without_a_path() {
        let set = SetDescription::of(&set_with_a_file_without_a_path()).unwrap();
        let described: Vec<_> = set.assets.iter().map(|a| a.path.as_str()).collect();
        assert_eq!(described, ["@app/a.png"]);
    }

    #[test]
    fn assets_for_scopes_files_to_targets() {
        use super::super::{AssetFile, AssetKind};
        use crate::platform::Os;
        static ALL: &[AssetFile] = &[AssetFile {
            uri: "asset:/@app/a.png",
            source: Some("/app/assets/a.png"),
            kind: AssetKind::Image,
        }];
        static WEB: &[AssetFile] = &[AssetFile {
            uri: "asset:/@app/zh-CN.json",
            source: Some("/app/assets/zh-CN.json"),
            kind: AssetKind::File,
        }];
        let mut registry = Registry::ui_set("test/assets");
        registry.assets(ALL).assets_for(&[Os::Web], WEB);
        let set = SetDescription::of(&registry).unwrap();
        let scoped: Vec<_> = set
            .assets
            .iter()
            .map(|a| (a.path.as_str(), a.targets.as_slice()))
            .collect();
        assert_eq!(
            scoped,
            [("@app/a.png", &[][..]), ("@app/zh-CN.json", &[Os::Web][..])]
        );
        // Every file stays among `asset_files`, whatever its targets.
        assert_eq!(registry.asset_files().count(), 2);
    }

    #[test]
    fn another_format_or_a_broken_document_is_refused() {
        let json = Description::of(&[set()]).to_json();
        let mut value: Value = serde_json::from_str(&json).unwrap();
        value["format"] = (FORMAT + 1).into();
        let error = Description::from_json(&value.to_string()).unwrap_err();
        assert!(error.contains(&format!("format {}", FORMAT + 1)), "{error}");
        value["format"] = FORMAT.into();
        value["sets"][0]["exports"][0]["kind"] = "widget".into();
        let error = Description::from_json(&value.to_string()).unwrap_err();
        assert!(
            error.contains("sets[0] (test/description).exports[0].kind: unknown kind \"widget\""),
            "{error}"
        );
        assert!(
            Description::from_json("{")
                .unwrap_err()
                .starts_with("not JSON")
        );
        assert!(
            Description::from_json("{}")
                .unwrap_err()
                .contains("no format")
        );
    }

    /// A part of a [`SetParts`].
    fn part(name: &str, exports: &[&str], set_level: bool, submodules: &[&str]) -> PartDescription {
        PartDescription {
            name: name.into(),
            exports: exports.iter().map(|e| (*e).to_owned()).collect(),
            set_level,
            submodules: submodules.iter().map(|e| (*e).to_owned()).collect(),
        }
    }

    /// The rest of the function of the test's split set: a value and a
    /// submodule.
    fn rest(r: &mut Registry) {
        let mut charts = Registry::ui_set("test/split/charts");
        charts.register::<Plain>();
        r.native_values(&["Stack"]).submodule(charts);
    }

    fn badges(r: &mut Registry) {
        r.register::<Badge>();
    }

    /// The set of the test as its function makes it.
    fn whole() -> Registry {
        let mut set = Registry::ui_set("test/split");
        set.register::<Badge>();
        rest(&mut set);
        set
    }

    /// `whole` in parts, as `#[native_module]` splits it.
    fn split() -> Option<Split> {
        Some(("test/split", &[("__set", rest), ("Badge", badges)]))
    }

    /// `describe_split` of `sets` and `split`, each set of parts made in
    /// this process (none for `fails`).
    fn describe(sets: &[fn() -> Registry], split: &[fn() -> Option<Split>]) -> String {
        describe_with(sets, split, |i| {
            let (specifier, parts) = split[i]()?;
            (specifier != "test/fails").then(|| compared(&made_of_parts((specifier, parts))))
        })
    }

    /// The describe program keeps the parts of a set only when they
    /// register what its function does: the parts' description is the
    /// set's, submodules and all, and so is what it leaves out (a setup).
    /// Otherwise, or when making the parts fails, the set is described
    /// whole, saying so. A component's part
    /// exports what it registers, `__set` the rest. The document reads as
    /// before.
    #[test]
    fn a_split_set_keeps_its_parts_only_when_they_register_the_same() {
        fn none() -> Option<Split> {
            None
        }
        fn other() -> Option<Split> {
            Some(("test/split", &[("Badge", badges)]))
        }
        fn fails() -> Option<Split> {
            Some(("test/fails", &[("Badge", badges)]))
        }
        fn set_up(r: &mut Registry) {
            rest(r);
            r.setup(|| {});
        }
        fn setup() -> Option<Split> {
            Some(("test/split", &[("__set", set_up), ("Badge", badges)]))
        }
        let sets: [fn() -> Registry; 2] = [whole, set];
        let json = describe(&sets, &[split, none]);
        // What any reader of the format reads.
        let made: Vec<Registry> = sets.iter().map(|set| set()).collect();
        assert_eq!(
            Description::from_json(&json).unwrap(),
            Description::of(&made)
        );
        assert_eq!(
            parts_from_json(&json).unwrap(),
            [SetParts {
                specifier: "test/split".into(),
                parts: vec![
                    part("__set", &["Stack"], true, &["test/split/charts"]),
                    part("Badge", &["Badge"], false, &[]),
                ],
                split_changes: false,
                ..SetParts::default()
            }]
        );
        let changes = SetParts {
            specifier: "test/split".into(),
            parts: Vec::new(),
            split_changes: true,
            ..SetParts::default()
        };
        for bad in [other as fn() -> Option<Split>, fails, setup] {
            let json = describe(&[whole], &[bad]);
            assert_eq!(
                parts_from_json(&json).unwrap(),
                std::slice::from_ref(&changes)
            );
        }
        // A set not split, and a description without parts, have none.
        let plain = Description::of(&[whole()]).to_json();
        assert!(parts_from_json(&plain).unwrap().is_empty());
        let value: serde_json::Value = serde_json::from_str(&describe(&[set], &[none])).unwrap();
        assert!(value["sets"][0].get("parts").is_none());
        assert!(value["sets"][0].get("split_changes").is_none());
    }

    /// Each set says the crate it comes from, a submodule its parent's
    /// unless it records its own; a set that records none says nothing, and
    /// the document reads as before.
    #[test]
    fn sets_say_the_crate_they_come_from() {
        fn defined() -> Registry {
            let mut set = whole();
            set.defined_by(crate::element::SetCrate::new("acme-ui", "0.3.1"));
            set
        }
        let json = describe(&[defined, set], &[split, split]);
        let krate = |specifier: &str| SetCrateDescription {
            specifier: specifier.into(),
            name: "acme-ui".into(),
            version: "0.3.1".into(),
        };
        assert_eq!(
            crates_from_json(&json).unwrap(),
            [krate("test/split"), krate("test/split/charts")]
        );
        assert_eq!(
            Description::from_json(&json).unwrap(),
            Description::of(&[defined(), set()])
        );
        assert!(
            crates_from_json(&Description::of(&[whole()]).to_json())
                .unwrap()
                .is_empty()
        );
        let mut broken: serde_json::Value = serde_json::from_str(&json).unwrap();
        broken["sets"][0]["crate"]
            .as_object_mut()
            .unwrap()
            .remove("name");
        assert!(crates_from_json(&broken.to_string()).is_err());
    }

    /// Each submodule says the set of the list that serves it, nested ones
    /// too, so a set of the list imported by a path under another's
    /// specifier is still a set of its own; a description without
    /// submodules has none.
    #[test]
    fn submodules_say_the_set_that_serves_them() {
        fn nested() -> Registry {
            let mut deep = Registry::ui_set("test/nested/charts/deep");
            deep.register::<Plain>();
            let mut charts = Registry::ui_set("test/nested/charts");
            charts.submodule(deep);
            let mut set = Registry::ui_set("test/nested");
            set.submodule(charts);
            set
        }
        fn under() -> Registry {
            Registry::ui_set("test/nested/extra")
        }
        fn none() -> Option<Split> {
            None
        }
        let json = describe(&[nested, under, whole], &[none, none, split]);
        let of = |s: &str| Some(s.to_owned());
        assert_eq!(
            submodules_from_json(&json).unwrap(),
            [
                None,
                of("test/nested"),
                of("test/nested"),
                None,
                None,
                of("test/split"),
            ]
        );
        // What any reader of the format reads.
        assert_eq!(
            Description::from_json(&json).unwrap(),
            Description::of(&[nested(), under(), whole()])
        );
        let plain = Description::of(&[whole()]).to_json();
        assert_eq!(submodules_from_json(&plain).unwrap(), [None, None]);
        let mut broken: serde_json::Value = serde_json::from_str(&json).unwrap();
        broken["sets"][1]["submodule_of"] = 1.into();
        assert!(submodules_from_json(&broken.to_string()).is_err());
    }

    /// A part written without what a later format added reads as one with
    /// no set-level registration.
    #[test]
    fn a_part_without_later_keys_is_read() {
        let json = describe(&[whole], &[split]);
        let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
        let badge = value["sets"][0]["parts"][1].as_object_mut().unwrap();
        badge.remove("set_level");
        badge.remove("submodules");
        let read = parts_from_json(&value.to_string()).unwrap();
        assert_eq!(read[0].parts[1], part("Badge", &["Badge"], false, &[]));
    }

    #[test]
    fn empty_view_models_and_contracts_are_omitted_in_json() {
        let description = Description::of(&[set()]);
        assert!(description.view_models.is_empty());
        assert!(description.contracts.is_empty());
        let json = description.to_json();
        let value: Value = serde_json::from_str(&json).unwrap();
        assert!(value.get("view_models").is_none(), "{json}");
        assert!(value.get("contracts").is_none(), "{json}");
        assert_eq!(Description::from_json(&json).unwrap(), description);
        // `describe_with` also omits empty keys.
        let split_json = describe(&[set], &[|| None]);
        let split_val: Value = serde_json::from_str(&split_json).unwrap();
        assert!(split_val.get("view_models").is_none(), "{split_json}");
        assert!(split_val.get("contracts").is_none(), "{split_json}");
    }

    #[test]
    fn view_models_and_contracts_round_trip_and_merge() {
        let mut r = Registry::ui_set("app/native");
        r.register::<Badge>();
        // Variant registered before the VM itself merges cleanly.
        r.describe_view_model_variant("OrdersVm", "Empty", "Empty");
        r.describe_view_model(ViewModelDescription {
            class_name: "OrdersVm".into(),
            module: String::new(), // defaults to registry specifier
            contract: Some("OrdersViewModel".into()),
            design_variants: vec![ViewModelVariantDescription {
                id: "Filled".into(),
                label: "Filled".into(),
            }],
        });
        // A VM without a contract omits the optional `contract` key.
        r.describe_view_model(ViewModelDescription {
            class_name: "SettingsVm".into(),
            module: String::new(),
            contract: None,
            design_variants: Vec::new(),
        });
        r.describe_contract(ContractDescription {
            trait_name: "UserService".into(),
            token_export: "UserService".into(),
            ts_interface: "UserService".into(),
            module: String::new(),
            is_view_model: false,
        });
        // Contract upgraded to ViewModel contract preserves `is_view_model = true`.
        r.describe_contract(ContractDescription {
            trait_name: "OrdersViewModel".into(),
            token_export: "OrdersViewModel".into(),
            ts_interface: "OrdersViewModel".into(),
            module: String::new(),
            is_view_model: false,
        });
        r.describe_contract(ContractDescription {
            trait_name: "OrdersViewModel".into(),
            token_export: "OrdersViewModel".into(),
            ts_interface: "OrdersViewModel".into(),
            module: "app/native".into(),
            is_view_model: true,
        });

        let description = Description::of(&[r]);
        let json = description.to_json();
        let value: Value = serde_json::from_str(&json).unwrap();

        assert_eq!(
            value["view_models"],
            json!([
                {
                    "class_name": "OrdersVm",
                    "module": "app/native",
                    "contract": "OrdersViewModel",
                    "design_variants": [
                        { "id": "Empty", "label": "Empty" },
                        { "id": "Filled", "label": "Filled" },
                    ],
                },
                {
                    "class_name": "SettingsVm",
                    "module": "app/native",
                    "design_variants": [],
                },
            ])
        );
        assert!(value["view_models"][1].get("contract").is_none());
        assert_eq!(
            value["contracts"],
            json!([
                {
                    "trait_name": "UserService",
                    "token_export": "UserService",
                    "ts_interface": "UserService",
                    "module": "app/native",
                    "is_view_model": false,
                },
                {
                    "trait_name": "OrdersViewModel",
                    "token_export": "OrdersViewModel",
                    "ts_interface": "OrdersViewModel",
                    "module": "app/native",
                    "is_view_model": true,
                },
            ])
        );

        let parsed = Description::from_json(&json).unwrap();
        assert_eq!(parsed, description);
    }

    /// A served UI set declaring `Registry::split_parts` is promoted with its
    /// own parts and `split_package` when its `serve(...)` call is isolated in
    /// its own non-set-level part, and left folded when called inside `__set`.
    #[test]
    fn a_split_capable_served_set_is_described_when_isolated_and_folded_when_in_set() {
        fn acme_badge(r: &mut Registry) {
            r.register::<Badge>();
        }
        fn acme_plain(r: &mut Registry) {
            r.register::<Plain>();
        }
        #[allow(clippy::type_complexity)]
        const ACME_PARTS: &[(&str, fn(&mut Registry))] =
            &[("badge", acme_badge), ("plain", acme_plain)];
        fn acme_set() -> Registry {
            let mut r = Registry::ui_set("acme/ui");
            acme_badge(&mut r);
            acme_plain(&mut r);
            r.split_parts("acme-ui", ACME_PARTS);
            r
        }
        fn parent_core(r: &mut Registry) {
            r.native_values(&["Host"]);
        }
        fn parent_serve_acme(r: &mut Registry) {
            r.serve(acme_set());
        }
        fn parent_whole() -> Registry {
            let mut r = Registry::ui_set("test/parent");
            parent_core(&mut r);
            parent_serve_acme(&mut r);
            r
        }
        fn parent_split_isolated() -> Option<Split> {
            Some((
                "test/parent",
                &[("__set", parent_core), ("__serve_0", parent_serve_acme)],
            ))
        }
        let json = describe(&[parent_whole], &[parent_split_isolated]);
        let parts = parts_from_json(&json).unwrap();
        assert_eq!(parts.len(), 2, "{parts:?}");
        assert_eq!(parts[0].specifier, "test/parent");
        assert_eq!(parts[0].split_package, None);
        assert_eq!(
            parts[0].parts,
            vec![
                part("__set", &["Host"], true, &[]),
                part("__serve_0", &[], false, &["acme/ui"]),
            ]
        );
        assert_eq!(parts[1].specifier, "acme/ui");
        assert_eq!(parts[1].split_package.as_deref(), Some("acme-ui"));
        assert_eq!(parts[1].served_by.as_deref(), Some("test/parent"));
        assert_eq!(
            parts[1].parts,
            vec![
                part("badge", &["Badge"], false, &[]),
                part("plain", &["Plain"], false, &[]),
            ]
        );

        // When `serve(acme_set())` is NOT isolated (runs inside `__set`),
        // `acme/ui` must NOT be promoted with `split_package`.
        fn parent_set_with_serve(r: &mut Registry) {
            parent_core(r);
            parent_serve_acme(r);
        }
        fn parent_split_unisolated() -> Option<Split> {
            Some(("test/parent", &[("__set", parent_set_with_serve)]))
        }
        let unisolated =
            parts_from_json(&describe(&[parent_whole], &[parent_split_unisolated])).unwrap();
        assert_eq!(unisolated.len(), 1, "{unisolated:?}");
        assert_eq!(unisolated[0].specifier, "test/parent");
        assert_eq!(unisolated[0].split_package, None);
    }
}

/// The sets an app's crates serve (`Registry::serve`) in its description:
/// each once, with the crate that serves it.
#[cfg(test)]
mod served {
    use super::*;
    use crate::prelude::*;

    /// A library's component.
    #[component]
    fn Chip() -> impl IntoElement {
        view()
    }

    /// An app's component.
    #[component]
    fn Card() -> impl IntoElement {
        view()
    }

    fn library() -> Registry {
        let mut set = Registry::ui_set("acme/ui");
        set.register::<Chip>();
        set
    }

    fn app(specifier: &'static str) -> Registry {
        let mut app = Registry::ui_set(specifier);
        app.serve(library());
        app
    }

    #[test]
    fn each_set_is_described_once_with_the_entry_serving_it() {
        let mut first = app("app/a");
        first.register::<Card>();
        let description = Description::of(&[first, app("app/b")]);
        let sets: Vec<_> = description
            .sets
            .iter()
            .map(|s| (s.specifier.as_str(), s.entry))
            .collect();
        assert_eq!(sets, [("app/a", 0), ("acme/ui", 0), ("app/b", 1)]);
        // Each component with its Rust type.
        assert_eq!(
            description.sets[1].component_types,
            [ComponentTypeDescription::new(
                "Chip",
                "nsh_core::element::description::served::Chip"
            )]
        );
        assert_eq!(description.sets[0].component_types[0].name, "Card");
        // In the JSON, as written.
        let json = description.to_json();
        assert!(json.contains("\"entry\":1"), "{json}");
        assert_eq!(Description::from_json(&json).unwrap(), description);
        // A set described on its own is its own entry.
        assert_eq!(SetDescription::from(&library()).entry, 0);
    }

    #[test]
    fn a_set_without_its_entry_or_component_types_is_refused() {
        let json = Description::of(&[app("app/a")]).to_json();
        let mut value: Value = serde_json::from_str(&json).unwrap();
        value["sets"][1]
            .as_object_mut()
            .unwrap()
            .remove("entry")
            .unwrap();
        let error = Description::from_json(&value.to_string()).unwrap_err();
        assert_eq!(error, "sets[1] (acme/ui): no index entry");
        let mut value: Value = serde_json::from_str(&json).unwrap();
        value["sets"][0]
            .as_object_mut()
            .unwrap()
            .remove("componentTypes")
            .unwrap();
        let error = Description::from_json(&value.to_string()).unwrap_err();
        assert_eq!(error, "sets[0] (app/a): no list componentTypes");
        // A description of format 7, before served sets and look schemas, is refused.
        let old = json.replace(&format!("\"format\":{FORMAT}"), "\"format\":7");
        let error = Description::from_json(&old).unwrap_err();
        assert_eq!(
            error,
            format!("the description is in format 7, and this nsh reads format {FORMAT}")
        );
    }
}

/// Two sets registering one component, which the toolchain refuses from
/// the description before an engine starts.
#[cfg(test)]
mod duplicate_components {
    use super::*;
    use crate::prelude::*;

    /// Registered by two sets.
    #[component]
    fn Chip() -> impl IntoElement {
        view()
    }

    fn set(specifier: &'static str) -> SetDescription {
        let mut set = Registry::ui_set(specifier);
        set.register::<Chip>();
        SetDescription::from(&set)
    }

    #[test]
    fn a_component_two_sets_register_is_named_with_both() {
        assert_eq!(
            component_clash(&[set("app/native"), set("acme/ui")]).unwrap(),
            "component `nsh_core::element::description::duplicate_components::Chip` is registered by both `app/native` and `acme/ui`: register it in one set; a library's set is served with `Registry::serve`"
        );
        // One set, or one listed twice, registers it once.
        assert_eq!(component_clash(&[set("app/native")]), None);
        assert_eq!(
            component_clash(&[set("app/native"), set("app/native")]),
            None
        );
        assert_eq!(
            component_clash(&[set("app/native"), Registry::ui_set("acme/ui").into()]),
            None
        );
    }
}

#[cfg(test)]
mod inspector_description_tests {
    use super::*;
    use crate::{
        element::{
            DeprecatedMeta, ExposeProps, PropEditor, PropInspectorMeta, SlotConstraintMeta,
            SlotConstraintMode, VisibleWhen, VisibleWhenValue, declarations,
        },
        prelude::*,
    };

    #[derive(Clone, PartialEq, Props)]
    struct KnobProps {
        /// Hidden id.
        #[inspector(hidden)]
        internal_id: String,
        /// Gain level.
        #[inspector(
            editor = "slider",
            min = 0.0,
            max = 100.0,
            soft_min = 10.0,
            soft_max = 90.0,
            step = 5.0,
            unit = "%",
            group = "Audio",
            order = 1,
            label = "Gain"
        )]
        gain: f64,
        /// Deprecated flag.
        #[inspector(
            editor = "checkbox",
            advanced,
            deprecated = "Use enabled",
            read_only,
            design_only,
            visible_when(prop = "gain", not_equals = 0.0)
        )]
        legacy: bool,
        /// Action slot.
        #[inspector(
            accepts = ["Button", "group:Actions"],
            rejects = ["Tooltip"],
            constraint_mode = "preferred",
            max_count = 1,
            required,
            accepts_hint = "Action buttons",
            expose_props = ["text"]
        )]
        action: Option<Slot>,
    }

    /// Rotary knob component.
    #[component]
    fn Knob(_props: KnobProps, _cx: Scope<NoEvent>) -> impl IntoElement {
        view()
    }

    #[test]
    fn inspector_metadata_round_trips_in_set_description_and_dts() {
        let mut reg = Registry::ui_set("test/knob");
        reg.register::<Knob>();

        let set = SetDescription::of(&reg).expect("set description");
        let knob = &set.component_types[0];
        assert_eq!(knob.name, "Knob");
        assert_eq!(knob.inspector.len(), 4);
        assert_eq!(
            knob.inspector.get("internalId"),
            Some(&PropInspectorMeta {
                hidden: true,
                ..PropInspectorMeta::default()
            })
        );
        assert_eq!(
            knob.inspector.get("gain"),
            Some(&PropInspectorMeta {
                editor: Some(PropEditor::Slider {
                    min: 0.0,
                    max: 100.0,
                    soft_min: Some(10.0),
                    soft_max: Some(90.0),
                    step: Some(5.0),
                    unit: Some("%".into()),
                }),
                group: Some("Audio".into()),
                order: Some(1),
                label: Some("Gain".into()),
                ..PropInspectorMeta::default()
            })
        );
        assert_eq!(
            knob.inspector.get("legacy"),
            Some(&PropInspectorMeta {
                editor: Some(PropEditor::Checkbox),
                advanced: true,
                deprecated: Some(DeprecatedMeta::Message("Use enabled".into())),
                read_only: true,
                design_only: true,
                visible_when: Some(VisibleWhen::NotEquals {
                    prop: "gain".into(),
                    not_equals: VisibleWhenValue::Number(0.0),
                }),
                ..PropInspectorMeta::default()
            })
        );
        assert_eq!(
            knob.inspector.get("action"),
            Some(&PropInspectorMeta {
                slot: Some(SlotConstraintMeta {
                    accepts: Some(vec!["Button".into(), "group:Actions".into()]),
                    rejects: Some(vec!["Tooltip".into()]),
                    constraint_mode: Some(SlotConstraintMode::Preferred),
                    max_count: Some(1),
                    required: Some(true),
                    placeholder: None,
                    accepts_hint: Some("Action buttons".into()),
                    expose_props: Some(ExposeProps::Only(vec!["text".into()])),
                }),
                ..PropInspectorMeta::default()
            })
        );

        let desc = Description::of(&[reg.clone()]);
        let json_text = desc.to_json();
        let parsed = Description::from_json(&json_text).expect("round-trip JSON");
        assert_eq!(parsed, desc);

        // Backward-compatibility: format-10 JSON without `"inspector"` parses cleanly.
        let mut raw: Value = serde_json::from_str(&json_text).unwrap();
        raw["sets"][0]["componentTypes"][0]
            .as_object_mut()
            .unwrap()
            .remove("inspector");
        let legacy = Description::from_json(&raw.to_string()).unwrap();
        assert!(legacy.sets[0].component_types[0].inspector.is_empty());

        // `.d.ts` emission preserves Hidden<T> and Inspector<T, { ... }>.
        let dts = declarations(&reg, &[]);
        assert!(dts.contains("type Hidden<T> = T;"), "{dts}");
        assert!(dts.contains("type Inspector<T, _Attr> = T;"), "{dts}");
        assert!(dts.contains("internalId: Hidden<string>;"), "{dts}");
        assert!(
            dts.contains(r#"gain: Inspector<number, { readonly editor: "slider"; readonly min: 0; readonly max: 100; readonly softMin: 10; readonly softMax: 90; readonly step: 5; readonly unit: "%"; readonly group: "Audio"; readonly order: 1; readonly label: "Gain" }>;"#),
            "{dts}"
        );
        assert!(
            dts.contains(r#"action?: Inspector<JSX.Element, { readonly accepts: readonly ["Button", "group:Actions"]; readonly rejects: readonly ["Tooltip"]; readonly constraintMode: "preferred"; readonly maxCount: 1; readonly required: true; readonly acceptsHint: "Action buttons"; readonly exposeProps: readonly ["text"] }>;"#),
            "{dts}"
        );
    }
}
