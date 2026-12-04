//! Resolving a document: the layers, then references, once.
//!
//! [`resolve`] is the one implementation of the stack:
//!
//! 1. every token's `value`;
//! 2. for each modifier in `resolutionOrder`, the entries of its selected
//!    context (the [`Selection`]'s pick, or else its `default`);
//! 3. the patches, in the order given, a later one winning (the app's patch,
//!    then the host's, then a scope's);
//! 4. references, resolved once against the final values.
//!
//! A cycle the layers form loses its highest entry (`reference-cycle`), and
//! its token takes the next layer down's value; this repeats until no cycle
//! remains. It costs O(tokens + references + patch entries) per run, and
//! runs once per change, never per read.

use std::collections::{HashMap, HashSet};

use crate::{
    diagnostic::{Diagnostic, code, pointer},
    document::{Map, Modifier, ThemeDocument, Token},
    json::Json,
    read::{RefProblem, bad_value, check_references, reference_diagnostic, undeclared},
    value::{self, Value, ValueType},
};

/// Which context each modifier shows. A modifier it doesn't name shows its
/// `default`.
#[non_exhaustive]
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Selection {
    /// Modifier name → context name.
    pub picks: Map<String>,
}

impl Selection {
    /// No pick: every modifier shows its default.
    pub fn new() -> Self {
        Self::default()
    }

    /// The selection with `modifier` showing `context`.
    pub fn with(mut self, modifier: impl Into<String>, context: impl Into<String>) -> Self {
        self.picks.insert(modifier, context.into());
        self
    }

    /// Picks `context` for `modifier`, returning the previous pick.
    pub fn set(
        &mut self,
        modifier: impl Into<String>,
        context: impl Into<String>,
    ) -> Option<String> {
        self.picks.insert(modifier, context.into())
    }

    /// Removes the pick of `modifier`: it shows its default again.
    pub fn remove(&mut self, modifier: &str) -> Option<String> {
        self.picks.remove(modifier)
    }

    /// The context picked for `modifier`.
    pub fn get(&self, modifier: &str) -> Option<&str> {
        self.picks.get(modifier).map(String::as_str)
    }
}

/// An override patch: values for declared tokens.
///
/// A patch is stored as given, its values in their JSON form: they are read
/// against the active document's types. [`Patch::check`] is its one
/// validator, and [`resolve`] skips the entries it refuses, so an override of
/// a name one document lacks applies again when a document that declares it
/// is active.
#[non_exhaustive]
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Patch {
    /// Token name → value, in its JSON form, numbers as `f64` (as
    /// [`Patch::set_value`] and `read_patch` store them).
    pub values: Map<serde_json::Value>,
}

impl Patch {
    /// An empty patch.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the value of `token` (in its JSON form); a replaced entry keeps
    /// its place. Numbers are stored as `f64`, as `read_patch` stores them,
    /// so a patch equals itself after `write_patch` and `read_patch`.
    pub fn set_value(
        &mut self,
        token: impl Into<String>,
        value: serde_json::Value,
    ) -> Option<serde_json::Value> {
        self.values
            .insert(token, Json::from_serde(&value).to_serde())
    }

    /// Sets the value of `token` from a typed value.
    pub fn set(&mut self, token: impl Into<String>, value: &Value) -> Option<serde_json::Value> {
        self.values.insert(token, value.to_json())
    }

    /// Removes the value of `token`.
    pub fn remove_value(&mut self, token: &str) -> Option<serde_json::Value> {
        self.values.remove(token)
    }

    /// Merges `later` into this patch: its entries replace this one's for
    /// the same token, new ones go last.
    pub fn merge(&mut self, later: &Patch) {
        for (name, value) in later.values.iter() {
            self.values.insert(name, value.clone());
        }
    }

