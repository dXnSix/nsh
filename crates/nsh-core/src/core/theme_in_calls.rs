//! Rust's theme writes (`set_tokens`, `set_color_scheme`) inside a synchronous
//! call from JS, where no reactive runtime is entered: each goes as the root's
//! op through the VM's [`CallTasks`]. Inside the runtime they stay actions of
//! the executor, and outside both `set_color_scheme` / `set_tokens` panic as
//! before.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

use super::tests::core;
use crate::{
    Op, Prop, ROOT_ID,
    element::{
        CallTasks, ResolvedTokens, RustCall, RustOp, TaskStart, ToJs, Token, register_call_tasks,
        runtime_entered, set_color_scheme, set_tokens,
    },
    platform::Appearance,
};

#[derive(Default)]
struct FakeCall {
    calling: Cell<bool>,
    ops: RefCell<Vec<Op>>,
}

impl CallTasks for FakeCall {
    fn in_call(&self) -> bool {
        self.calling.get()
    }

    fn push_op(&self, op: Op) {
        self.ops.borrow_mut().push(op);
    }
}

fn registered() -> Rc<FakeCall> {
    let call = Rc::new(FakeCall::default());
    let tasks: Rc<dyn CallTasks> = call.clone();
    register_call_tasks(Rc::downgrade(&tasks));
    call
}

fn root_props(ops: Vec<Op>) -> Vec<Option<Prop>> {
    ops.into_iter()
        .map(|op| match op {
            Op::SetProp { id: ROOT_ID, prop } => Some(prop),
            _ => None,
        })
        .collect()
}

#[test]
fn inside_a_call_each_write_is_the_root_op_js_sends() {
    let call = registered();
    call.calling.set(true);
    assert!(!runtime_entered());
    let mut tokens = ResolvedTokens::new();
    tokens.insert("theme.dimensions.radius.card", Token::Number(12.0));
    let tokens = Arc::new(tokens);
    set_tokens(tokens.clone());
    set_color_scheme(Appearance::Dark);
    call.calling.set(false);
    assert_eq!(
        root_props(call.ops.take()),
        [
            Some(Prop::UiTokens(tokens)),
            Some(Prop::Appearance(Appearance::Dark)),
        ]
    );
}

#[test]
fn a_task_started_in_a_call_goes_as_an_op_through_the_same_host() {
    let call = registered();
    call.calling.set(true);
    let task: TaskStart = Box::new(|| Box::pin(async { Ok(Box::new(()) as Box<dyn ToJs>) }));
    CallTasks::start_task(&*call, task);
    call.calling.set(false);
    let ops = call.ops.take();
    assert!(
        matches!(
            ops.as_slice(),
            [Op::Rust(RustOp {
                call: 0,
                run: RustCall::Task(_)
            })]
        ),
        "{ops:?}"
    );
}

#[test]
fn inside_the_runtime_a_write_stays_the_executor_s() {
    let call = registered();
    call.calling.set(true);
    let mut c = core();
    c.apply(Op::Rust(RustOp {
        call: 0,
        run: RustCall::Op(Box::new(|_| {
            let mut t = ResolvedTokens::new();
            t.insert("theme.dimensions.radius.card", Token::Number(12.0));
            set_tokens(Arc::new(t));
            Ok(Box::new(()) as Box<dyn ToJs>)
        })),
    }))
    .unwrap();
    call.calling.set(false);
    assert!(call.ops.borrow().is_empty());
}

#[test]
fn outside_a_call_and_the_runtime_a_write_panics_as_before() {
    let call = registered();
    let panicked = std::panic::catch_unwind(|| set_color_scheme(Appearance::Dark)).is_err();
    assert!(panicked);
    assert!(call.ops.borrow().is_empty());
}
