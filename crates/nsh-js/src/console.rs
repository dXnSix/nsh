use rquickjs::{Ctx, Function, Object, Value, function::Rest};

pub(crate) use nsh_script_sandbox::format_value;

/// Installs `console`, routed to the `log` facade with target `js`.
pub(crate) fn install(cx: &Ctx<'_>) -> rquickjs::Result<()> {
    let console = Object::new(cx.clone())?;
    for (name, level) in [
        ("log", log::Level::Info),
        ("info", log::Level::Info),
        ("debug", log::Level::Debug),
        ("warn", log::Level::Warn),
        ("error", log::Level::Error),
    ] {
        let f = Function::new(cx.clone(), move |args: Rest<Value<'_>>| {
            if !log::log_enabled!(target: "js", level) {
                return;
            }
            let mut line = String::new();
            for (i, arg) in args.0.iter().enumerate() {
                if i > 0 {
                    line.push(' ');
                }
                nsh_script_sandbox::format_value(arg, &mut line);
            }
            log::log!(target: "js", level, "{line}");
        })?;
        console.set(name, f)?;
    }
    cx.globals().set("console", console)
}