    /// Whether the patch has no entry.
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Checks the patch against `document`: `undeclared-token` for a value of
    /// a name the document doesn't declare (a patch never adds a name),
    /// `bad-value` for a value that doesn't fit the token's type,
    /// `reference-missing` / `reference-type` for its references, and
    /// `unknown-member` warnings for unknown compound members. [`resolve`]
    /// skips exactly the entries this refuses.
    pub fn check(&self, document: &ThemeDocument) -> Vec<Diagnostic> {
        let mut diagnostics = Vec::new();
        for (name, json) in self.values.iter() {
            if let Err(Some(diagnostic)) = patch_value(document, name, json, &mut diagnostics) {
                diagnostics.push(diagnostic);
            }
        }
        diagnostics
    }
}

/// A patch's value for `name`, read against the document: the value, or
/// the diagnostic that refuses it (`None` never: a refusal always says why).
fn patch_value(
    document: &ThemeDocument,
    name: &str,
    json: &serde_json::Value,
    warnings: &mut Vec<Diagnostic>,
) -> Result<Value, Option<Diagnostic>> {
    let at = pointer(["values", name]);
    let Some(token) = document.tokens.get(name) else {
        return Err(Some(undeclared(&at, name, "the patch")));
    };
    let what = format!("token `{name}` in the patch");
    let mut unknown = Vec::new();
    let value = value::parse(token.value_type, &Json::from_serde(json), &mut unknown)
        .and_then(|value| value::validate(token.value_type, &value).map(|()| value))
        .map_err(|reason| Some(bad_value(&at, &what, token.value_type, &reason)))?;
    check_references(token.value_type, &value, &document.tokens, &HashSet::new())
        .map_err(|problem| reference_diagnostic(problem, &at, &what))?;
    for path in unknown {
        let full: Vec<&str> = ["values", name]
            .into_iter()
            .chain(path.iter().map(String::as_str))
            .collect();
        let member = full.last().copied().unwrap_or_default();
        warnings.push(Diagnostic::warning(
            code::UNKNOWN_MEMBER,
            pointer(full.iter().copied()),
            format!(
                "`{member}` is not a member of the {} of {what}; it is ignored.",
                token.value_type
            ),
        ));
    }
    Ok(value)
}

/// What [`resolve`] gives: every token's final value, with no reference
/// left, and the diagnostics.
#[non_exhaustive]
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Resolved {
    /// Token name → its value, in the document's order. A token whose every
    /// entry a cycle refused, or that refers to such a token, has none.
    pub values: Map<Value>,
    /// `unknown-context`, `reference-missing` and `reference-cycle`.
    pub diagnostics: Vec<Diagnostic>,
}

/// Alias for [`Resolved`], used by [`resolve_layered`].
pub type ResolvedTheme = Resolved;

/// What differs between two [`Resolved`]s.
#[non_exhaustive]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// The token names whose values differ (or that one of the two lacks).
    pub tokens: Vec<String>,
}

impl Changes {
    /// Whether nothing differs.
    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }
}

impl Resolved {
    /// The resolved value of the token `name`.
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.values.get(name)
    }

    /// The token names that differ from `other`: exactly the tokens whose
    /// values differ. This one's order first, then names only `other` has.
    pub fn changed(&self, other: &Resolved) -> Changes {
        let mut changes = Changes::default();
        for (name, value) in self.values.iter() {
            if other.values.get(name) != Some(value) {
                changes.tokens.push(name.to_owned());
            }
        }
        for name in other.values.keys() {
            if !self.values.contains_key(name) {
                changes.tokens.push(name.to_owned());
            }
        }
        changes
    }
}

/// One entry of a token's stack.
struct Entry {
    /// (layer, position in that layer): higher wins, and loses first in a
    /// cycle.
    rank: (usize, usize),
    value: Value,
    pointer: String,
    /// Where the entry is, for messages.
    place: String,
}

