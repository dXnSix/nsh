use std::rc::Rc;

use rquickjs::{Ctx, Function, Object, Value, function::Rest};

pub(crate) use nsh_script_sandbox::format_value;

use crate::host::Shared;

/// Installs `console`, routed to the `log` facade with target `js` and any
/// registered per-VM console observer (`Host::set_console_handler`).
pub(crate) fn install(cx: &Ctx<'_>, shared: Rc<Shared>) -> rquickjs::Result<()> {
    let console = Object::new(cx.clone())?;
    for (name, level) in [
        ("log", log::Level::Info),
        ("info", log::Level::Info),
        ("debug", log::Level::Debug),
        ("warn", log::Level::Warn),
        ("error", log::Level::Error),
    ] {
        let shared = shared.clone();
        let f = Function::new(cx.clone(), move |args: Rest<Value<'_>>| {
            let log_on = log::log_enabled!(target: "js", level);
            let observer = shared.on_console.borrow().clone();
            if !log_on && observer.is_none() {
                return;
            }
            let mut line = String::new();
            for (i, arg) in args.0.iter().enumerate() {
                if i > 0 {
                    line.push(' ');
                }
                nsh_script_sandbox::format_value(arg, &mut line);
            }
            if log_on {
                log::log!(target: "js", level, "{line}");
            }
            if let Some(observer) = observer {
                observer(level, &line);
            }
        })?;
        console.set(name, f)?;
    }
    cx.globals().set("console", console)
}
