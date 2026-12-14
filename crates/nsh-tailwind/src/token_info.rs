//! The token store as data, for tools and code that inspects tokens
//! dynamically (TS's `tokens.get`, `tokens.kind`, `tokens.names`, and
//! `tokens.entries`).

use crate::{
    JsonValue,
    tokens::{ResolvedTokens, Token},
};

/// A token as [`ResolvedTokens::infos`] lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenInfo {
    /// Its exact DTCG dot-path.
    pub name: Box<str>,
    /// Its value kind name ([`ResolvedTokens::kind_name`]).
    pub kind: &'static str,
}

impl TokenInfo {
    /// It as JSON: `{ name, kind }`.
    pub fn to_json(&self) -> JsonValue {
        serde_json::json!({
            "name": &*self.name,
            "kind": self.kind,
        })
    }
}

impl ResolvedTokens {
    /// The canonical kind name of token `path` (`"color"`, `"number"`, etc.).
    pub fn kind_name(&self, path: &str) -> Option<&'static str> {
        self.kind_of(path).map(|kind| kind.name())
    }

    /// Each token in the store, sorted by path, with its kind name.
    pub fn infos(&self) -> Vec<TokenInfo> {
        let mut names: Vec<&str> = self.iter().map(|(name, _)| name).collect();
        names.sort_unstable();
        names
            .into_iter()
            .filter_map(|name| {
                Some(TokenInfo {
                    name: name.into(),
                    kind: self.kind_name(name)?,
                })
            })
            .collect()
    }

    /// Token `path` as JSON: `{ kind, value }`, as TS's `tokens.get` returns
    /// it. `None` when absent.
    pub fn value_json(&self, path: &str) -> Option<JsonValue> {
        let kind = self.kind_name(path)?;
        let value = self.json(path)?;
        Some(serde_json::json!({ "kind": kind, "value": value }))
    }

    /// Whether `self` and `other` have the exact same token paths and kinds.
    pub fn same_names(&self, other: &ResolvedTokens) -> bool {
        self.len() == other.len()
            && self
                .iter()
                .all(|(n, t)| other.get(n).map(Token::kind) == Some(t.kind()))
    }
}