/// Resolves `document` under `selection` and `patches` (a later patch
/// winning). Never panics.
pub fn resolve(document: &ThemeDocument, selection: &Selection, patches: &[&Patch]) -> Resolved {
    let tokens = &document.tokens;
    let mut diagnostics = Vec::new();
    let mut stacks: Vec<Vec<Entry>> = (0..tokens.len()).map(|_| Vec::new()).collect();
    let none = HashSet::new();

    // A document's entry: a missing reference is reported, a wrong type
    // (an unchecked document) skipped, as `check` reports it.
    let mut push_document_entry =
        |index: usize,
         entry: Entry,
         ty: ValueType,
         what: &str,
         diagnostics: &mut Vec<Diagnostic>| {
            if value::validate(ty, &entry.value).is_err() {
                return;
            }
            match check_references(ty, &entry.value, tokens, &none) {
                Ok(()) => stacks[index].push(entry),
                Err(problem @ RefProblem::Missing(_)) => {
                    diagnostics.extend(reference_diagnostic(problem, &entry.pointer, what));
                }
                Err(_) => {}
            }
        };

    // 1. The tokens' own values.
    for (index, (name, token)) in tokens.iter().enumerate() {
        let entry = Entry {
            rank: (0, index),
            value: token.value.clone(),
            pointer: pointer(["tokens", name]),
            place: "its own value".to_owned(),
        };
        push_document_entry(
            index,
            entry,
            token.value_type,
            &format!("token `{name}`"),
            &mut diagnostics,
        );
    }

    // 2. The selected contexts, in resolutionOrder.
    let mut layer = 1;
    let mut seen = HashSet::new();
    for modifier_name in &document.resolution_order {
        if !seen.insert(modifier_name.as_str()) {
            continue;
        }
        let Some(modifier) = document.modifiers.get(modifier_name) else {
            continue;
        };
        let picked = selection.get(modifier_name);
        let context_name = match picked {
            Some(pick) if modifier.contexts.contains_key(pick) => pick,
            Some(pick) => {
                diagnostics.push(Diagnostic::warning(
                    code::UNKNOWN_CONTEXT,
                    pointer(["modifiers", modifier_name]),
                    format!(
                        "Modifier `{modifier_name}` has no context `{pick}`; its default `{}` is used.",
                        modifier.default
                    ),
                ));
                modifier.default.as_str()
            }
            None => modifier.default.as_str(),
        };
        let Some(context) = modifier.contexts.get(context_name) else {
            continue;
        };
        for (position, (token_name, value)) in context.values.iter().enumerate() {
            let Some(index) = tokens.position(token_name) else {
                continue;
            };
            let Some((_, token)) = tokens.get_index(index) else {
                continue;
            };
            let place = format!("context `{context_name}` of modifier `{modifier_name}`");
            let entry = Entry {
                rank: (layer, position),
                value: value.clone(),
                pointer: pointer([
                    "modifiers",
                    modifier_name,
                    "contexts",
                    context_name,
                    token_name,
                ]),
                place: place.clone(),
            };
            let what = format!("token `{token_name}` in {place}");
            push_document_entry(index, entry, token.value_type, &what, &mut diagnostics);
        }
        layer += 1;
    }

    // 3. The patches, each entry as `Patch::check` takes it.
    for (number, patch) in patches.iter().enumerate() {
        for (position, (token_name, json)) in patch.values.iter().enumerate() {
            let Ok(value) = patch_value(document, token_name, json, &mut Vec::new()) else {
                continue;
            };
            let Some(index) = tokens.position(token_name) else {
                continue;
            };
            stacks[index].push(Entry {
                rank: (layer, position),
                value,
                pointer: pointer(["values", token_name]),
                place: format!("patch {}", number + 1),
            });
        }
        layer += 1;
    }

    resolve_stacks(tokens, &mut stacks, diagnostics)
}

