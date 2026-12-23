//! The parts of a `RichEditor` the app styles: the editor's own (the root,
//! the content, the caret, the selection, the placeholder, ...) and those
//! of the document's nodes and marks, by type name. Classes
//! ([`RichEditorClasses`]) and inline styles ([`RichEditorStyles`]) both
//! name a node's part by its type (`heading`) or by its type and an
//! attribute's value (`heading[level=2]`), which comes after the type's.

use std::collections::BTreeMap;

use nsh_core::{
    StyleDecl, StyleKey,
    element::{JsHost, JsIn, JsOwned, JsValue, PropError, Style, TsTypes},
    geometry::{px, relative},
    prelude::*,
};
use serde_json::Value;

use crate::{
    rich_editor::model::{Attrs, Mark, Node},
    text_view::PartStyle,
};

/// Tailwind classes of a `RichEditor`'s parts (`classes={{ caret:
/// "bg-primary", nodes: { heading: "font-bold", "heading[level=1]":
/// "text-3xl" }, marks: { bold: "font-bold" } }}`), after the parts' own
/// styles.
#[derive(Debug, Clone, Default, PartialEq, JsObject)]
#[non_exhaustive]
pub struct RichEditorClasses {
    /// The editor's box.
    #[prop(skip_none)]
    pub root: Option<SharedString>,
    /// The box of the document's blocks, in the editor's scroll view (its
    /// padding is the room around the text).
    #[prop(skip_none)]
    pub content: Option<SharedString>,
    /// The caret (2 points wide, in the theme's `foreground`).
    #[prop(skip_none)]
    pub caret: Option<SharedString>,
    /// The background of selected text (the theme's selection color).
    #[prop(skip_none)]
    pub selection: Option<SharedString>,
    /// The placeholder, a span after the empty textblock's (empty) text,
    /// in the block's typography (in the theme's `muted-foreground`).
    #[prop(skip_none)]
    pub placeholder: Option<SharedString>,
    /// The gap cursor, a horizontal caret between blocks where no text can
    /// go (20 points wide, 2 high, the caret's color).
    #[prop(skip_none)]
    pub gap_cursor: Option<SharedString>,
    /// Where a dragged selection drops: a caret in text, a line between
    /// blocks (in the caret's color).
    #[prop(skip_none)]
    pub drop_cursor: Option<SharedString>,
    /// The checkbox of a task item (a node whose spec's `extra.render` is
    /// `"task"`, with a `checked` attribute): the item is a row of the
    /// checkbox and its content; a `Checkbox` with no look, whose `checked:`
    /// classes follow the item.
    #[prop(skip_none)]
    pub task_checkbox: Option<SharedString>,
    /// The mark in a done task item's checkbox: a `✓` centered in it, at
    /// 12 points, bold, in the theme's `foreground` (`text-primary` on an
    /// outlined box, `text-primary-foreground` on a filled one). Drawn only
    /// when the app gives this part classes or a style.
    #[prop(skip_none)]
    pub task_checkmark: Option<SharedString>,
    /// A block the selection is in while the editor has the focus (after
    /// its node's classes), as `focusMode` picks them.
    #[prop(skip_none)]
    pub focused_node: Option<SharedString>,
    /// What an input method is composing, in the line at the caret, in its
    /// block's typography (underlined).
    #[prop(skip_none)]
    pub composition: Option<SharedString>,
    /// A node a node selection holds (after its node's classes).
    #[prop(skip_none)]
    pub selected_node: Option<SharedString>,
    /// The marker of a bulleted list's item (`•`, `◦`, `▪` by depth), for
    /// lists whose node spec's `extra.listMarker` is `"bullet"`: placed in
    /// the indent before the item, its end against it (in the list's
    /// indent, the list's node classes', as a browser indents `ul`).
    #[prop(skip_none)]
    pub bullet_marker: Option<SharedString>,
    /// The marker of a numbered list's item (`1.`, `a.`, `i.` by depth),
    /// for lists whose node spec's `extra.listMarker` is `"ordered"`,
    /// placed as `bulletMarker`.
    #[prop(skip_none)]
    pub ordered_marker: Option<SharedString>,
    /// Over each cell a cell selection holds (the theme's selection
    /// color by default).
    #[prop(skip_none)]
    pub selected_cell: Option<SharedString>,
    /// The bar of a grip on the top border of a column and the left border
    /// of a row of the table the selection is in: pressing it selects the
    /// column or row, dragging it moves it.
    #[prop(skip_none)]
    pub table_grip: Option<SharedString>,
    /// The line a column's right border or a row's bottom border shows
    /// while the pointer is on it (it resizes them) or drags it.
    #[prop(skip_none)]
    pub table_resize_handle: Option<SharedString>,
    /// Where a dragged row or column drops.
    #[prop(skip_none)]
    pub table_drop_indicator: Option<SharedString>,
    /// The knobs of the handles at the ends of a selection a touch made
    /// (a 10 point dot in the theme's `primary`, above the start's line and
    /// below the end's); the hit area around each is the editor's.
    #[prop(skip_none)]
    pub selection_handle: Option<SharedString>,
    /// The start's knob, after `selectionHandle`.
    #[prop(skip_none)]
    pub selection_handle_start: Option<SharedString>,
    /// The end's knob, after `selectionHandle`.
    #[prop(skip_none)]
    pub selection_handle_end: Option<SharedString>,
    /// The nodes' boxes, by type name (`paragraph`) or by type and
    /// attribute (`heading[level=2]`).
    #[prop(skip_none)]
    pub nodes: Option<BTreeMap<String, String>>,
    /// The marks' text, by type name (`bold`) or by type and attribute
    /// (`link[href=…]`).
    #[prop(skip_none)]
    pub marks: Option<BTreeMap<String, String>>,
}

