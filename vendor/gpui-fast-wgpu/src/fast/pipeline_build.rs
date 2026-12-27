//! Short-lived parallel pipeline construction, not part of the frame loop.
use std::thread::{self, Builder, ScopedJoinHandle};

fn parallel(info: &wgpu::AdapterInfo) -> bool {
    // Measured on NVIDIA Vulkan only. In particular, GL contexts can be
    // thread-affine and software drivers already use their own worker pool.
    info.backend == wgpu::Backend::Vulkan
        && info.vendor == 0x10de
        && info.device_type == wgpu::DeviceType::DiscreteGpu
        && thread::available_parallelism().is_ok_and(|count| count.get() >= 4)
}

pub(crate) fn compile<A: Send, B: Send, C: Send, D>(
    device: &wgpu::Device,
    quads: impl Fn() -> A + Sync,
    paths: impl Fn() -> B + Sync,
    effects: impl Fn() -> C + Sync,
    text: impl FnOnce() -> D,
) -> (A, B, C, D) {
    if !parallel(&device.adapter_info()) {
        return (quads(), paths(), effects(), text());
    }
    thread::scope(|scope| {
        let a = Builder::new().spawn_scoped(scope, &quads);
        let b = Builder::new().spawn_scoped(scope, &paths);
        let c = Builder::new().spawn_scoped(scope, &effects);
        let d = text();
        (finish(a, &quads), finish(b, &paths), finish(c, &effects), d)
    })
}

// A thread quota must not prevent opening a window. If compilation itself
// panics, propagate it rather than trying the same driver call twice.
fn finish<T>(job: std::io::Result<ScopedJoinHandle<'_, T>>, inline: impl FnOnce() -> T) -> T {
    match job {
        Ok(handle) => handle
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
        Err(_) => inline(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compile_inline_only_if_worker_could_not_start() {
        thread::scope(|scope| {
            let job = Builder::new().spawn_scoped(scope, || 42);
            assert_eq!(finish(job, || panic!("compiled twice")), 42);
        });
        assert_eq!(
            finish(Err(std::io::ErrorKind::WouldBlock.into()), || 17),
            17
        );
    }
}