/// Resolves `[Layer 1: module_defaults (base + module modifiers)]` →
/// `[Layer 2: workspace base tokens & module overrides]` →
/// `[Layer 3: workspace modifiers]`.
///
/// - **Layer 1:** For each module default document, pushes its base tokens and
///   then its own modifier contexts in its `resolution_order`. Each module
///   modifier picks a context by matching `selection` on exact modifier name,
///   else matching `color_mode_hint`'s light/dark role, else falling back to
///   the module modifier's `default` context.
/// - **Layer 2:** Overlays `workspace.tokens` on top of Layer 1, so a single
///   workspace base alias (e.g. `{surface.panel}`) overrides Layer 1's module
///   default and is never clobbered by Layer 1's module modifiers.
/// - **Layer 3:** Applies `workspace.modifiers` in `workspace.resolution_order`
///   according to `selection`, then resolves all `{alias}` chains across the
///   merged map with cycle and missing-reference diagnostics.
///
/// `color_mode_hint`: optional `(workspace_modifier_name, light_ctx, dark_ctx)`
/// so a workspace using e.g. `theme: light/dark` still activates a module's
/// `colorMode: light/dark`.
pub fn resolve_layered(
    module_defaults: &[&ThemeDocument],
    workspace: &ThemeDocument,
    selection: &HashMap<String, String>,
    color_mode_hint: Option<(&str, &str, &str)>,
) -> (ResolvedTheme, Vec<Diagnostic>) {
    // Build merged token declarations (Layer 1 modules in order, overlaid by Layer 2 workspace).
    let mut tokens: Map<Token> = Map::new();
    for module_doc in module_defaults {
        for (name, token) in module_doc.tokens.iter() {
            tokens.insert(name, token.clone());
        }
    }
    for (name, token) in workspace.tokens.iter() {
        tokens.insert(name, token.clone());
    }

    let mut diagnostics = Vec::new();
    let mut stacks: Vec<Vec<Entry>> = (0..tokens.len()).map(|_| Vec::new()).collect();
    let none = HashSet::new();

    let push_entry = |index: usize,
                      entry: Entry,
                      ty: ValueType,
                      what: &str,
                      stacks: &mut [Vec<Entry>],
                      diagnostics: &mut Vec<Diagnostic>| {
        if value::validate(ty, &entry.value).is_err() {
            return;
        }
        match check_references(ty, &entry.value, &tokens, &none) {
            Ok(()) => stacks[index].push(entry),
            Err(problem @ RefProblem::Missing(_)) => {
                diagnostics.extend(reference_diagnostic(problem, &entry.pointer, what));
            }
            Err(_) => {}
        }
    };

    let mut layer = 0usize;

    // Layer 1: Module defaults (each module's base tokens + its own modifiers).
    for module_doc in module_defaults {
        let mod_label = module_doc.name.as_deref().unwrap_or("module");
        for (position, (name, token)) in module_doc.tokens.iter().enumerate() {
            let Some(index) = tokens.position(name) else {
                continue;
            };
            let Some((_, merged)) = tokens.get_index(index) else {
                continue;
            };
            if merged.value_type != token.value_type {
                continue;
            }
            let entry = Entry {
                rank: (layer, position),
                value: token.value.clone(),
                pointer: pointer(["tokens", name]),
                place: format!("module `{mod_label}` default"),
            };
            push_entry(
                index,
                entry,
                merged.value_type,
                &format!("token `{name}` in module `{mod_label}`"),
                &mut stacks,
                &mut diagnostics,
            );
        }
        layer += 1;

        let mut seen = HashSet::new();
        for modifier_name in &module_doc.resolution_order {
            if !seen.insert(modifier_name.as_str()) {
                continue;
            }
            let Some(modifier) = module_doc.modifiers.get(modifier_name) else {
                continue;
            };
            let context_name =
                pick_module_context(modifier_name, modifier, workspace, selection, color_mode_hint);
            let Some(context) = modifier.contexts.get(context_name) else {
                continue;
            };
            for (position, (token_name, value)) in context.values.iter().enumerate() {
                let Some(index) = tokens.position(token_name) else {
                    continue;
                };
                let Some((_, merged)) = tokens.get_index(index) else {
                    continue;
                };
                if let Some(mod_tok) = module_doc.tokens.get(token_name)
                    && mod_tok.value_type != merged.value_type
                {
                    continue;
                }
                let place = format!(
                    "context `{context_name}` of modifier `{modifier_name}` in module `{mod_label}`"
                );
                let entry = Entry {
                    rank: (layer, position),
                    value: value.clone(),
                    pointer: pointer([
                        "modifiers",
                        modifier_name,
                        "contexts",
                        context_name,
                        token_name,
                    ]),
                    place: place.clone(),
                };
                push_entry(
                    index,
                    entry,
                    merged.value_type,
                    &format!("token `{token_name}` in {place}"),
                    &mut stacks,
                    &mut diagnostics,
                );
            }
            layer += 1;
        }
    }

    // Layer 2: Workspace base tokens & module overrides.
    for (position, (name, token)) in workspace.tokens.iter().enumerate() {
        let Some(index) = tokens.position(name) else {
            continue;
        };
        let entry = Entry {
            rank: (layer, position),
            value: token.value.clone(),
            pointer: pointer(["tokens", name]),
            place: "its own value".to_owned(),
        };
        push_entry(
            index,
            entry,
            token.value_type,
            &format!("token `{name}`"),
            &mut stacks,
            &mut diagnostics,
        );
    }
    layer += 1;

    // Layer 3: Workspace modifiers in workspace.resolution_order.
    let mut seen = HashSet::new();
    for modifier_name in &workspace.resolution_order {
        if !seen.insert(modifier_name.as_str()) {
            continue;
        }
        let Some(modifier) = workspace.modifiers.get(modifier_name) else {
            continue;
        };
        let picked = selection.get(modifier_name).map(String::as_str);
        let context_name = match picked {
            Some(pick) if modifier.contexts.contains_key(pick) => pick,
            Some(pick) => {
                diagnostics.push(Diagnostic::warning(
                    code::UNKNOWN_CONTEXT,
                    pointer(["modifiers", modifier_name]),
                    format!(
                        "Modifier `{modifier_name}` has no context `{pick}`; its default `{}` is used.",
                        modifier.default
                    ),
                ));
                modifier.default.as_str()
            }
            None => modifier.default.as_str(),
        };
        let Some(context) = modifier.contexts.get(context_name) else {
            continue;
        };
        for (position, (token_name, value)) in context.values.iter().enumerate() {
            let Some(index) = tokens.position(token_name) else {
                continue;
            };
            let Some((_, merged)) = tokens.get_index(index) else {
                continue;
            };
            let place = format!("context `{context_name}` of modifier `{modifier_name}`");
            let entry = Entry {
                rank: (layer, position),
                value: value.clone(),
                pointer: pointer([
                    "modifiers",
                    modifier_name,
                    "contexts",
                    context_name,
                    token_name,
                ]),
                place: place.clone(),
            };
            push_entry(
                index,
                entry,
                merged.value_type,
                &format!("token `{token_name}` in {place}"),
                &mut stacks,
                &mut diagnostics,
            );
        }
        layer += 1;
    }

    let resolved = resolve_stacks(&tokens, &mut stacks, diagnostics);
    let diags = resolved.diagnostics.clone();
    (resolved, diags)
}