/// Inline styles of a `RichEditor`'s parts, over their classes, named as
/// [`RichEditorClasses`]'s.
#[derive(Debug, Clone, Default, PartialEq, JsObject)]
#[non_exhaustive]
pub struct RichEditorStyles {
    /// The editor's box.
    #[prop(skip_none)]
    pub root: Option<PartStyle>,
    /// The box of the document's blocks.
    #[prop(skip_none)]
    pub content: Option<PartStyle>,
    /// The caret.
    #[prop(skip_none)]
    pub caret: Option<PartStyle>,
    /// The background of selected text.
    #[prop(skip_none)]
    pub selection: Option<PartStyle>,
    /// The placeholder.
    #[prop(skip_none)]
    pub placeholder: Option<PartStyle>,
    /// The gap cursor.
    #[prop(skip_none)]
    pub gap_cursor: Option<PartStyle>,
    /// The drop cursor.
    #[prop(skip_none)]
    pub drop_cursor: Option<PartStyle>,
    /// A task item's checkbox.
    #[prop(skip_none)]
    pub task_checkbox: Option<PartStyle>,
    /// The mark in a done task item's checkbox (drawn only when this part
    /// or its classes are given).
    #[prop(skip_none)]
    pub task_checkmark: Option<PartStyle>,
    /// A block the selection is in, while focused.
    #[prop(skip_none)]
    pub focused_node: Option<PartStyle>,
    /// What an input method is composing.
    #[prop(skip_none)]
    pub composition: Option<PartStyle>,
    /// A node a node selection holds.
    #[prop(skip_none)]
    pub selected_node: Option<PartStyle>,
    /// The marker of a bulleted list's item.
    #[prop(skip_none)]
    pub bullet_marker: Option<PartStyle>,
    /// The marker of a numbered list's item.
    #[prop(skip_none)]
    pub ordered_marker: Option<PartStyle>,
    /// Over a selected cell.
    #[prop(skip_none)]
    pub selected_cell: Option<PartStyle>,
    /// A table's grip bar.
    #[prop(skip_none)]
    pub table_grip: Option<PartStyle>,
    /// A column's or row's resize line.
    #[prop(skip_none)]
    pub table_resize_handle: Option<PartStyle>,
    /// Where a dragged row or column drops.
    #[prop(skip_none)]
    pub table_drop_indicator: Option<PartStyle>,
    /// The knobs of a touch selection's handles.
    #[prop(skip_none)]
    pub selection_handle: Option<PartStyle>,
    /// The start's knob.
    #[prop(skip_none)]
    pub selection_handle_start: Option<PartStyle>,
    /// The end's knob.
    #[prop(skip_none)]
    pub selection_handle_end: Option<PartStyle>,
    /// The nodes' boxes, by type name or type and attribute.
    #[prop(skip_none)]
    pub nodes: Option<PartStyles>,
    /// Parametric attribute-driven node style rules (e.g., numeric `column[width]`
    /// mapped to `flexGrow` without pre-registering discrete entries).
    #[prop(skip_none)]
    pub node_rules: Option<Vec<ParametricNodeStyle>>,
    /// The marks' text, by type name or type and attribute.
    #[prop(skip_none)]
    pub marks: Option<PartStyles>,
}

