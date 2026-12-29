//! Uncapped throughput of a moving chat, including WGPU submission and a
//! bounded queue drain. No swapchain, compositor, disk history or LLM traffic.
use super::*;
use ::gpui::HeadlessAppContext;
use anyhow::{Context as _, Result, ensure};
use gpui_kit::component::scroll::ScrollbarHandle;
use gpui_wgpu::{CosmicTextSystem, WgpuHeadlessRenderer, wgpu};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{sync::Arc, time::Duration};

const WIDTH: u32 = 1280;
const HEIGHT: u32 = 800;
const WARMUP: usize = 128;

struct Chat {
    scroller: Entity<scroller::ChatScroller>,
    mixed: bool,
    _observe: Subscription,
}

impl Render for Chat {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mixed = self.mixed;
        let list = scroller::ChatList::new("chat-fps", self.scroller.clone(), move |i, _, cx| {
            message(i, mixed, cx)
        });
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(super::super::wheel::layer())
            .child(div().p_3().child("Proteus · локальная история"))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(list.step_on_frame()),
            )
            .child(div().p_3().child("Введите сообщение…"))
    }
}

fn message(i: usize, mixed: bool, cx: &App) -> AnyElement {
    let mut body = v_flex()
        .w_full()
        .max_w(px(820.))
        .text_sm()
        .line_height(px(20.))
        .child(div().text_color(cx.theme().muted_foreground).child(format!(
            "Сообщение {i} · {:02}:{:02}",
            i / 60,
            i % 60
        )))
        .child("Вчера мы открыли большой проект. До следующего сообщения остался один шаг.");
    if mixed && i.is_multiple_of(3) {
        body = body.child(
            v_flex()
                .rounded_lg()
                .px_3()
                .py_2()
                .bg(cx.theme().muted)
                .child("$ cargo build --release --locked")
                .child(format!("   Compiling package_{i} v0.2.2"))
                .child("   Finished release profile [optimized]"),
        );
    } else if i.is_multiple_of(2) {
        body = body.child(
            "Проверим прокрутку на коротких строках и длинных репликах. Ответ уже в истории.",
        );
    }
    div()
        .flex()
        .justify_center()
        .w_full()
        .px_6()
        .py_2()
        .child(body)
        .into_any_element()
}

fn fence(device: &wgpu::Device) -> Result<()> {
    device.poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: Some(Duration::from_secs(10)),
    })?;
    Ok(())
}

fn distribution(samples: &mut [Duration]) -> Value {
    samples.sort_unstable();
    let ms = |p: usize| samples[(samples.len() * p).div_ceil(100) - 1].as_secs_f64() * 1e3;
    json!({"p50": ms(50), "p95": ms(95), "p99": ms(99), "max": ms(100)})
}