impl ThemeDocument {
    /// Composes `module_defaults` (Layer 1, with matched module modifier contexts
    /// applied) beneath `workspace` (Layer 2 tokens + Layer 3 modifiers) into a
    /// merged `ThemeDocument` for metadata lookup (token kinds, paths, docs,
    /// `hidden`, `scopes`, and workspace modifiers).
    pub fn compose_layered(
        module_defaults: &[&ThemeDocument],
        workspace: &ThemeDocument,
        selection: &HashMap<String, String>,
        color_mode_hint: Option<(&str, &str, &str)>,
    ) -> ThemeDocument {
        let mut doc = ThemeDocument::new();
        doc.name = workspace.name.clone();
        for module_doc in module_defaults {
            for (name, token) in module_doc.tokens.iter() {
                doc.tokens.insert(name, token.clone());
            }
            let mut seen = HashSet::new();
            for modifier_name in &module_doc.resolution_order {
                if !seen.insert(modifier_name.as_str()) {
                    continue;
                }
                let Some(modifier) = module_doc.modifiers.get(modifier_name) else {
                    continue;
                };
                let context_name = pick_module_context(
                    modifier_name,
                    modifier,
                    workspace,
                    selection,
                    color_mode_hint,
                );
                let Some(context) = modifier.contexts.get(context_name) else {
                    continue;
                };
                for (token_name, value) in context.values.iter() {
                    if let Some(tok) = doc.tokens.get_mut(token_name) {
                        tok.value = value.clone();
                    }
                }
            }
        }
        for (name, token) in workspace.tokens.iter() {
            doc.tokens.insert(name, token.clone());
        }
        doc.modifiers = workspace.modifiers.clone();
        doc.resolution_order = workspace.resolution_order.clone();
        doc
    }
}