/// Which style property a [`ParametricNodeStyle`] drives from a numeric node attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum ParametricStyleProperty {
    /// CSS `flex-grow`.
    FlexGrow,
    /// CSS `flex-shrink`.
    FlexShrink,
    /// CSS `flex-basis`.
    FlexBasis,
    /// CSS `width`.
    Width,
    /// CSS `height`.
    Height,
    /// CSS `min-width`.
    MinWidth,
    /// CSS `max-width`.
    MaxWidth,
    /// CSS `min-height`.
    MinHeight,
    /// CSS `max-height`.
    MaxHeight,
    /// CSS `padding-left`.
    PaddingLeft,
    /// CSS `padding-right`.
    PaddingRight,
    /// CSS `padding-top`.
    PaddingTop,
    /// CSS `padding-bottom`.
    PaddingBottom,
    /// CSS `margin-left`.
    MarginLeft,
    /// CSS `margin-right`.
    MarginRight,
    /// CSS `margin-top`.
    MarginTop,
    /// CSS `margin-bottom`.
    MarginBottom,
    /// CSS `gap`.
    Gap,
    /// CSS `font-size`.
    FontSize,
    /// CSS `opacity`.
    Opacity,
    /// CSS `border-radius`.
    BorderRadius,
}

impl ParametricStyleProperty {
    fn style_key(self) -> StyleKey {
        match self {
            Self::FlexGrow => StyleKey::FlexGrow,
            Self::FlexShrink => StyleKey::FlexShrink,
            Self::FlexBasis => StyleKey::FlexBasis,
            Self::Width => StyleKey::Width,
            Self::Height => StyleKey::Height,
            Self::MinWidth => StyleKey::MinWidth,
            Self::MaxWidth => StyleKey::MaxWidth,
            Self::MinHeight => StyleKey::MinHeight,
            Self::MaxHeight => StyleKey::MaxHeight,
            Self::PaddingLeft => StyleKey::PaddingLeft,
            Self::PaddingRight => StyleKey::PaddingRight,
            Self::PaddingTop => StyleKey::PaddingTop,
            Self::PaddingBottom => StyleKey::PaddingBottom,
            Self::MarginLeft => StyleKey::MarginLeft,
            Self::MarginRight => StyleKey::MarginRight,
            Self::MarginTop => StyleKey::MarginTop,
            Self::MarginBottom => StyleKey::MarginBottom,
            Self::Gap => StyleKey::Gap,
            Self::FontSize => StyleKey::FontSize,
            Self::Opacity => StyleKey::Opacity,
            Self::BorderRadius => StyleKey::BorderRadius,
        }
    }

    fn is_number(self) -> bool {
        matches!(self, Self::FlexGrow | Self::FlexShrink | Self::Opacity)
    }
}

/// Unit applied when converting a numeric attribute into a length style property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, PropEnum)]
pub enum ParametricUnit {
    /// Points / CSS pixels.
    #[default]
    Px,
    /// Percentage (`0..=100` mapped to `0.0..=1.0`).
    Percent,
}