pub(super) fn run(args: &[String]) -> Result<()> {
    let mixed = match args.first().map(String::as_str) {
        Some("mixed") => true,
        Some("text") => false,
        _ => anyhow::bail!("--fps text|mixed [frames] [batch] [step_px] [scale]"),
    };
    let number = |i: usize, default| -> Result<usize> {
        Ok(args
            .get(i)
            .map(|s| s.parse())
            .transpose()?
            .unwrap_or(default))
    };
    let frames = number(1, 4096)?;
    let batch = number(2, 1)?;
    let step = number(3, 12)?;
    let scale = u32::try_from(number(4, 1)?)?;
    ensure!(
        args.len() <= 5
            && (1..=2).contains(&scale)
            && (1..=100_000).contains(&frames)
            && (1..=32).contains(&batch)
            && (1..=128).contains(&step),
        "invalid benchmark arguments"
    );
    let renderer = WgpuHeadlessRenderer::new()?;
    let info = renderer.context().adapter.get_info();
    ensure!(
        info.device_type != wgpu::DeviceType::Cpu,
        "software adapter: {}",
        info.name
    );
    let device = renderer.context().device.clone();
    let renderer = RefCell::new(Some(renderer));
    let mut app = HeadlessAppContext::with_platform(
        Arc::new(CosmicTextSystem::new("IBM Plex Sans")),
        Arc::new(gpui_kit::assets::AllAssets),
        move || {
            Ok(Some(Box::new(
                renderer.borrow_mut().take().expect("one window"),
            )))
        },
    );
    app.update(gpui_kit::init);
    let scroller = app.update(initial_scroller);
    let scrollbar = app.update(|cx| scroller.read(cx).scrollbar_handle());
    let window = app
        .open_window(size(px(WIDTH as f32), px(HEIGHT as f32)), |window, cx| {
            // Keep the scrollbar visible without a wall-clock-dependent fade
            // or width animation in the reference images.
            cx.set_reduce_motion(true);
            let view = cx.new(|cx: &mut Context<Chat>| Chat {
                _observe: cx.observe(&scroller, |_, _, cx| cx.notify()),
                scroller: scroller.clone(),
                mixed,
            });
            cx.new(|cx| gpui_kit::base::Root::new(view, window, cx))
        })?
        .into();
    app.simulate_window_scale_factor_change(window, scale as f32);
    app.run_until_parked();
    let origin = scrollbar.viewport_bounds().center();
    ensure!(origin.x > px(0.) && origin.y > px(0.), "empty viewport");
    let advance = |app: &mut HeadlessAppContext, delta: f32| -> Result<()> {
        app.update_window(window, |_, w, cx| {
            probe::pointer_wheel(w, cx, origin, -delta);
            w.simulate_next_frame(cx);
        })?;
        Ok(())
    };
    for i in 0..WARMUP {
        advance(&mut app, if i < WARMUP / 2 { 12. } else { -12. })?;
        app.submit_frame(window)?;
        if (i + 1) % batch == 0 || i + 1 == WARMUP {
            fence(&device)?;
        }
    }
    // Pixel readbacks are independent of measured submissions and outside the timer.
    let before = app.capture_screenshot(window)?;
    let dimensions = before.dimensions();
    ensure!(
        dimensions == (WIDTH * scale, HEIGHT * scale),
        "unexpected target {dimensions:?}"
    );

    advance(&mut app, step as f32)?;
    let after = app.capture_screenshot(window)?;
    let changed = before
        .pixels()
        .zip(after.pixels())
        .filter(|(a, b)| a != b)
        .count();
    ensure!(
        changed > 1000,
        "only {changed} pixels changed at {origin:?}"
    );
    // Fingerprint both frames outside the timed loop for rendering comparisons.
    let mut fingerprint = Sha256::new();
    fingerprint.update(before.as_raw());
    fingerprint.update(after.as_raw());
    let fingerprint = format!("{:x}", fingerprint.finalize());
    drop((before, after));
    // Track one visible row common to both draws. A scrollbar can legitimately
    // move backwards while the list learns taller rows in the leading overdraw.
    let anchor = |app: &mut HeadlessAppContext, row: Option<usize>| {
        app.update(|cx| {
            let state = scroller.read(cx);
            let row = row.unwrap_or_else(|| {
                let range = state.visible_rows();
                (range.start + range.end) / 2
            });
            state
                .row_bounds(row)
                .map(|bounds| (row, f32::from(bounds.top())))
        })
    };
    let mut previous = anchor(&mut app, None).context("no visible message in warmup")?;
    app.update_window(window, |_, w, _| w.reset_layout_stats())?;
    let mut update = Vec::with_capacity(frames);
    let mut submit = Vec::with_capacity(frames);
    let mut gaps = Vec::with_capacity(frames);
    let mut drains = Vec::with_capacity(frames.div_ceil(batch));
    let span = (12000 / step).min(512);
    fence(&device)?;
    let start = Instant::now();
    let mut last = start;
    for i in 0..frames {
        let delta = if i / span % 2 == 0 {
            step as f32
        } else {
            -(step as f32)
        };
        advance(&mut app, delta)?;
        let (row, top) = previous;
        let Some((_, next)) = anchor(&mut app, Some(row)) else {
            anyhow::bail!("lost row {row} at frame {i}, wanted {delta} px");
        };
        ensure!(
            (top - next - delta).abs() < 0.5,
            "wrong scroll at frame {i}, row {row}: {top} -> {next}, wanted {delta} px"
        );
        previous = anchor(&mut app, None).context("no visible chat message")?;
        let drawn = Instant::now();
        app.submit_frame(window)?;
        let submitted = Instant::now();
        if (i + 1) % batch == 0 || i + 1 == frames {
            fence(&device)?;
            drains.push(submitted.elapsed());
        }
        let now = Instant::now();
        gaps.push(now - last);
        update.push(drawn - last);
        submit.push(submitted - drawn);
        last = now;
    }
    let elapsed = last - start;
    let stats = app.update_window(window, |_, w, _| w.layout_stats())?;
    // Check asynchronous device errors even on the last frame.
    app.capture_screenshot(window)?;
    ensure!(
        stats.frames == frames as u64,
        "{} draws for {frames} steps",
        stats.frames
    );
    let us = |time: Duration| time.as_secs_f64() * 1e6 / frames as f64;
    println!(
        "{}",
        json!({
            "mode": "offscreen", "gpu": info.name, "driver": info.driver_info,
            "reduce_motion": true,
            "backend": format!("{:?}", info.backend), "corpus": args[0], "rows": ROWS,
            "width": dimensions.0, "height": dimensions.1, "scale": scale,
            "frames": frames, "warmup": WARMUP, "step_px": step, "batch": batch,
            "elapsed_ms": elapsed.as_secs_f64() * 1e3, "fps": frames as f64 / elapsed.as_secs_f64(),
            "frame_gap_ms": distribution(&mut gaps), "update_ms": distribution(&mut update),
            "submit_ms": distribution(&mut submit), "drain_ms": distribution(&mut drains),
            "changed_pixels": changed, "probe_sha256": fingerprint,
            "draws": stats.frames, "composites": stats.layer_frames_composited,
            "repaints": stats.layer_frames_repainted, "shaped": stats.lines_shaped,
            "dirtied": stats.tiles_dirtied, "input_rebuilds": stats.layer_rebuilds_for_input,
            "layers": std::env::var("GPUI_SCROLL_LAYERS").as_deref() != Ok("0"),
            "avg_us": {"build": us(stats.build_time), "prepaint": us(stats.prepaint_time),
                       "paint": us(stats.paint_time)},
        })
    );
    Ok(())
}