fn find_context_key<'a>(modifier: &'a Modifier, target: &str) -> Option<&'a str> {
    if modifier.contexts.contains_key(target) {
        return modifier.contexts.keys().find(|&k| k == target);
    }
    modifier
        .contexts
        .keys()
        .find(|&k| k.eq_ignore_ascii_case(target))
}

fn pick_module_context<'a>(
    mod_name: &str,
    modifier: &'a Modifier,
    workspace: &ThemeDocument,
    selection: &HashMap<String, String>,
    color_mode_hint: Option<(&str, &str, &str)>,
) -> &'a str {
    // 1. Exact modifier name match in selection.
    if let Some(pick) = selection.get(mod_name) {
        if let Some(found) = find_context_key(modifier, pick) {
            return found;
        }
        if let Some((ws_mod, light_ctx, dark_ctx)) = color_mode_hint
            && mod_name == ws_mod
        {
            if pick == light_ctx
                && let Some(found) = find_context_key(modifier, "light")
            {
                return found;
            }
            if pick == dark_ctx
                && let Some(found) = find_context_key(modifier, "dark")
            {
                return found;
            }
        }
        return modifier.default.as_str();
    }

    // 2. Color-mode role match via color_mode_hint (e.g. workspace `theme: dark` -> module `colorMode: dark`).
    if let Some((ws_mod, light_ctx, dark_ctx)) = color_mode_hint {
        let ws_active = selection
            .get(ws_mod)
            .map(String::as_str)
            .or_else(|| workspace.modifiers.get(ws_mod).map(|m| m.default.as_str()));
        if let Some(ws_active) = ws_active {
            let role = if ws_active == dark_ctx {
                Some((dark_ctx, "dark"))
            } else if ws_active == light_ctx {
                Some((light_ctx, "light"))
            } else {
                None
            };
            if let Some((hint_ctx, canonical)) = role {
                let has_color_pair = (find_context_key(modifier, "light").is_some()
                    && find_context_key(modifier, "dark").is_some())
                    || (find_context_key(modifier, light_ctx).is_some()
                        && find_context_key(modifier, dark_ctx).is_some());
                if has_color_pair {
                    if let Some(found) = find_context_key(modifier, hint_ctx) {
                        return found;
                    }
                    if let Some(found) = find_context_key(modifier, canonical) {
                        return found;
                    }
                }
            }
        }
    }

    // 3. Fallback to module modifier's default context.
    modifier.default.as_str()
}