/// Attribute-driven parametric style rule for `RichEditor` nodes.
///
/// Matches nodes of type `node` carrying numeric attribute `attr`, clamps/scales
/// its numeric value, and emits a typed [`StyleDecl`] for `property` (plus any
/// optional static `base` style).
#[derive(Debug, Clone, PartialEq, JsObject)]
#[non_exhaustive]
pub struct ParametricNodeStyle {
    /// Node type name (e.g. `"column"`).
    pub node: SharedString,
    /// Numeric attribute name on the node (e.g. `"width"`).
    pub attr: SharedString,
    /// Style property driven by the attribute's numeric value.
    pub property: ParametricStyleProperty,
    /// Unit for length properties (`Px` by default; ignored for unitless numbers).
    #[prop(skip_none)]
    pub unit: Option<ParametricUnit>,
    /// Optional multiplier applied to the attribute value before clamping (default `1.0`).
    #[prop(skip_none)]
    pub scale: Option<f32>,
    /// Optional lower clamp bound.
    #[prop(skip_none)]
    pub min: Option<f32>,
    /// Optional upper clamp bound.
    #[prop(skip_none)]
    pub max: Option<f32>,
    /// Optional static style merged whenever this rule matches (e.g. `flexBasis: 0, minWidth: 0`).
    #[prop(skip_none)]
    pub base: Option<PartStyle>,
}

impl ParametricNodeStyle {
    /// Creates a new parametric rule mapping `node[attr]` to `property`.
    pub fn new(
        node: impl Into<SharedString>,
        attr: impl Into<SharedString>,
        property: ParametricStyleProperty,
    ) -> Self {
        Self {
            node: node.into(),
            attr: attr.into(),
            property,
            unit: None,
            scale: None,
            min: None,
            max: None,
            base: None,
        }
    }

    /// Evaluates this rule against a node's type name and attributes.
    pub(crate) fn evaluate(&self, node_name: &str, attrs: &Attrs) -> Option<Vec<Style>> {
        if self.node.as_str() != node_name {
            return None;
        }
        let raw = attrs.get(self.attr.as_str())?;
        let num = match raw {
            Value::Number(n) => n.as_f64()? as f32,
            Value::String(s) => s.trim().parse::<f32>().ok()?,
            _ => return None,
        };
        if !num.is_finite() {
            return None;
        }
        let mut value = num * self.scale.unwrap_or(1.0);
        if let Some(min) = self.min {
            value = value.max(min);
        }
        if let Some(max) = self.max {
            value = value.min(max);
        }
        let key = self.property.style_key();
        let prop_val = if self.property.is_number() {
            key.number_value(value).ok()?
        } else {
            let len = match self.unit.unwrap_or_default() {
                ParametricUnit::Px => Length::from(px(value)),
                ParametricUnit::Percent => Length::from(relative(value / 100.0)),
            };
            key.length_value(len).ok()?
        };
        let mut out = Vec::with_capacity(2);
        if let Some(base) = &self.base {
            out.push(base.0.clone());
        }
        out.push(Style::from_decls(vec![StyleDecl::Set(key, prop_val)]));
        Some(out)
    }
}

/// Styles by part name: `Record<string, StyleProp<TextStyle>>`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PartStyles(pub BTreeMap<String, Style>);

impl JsValue for PartStyles {
    fn ts_type(_types: &mut TsTypes) -> String {
        "Record<string, StyleProp<TextStyle>>".into()
    }

    fn from_js(value: JsIn<'_>) -> Result<Self, PropError> {
        if value.is_nullish() {
            return Ok(Self::default());
        }
        let mut out = BTreeMap::new();
        for key in value.keys()? {
            let field = value.field(&key)?;
            out.insert(key, Style::from_js(field.get())?);
        }
        Ok(Self(out))
    }

    fn to_js<'a>(&self, host: &'a dyn JsHost) -> Result<JsOwned<'a>, PropError> {
        let object = JsOwned::new(host, host.new_object()?);
        for (key, style) in &self.0 {
            let value = style.to_js(host)?;
            host.set_field(object.get().raw(), key, value.into_raw())?;
        }
        Ok(object)
    }
}

/// One of the editor's own parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Part {
    Root,
    Content,
    Caret,
    Selection,
    Placeholder,
    Composition,
    SelectedNode,
    BulletMarker,
    OrderedMarker,
    GapCursor,
    DropCursor,
    TaskCheckbox,
    TaskCheckmark,
    FocusedNode,
    SelectedCell,
    TableGrip,
    TableResizeHandle,
    TableDropIndicator,
    SelectionHandle,
    SelectionHandleStart,
    SelectionHandleEnd,
}

