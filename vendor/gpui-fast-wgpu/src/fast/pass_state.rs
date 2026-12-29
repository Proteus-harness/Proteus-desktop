// Modified by Longbridge for gpui-fast.
//! Render pass state set only when it changes.
//!
//! Upstream sets the pipeline and every bind group before each batch's draw.
//! wgpu-core 31 filters identical pipelines and static bind groups too; doing
//! it here avoids repeated API calls. That filter explicitly excludes dynamic
//! offsets, so `draw_scene` tracks the clip binding separately for each pass.
//!
//! Bind groups stay bound across `set_pipeline` in WebGPU, so skipping a call
//! whose bind group is already bound draws the same image.

/// What the current render pass has bound.
#[derive(Default)]
pub(crate) struct PassState {
    pipeline: Option<wgpu::RenderPipeline>,
    bind_groups: [Option<wgpu::BindGroup>; 4],
}

impl PassState {
    pub(crate) fn set_pipeline(
        &mut self,
        pass: &mut wgpu::RenderPass<'_>,
        pipeline: &wgpu::RenderPipeline,
    ) {
        if self.pipeline.as_ref() != Some(pipeline) {
            pass.set_pipeline(pipeline);
            self.pipeline = Some(pipeline.clone());
        }
    }

    pub(crate) fn set_bind_group(
        &mut self,
        pass: &mut wgpu::RenderPass<'_>,
        index: u32,
        bind_group: &wgpu::BindGroup,
    ) {
        let slot = &mut self.bind_groups[index as usize];
        if slot.as_ref() != Some(bind_group) {
            pass.set_bind_group(index, bind_group, &[]);
            *slot = Some(bind_group.clone());
        }
    }
}
