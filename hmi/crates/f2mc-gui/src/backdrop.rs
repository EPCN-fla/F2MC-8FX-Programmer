//! One tagged viewport capture per read dialog. Only the blurred texture survives opening.
use egui::{Color32, ColorImage, Context, TextureHandle, UserData};
use std::time::{Duration, Instant};

pub struct Capture {
    pub tag: UserData,
    started: Instant,
}

impl Capture {
    pub fn request(ctx: &Context) -> Self {
        // UserData equality uses Arc identity, so a late frame cannot open a later dialog.
        let tag = UserData::new("read-mode");
        ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(tag.clone()));
        ctx.request_repaint_after(Duration::from_millis(24));
        Self {
            tag,
            started: Instant::now(),
        }
    }

    pub fn image(&self, ctx: &Context) -> Option<TextureHandle> {
        let id = ctx.viewport_id();
        let image = ctx.input(|i| {
            i.events.iter().find_map(|event| match event {
                egui::Event::Screenshot {
                    viewport_id,
                    user_data,
                    image,
                } if *viewport_id == id && user_data == &self.tag && !image.size.contains(&0) => {
                    Some(image.clone())
                }
                _ => None,
            })
        })?;
        let step = (ctx.pixels_per_point() * 2.5).round().clamp(2.0, 8.0) as usize;
        Some(ctx.load_texture(
            "read-mode-blur",
            gaussian(&image, step),
            egui::TextureOptions::LINEAR,
        ))
    }

    pub fn waiting(&self, ctx: &Context) -> bool {
        if self.started.elapsed() >= Duration::from_millis(350) {
            return false;
        }
        ctx.request_repaint_after(Duration::from_millis(24));
        true
    }
}

pub fn paint(ctx: &Context, texture: &TextureHandle) {
    let layer = egui::LayerId::new(egui::Order::Middle, egui::Id::new("read-mode-background"));
    let uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
    ctx.layer_painter(layer)
        .image(texture.id(), ctx.viewport_rect(), uv, Color32::WHITE);
}

// Average each tile before decimation, then convolve both axes with a normalized
// discrete Gaussian (sigma 1.5, radius 4). Keep Color32 channels premultiplied.
fn gaussian(src: &ColorImage, step: usize) -> ColorImage {
    let [w, h] = src.size;
    let (width, height) = (w.div_ceil(step), h.div_ceil(step));
    let mut pixels = Vec::with_capacity(width * height);
    for y in (0..h).step_by(step) {
        for x in (0..w).step_by(step) {
            let nx = step.min(w - x);
            let ny = step.min(h - y);
            let mut sum = [0u32; 4];
            for row in y..y + ny {
                let first = row * w + x;
                for p in &src.pixels[first..first + nx] {
                    for (a, b) in sum.iter_mut().zip(p.to_array()) {
                        *a += u32::from(b);
                    }
                }
            }
            let count = (nx * ny) as u32;
            pixels.push(sum.map(|v| ((v + count / 2) / count) as u8));
        }
    }
    let mut temp = vec![[0u8; 4]; pixels.len()];
    for (len, lines, stride, pitch) in [(width, height, 1, width), (height, width, width, 1)] {
        for line in 0..lines {
            for i in 0..len {
                let mut sum = [0u32; 4];
                for (k, weight) in [8u32, 36, 110, 213, 266, 213, 110, 36, 8]
                    .into_iter()
                    .enumerate()
                {
                    let pos = (i + k).saturating_sub(4).min(len - 1);
                    let sample = pixels[line * pitch + pos * stride];
                    for (a, b) in sum.iter_mut().zip(sample) {
                        *a += u32::from(b) * weight;
                    }
                }
                temp[line * pitch + i * stride] = sum.map(|v| ((v + 500) / 1000) as u8);
            }
        }
        std::mem::swap(&mut pixels, &mut temp);
    }
    let colors = pixels
        .into_iter()
        .map(|[r, g, b, a]| Color32::from_rgba_premultiplied(r, g, b, a))
        .collect();
    ColorImage::new([width, height], colors)
}