impl RichEditorClasses {
    pub(crate) fn part(&self, part: Part) -> Option<&SharedString> {
        match part {
            Part::Root => self.root.as_ref(),
            Part::Content => self.content.as_ref(),
            Part::Caret => self.caret.as_ref(),
            Part::Selection => self.selection.as_ref(),
            Part::Placeholder => self.placeholder.as_ref(),
            Part::Composition => self.composition.as_ref(),
            Part::SelectedNode => self.selected_node.as_ref(),
            Part::BulletMarker => self.bullet_marker.as_ref(),
            Part::OrderedMarker => self.ordered_marker.as_ref(),
            Part::GapCursor => self.gap_cursor.as_ref(),
            Part::DropCursor => self.drop_cursor.as_ref(),
            Part::TaskCheckbox => self.task_checkbox.as_ref(),
            Part::TaskCheckmark => self.task_checkmark.as_ref(),
            Part::FocusedNode => self.focused_node.as_ref(),
            Part::SelectedCell => self.selected_cell.as_ref(),
            Part::TableGrip => self.table_grip.as_ref(),
            Part::TableResizeHandle => self.table_resize_handle.as_ref(),
            Part::TableDropIndicator => self.table_drop_indicator.as_ref(),
            Part::SelectionHandle => self.selection_handle.as_ref(),
            Part::SelectionHandleStart => self.selection_handle_start.as_ref(),
            Part::SelectionHandleEnd => self.selection_handle_end.as_ref(),
        }
    }
}

impl RichEditorStyles {
    /// Whether the styles a block picks have typed styles (a Rust app's):
    /// a node's, or the selected or focused node's.
    pub(crate) fn blocks_typed(&self) -> bool {
        [&self.selected_node, &self.focused_node]
            .into_iter()
            .any(|s| s.as_ref().is_some_and(|s| s.0.is_typed()))
            || self
                .nodes
                .as_ref()
                .is_some_and(|n| n.0.values().any(Style::is_typed))
            || self
                .node_rules
                .as_ref()
                .is_some_and(|rules| !rules.is_empty())
    }

    pub(crate) fn part(&self, part: Part) -> Option<&Style> {
        let style = match part {
            Part::Root => &self.root,
            Part::Content => &self.content,
            Part::Caret => &self.caret,
            Part::Selection => &self.selection,
            Part::Placeholder => &self.placeholder,
            Part::Composition => &self.composition,
            Part::SelectedNode => &self.selected_node,
            Part::BulletMarker => &self.bullet_marker,
            Part::OrderedMarker => &self.ordered_marker,
            Part::GapCursor => &self.gap_cursor,
            Part::DropCursor => &self.drop_cursor,
            Part::TaskCheckbox => &self.task_checkbox,
            Part::TaskCheckmark => &self.task_checkmark,
            Part::FocusedNode => &self.focused_node,
            Part::SelectedCell => &self.selected_cell,
            Part::TableGrip => &self.table_grip,
            Part::TableResizeHandle => &self.table_resize_handle,
            Part::TableDropIndicator => &self.table_drop_indicator,
            Part::SelectionHandle => &self.selection_handle,
            Part::SelectionHandleStart => &self.selection_handle_start,
            Part::SelectionHandleEnd => &self.selection_handle_end,
        };
        style.as_ref().map(|s| &s.0)
    }
}

/// The part names of a node or mark of type `name` with `attrs`: the
/// type's, then one per attribute with a plain value.
pub(crate) fn part_names(name: &str, attrs: &Attrs) -> Vec<String> {
    let mut names = vec![name.to_owned()];
    for (key, value) in attrs {
        let value = match value {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            _ => continue,
        };
        names.push(format!("{name}[{key}={value}]"));
    }
    names
}

/// The classes of a node's part.
pub(crate) fn node_classes(classes: &RichEditorClasses, node: &Node) -> Vec<String> {
    lookup(classes.nodes.as_ref(), node.ty().name(), node.attrs())
}

/// The classes of a mark's part.
pub(crate) fn mark_classes(classes: &RichEditorClasses, mark: &Mark) -> Vec<String> {
    lookup(classes.marks.as_ref(), mark.ty().name(), mark.attrs())
}

