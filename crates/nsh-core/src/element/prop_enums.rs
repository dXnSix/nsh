//! [`JsValue`], [`PropEnum`], and [`crate::js::host::HostValue`]
//! implementations for the 9 unit enums defined in [`nsh_tailwind`].
//!
//! Keeping these trait impls in `nsh-core` (where all three traits are local)
//! satisfies Rust's orphan rules while keeping `nsh-tailwind` free of
//! `nsh-macros` and JS bridge dependencies.

use crate::{
    BackdropMaterial, EllipsizeMode, MacOsBackdropBlending, MacOsBackdropMaterial,
    MacOsBackdropState, PointerEvents, ResizeMode, WindowsBackdropMaterial,
    element::{DECLARATIONS, JsHost, JsIn, JsOwned, JsValue, PropEnum, PropError, TsTypes},
    geometry::Axis,
    js::host::{HostCx, HostInput, HostValue},
};

macro_rules! impl_prop_enum {
    (
        $ty:ident,
        $type_name:literal,
        $doc:literal,
        $ts:literal,
        { $($variant:ident => $name:literal),+ $(,)? }
    ) => {
        impl JsValue for $ty {
            fn ts_type(types: &mut TsTypes) -> String {
                if DECLARATIONS {
                    types.declare($type_name, |_| {
                        if $doc.is_empty() {
                            format!("export type {} = {};", $type_name, $ts)
                        } else {
                            format!("/** {} */\nexport type {} = {};", $doc, $type_name, $ts)
                        }
                    })
                } else {
                    String::new()
                }
            }

            fn from_js(value: JsIn<'_>) -> Result<Self, PropError> {
                Ok(match value.as_string().as_deref() {
                    $(Some($name) => Self::$variant,)+
                    _ => return Err(value.expected(concat!("one of ", $ts))),
                })
            }

            fn to_js<'a>(&self, host: &'a dyn JsHost) -> Result<JsOwned<'a>, PropError> {
                let name = <Self as PropEnum>::js_name(self);
                Ok(JsOwned::new(host, host.new_string(name)?))
            }
        }

        impl PropEnum for $ty {
            fn js_name(&self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)+
                    #[allow(unreachable_patterns)]
                    _ => unreachable!(),
                }
            }
        }

        impl HostValue for $ty {
            fn decode<I: HostInput>(input: &I, _cx: &mut HostCx) -> Option<Self> {
                Some(match input.as_string()?.as_str() {
                    $($name => Self::$variant,)+
                    _ => return None,
                })
            }

            fn ts_type(types: &mut TsTypes) -> String {
                <Self as JsValue>::ts_type(types)
            }
        }
    };
}

impl_prop_enum!(
    Axis,
    "Axis",
    r#"A direction in two dimensions (`"vertical"` or `"horizontal"` in JS: a prop that names one, a split's or a resizable group's)."#,
    r#""vertical" | "horizontal""#,
    {
        Vertical => "vertical",
        Horizontal => "horizontal",
    }
);

impl_prop_enum!(
    EllipsizeMode,
    "EllipsizeMode",
    "Where text that does not fit `numberOfLines` is cut (`textOverflow`).",
    r#""tail" | "head" | "middle" | "clip""#,
    {
        Tail => "tail",
        Head => "head",
        Middle => "middle",
        Clip => "clip",
    }
);

impl_prop_enum!(
    BackdropMaterial,
    "BackdropMaterial",
    "`ios={{ backdropMaterial }}`: the system material a `backdropFilter` blur draws.  iOS blurs a backdrop with a material rather than a plain Gaussian blur: each one blurs and tints by a fixed amount, and the thicker it is, the less of what is behind it comes through. A navigation bar over scrolling content usually wants a thicker one than the thinnest, which on its own is too faint to keep its contents legible.  There is no CSS for this -- `backdrop-filter` only describes filters -- so the names follow Apple's `UIBlurEffectStyle.system*Material`.  Read on iOS, where it picks the material; the blur's radius still sets how strongly it is applied, as an approximation rather than a Gaussian radius.",
    r#""ultraThin" | "thin" | "regular" | "thick" | "chrome""#,
    {
        UltraThin => "ultraThin",
        Thin => "thin",
        Regular => "regular",
        Thick => "thick",
        Chrome => "chrome",
    }
);

impl_prop_enum!(
    MacOsBackdropMaterial,
    "MacOsBackdropMaterial",
    "`NSVisualEffectMaterial`: the material of a `MacOsBackdrop`.  The roles AppKit still documents: the newer content and under-window roles, and the older named roles apps still use (which AppKit marks deprecated in favor of the newer ones).",
    r#""titlebar" | "selection" | "menu" | "popover" | "sidebar" | "headerView" | "sheet" | "windowBackground" | "hudWindow" | "fullScreenUI" | "toolTip" | "contentBackground" | "underWindowBackground" | "underPageBackground""#,
    {
        Titlebar => "titlebar",
        Selection => "selection",
        Menu => "menu",
        Popover => "popover",
        Sidebar => "sidebar",
        HeaderView => "headerView",
        Sheet => "sheet",
        WindowBackground => "windowBackground",
        HudWindow => "hudWindow",
        FullScreenUI => "fullScreenUI",
        ToolTip => "toolTip",
        ContentBackground => "contentBackground",
        UnderWindowBackground => "underWindowBackground",
        UnderPageBackground => "underPageBackground",
    }
);

impl_prop_enum!(
    MacOsBackdropBlending,
    "MacOsBackdropBlending",
    "`NSVisualEffectBlendingMode`: what a `MacOsBackdrop` blurs.",
    r#""withinWindow" | "behindWindow""#,
    {
        WithinWindow => "withinWindow",
        BehindWindow => "behindWindow",
    }
);

impl_prop_enum!(
    MacOsBackdropState,
    "MacOsBackdropState",
    "`NSVisualEffectState`: whether a `MacOsBackdrop` follows the window's active state.",
    r#""followsWindowActiveState" | "active" | "inactive""#,
    {
        FollowsWindowActiveState => "followsWindowActiveState",
        Active => "active",
        Inactive => "inactive",
    }
);

impl_prop_enum!(
    WindowsBackdropMaterial,
    "WindowsBackdropMaterial",
    "The material of a `WindowsBackdrop`.",
    r#""blur""#,
    {
        Blur => "blur",
    }
);

impl_prop_enum!(
    PointerEvents,
    "PointerEvents",
    "Which touches a view and its children receive (`pointerEvents`).",
    r#""auto" | "none" | "box-none" | "box-only""#,
    {
        Auto => "auto",
        None => "none",
        BoxNone => "box-none",
        BoxOnly => "box-only",
    }
);

impl_prop_enum!(
    ResizeMode,
    "ResizeMode",
    "How an image fits its box.",
    r#""cover" | "contain" | "stretch" | "center" | "scale-down""#,
    {
        Cover => "cover",
        Contain => "contain",
        Stretch => "stretch",
        Center => "center",
        ScaleDown => "scale-down",
    }
);
