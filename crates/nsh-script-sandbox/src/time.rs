//! Monotonic clock usable on native targets (`std::time::Instant`) and on
//! `wasm32` (backed by the web runtime's `nsh.now_ms` import).

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use std::time::Instant;

#[cfg(target_arch = "wasm32")]
pub(crate) use self::wasm::Instant;

#[cfg(target_arch = "wasm32")]
mod wasm {
    use std::time::Duration;

    #[link(wasm_import_module = "nsh")]
    unsafe extern "C" {
        /// Milliseconds since the page's time origin (`performance.now()`).
        fn now_ms() -> f64;
    }

    /// A point in time, from the page's time origin.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub(crate) struct Instant(Duration);

    impl Instant {
        /// Now.
        pub(crate) fn now() -> Self {
            // SAFETY: a pure host function without arguments.
            let ms = unsafe { now_ms() };
            Self(Duration::from_secs_f64(ms.max(0.0) / 1000.0))
        }

        /// The time since `self`.
        pub(crate) fn elapsed(&self) -> Duration {
            Self::now().0.saturating_sub(self.0)
        }

        /// `self + duration`, if representable.
        pub(crate) fn checked_add(&self, duration: Duration) -> Option<Self> {
            self.0.checked_add(duration).map(Self)
        }
    }
}
