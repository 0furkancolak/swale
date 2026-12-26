//! Database clients need tokio, the window has its own executor. This runs work on the first and hands the
//! result to the second.

use anyhow::Result;
use gpui_kit::{App, Global};
use tokio_util::task::AbortOnDropHandle;

pub struct Runtime(tokio::runtime::Runtime);

impl Global for Runtime {}

pub fn build() -> Result<Runtime> {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build()?;
    Ok(Runtime(runtime))
}

/// Starts at once, and runs to its end even if nobody waits for the result.
pub fn spawn<T, Work>(cx: &App, work: Work) -> impl Future<Output = Result<T>> + use<T, Work>
where
    T: Send + 'static,
    Work: Future<Output = Result<T>> + Send + 'static,
{
    let running = cx.global::<Runtime>().0.spawn(work);
    async move { running.await? }
}

/// Starts at once, and stops when nobody waits for the result any more.
pub fn spawn_while_wanted<T, Work>(cx: &App, work: Work) -> impl Future<Output = Result<T>> + use<T, Work>
where
    T: Send + 'static,
    Work: Future<Output = Result<T>> + Send + 'static,
{
    let running = AbortOnDropHandle::new(cx.global::<Runtime>().0.spawn(work));
    async move { running.await? }
}

/// For calls that block, such as the keychain asking for permission.
pub fn spawn_blocking<T, Work>(cx: &App, work: Work) -> impl Future<Output = Result<T>> + use<T, Work>
where
    T: Send + 'static,
    Work: FnOnce() -> Result<T> + Send + 'static,
{
    let running = cx.global::<Runtime>().0.spawn_blocking(work);
    async move { running.await? }
}
