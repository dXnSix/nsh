//! What a script runtime returns for a theme write before the core applies
//! it (TS's `setTheme` and `updateTheme`, on nsh-js and the web player).
//!
//! A write is an op the core applies with the turn's other ops, resolving
//! the theme once (`Core::install_theme`); the runtime resolves nothing.
//! It returns the write's diagnostics at once, though: what reading the
//! text gives (`super::theme::read_document`, `super::theme::read_patch`)
//! and what the active document refuses of a patch (`Patch::check`).
//! The core logs them when it applies the write.

use nsh_theme::{Diagnostic, Patch, ThemeDocument};

use super::Tokens;

impl Tokens {
    /// Additional document checks beyond `read_document` (none currently).
    pub fn check_document(&self, _document: &ThemeDocument) -> Vec<Diagnostic> {
        Vec::new()
    }

    /// What `document` refuses of `patch` (`Patch::check`: a name it
    /// doesn't declare, a value that doesn't fit, a reference onto no token).
    pub fn check_patch(&self, document: &ThemeDocument, patch: &Patch) -> Vec<Diagnostic> {
        patch.check(document)
    }

    /// The active document these were resolved with, shared: the one TS's
    /// writes are checked against until the core applies them. `None`:
    /// made of values alone.
    pub fn active_document(&self) -> Option<&std::sync::Arc<ThemeDocument>> {
        self.layers().map(|layers| &layers.document)
    }
}

impl Tokens {
    /// The tokens the core installs when it takes the app's built-in
    /// document `document` and overrides `overrides` (`Prop::UiAppTheme`)
    /// over the layers these were resolved from, with no `setTheme`
    /// document active: the same stack and the same resolution as the
    /// core's install (`Tokens::resolve_layers`), the document in place of
    /// these' (the picks it lacks dropped), the overrides as the app's
    /// patch, the host's patch kept. What a script runtime reads from the
    /// bundle's setup on, before the core applies the op, so that the entry's
    /// code reads the app's theme (TS's `setup`): the core's own install gives
    /// equal tokens, and nothing reads again. The diagnostics are the core's
    /// to log when it installs. These as they are when they were made of
    /// values alone, or neither is given.
    pub fn with_app_theme(
        self: &std::sync::Arc<Self>,
        document: Option<&std::sync::Arc<ThemeDocument>>,
        overrides: Option<&std::sync::Arc<Patch>>,
    ) -> std::sync::Arc<Tokens> {
        let Some(layers) = self.layers() else {
            return self.clone();
        };
        if document.is_none() && overrides.is_none() {
            return self.clone();
        }
        // As the core's `ThemeState::themed` decides it.
        let themed = self.is_themed()
            || document.is_some()
            || overrides.is_some_and(|overrides| !overrides.is_empty());
        let document = document.cloned().unwrap_or_else(|| layers.document.clone());
        let mut selection = layers.selection.clone();
        super::theme::keep_picks(&mut selection, &document);
        let mut patches = layers.patches.clone();
        if let Some(overrides) = overrides {
            // The app's patch is the first, as the core layers them.
            match patches.first_mut() {
                Some(app) => *app = overrides.clone(),
                None => patches.push(overrides.clone()),
            }
        }
        let (mut tokens, _) =
            Tokens::resolve_layers(std::sync::Arc::new(super::tokens::ThemeLayers {
                document,
                selection,
                patches,
            }));
        tokens.set_themed(themed);
        std::sync::Arc::new(tokens)
    }
}
