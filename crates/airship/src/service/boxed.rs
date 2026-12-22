use std::{future::Future, pin::Pin};

#[inline(never)]
pub(super) fn boxed<F: Future>(build: impl FnOnce() -> F) -> Pin<Box<F>> {
    Box::pin(build())
}