fn resolve_stacks(
    tokens: &Map<Token>,
    stacks: &mut [Vec<Entry>],
    mut diagnostics: Vec<Diagnostic>,
) -> Resolved {
    // 4. References, once, against the final values; a cycle loses its
    // highest entry until none remains. The walk's state survives a cycle's
    // break: a token already done never depends on one still on the walk,
    // so only the walk's tokens are walked again.
    let mut visits = vec![Visit::New; tokens.len()];
    let mut walk: Vec<Step> = Vec::new();
    for start in 0..tokens.len() {
        if !matches!(visits[start], Visit::New) {
            continue;
        }
        loop {
            visits[start] = Visit::Open(0);
            walk.push((start, targets(tokens, stacks, start), 0));
            let Err(cycle) = advance(tokens, stacks, &mut visits, &mut walk) else {
                break;
            };
            for (index, _, _) in walk.drain(..) {
                visits[index] = Visit::New;
            }
            let loser = cycle
                .iter()
                .copied()
                .max_by_key(|&i| stacks[i].last().map_or((0, 0), |entry| entry.rank));
            let Some(entry) = loser.and_then(|i| stacks[i].pop()) else {
                // Every token of a cycle has an entry; never reached.
                for index in cycle {
                    visits[index] = Visit::Done(None);
                }
                break;
            };
            let names: Vec<&str> = cycle
                .iter()
                .chain(cycle.first())
                .filter_map(|&i| tokens.get_index(i).map(|(name, _)| name))
                .collect();
            let loser_name = loser
                .and_then(|i| tokens.get_index(i))
                .map_or("", |(name, _)| name);
            diagnostics.push(Diagnostic::error(
                code::REFERENCE_CYCLE,
                entry.pointer,
                format!(
                    "The references {} form a cycle; the entry of `{loser_name}` in {} is left out.",
                    names.join(" → "),
                    entry.place
                ),
            ));
        }
    }
    let values = visits.into_iter().map(|visit| match visit {
        Visit::Done(value) => value,
        _ => None,
    });

    let mut resolved_values = Map::new();
    for (index, value) in values.into_iter().enumerate() {
        if let (Some(value), Some((name, _))) = (value, tokens.get_index(index)) {
            resolved_values.insert(name, value);
        }
    }

    Resolved {
        values: resolved_values,
        diagnostics,
    }
}

#[derive(Clone)]
enum Visit {
    New,
    /// On the walk's stack at this depth.
    Open(usize),
    Done(Option<Value>),
}

/// A token on the walk: its index, its references' targets, the next one
/// to visit.
type Step = (usize, Vec<Option<usize>>, usize);

/// The tokens the top entry of `index`'s stack refers to.
fn targets(tokens: &Map<Token>, stacks: &[Vec<Entry>], index: usize) -> Vec<Option<usize>> {
    let (Some(entry), Some((_, token))) = (stacks[index].last(), tokens.get_index(index)) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    value::references(token.value_type, &entry.value, &mut found);
    found
        .into_iter()
        .map(|(name, _)| tokens.position(name))
        .collect()
}

/// Walks on until `walk` is empty, each token's value from the top of its
/// stack with references replaced; a cycle's tokens (in reference order)
/// when the top entries form one, the walk left as it is. Iterative: no
/// input recurses.
fn advance(
    tokens: &Map<Token>,
    stacks: &[Vec<Entry>],
    visits: &mut [Visit],
    walk: &mut Vec<Step>,
) -> Result<(), Vec<usize>> {
    while let Some((index, deps, next)) = walk.last_mut() {
        if let Some(dep) = deps.get(*next).copied() {
            *next += 1;
            let Some(dep) = dep else { continue };
            match visits[dep] {
                Visit::Done(_) => {}
                Visit::Open(depth) => {
                    return Err(walk[depth..].iter().map(|(i, _, _)| *i).collect());
                }
                Visit::New => {
                    visits[dep] = Visit::Open(walk.len());
                    let dep_targets = targets(tokens, stacks, dep);
                    walk.push((dep, dep_targets, 0));
                }
            }
            continue;
        }
        let index = *index;
        let value = stacks[index].last().and_then(|entry| {
            let lookup = |name: &str| match tokens.position(name).map(|i| &visits[i]) {
                Some(Visit::Done(value)) => value.clone(),
                _ => None,
            };
            value::substitute(&entry.value, &lookup)
        });
        visits[index] = Visit::Done(value);
        walk.pop();
    }
    Ok(())
}