fn lookup(map: Option<&BTreeMap<String, String>>, name: &str, attrs: &Attrs) -> Vec<String> {
    let Some(map) = map else {
        return Vec::new();
    };
    part_names(name, attrs)
        .iter()
        .filter_map(|n| map.get(n).cloned())
        .collect()
}

/// The styles of a node's part, in order: static `nodes` matches followed by
/// any matching parametric [`RichEditorStyles::node_rules`].
pub(crate) fn node_styles(styles: &RichEditorStyles, node: &Node) -> Vec<Style> {
    let mut out = lookup_style(styles.nodes.as_ref(), node.ty().name(), node.attrs());
    if let Some(rules) = &styles.node_rules {
        for rule in rules {
            if let Some(mut computed) = rule.evaluate(node.ty().name(), node.attrs()) {
                out.append(&mut computed);
            }
        }
    }
    out
}

/// The styles of a mark's part, in order.
pub(crate) fn mark_styles(styles: &RichEditorStyles, mark: &Mark) -> Vec<Style> {
    lookup_style(styles.marks.as_ref(), mark.ty().name(), mark.attrs())
}

fn lookup_style(map: Option<&PartStyles>, name: &str, attrs: &Attrs) -> Vec<Style> {
    let Some(map) = map else {
        return Vec::new();
    };
    part_names(name, attrs)
        .iter()
        .filter_map(|n| map.0.get(n).cloned())
        .collect()
}

/// `classes` joined, `None` when there are none.
pub(crate) fn join(classes: Vec<String>) -> Option<SharedString> {
    (!classes.is_empty()).then(|| SharedString::from(classes.join(" ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attribute_parts_follow_the_type() {
        let mut attrs = Attrs::new();
        attrs.insert("level".into(), Value::from(2));
        attrs.insert("id".into(), Value::Null);
        assert_eq!(
            part_names("heading", &attrs),
            ["heading", "heading[level=2]"]
        );
        let classes = RichEditorClasses {
            nodes: Some(BTreeMap::from([
                ("heading".into(), "font-bold".into()),
                ("heading[level=2]".into(), "text-xl".into()),
            ])),
            ..Default::default()
        };
        assert_eq!(
            lookup(classes.nodes.as_ref(), "heading", &attrs),
            ["font-bold", "text-xl"]
        );
    }

    #[test]
    fn parametric_node_style_drives_column_width_without_static_table() {
        let mut rule =
            ParametricNodeStyle::new("column", "width", ParametricStyleProperty::FlexGrow);
        rule.min = Some(8.0);
        rule.max = Some(100.0);
        rule.base = Some(PartStyle(Style::from_decls(vec![
            StyleDecl::Set(
                StyleKey::FlexBasis,
                StyleKey::FlexBasis
                    .length_value(Length::from(px(0.0)))
                    .unwrap(),
            ),
            StyleDecl::Set(
                StyleKey::MinWidth,
                StyleKey::MinWidth
                    .length_value(Length::from(px(0.0)))
                    .unwrap(),
            ),
        ])));

        let styles = RichEditorStyles {
            node_rules: Some(vec![rule.clone()]),
            ..Default::default()
        };
        assert!(styles.blocks_typed());

        // Arbitrary fractional / unclamped values evaluate cleanly without 93 static entries.
        let mut attrs = Attrs::new();
        attrs.insert("width".into(), Value::from(37.5));
        let evaluated = rule
            .evaluate("column", &attrs)
            .expect("column[width] matches");
        assert_eq!(evaluated.len(), 2);
        assert_eq!(evaluated[0], rule.base.as_ref().unwrap().0);
        assert_eq!(
            evaluated[1],
            Style::from_decls(vec![StyleDecl::Set(
                StyleKey::FlexGrow,
                StyleKey::FlexGrow.number_value(37.5).unwrap(),
            )])
        );

        // Clamping honors min/max bounds.
        attrs.insert("width".into(), Value::from(3));
        let clamped = rule.evaluate("column", &attrs).unwrap();
        assert_eq!(
            clamped[1],
            Style::from_decls(vec![StyleDecl::Set(
                StyleKey::FlexGrow,
                StyleKey::FlexGrow.number_value(8.0).unwrap(),
            )])
        );

        // Unrelated node types do not match.
        assert!(rule.evaluate("paragraph", &attrs).is_none());
    }
}
