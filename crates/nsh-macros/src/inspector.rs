//! Compile-time parsing and validation of `#[inspector(...)]` field attributes on
//! `#[derive(Props)]`.

use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::quote;
use syn::{
    Attribute, Expr, Ident, Lit, LitBool, LitFloat, LitInt, LitStr, Token, Type, bracketed,
    ext::IdentExt,
    parenthesized,
    parse::{Parse, ParseStream},
    punctuated::Punctuated,
};

use crate::{Kind, is_number, last_segment};

const VALID_EDITORS: &[&str] = &[
    "switch",
    "checkbox",
    "input",
    "textarea",
    "slider",
    "scrub",
    "combobox",
    "segmented",
    "color",
    "spacing",
    "asset",
    "colorToken",
    "spacingToken",
    "radiusToken",
    "icon",
];

#[derive(Debug, Clone)]
enum ScalarVal {
    Bool(bool),
    Number(f64),
    String(String),
}

impl ScalarVal {
    fn to_tokens(&self, ui: &TokenStream2) -> TokenStream2 {
        match self {
            Self::Bool(b) => quote!(#ui::VisibleWhenValue::Bool(#b)),
            Self::Number(n) => quote!(#ui::VisibleWhenValue::Number(#n)),
            Self::String(s) => {
                quote!(#ui::VisibleWhenValue::String(::std::string::String::from(#s)))
            }
        }
    }
}

#[derive(Debug, Clone)]
enum ParsedVisibleWhen {
    Equals {
        prop: String,
        value: ScalarVal,
    },
    NotEquals {
        prop: String,
        value: ScalarVal,
    },
    In {
        prop: String,
        values: Vec<ScalarVal>,
    },
    Truthy {
        prop: String,
    },
    Falsy {
        prop: String,
    },
}

#[derive(Debug, Clone)]
enum ParsedDeprecated {
    Flag(bool),
    Message(String),
}

#[derive(Debug, Clone)]
enum ParsedExposeProps {
    All(bool),
    Only(Vec<String>),
}

#[derive(Default)]
struct RawInspectorAttr {
    any: bool,
    hidden: Option<bool>,
    editor: Option<(String, Span)>,
    group: Option<String>,
    order: Option<i32>,
    label: Option<String>,
    advanced: Option<bool>,
    deprecated: Option<ParsedDeprecated>,
    read_only: Option<bool>,
    design_only: Option<bool>,
    min: Option<(f64, Span)>,
    max: Option<(f64, Span)>,
    soft_min: Option<(f64, Span)>,
    soft_max: Option<(f64, Span)>,
    step: Option<(f64, Span)>,
    unit: Option<(String, Span)>,
    token_prefix: Option<(String, Span)>,
    visible_when: Option<ParsedVisibleWhen>,
    accepts: Option<(Vec<String>, Span)>,
    rejects: Option<(Vec<String>, Span)>,
    constraint_mode: Option<(String, Span)>,
    max_count: Option<(u32, Span)>,
    required: Option<(bool, Span)>,
    placeholder: Option<(String, Span)>,
    accepts_hint: Option<(String, Span)>,
    expose_props: Option<(ParsedExposeProps, Span)>,
}

fn parse_f64_expr(input: ParseStream<'_>) -> syn::Result<f64> {
    let neg = if input.peek(Token![-]) {
        let _: Token![-] = input.parse()?;
        true
    } else if input.peek(Token![+]) {
        let _: Token![+] = input.parse()?;
        false
    } else {
        false
    };
    let val = if input.peek(LitFloat) {
        input.parse::<LitFloat>()?.base10_parse::<f64>()?
    } else if input.peek(LitInt) {
        input.parse::<LitInt>()?.base10_parse::<f64>()?
    } else {
        return Err(input.error("expected a numeric literal"));
    };
    Ok(if neg { -val } else { val })
}

fn parse_i32_expr(input: ParseStream<'_>) -> syn::Result<i32> {
    let neg = if input.peek(Token![-]) {
        let _: Token![-] = input.parse()?;
        true
    } else {
        false
    };
    let lit: LitInt = input.parse()?;
    let val = lit.base10_parse::<i64>()?;
    let signed = if neg { -val } else { val };
    i32::try_from(signed).map_err(|_| syn::Error::new(lit.span(), "order out of i32 range"))
}

fn parse_scalar(input: ParseStream<'_>) -> syn::Result<ScalarVal> {
    if input.peek(LitBool) {
        Ok(ScalarVal::Bool(input.parse::<LitBool>()?.value))
    } else if input.peek(LitStr) {
        Ok(ScalarVal::String(input.parse::<LitStr>()?.value()))
    } else if input.peek(LitFloat)
        || input.peek(LitInt)
        || input.peek(Token![-])
        || input.peek(Token![+])
    {
        Ok(ScalarVal::Number(parse_f64_expr(input)?))
    } else {
        Err(input.error("expected a string, number, or boolean literal"))
    }
}

fn parse_string_list(input: ParseStream<'_>) -> syn::Result<Vec<String>> {
    let content;
    bracketed!(content in input);
    let items = Punctuated::<LitStr, Token![,]>::parse_terminated(&content)?;
    Ok(items.into_iter().map(|s| s.value()).collect())
}

fn parse_scalar_list(input: ParseStream<'_>) -> syn::Result<Vec<ScalarVal>> {
    let content;
    bracketed!(content in input);
    let mut items = Vec::new();
    while !content.is_empty() {
        items.push(parse_scalar(&content)?);
        if content.peek(Token![,]) {
            let _: Token![,] = content.parse()?;
        } else {
            break;
        }
    }
    Ok(items)
}

fn parse_visible_when(input: ParseStream<'_>) -> syn::Result<ParsedVisibleWhen> {
    let content;
    let paren = parenthesized!(content in input);
    let mut prop: Option<String> = None;
    let mut predicate: Option<ParsedVisibleWhen> = None;
    let mut set_pred = |span: Span, next: ParsedVisibleWhen| -> syn::Result<()> {
        if predicate.is_some() {
            return Err(syn::Error::new(
                span,
                "`visible_when(...)` takes exactly one predicate (`equals`, `not_equals`, `in`, `truthy`, or `falsy`)",
            ));
        }
        predicate = Some(next);
        Ok(())
    };

    while !content.is_empty() {
        let key = Ident::parse_any(&content)?;
        let key_str = key.to_string();
        let key_name = key_str.strip_prefix("r#").unwrap_or(&key_str);
        match key_name {
            "prop" => {
                let _: Token![=] = content.parse()?;
                prop = Some(content.parse::<LitStr>()?.value());
            }
            "equals" => {
                let _: Token![=] = content.parse()?;
                let val = parse_scalar(&content)?;
                set_pred(
                    key.span(),
                    ParsedVisibleWhen::Equals {
                        prop: String::new(),
                        value: val,
                    },
                )?;
            }
            "not_equals" => {
                let _: Token![=] = content.parse()?;
                let val = parse_scalar(&content)?;
                set_pred(
                    key.span(),
                    ParsedVisibleWhen::NotEquals {
                        prop: String::new(),
                        value: val,
                    },
                )?;
            }
            "in" => {
                let _: Token![=] = content.parse()?;
                let values = parse_scalar_list(&content)?;
                set_pred(
                    key.span(),
                    ParsedVisibleWhen::In {
                        prop: String::new(),
                        values,
                    },
                )?;
            }
            "truthy" => {
                if content.peek(Token![=]) {
                    let _: Token![=] = content.parse()?;
                    let b = content.parse::<LitBool>()?.value;
                    if !b {
                        return Err(syn::Error::new(
                            key.span(),
                            "`truthy` must be `true` (use `falsy` for false)",
                        ));
                    }
                }
                set_pred(
                    key.span(),
                    ParsedVisibleWhen::Truthy {
                        prop: String::new(),
                    },
                )?;
            }
            "falsy" => {
                if content.peek(Token![=]) {
                    let _: Token![=] = content.parse()?;
                    let b = content.parse::<LitBool>()?.value;
                    if !b {
                        return Err(syn::Error::new(
                            key.span(),
                            "`falsy` must be `true` (use `truthy` for true)",
                        ));
                    }
                }
                set_pred(
                    key.span(),
                    ParsedVisibleWhen::Falsy {
                        prop: String::new(),
                    },
                )?;
            }
            other => {
                return Err(syn::Error::new(
                    key.span(),
                    format!(
                        "unknown `visible_when` key `{other}`; expected `prop`, `equals`, `not_equals`, `in`, `truthy`, or `falsy`"
                    ),
                ));
            }
        }
        if content.peek(Token![,]) {
            let _: Token![,] = content.parse()?;
        } else if !content.is_empty() {
            return Err(content.error("expected `,` in `visible_when(...)`"));
        }
    }

    let Some(prop) = prop.filter(|p| !p.trim().is_empty()) else {
        return Err(syn::Error::new(
            paren.span.join(),
            "`visible_when(...)` requires `prop = \"...\"`",
        ));
    };
    let Some(mut pred) = predicate else {
        return Err(syn::Error::new(
            paren.span.join(),
            "`visible_when(...)` requires one predicate (`equals`, `not_equals`, `in`, `truthy`, or `falsy`)",
        ));
    };
    match &mut pred {
        ParsedVisibleWhen::Equals { prop: p, .. }
        | ParsedVisibleWhen::NotEquals { prop: p, .. }
        | ParsedVisibleWhen::In { prop: p, .. }
        | ParsedVisibleWhen::Truthy { prop: p }
        | ParsedVisibleWhen::Falsy { prop: p } => *p = prop,
    }
    Ok(pred)
}

struct InspectorArgs(Vec<InspectorItem>);

enum InspectorItem {
    Hidden(bool, Span),
    Editor(String, Span),
    Group(String, Span),
    Order(i32, Span),
    Label(String, Span),
    Advanced(bool, Span),
    Deprecated(ParsedDeprecated, Span),
    ReadOnly(bool, Span),
    DesignOnly(bool, Span),
    Min(f64, Span),
    Max(f64, Span),
    SoftMin(f64, Span),
    SoftMax(f64, Span),
    Step(f64, Span),
    Unit(String, Span),
    TokenPrefix(String, Span),
    VisibleWhen(ParsedVisibleWhen, Span),
    Accepts(Vec<String>, Span),
    Rejects(Vec<String>, Span),
    ConstraintMode(String, Span),
    MaxCount(u32, Span),
    Required(bool, Span),
    Placeholder(String, Span),
    AcceptsHint(String, Span),
    ExposeProps(ParsedExposeProps, Span),
}

fn parse_opt_bool(input: ParseStream<'_>) -> syn::Result<bool> {
    if input.peek(Token![=]) {
        let _: Token![=] = input.parse()?;
        Ok(input.parse::<LitBool>()?.value)
    } else {
        Ok(true)
    }
}

impl Parse for InspectorArgs {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let mut items = Vec::new();
        while !input.is_empty() {
            let key = Ident::parse_any(input)?;
            let span = key.span();
            let key_str = key.to_string();
            let key_name = key_str.strip_prefix("r#").unwrap_or(&key_str);
            let item = match key_name {
                "hidden" => InspectorItem::Hidden(parse_opt_bool(input)?, span),
                "editor" => {
                    let _: Token![=] = input.parse()?;
                    let lit: LitStr = input.parse()?;
                    InspectorItem::Editor(lit.value(), lit.span())
                }
                "group" => {
                    let _: Token![=] = input.parse()?;
                    InspectorItem::Group(input.parse::<LitStr>()?.value(), span)
                }
                "order" => {
                    let _: Token![=] = input.parse()?;
                    InspectorItem::Order(parse_i32_expr(input)?, span)
                }
                "label" => {
                    let _: Token![=] = input.parse()?;
                    InspectorItem::Label(input.parse::<LitStr>()?.value(), span)
                }
                "advanced" => InspectorItem::Advanced(parse_opt_bool(input)?, span),
                "deprecated" => {
                    let val = if input.peek(Token![=]) {
                        let _: Token![=] = input.parse()?;
                        if input.peek(LitBool) {
                            ParsedDeprecated::Flag(input.parse::<LitBool>()?.value)
                        } else if input.peek(LitStr) {
                            ParsedDeprecated::Message(input.parse::<LitStr>()?.value())
                        } else {
                            return Err(
                                input.error("expected boolean or string literal for `deprecated`")
                            );
                        }
                    } else {
                        ParsedDeprecated::Flag(true)
                    };
                    InspectorItem::Deprecated(val, span)
                }
                "read_only" => InspectorItem::ReadOnly(parse_opt_bool(input)?, span),
                "design_only" => InspectorItem::DesignOnly(parse_opt_bool(input)?, span),
                "min" => {
                    let _: Token![=] = input.parse()?;
                    InspectorItem::Min(parse_f64_expr(input)?, span)
                }
                "max" => {
                    let _: Token![=] = input.parse()?;
                    InspectorItem::Max(parse_f64_expr(input)?, span)
                }
                "soft_min" => {
                    let _: Token![=] = input.parse()?;
                    InspectorItem::SoftMin(parse_f64_expr(input)?, span)
                }
                "soft_max" => {
                    let _: Token![=] = input.parse()?;
                    InspectorItem::SoftMax(parse_f64_expr(input)?, span)
                }
                "step" => {
                    let _: Token![=] = input.parse()?;
                    InspectorItem::Step(parse_f64_expr(input)?, span)
                }
                "unit" => {
                    let _: Token![=] = input.parse()?;
                    InspectorItem::Unit(input.parse::<LitStr>()?.value(), span)
                }
                "token_prefix" => {
                    let _: Token![=] = input.parse()?;
                    InspectorItem::TokenPrefix(input.parse::<LitStr>()?.value(), span)
                }
                "visible_when" => InspectorItem::VisibleWhen(parse_visible_when(input)?, span),
                "accepts" => {
                    let _: Token![=] = input.parse()?;
                    InspectorItem::Accepts(parse_string_list(input)?, span)
                }
                "rejects" => {
                    let _: Token![=] = input.parse()?;
                    InspectorItem::Rejects(parse_string_list(input)?, span)
                }
                "constraint_mode" => {
                    let _: Token![=] = input.parse()?;
                    let lit: LitStr = input.parse()?;
                    InspectorItem::ConstraintMode(lit.value(), lit.span())
                }
                "max_count" => {
                    let _: Token![=] = input.parse()?;
                    let lit: LitInt = input.parse()?;
                    let val = lit.base10_parse::<u32>()?;
                    InspectorItem::MaxCount(val, span)
                }
                "required" => InspectorItem::Required(parse_opt_bool(input)?, span),
                "placeholder" => {
                    let _: Token![=] = input.parse()?;
                    InspectorItem::Placeholder(input.parse::<LitStr>()?.value(), span)
                }
                "accepts_hint" => {
                    let _: Token![=] = input.parse()?;
                    InspectorItem::AcceptsHint(input.parse::<LitStr>()?.value(), span)
                }
                "expose_props" => {
                    let val = if input.peek(Token![=]) {
                        let _: Token![=] = input.parse()?;
                        if input.peek(LitBool) {
                            ParsedExposeProps::All(input.parse::<LitBool>()?.value)
                        } else {
                            ParsedExposeProps::Only(parse_string_list(input)?)
                        }
                    } else {
                        ParsedExposeProps::All(true)
                    };
                    InspectorItem::ExposeProps(val, span)
                }
                other => {
                    return Err(syn::Error::new(
                        span,
                        format!(
                            "unknown `#[inspector(...)]` key `{other}`; expected one of: \
                             `hidden`, `editor`, `group`, `order`, `label`, `advanced`, `deprecated`, \
                             `read_only`, `design_only`, `min`, `max`, `soft_min`, `soft_max`, `step`, \
                             `unit`, `token_prefix`, `visible_when`, `accepts`, `rejects`, \
                             `constraint_mode`, `max_count`, `required`, `placeholder`, `accepts_hint`, `expose_props`"
                        ),
                    ));
                }
            };
            items.push(item);
            if input.peek(Token![,]) {
                let _: Token![,] = input.parse()?;
            } else if !input.is_empty() {
                return Err(input.error("expected `,` between `#[inspector(...)]` arguments"));
            }
        }
        Ok(Self(items))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ValueTypeClass {
    Bool,
    Number,
    String,
    Color,
    Custom,
}

fn unwrap_option(ty: &Type) -> &Type {
    match last_segment(ty) {
        Some((id, Some(inner))) if id == "Option" => inner,
        _ => ty,
    }
}

fn classify_value_type(ty: &Type) -> ValueTypeClass {
    let inner = unwrap_option(ty);
    if is_number(inner) {
        return ValueTypeClass::Number;
    }
    match last_segment(inner) {
        Some((id, None)) if id == "bool" => ValueTypeClass::Bool,
        Some((id, None))
            if matches!(
                id.to_string().as_str(),
                "String"
                    | "SharedString"
                    | "AssetSrc"
                    | "IconSrc"
                    | "IllustrationSrc"
                    | "ImageSrc"
                    | "SvgSrc"
                    | "FontAsset"
                    | "ImageAsset"
            ) =>
        {
            ValueTypeClass::String
        }
        Some((id, None))
            if matches!(
                id.to_string().as_str(),
                "Color" | "Hsla" | "Rgba" | "AdaptiveColor"
            ) =>
        {
            ValueTypeClass::Color
        }
        _ => ValueTypeClass::Custom,
    }
}

/// Parses and compile-time validates all `#[inspector(...)]` attributes on a `#[derive(Props)]`
/// field, returning the `Option<PropInspectorMeta>` initializer expression for `PropSpec.inspector`.
pub(crate) fn inspector_attr(
    attrs: &[Attribute],
    kind: &Kind<'_>,
    ty: &Type,
    ui: &TokenStream2,
) -> syn::Result<TokenStream2> {
    let mut raw = RawInspectorAttr::default();
    for attr in attrs {
        if !attr.path().is_ident("inspector") {
            continue;
        }
        raw.any = true;
        let parsed: InspectorArgs = attr.parse_args()?;
        for item in parsed.0 {
            match item {
                InspectorItem::Hidden(v, s) => {
                    if raw.hidden.replace(v).is_some() {
                        return Err(syn::Error::new(s, "duplicate `hidden` in `#[inspector]`"));
                    }
                }
                InspectorItem::Editor(v, s) => {
                    if !VALID_EDITORS.contains(&v.as_str()) {
                        return Err(syn::Error::new(
                            s,
                            format!(
                                "unknown `#[inspector(editor = \"{v}\")]`; expected one of: {}",
                                VALID_EDITORS.join(", ")
                            ),
                        ));
                    }
                    if raw.editor.replace((v, s)).is_some() {
                        return Err(syn::Error::new(s, "duplicate `editor` in `#[inspector]`"));
                    }
                }
                InspectorItem::Group(v, s) => {
                    if raw.group.replace(v).is_some() {
                        return Err(syn::Error::new(s, "duplicate `group` in `#[inspector]`"));
                    }
                }
                InspectorItem::Order(v, s) => {
                    if raw.order.replace(v).is_some() {
                        return Err(syn::Error::new(s, "duplicate `order` in `#[inspector]`"));
                    }
                }
                InspectorItem::Label(v, s) => {
                    if raw.label.replace(v).is_some() {
                        return Err(syn::Error::new(s, "duplicate `label` in `#[inspector]`"));
                    }
                }
                InspectorItem::Advanced(v, s) => {
                    if raw.advanced.replace(v).is_some() {
                        return Err(syn::Error::new(s, "duplicate `advanced` in `#[inspector]`"));
                    }
                }
                InspectorItem::Deprecated(v, s) => {
                    if raw.deprecated.replace(v).is_some() {
                        return Err(syn::Error::new(
                            s,
                            "duplicate `deprecated` in `#[inspector]`",
                        ));
                    }
                }
                InspectorItem::ReadOnly(v, s) => {
                    if raw.read_only.replace(v).is_some() {
                        return Err(syn::Error::new(
                            s,
                            "duplicate `read_only` in `#[inspector]`",
                        ));
                    }
                }
                InspectorItem::DesignOnly(v, s) => {
                    if raw.design_only.replace(v).is_some() {
                        return Err(syn::Error::new(
                            s,
                            "duplicate `design_only` in `#[inspector]`",
                        ));
                    }
                }
                InspectorItem::Min(v, s) => {
                    if raw.min.replace((v, s)).is_some() {
                        return Err(syn::Error::new(s, "duplicate `min` in `#[inspector]`"));
                    }
                }
                InspectorItem::Max(v, s) => {
                    if raw.max.replace((v, s)).is_some() {
                        return Err(syn::Error::new(s, "duplicate `max` in `#[inspector]`"));
                    }
                }
                InspectorItem::SoftMin(v, s) => {
                    if raw.soft_min.replace((v, s)).is_some() {
                        return Err(syn::Error::new(s, "duplicate `soft_min` in `#[inspector]`"));
                    }
                }
                InspectorItem::SoftMax(v, s) => {
                    if raw.soft_max.replace((v, s)).is_some() {
                        return Err(syn::Error::new(s, "duplicate `soft_max` in `#[inspector]`"));
                    }
                }
                InspectorItem::Step(v, s) => {
                    if v <= 0.0 || !v.is_finite() {
                        return Err(syn::Error::new(
                            s,
                            "`step` must be a positive finite number",
                        ));
                    }
                    if raw.step.replace((v, s)).is_some() {
                        return Err(syn::Error::new(s, "duplicate `step` in `#[inspector]`"));
                    }
                }
                InspectorItem::Unit(v, s) => {
                    if raw.unit.replace((v, s)).is_some() {
                        return Err(syn::Error::new(s, "duplicate `unit` in `#[inspector]`"));
                    }
                }
                InspectorItem::TokenPrefix(v, s) => {
                    if raw.token_prefix.replace((v, s)).is_some() {
                        return Err(syn::Error::new(
                            s,
                            "duplicate `token_prefix` in `#[inspector]`",
                        ));
                    }
                }
                InspectorItem::VisibleWhen(v, s) => {
                    if raw.visible_when.replace(v).is_some() {
                        return Err(syn::Error::new(
                            s,
                            "duplicate `visible_when` in `#[inspector]`",
                        ));
                    }
                }
                InspectorItem::Accepts(v, s) => {
                    if raw.accepts.replace((v, s)).is_some() {
                        return Err(syn::Error::new(s, "duplicate `accepts` in `#[inspector]`"));
                    }
                }
                InspectorItem::Rejects(v, s) => {
                    if raw.rejects.replace((v, s)).is_some() {
                        return Err(syn::Error::new(s, "duplicate `rejects` in `#[inspector]`"));
                    }
                }
                InspectorItem::ConstraintMode(v, s) => {
                    if v != "strict" && v != "preferred" {
                        return Err(syn::Error::new(
                            s,
                            format!(
                                "unknown `constraint_mode = \"{v}\"` (expected `\"strict\"` or `\"preferred\"`)"
                            ),
                        ));
                    }
                    if raw.constraint_mode.replace((v, s)).is_some() {
                        return Err(syn::Error::new(
                            s,
                            "duplicate `constraint_mode` in `#[inspector]`",
                        ));
                    }
                }
                InspectorItem::MaxCount(v, s) => {
                    if raw.max_count.replace((v, s)).is_some() {
                        return Err(syn::Error::new(
                            s,
                            "duplicate `max_count` in `#[inspector]`",
                        ));
                    }
                }
                InspectorItem::Required(v, s) => {
                    if raw.required.replace((v, s)).is_some() {
                        return Err(syn::Error::new(s, "duplicate `required` in `#[inspector]`"));
                    }
                }
                InspectorItem::Placeholder(v, s) => {
                    if raw.placeholder.replace((v, s)).is_some() {
                        return Err(syn::Error::new(
                            s,
                            "duplicate `placeholder` in `#[inspector]`",
                        ));
                    }
                }
                InspectorItem::AcceptsHint(v, s) => {
                    if raw.accepts_hint.replace((v, s)).is_some() {
                        return Err(syn::Error::new(
                            s,
                            "duplicate `accepts_hint` in `#[inspector]`",
                        ));
                    }
                }
                InspectorItem::ExposeProps(v, s) => {
                    if raw.expose_props.replace((v, s)).is_some() {
                        return Err(syn::Error::new(
                            s,
                            "duplicate `expose_props` in `#[inspector]`",
                        ));
                    }
                }
            }
        }
    }

    if !raw.any {
        return Ok(quote!(::core::option::Option::None));
    }

    let first_slot_span = raw
        .accepts
        .as_ref()
        .map(|(_, s)| *s)
        .or_else(|| raw.rejects.as_ref().map(|(_, s)| *s))
        .or_else(|| raw.constraint_mode.as_ref().map(|(_, s)| *s))
        .or_else(|| raw.max_count.as_ref().map(|(_, s)| *s))
        .or_else(|| raw.required.as_ref().map(|(_, s)| *s))
        .or_else(|| raw.placeholder.as_ref().map(|(_, s)| *s))
        .or_else(|| raw.accepts_hint.as_ref().map(|(_, s)| *s))
        .or_else(|| raw.expose_props.as_ref().map(|(_, s)| *s));

    let first_num_span = raw
        .min
        .as_ref()
        .map(|(_, s)| *s)
        .or_else(|| raw.max.as_ref().map(|(_, s)| *s))
        .or_else(|| raw.soft_min.as_ref().map(|(_, s)| *s))
        .or_else(|| raw.soft_max.as_ref().map(|(_, s)| *s))
        .or_else(|| raw.step.as_ref().map(|(_, s)| *s))
        .or_else(|| raw.unit.as_ref().map(|(_, s)| *s));

    let is_slot_field = matches!(kind, Kind::Slot | Kind::Children);
    if !is_slot_field && let Some(span) = first_slot_span {
        return Err(syn::Error::new(
            span,
            "slot constraint attributes (`accepts`, `rejects`, `constraint_mode`, `max_count`, `required`, `placeholder`, `accepts_hint`, `expose_props`) are only valid on `Option<Slot>` or `Children` fields",
        ));
    }
    if is_slot_field {
        if let Some((ed, span)) = &raw.editor {
            return Err(syn::Error::new(
                *span,
                format!("`editor = \"{ed}\"` is not valid on a slot/children field"),
            ));
        }
        if let Some(span) = first_num_span {
            return Err(syn::Error::new(
                span,
                "numeric editor options (`min`, `max`, `soft_min`, `soft_max`, `step`, `unit`) are not valid on a slot/children field",
            ));
        }
        if let Some((_, span)) = &raw.token_prefix {
            return Err(syn::Error::new(
                *span,
                "`token_prefix` is not valid on a slot/children field",
            ));
        }
    }

    if matches!(kind, Kind::Renderer(_) | Kind::Items) {
        if let Some((ed, span)) = &raw.editor {
            return Err(syn::Error::new(
                *span,
                format!("`editor = \"{ed}\"` is not valid on a renderer/items field"),
            ));
        }
        if let Some(span) = first_num_span {
            return Err(syn::Error::new(
                span,
                "numeric editor options are not valid on a renderer/items field",
            ));
        }
        if let Some((_, span)) = &raw.token_prefix {
            return Err(syn::Error::new(
                *span,
                "`token_prefix` is not valid on a renderer/items field",
            ));
        }
    }

    if let (Some((min, min_s)), Some((max, _))) = (&raw.min, &raw.max)
        && min > max
    {
        return Err(syn::Error::new(
            *min_s,
            format!("`min` ({min}) must be <= `max` ({max})"),
        ));
    }
    if let (Some((smin, smin_s)), Some((smax, _))) = (&raw.soft_min, &raw.soft_max)
        && smin > smax
    {
        return Err(syn::Error::new(
            *smin_s,
            format!("`soft_min` ({smin}) must be <= `soft_max` ({smax})"),
        ));
    }

    let editor_tokens = if matches!(kind, Kind::Value) {
        let class = classify_value_type(ty);
        if let Some((ed, span)) = &raw.editor {
            let allowed = match class {
                ValueTypeClass::Bool => matches!(ed.as_str(), "switch" | "checkbox"),
                ValueTypeClass::Number => matches!(
                    ed.as_str(),
                    "input" | "scrub" | "slider" | "spacing" | "spacingToken" | "radiusToken"
                ),
                ValueTypeClass::String => matches!(
                    ed.as_str(),
                    "input"
                        | "textarea"
                        | "color"
                        | "asset"
                        | "colorToken"
                        | "spacingToken"
                        | "radiusToken"
                        | "icon"
                ),
                ValueTypeClass::Color => matches!(ed.as_str(), "color" | "colorToken"),
                ValueTypeClass::Custom => {
                    !matches!(ed.as_str(), "switch" | "checkbox" | "slider" | "scrub")
                }
            };
            if !allowed {
                return Err(syn::Error::new(
                    *span,
                    format!(
                        "`editor = \"{ed}\"` is incompatible with field type `{}`",
                        quote!(#ty)
                    ),
                ));
            }
        }
        if let Some(span) = first_num_span
            && !matches!(class, ValueTypeClass::Number | ValueTypeClass::Custom)
        {
            return Err(syn::Error::new(
                span,
                format!(
                    "numeric editor options (`min`, `max`, `soft_min`, `soft_max`, `step`, `unit`) are incompatible with field type `{}`",
                    quote!(#ty)
                ),
            ));
        }

        let effective_editor: Option<&str> = match (&raw.editor, first_num_span) {
            (Some((ed, _)), _) => Some(ed.as_str()),
            (None, Some(_)) => Some("scrub"),
            (None, None) => None,
        };

        if let Some((_, tp_span)) = &raw.token_prefix
            && !matches!(
                effective_editor,
                Some("colorToken" | "spacingToken" | "radiusToken")
            )
        {
            return Err(syn::Error::new(
                *tp_span,
                "`token_prefix` requires `editor = \"colorToken\"`, `\"spacingToken\"`, or `\"radiusToken\"`",
            ));
        }

        if let Some(span) = first_num_span
            && !matches!(
                effective_editor,
                Some("slider" | "scrub" | "spacing" | "input")
            )
        {
            return Err(syn::Error::new(
                span,
                "numeric bounds (`min`, `max`, `soft_min`, `soft_max`, `step`, `unit`) require a numeric editor (`slider`, `scrub`, `spacing`, or `input`)",
            ));
        }

        let opt_f64 = |v: Option<(f64, Span)>| match v {
            Some((n, _)) => quote!(::core::option::Option::Some(#n)),
            None => quote!(::core::option::Option::None),
        };
        let opt_str = |v: Option<&(String, Span)>| match v {
            Some((s, _)) => quote!(::core::option::Option::Some(::std::string::String::from(#s))),
            None => quote!(::core::option::Option::None),
        };

        match effective_editor {
            None => quote!(::core::option::Option::None),
            Some("switch") => quote!(::core::option::Option::Some(#ui::PropEditor::Switch)),
            Some("checkbox") => quote!(::core::option::Option::Some(#ui::PropEditor::Checkbox)),
            Some("input") => quote!(::core::option::Option::Some(#ui::PropEditor::Input)),
            Some("textarea") => quote!(::core::option::Option::Some(#ui::PropEditor::Textarea)),
            Some("slider") => {
                let ed_span = raw
                    .editor
                    .as_ref()
                    .map(|(_, s)| *s)
                    .unwrap_or_else(Span::call_site);
                let Some((min, _)) = raw.min else {
                    return Err(syn::Error::new(
                        ed_span,
                        "`editor = \"slider\"` requires `min = <number>` and `max = <number>`",
                    ));
                };
                let Some((max, _)) = raw.max else {
                    return Err(syn::Error::new(
                        ed_span,
                        "`editor = \"slider\"` requires `min = <number>` and `max = <number>`",
                    ));
                };
                if min >= max {
                    return Err(syn::Error::new(
                        ed_span,
                        format!("`editor = \"slider\"` requires `min` ({min}) < `max` ({max})"),
                    ));
                }
                let soft_min = opt_f64(raw.soft_min);
                let soft_max = opt_f64(raw.soft_max);
                let step = opt_f64(raw.step);
                let unit = opt_str(raw.unit.as_ref());
                quote!(::core::option::Option::Some(#ui::PropEditor::Slider {
                    min: #min,
                    max: #max,
                    soft_min: #soft_min,
                    soft_max: #soft_max,
                    step: #step,
                    unit: #unit,
                }))
            }
            Some("scrub") => {
                let min = opt_f64(raw.min);
                let max = opt_f64(raw.max);
                let soft_min = opt_f64(raw.soft_min);
                let soft_max = opt_f64(raw.soft_max);
                let step = opt_f64(raw.step);
                let unit = opt_str(raw.unit.as_ref());
                quote!(::core::option::Option::Some(#ui::PropEditor::Scrub {
                    min: #min,
                    max: #max,
                    soft_min: #soft_min,
                    soft_max: #soft_max,
                    step: #step,
                    unit: #unit,
                }))
            }
            Some("combobox") => quote!(::core::option::Option::Some(#ui::PropEditor::Combobox)),
            Some("segmented") => quote!(::core::option::Option::Some(#ui::PropEditor::Segmented)),
            Some("color") => quote!(::core::option::Option::Some(#ui::PropEditor::Color)),
            Some("spacing") => {
                let min = opt_f64(raw.min);
                let max = opt_f64(raw.max);
                let step = opt_f64(raw.step);
                let unit = opt_str(raw.unit.as_ref());
                quote!(::core::option::Option::Some(#ui::PropEditor::Spacing {
                    min: #min,
                    max: #max,
                    step: #step,
                    unit: #unit,
                }))
            }
            Some("asset") => quote!(::core::option::Option::Some(#ui::PropEditor::Asset)),
            Some("colorToken") => {
                let token_prefix = opt_str(raw.token_prefix.as_ref());
                quote!(::core::option::Option::Some(#ui::PropEditor::ColorToken { token_prefix: #token_prefix }))
            }
            Some("spacingToken") => {
                let token_prefix = opt_str(raw.token_prefix.as_ref());
                quote!(::core::option::Option::Some(#ui::PropEditor::SpacingToken { token_prefix: #token_prefix }))
            }
            Some("radiusToken") => {
                let token_prefix = opt_str(raw.token_prefix.as_ref());
                quote!(::core::option::Option::Some(#ui::PropEditor::RadiusToken { token_prefix: #token_prefix }))
            }
            Some("icon") => quote!(::core::option::Option::Some(#ui::PropEditor::Icon)),
            Some(_) => unreachable!("validated above"),
        }
    } else {
        quote!(::core::option::Option::None)
    };

    let hidden = raw.hidden.unwrap_or(false);
    let group = match &raw.group {
        Some(g) => quote!(::core::option::Option::Some(::std::string::String::from(#g))),
        None => quote!(::core::option::Option::None),
    };
    let order = match raw.order {
        Some(o) => quote!(::core::option::Option::Some(#o)),
        None => quote!(::core::option::Option::None),
    };
    let label = match &raw.label {
        Some(l) => quote!(::core::option::Option::Some(::std::string::String::from(#l))),
        None => quote!(::core::option::Option::None),
    };
    let advanced = raw.advanced.unwrap_or(false);
    let deprecated = match &raw.deprecated {
        Some(ParsedDeprecated::Flag(b)) => {
            quote!(::core::option::Option::Some(#ui::DeprecatedMeta::Flag(#b)))
        }
        Some(ParsedDeprecated::Message(m)) => quote!(::core::option::Option::Some(
            #ui::DeprecatedMeta::Message(::std::string::String::from(#m))
        )),
        None => quote!(::core::option::Option::None),
    };
    let read_only = raw.read_only.unwrap_or(false);
    let design_only = raw.design_only.unwrap_or(false);
    let visible_when = match &raw.visible_when {
        Some(ParsedVisibleWhen::Equals { prop, value }) => {
            let v = value.to_tokens(ui);
            quote!(::core::option::Option::Some(#ui::VisibleWhen::Equals {
                prop: ::std::string::String::from(#prop),
                equals: #v,
            }))
        }
        Some(ParsedVisibleWhen::NotEquals { prop, value }) => {
            let v = value.to_tokens(ui);
            quote!(::core::option::Option::Some(#ui::VisibleWhen::NotEquals {
                prop: ::std::string::String::from(#prop),
                not_equals: #v,
            }))
        }
        Some(ParsedVisibleWhen::In { prop, values }) => {
            let vals: Vec<_> = values.iter().map(|v| v.to_tokens(ui)).collect();
            quote!(::core::option::Option::Some(#ui::VisibleWhen::In {
                prop: ::std::string::String::from(#prop),
                values: ::std::vec![#(#vals),*],
            }))
        }
        Some(ParsedVisibleWhen::Truthy { prop }) => {
            quote!(::core::option::Option::Some(#ui::VisibleWhen::Truthy {
                prop: ::std::string::String::from(#prop),
                truthy: true,
            }))
        }
        Some(ParsedVisibleWhen::Falsy { prop }) => {
            quote!(::core::option::Option::Some(#ui::VisibleWhen::Falsy {
                prop: ::std::string::String::from(#prop),
                falsy: true,
            }))
        }
        None => quote!(::core::option::Option::None),
    };

    let slot = if first_slot_span.is_some() {
        let accepts = match &raw.accepts {
            Some((list, _)) => {
                quote!(::core::option::Option::Some(
                    ::std::vec![#(::std::string::String::from(#list)),*]
                ))
            }
            None => quote!(::core::option::Option::None),
        };
        let rejects = match &raw.rejects {
            Some((list, _)) => {
                quote!(::core::option::Option::Some(
                    ::std::vec![#(::std::string::String::from(#list)),*]
                ))
            }
            None => quote!(::core::option::Option::None),
        };
        let constraint_mode = match &raw.constraint_mode {
            Some((m, _)) if m == "preferred" => {
                quote!(::core::option::Option::Some(#ui::SlotConstraintMode::Preferred))
            }
            Some(_) => quote!(::core::option::Option::Some(#ui::SlotConstraintMode::Strict)),
            None => quote!(::core::option::Option::None),
        };
        let max_count = match raw.max_count {
            Some((n, _)) => quote!(::core::option::Option::Some(#n)),
            None => quote!(::core::option::Option::None),
        };
        let required = match raw.required {
            Some((b, _)) => quote!(::core::option::Option::Some(#b)),
            None => quote!(::core::option::Option::None),
        };
        let placeholder = match &raw.placeholder {
            Some((s, _)) => quote!(::core::option::Option::Some(::std::string::String::from(#s))),
            None => quote!(::core::option::Option::None),
        };
        let accepts_hint = match &raw.accepts_hint {
            Some((s, _)) => quote!(::core::option::Option::Some(::std::string::String::from(#s))),
            None => quote!(::core::option::Option::None),
        };
        let expose_props = match &raw.expose_props {
            Some((ParsedExposeProps::All(b), _)) => {
                quote!(::core::option::Option::Some(#ui::ExposeProps::All(#b)))
            }
            Some((ParsedExposeProps::Only(list), _)) => {
                quote!(::core::option::Option::Some(#ui::ExposeProps::Only(::std::vec![#(::std::string::String::from(#list)),*])))
            }
            None => quote!(::core::option::Option::None),
        };
        quote!(::core::option::Option::Some(#ui::SlotConstraintMeta {
            accepts: #accepts,
            rejects: #rejects,
            constraint_mode: #constraint_mode,
            max_count: #max_count,
            required: #required,
            placeholder: #placeholder,
            accepts_hint: #accepts_hint,
            expose_props: #expose_props,
        }))
    } else {
        quote!(::core::option::Option::None)
    };

    Ok(quote! {
        if #ui::DECLARATIONS {
            ::core::option::Option::Some(#ui::PropInspectorMeta {
                hidden: #hidden,
                editor: #editor_tokens,
                group: #group,
                order: #order,
                label: #label,
                advanced: #advanced,
                deprecated: #deprecated,
                read_only: #read_only,
                design_only: #design_only,
                visible_when: #visible_when,
                slot: #slot,
            })
        } else {
            ::core::option::Option::None
        }
    })
}

// Unused imports guard for future expr/lit extensions.
const _: fn(&Expr, &Lit) = |_, _| {};

#[cfg(test)]
mod tests {
    use syn::DeriveInput;

    fn expand(src: &str) -> Result<String, String> {
        let input: DeriveInput = syn::parse_str(src).map_err(|e| e.to_string())?;
        crate::props(input)
            .map(|ts| ts.to_string())
            .map_err(|e| e.to_string())
    }

    #[test]
    fn rejects_slider_on_bool() {
        let err = expand(
            r#"
            struct BadProps {
                #[inspector(editor = "slider", min = 0.0, max = 10.0)]
                disabled: bool,
            }
            "#,
        )
        .unwrap_err();
        assert!(err.contains("incompatible with field type"), "{err}");
    }

    #[test]
    fn rejects_slider_on_prop_option_bool() {
        let err = expand(
            r#"
            struct BadProps {
                #[inspector(editor = "slider", min = 0.0, max = 10.0)]
                disabled: Prop<Option<bool>>,
            }
            "#,
        )
        .unwrap_err();
        assert!(err.contains("incompatible with field type"), "{err}");
    }

    #[test]
    fn rejects_switch_on_string() {
        let err = expand(
            r#"
            struct BadProps {
                #[inspector(editor = "switch")]
                title: String,
            }
            "#,
        )
        .unwrap_err();
        assert!(err.contains("incompatible with field type"), "{err}");
    }

    #[test]
    fn rejects_slider_missing_min_or_max() {
        let err = expand(
            r#"
            struct BadProps {
                #[inspector(editor = "slider", min = 0.0)]
                opacity: f64,
            }
            "#,
        )
        .unwrap_err();
        assert!(
            err.contains("requires `min = <number>` and `max = <number>`"),
            "{err}"
        );
    }

    #[test]
    fn rejects_unknown_editor_and_unknown_key() {
        let err = expand(
            r#"
            struct BadProps {
                #[inspector(editor = "dial")]
                value: f64,
            }
            "#,
        )
        .unwrap_err();
        assert!(
            err.contains("unknown `#[inspector(editor = \"dial\")]`"),
            "{err}"
        );

        let err2 = expand(
            r#"
            struct BadProps {
                #[inspector(bogus = 1)]
                value: f64,
            }
            "#,
        )
        .unwrap_err();
        assert!(
            err2.contains("unknown `#[inspector(...)]` key `bogus`"),
            "{err2}"
        );
    }

    #[test]
    fn rejects_slot_attrs_on_value_and_editor_on_slot() {
        let err = expand(
            r#"
            struct BadProps {
                #[inspector(accepts = ["Button"])]
                title: String,
            }
            "#,
        )
        .unwrap_err();
        assert!(
            err.contains("only valid on `Option<Slot>` or `Children`"),
            "{err}"
        );

        let err2 = expand(
            r#"
            struct BadProps {
                #[inspector(editor = "input")]
                header: Option<Slot>,
            }
            "#,
        )
        .unwrap_err();
        assert!(
            err2.contains("not valid on a slot/children field"),
            "{err2}"
        );
    }

    #[test]
    fn rejects_invalid_constraint_mode_and_visible_when() {
        let err = expand(
            r#"
            struct BadProps {
                #[inspector(constraint_mode = "loose")]
                header: Option<Slot>,
            }
            "#,
        )
        .unwrap_err();
        assert!(
            err.contains("unknown `constraint_mode = \"loose\"`"),
            "{err}"
        );

        let err2 = expand(
            r#"
            struct BadProps {
                #[inspector(visible_when(prop = "mode", truthy, falsy))]
                extra: String,
            }
            "#,
        )
        .unwrap_err();
        assert!(err2.contains("takes exactly one predicate"), "{err2}");
    }

    #[test]
    fn accepts_valid_full_inspector_suite() {
        let expanded = expand(
            r#"
            struct RichProps {
                #[inspector(hidden)]
                internal_id: Prop<String>,
                #[inspector(editor = "slider", min = 0, max = 100, soft_min = 10, soft_max = 90, step = 5, unit = "%", group = "Layout/Sizing", order = 1, label = "Opacity")]
                opacity: Prop<Option<f64>>,
                #[inspector(editor = "checkbox", advanced, deprecated = "Use isEnabled", read_only, design_only, visible_when(prop = "variant", in = ["primary", "danger"]))]
                legacy_flag: bool,
                #[inspector(editor = "colorToken", token_prefix = "theme.colors.")]
                tint: String,
                #[inspector(accepts = ["Button", "group:Actions"], rejects = ["Tooltip"], constraint_mode = "preferred", max_count = 1, required, placeholder = "Add action", accepts_hint = "Actions only", expose_props = ["text"])]
                action: Option<Slot>,
            }
            "#,
        )
        .expect("valid RichProps should expand");
        assert!(expanded.contains("PropInspectorMeta"), "{expanded}");
        assert!(expanded.contains("SlotConstraintMeta"), "{expanded}");
        assert!(expanded.contains("PropEditor :: Slider"), "{expanded}");
    }
}
