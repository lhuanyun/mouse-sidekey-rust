//! 光标周围的视觉反馈渲染：光圈、水波纹、音量/侧键状态卡片。
//!
//! 全部为纯软件光栅化（逐像素 alpha、预乘 BGRA），输出布局与 Wayland
//! `wl_shm::Format::Argb8888`（小端）完全一致，可直接拷进 shm 缓冲。
//! 渲染逻辑与 Windows 版 `mouse-sidekey-rust-Windows` 对齐（文案、配色、
//! 尺寸、时序一致）；文字由 `ab_glyph` 加载系统字体栅格化（无 GDI/Cairo 依赖）。

use std::sync::OnceLock;

use ab_glyph::{Font, FontVec, GlyphId, PxScale, ScaleFont, point};

// ── 视觉常量（与 Windows 版对齐）────────────────────────────────────────

pub const HALO_SIZE: f32 = 112.0;
pub const HALO_RADIUS: f32 = 24.0;
pub const HALO_GLOW: f32 = 12.0;

pub const CARD_WIDTH: f32 = 156.0;
pub const CARD_HEIGHT: f32 = 62.0;
pub const SIDE_CARD_HEIGHT: f32 = 54.0;
pub const CARD_PAD: f32 = 12.0;
pub const CARD_RADIUS: f32 = 18.0;
pub const CARD_GAP_ABOVE: f32 = 52.0;
pub const CARD_GAP_BELOW: f32 = 52.0;

/// 每格滚轮的光圈脉冲衰减时间（秒）。
pub const HALO_PULSE_SECS: f32 = 0.32;
/// 侧键水波纹总时长与进度映射时间（秒）。
pub const RIPPLE_TOTAL_SECS: f32 = 0.54;
pub const RIPPLE_PROGRESS_SECS: f32 = 0.52;
/// 音量卡片保留时间与淡出时间（秒）。
pub const CARD_HOLD_SECS: f32 = 0.85;
pub const CARD_FADE_SECS: f32 = 0.24;
/// 侧键状态卡片保留时间（秒）。
pub const SIDE_CARD_HOLD_SECS: f32 = 0.72;
/// 动画帧间隔（毫秒，约 30fps）。
pub const FRAME_MS: u64 = 30;

/// 光标周围光圈 / 水波纹的配色。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HaloColor {
    Volume,
    Mute,
    PlayPause,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HaloPalette {
    pub glow: (f32, f32, f32),
    pub core: (f32, f32, f32),
    pub outer: (f32, f32, f32),
}

impl HaloColor {
    pub fn palette(self) -> HaloPalette {
        match self {
            HaloColor::Volume => HaloPalette {
                glow: (80.0, 160.0, 255.0),
                core: (234.0, 244.0, 255.0),
                outer: (126.0, 185.0, 255.0),
            },
            HaloColor::Mute => HaloPalette {
                glow: (34.0, 197.0, 94.0),
                core: (230.0, 255.0, 238.0),
                outer: (74.0, 222.0, 128.0),
            },
            HaloColor::PlayPause => HaloPalette {
                glow: (217.0, 70.0, 239.0),
                core: (255.0, 238.0, 255.0),
                outer: (240.0, 171.0, 252.0),
            },
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "volume" => Some(HaloColor::Volume),
            "mute" => Some(HaloColor::Mute),
            "play" | "playpause" => Some(HaloColor::PlayPause),
            _ => None,
        }
    }
}

/// 侧键一次性状态卡片的文案；颜色沿用对应侧键光圈。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideCardKind {
    Mute,
    Unmute,
    Play,
    Pause,
    PlayPause,
}

impl SideCardKind {
    pub fn label(self) -> &'static str {
        match self {
            SideCardKind::Mute => "Mute",
            SideCardKind::Unmute => "Unmute",
            SideCardKind::Play => "Play",
            SideCardKind::Pause => "Pause",
            SideCardKind::PlayPause => "Play/Pause",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "Mute" => Some(SideCardKind::Mute),
            "Unmute" => Some(SideCardKind::Unmute),
            "Play" => Some(SideCardKind::Play),
            "Pause" => Some(SideCardKind::Pause),
            "Play/Pause" => Some(SideCardKind::PlayPause),
            _ => None,
        }
    }

    pub fn color(self) -> HaloColor {
        match self {
            SideCardKind::Mute | SideCardKind::Unmute => HaloColor::Mute,
            SideCardKind::Play | SideCardKind::Pause | SideCardKind::PlayPause => {
                HaloColor::PlayPause
            }
        }
    }
}

// ── 纯逻辑：时序与布局 ────────────────────────────────────────────────────

/// 每格滚轮触发一次的光圈脉冲：1 → 0（`HALO_PULSE_SECS` 秒内线性衰减）。
pub fn halo_pulse(elapsed: f32) -> f32 {
    (1.0 - elapsed / HALO_PULSE_SECS).clamp(0.0, 1.0)
}

/// 水波纹进度：动画期间返回 Some(0..=1)，超过总时长返回 None（该隐藏了）。
pub fn ripple_progress(elapsed: f32) -> Option<f32> {
    if elapsed < 0.0 || elapsed >= RIPPLE_TOTAL_SECS {
        None
    } else {
        Some((elapsed / RIPPLE_PROGRESS_SECS).clamp(0.0, 1.0))
    }
}

/// 卡片透明度：保持期 1.0，淡出期线性降到 0，结束返回 None（该隐藏了）。
pub fn card_alpha(elapsed: f32, hold: f32) -> Option<f32> {
    if elapsed < 0.0 || elapsed >= hold + CARD_FADE_SECS {
        None
    } else if elapsed <= hold {
        Some(1.0)
    } else {
        Some(1.0 - ((elapsed - hold) / CARD_FADE_SECS).clamp(0.0, 1.0))
    }
}

pub fn clamp_axis_f(v: f32, min_v: f32, max_v: f32) -> f32 {
    if max_v < min_v { min_v } else { v.clamp(min_v, max_v) }
}

/// 卡片左上角坐标（输入为某块屏幕工作区内的逻辑/像素坐标，单位一致即可）：
/// 默认在光标上方，顶部空间不够时翻到下方，并钳制在工作区内。
/// `width`/`height` 是包含阴影留白的画布尺寸。
pub fn card_position(
    pt: (f32, f32),
    scale: f32,
    width: f32,
    height: f32,
    work: (f32, f32, f32, f32),
) -> (f32, f32) {
    let s = scale.clamp(0.75, 4.0);
    let pad = CARD_PAD * s;
    let gap_above = CARD_GAP_ABOVE * s;
    let gap_below = CARD_GAP_BELOW * s;
    let margin = (4.0 * s).max(1.0);
    let (left, top, right, bottom) = work;
    let x = clamp_axis_f(pt.0 - width / 2.0, left + margin, right - width - margin);
    let y_above = pt.1 - gap_above - (height - pad);
    let y = if y_above < top + margin {
        pt.1 + gap_below - pad
    } else {
        y_above
    };
    let y = clamp_axis_f(y, top + margin, bottom - height - margin);
    (x, y)
}

pub fn volume_card_text(pct: Option<i32>) -> String {
    match pct {
        Some(v) => format!("{}%", v.clamp(0, 100)),
        None => "--%".to_string(),
    }
}

// ── 画布 ──────────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct Canvas {
    pub w: i32,
    pub h: i32,
    /// 预乘 alpha 的 BGRA（小端即 ARGB8888）。
    pub px: Vec<u8>,
}

impl Canvas {
    pub fn new(w: i32, h: i32) -> Self {
        Self {
            w,
            h,
            px: vec![0; (w.max(0) * h.max(0) * 4) as usize],
        }
    }

    pub fn blend(&mut self, x: i32, y: i32, r: f32, g: f32, b: f32, alpha: f32) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return;
        }
        let sa = alpha.clamp(0.0, 1.0);
        if sa <= 0.0 {
            return;
        }
        let idx = ((y * self.w + x) * 4) as usize;
        let sr = r / 255.0 * sa;
        let sg = g / 255.0 * sa;
        let sb = b / 255.0 * sa;
        let da = self.px[idx + 3] as f32 / 255.0;
        let dr = self.px[idx + 2] as f32 / 255.0;
        let dg = self.px[idx + 1] as f32 / 255.0;
        let db = self.px[idx] as f32 / 255.0;
        let inv = 1.0 - sa;
        let out_r = (sr + dr * inv).clamp(0.0, 1.0);
        let out_g = (sg + dg * inv).clamp(0.0, 1.0);
        let out_b = (sb + db * inv).clamp(0.0, 1.0);
        let out_a = (sa + da * inv).clamp(0.0, 1.0);
        self.px[idx] = (out_b * 255.0).round() as u8;
        self.px[idx + 1] = (out_g * 255.0).round() as u8;
        self.px[idx + 2] = (out_r * 255.0).round() as u8;
        self.px[idx + 3] = (out_a * 255.0).round() as u8;
    }
}

/// 把小块画布（预乘 BGRA）合成进全屏 shm 缓冲。
pub fn blit_tile(
    dst: &mut [u8],
    dst_w: i32,
    dst_h: i32,
    tile: &Canvas,
    ox: i32,
    oy: i32,
    opacity: f32,
) {
    let op = opacity.clamp(0.0, 1.0);
    if op <= 0.0 {
        return;
    }
    for ty in 0..tile.h {
        let dy = oy + ty;
        if dy < 0 || dy >= dst_h {
            continue;
        }
        for tx in 0..tile.w {
            let dx = ox + tx;
            if dx < 0 || dx >= dst_w {
                continue;
            }
            let si = ((ty * tile.w + tx) * 4) as usize;
            let sa = tile.px[si + 3] as f32 / 255.0 * op;
            if sa <= 0.0 {
                continue;
            }
            let di = ((dy * dst_w + dx) * 4) as usize;
            let sr = tile.px[si + 2] as f32 / 255.0 * op;
            let sg = tile.px[si + 1] as f32 / 255.0 * op;
            let sb = tile.px[si] as f32 / 255.0 * op;
            let da = dst[di + 3] as f32 / 255.0;
            let dr = dst[di + 2] as f32 / 255.0;
            let dg = dst[di + 1] as f32 / 255.0;
            let db = dst[di] as f32 / 255.0;
            let inv = 1.0 - sa;
            dst[di] = ((sb + db * inv).clamp(0.0, 1.0) * 255.0).round() as u8;
            dst[di + 1] = ((sg + dg * inv).clamp(0.0, 1.0) * 255.0).round() as u8;
            dst[di + 2] = ((sr + dr * inv).clamp(0.0, 1.0) * 255.0).round() as u8;
            dst[di + 3] = ((sa + da * inv).clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
}

/// 把缓冲里的矩形区域清零（透明）。
pub fn clear_rect(dst: &mut [u8], dst_w: i32, dst_h: i32, rect: (i32, i32, i32, i32)) {
    let (x, y, w, h) = rect;
    if w <= 0 || h <= 0 {
        return;
    }
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = (x + w).min(dst_w);
    let y1 = (y + h).min(dst_h);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    for py in y0..y1 {
        let start = ((py * dst_w + x0) * 4) as usize;
        let end = ((py * dst_w + x1) * 4) as usize;
        dst[start..end].fill(0);
    }
}

pub fn union_rect(
    a: Option<(i32, i32, i32, i32)>,
    b: (i32, i32, i32, i32),
) -> Option<(i32, i32, i32, i32)> {
    if b.2 <= 0 || b.3 <= 0 {
        return a;
    }
    Some(match a {
        None => b,
        Some(a) => {
            let x0 = a.0.min(b.0);
            let y0 = a.1.min(b.1);
            let x1 = (a.0 + a.2).max(b.0 + b.2);
            let y1 = (a.1 + a.3).max(b.1 + b.3);
            (x0, y0, x1 - x0, y1 - y0)
        }
    })
}

// ── 文字栅格化（ab_glyph + 系统字体）────────────────────────────────────

fn font_data() -> Option<&'static FontVec> {
    static FONT: OnceLock<Option<FontVec>> = OnceLock::new();
    FONT.get_or_init(|| {
        for p in [
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
            "/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
        ] {
            if let Ok(data) = std::fs::read(p) {
                if let Ok(f) = FontVec::try_from_vec(data) {
                    return Some(f);
                }
            }
        }
        None
    })
    .as_ref()
}

/// 把文字栅格化为 `width × height` 的灰度覆盖率蒙版（水平/垂直居中）。
/// 字体缺失时返回全零蒙版（卡片仍可正常渲染，只是没有文字）。
pub fn render_text_mask(text: &str, font_px: i32, width: i32, height: i32) -> Vec<u8> {
    let w = width.max(1);
    let h = height.max(1);
    let mut mask = vec![0u8; (w * h) as usize];
    if text.is_empty() {
        return mask;
    }
    let Some(font) = font_data() else {
        return mask;
    };
    let scale = PxScale::from(font_px.max(1) as f32);
    let sf = font.as_scaled(scale);

    // 先算总宽度（含字距）用于水平居中。
    let mut total = 0.0f32;
    let mut prev: Option<GlyphId> = None;
    for ch in text.chars() {
        let id = sf.glyph_id(ch);
        if let Some(p) = prev {
            total += sf.kern(p, id);
        }
        total += sf.h_advance(id);
        prev = Some(id);
    }
    let line_h = sf.ascent() - sf.descent();
    let baseline = (h as f32 - line_h) / 2.0 + sf.ascent();
    let mut pen = (w as f32 - total) / 2.0;
    let mut prev: Option<GlyphId> = None;
    for ch in text.chars() {
        let id = sf.glyph_id(ch);
        if let Some(p) = prev {
            pen += sf.kern(p, id);
        }
        let glyph = id.with_scale_and_position(scale, point(pen, baseline));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            outlined.draw(|gx, gy, c| {
                let px = bounds.min.x as i32 + gx as i32;
                let py = bounds.min.y as i32 + gy as i32;
                if px >= 0 && py >= 0 && px < w && py < h {
                    let idx = (py * w + px) as usize;
                    let v = (c.clamp(0.0, 1.0) * 255.0).round() as u8;
                    if v > mask[idx] {
                        mask[idx] = v;
                    }
                }
            });
        }
        pen += sf.h_advance(id);
        prev = Some(id);
    }
    mask
}

fn blend_text_mask(
    canvas: &mut Canvas,
    mask: &[u8],
    mw: i32,
    mh: i32,
    x: i32,
    y: i32,
    color: (f32, f32, f32),
    opacity: f32,
) {
    for my in 0..mh {
        for mx in 0..mw {
            let a = mask[(my * mw + mx) as usize] as f32 / 255.0;
            if a > 0.003 {
                canvas.blend(x + mx, y + my, color.0, color.1, color.2, a * opacity);
            }
        }
    }
}

// ── 圆角矩形 / 多边形辅助 ────────────────────────────────────────────────

/// 圆角矩形的有符号距离（负数在内部，0 在边缘）。
fn round_rect_sd(
    px: f32,
    py: f32,
    cx: f32,
    cy: f32,
    half_w: f32,
    half_h: f32,
    radius: f32,
) -> f32 {
    let r = radius.clamp(0.0, half_w.min(half_h));
    let qx = (px - cx).abs() - (half_w - r);
    let qy = (py - cy).abs() - (half_h - r);
    let outside = qx.max(0.0).hypot(qy.max(0.0));
    outside + qx.max(qy).min(0.0) - r
}

fn round_rect_coverage(
    px: f32,
    py: f32,
    cx: f32,
    cy: f32,
    half_w: f32,
    half_h: f32,
    radius: f32,
) -> f32 {
    (0.5 - round_rect_sd(px, py, cx, cy, half_w, half_h, radius)).clamp(0.0, 1.0)
}

fn point_in_poly(x: f32, y: f32, pts: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let mut j = pts.len() - 1;
    for i in 0..pts.len() {
        let (xi, yi) = pts[i];
        let (xj, yj) = pts[j];
        if ((yi > y) != (yj > y)) && (x < (xj - xi) * (y - yi) / (yj - yi) + xi) {
            inside = !inside;
        }
        j = i;
    }
    inside
}

// ── 图标与卡片外壳 ────────────────────────────────────────────────────────

/// 简洁的扬声器图标（3x3 超采样抗锯齿）。
/// `waves`：是否画声波；`muted`：是否叠加斜线（静音）。
fn draw_speaker_icon(
    canvas: &mut Canvas,
    cx: f32,
    cy: f32,
    s: f32,
    color: (f32, f32, f32),
    waves: bool,
    muted: bool,
) {
    let x0 = (cx - 16.0 * s).floor() as i32;
    let x1 = (cx + 16.0 * s).ceil() as i32;
    let y0 = (cy - 14.0 * s).floor() as i32;
    let y1 = (cy + 14.0 * s).ceil() as i32;
    let poly = [
        (-10.6, -3.0),
        (-5.5, -3.0),
        (0.6, -8.0),
        (0.6, 8.0),
        (-5.5, 3.0),
        (-10.6, 3.0),
    ];
    for y in y0..=y1 {
        for x in x0..=x1 {
            let mut cov = 0.0f32;
            for sy in 0..3 {
                for sx in 0..3 {
                    let px = x as f32 + (sx as f32 + 0.5) / 3.0;
                    let py = y as f32 + (sy as f32 + 0.5) / 3.0;
                    let lx = (px - cx) / s;
                    let ly = (py - cy) / s;
                    let in_speaker = point_in_poly(lx, ly, &poly);
                    let mut in_wave = false;
                    if waves {
                        let dx = lx - 0.8;
                        let dy = ly;
                        if dx > 1.2 && dy.abs() <= dx * 1.25 {
                            let r = dx.hypot(dy);
                            if (r - 5.4).abs() <= 0.95 || (r - 9.8).abs() <= 0.95 {
                                in_wave = true;
                            }
                        }
                    }
                    let in_slash = if muted {
                        let ax = lx + 11.0;
                        let ay = ly + 8.0;
                        let dx = 22.0f32;
                        let dy = 16.0f32;
                        let t = (ax * dx + ay * dy) / (dx * dx + dy * dy);
                        let perp = ((ax - t * dx) * dy - (ay - t * dy) * dx).abs()
                            / (dx * dx + dy * dy).sqrt();
                        (0.0..=1.0).contains(&t) && perp <= 1.55
                    } else {
                        false
                    };
                    if in_speaker || in_wave || in_slash {
                        cov += 1.0 / 9.0;
                    }
                }
            }
            if cov > 0.0 {
                canvas.blend(x, y, color.0, color.1, color.2, cov * 0.96);
            }
        }
    }
}

/// 3x3 超采样绘制播放/暂停图标。
fn draw_media_icon(
    canvas: &mut Canvas,
    cx: f32,
    cy: f32,
    s: f32,
    kind: SideCardKind,
    color: (f32, f32, f32),
) {
    let x0 = (cx - 15.0 * s).floor() as i32;
    let x1 = (cx + 15.0 * s).ceil() as i32;
    let y0 = (cy - 12.0 * s).floor() as i32;
    let y1 = (cy + 12.0 * s).ceil() as i32;
    let play_poly = [(-6.5, -8.5), (9.0, 0.0), (-6.5, 8.5)];
    let both_play = [(-12.0, -6.5), (-3.5, 0.0), (-12.0, 6.5)];
    for y in y0..=y1 {
        for x in x0..=x1 {
            let mut cov = 0.0f32;
            for sy in 0..3 {
                for sx in 0..3 {
                    let px = x as f32 + (sx as f32 + 0.5) / 3.0;
                    let py = y as f32 + (sy as f32 + 0.5) / 3.0;
                    let lx = (px - cx) / s;
                    let ly = (py - cy) / s;
                    let inside = match kind {
                        SideCardKind::Play => point_in_poly(lx, ly, &play_poly),
                        SideCardKind::Pause => {
                            ly.abs() <= 8.5
                                && ((lx >= -7.8 && lx <= -2.2) || (lx >= 2.2 && lx <= 7.8))
                        }
                        SideCardKind::PlayPause => {
                            point_in_poly(lx, ly, &both_play)
                                || (ly.abs() <= 6.5
                                    && ((lx >= 1.0 && lx <= 4.2) || (lx >= 6.0 && lx <= 9.2)))
                        }
                        _ => false,
                    };
                    if inside {
                        cov += 1.0 / 9.0;
                    }
                }
            }
            if cov > 0.0 {
                canvas.blend(x, y, color.0, color.1, color.2, cov * 0.97);
            }
        }
    }
}

fn draw_side_icon(
    canvas: &mut Canvas,
    cx: f32,
    cy: f32,
    s: f32,
    kind: SideCardKind,
    color: (f32, f32, f32),
) {
    match kind {
        SideCardKind::Mute => draw_speaker_icon(canvas, cx, cy, s, color, false, true),
        SideCardKind::Unmute => draw_speaker_icon(canvas, cx, cy, s, color, true, false),
        SideCardKind::Play | SideCardKind::Pause | SideCardKind::PlayPause => {
            draw_media_icon(canvas, cx, cy, s, kind, color)
        }
    }
}

/// 画卡片阴影、深色玻璃背景与细边框（音量卡片与侧键状态卡片共用）。
fn paint_card_shell(
    canvas: &mut Canvas,
    s: f32,
    card_x: f32,
    card_y: f32,
    card_w: f32,
    card_h: f32,
    radius: f32,
    border_color: (f32, f32, f32),
    border_alpha: f32,
) {
    let w = canvas.w;
    let h = canvas.h;
    let cx = card_x + card_w / 2.0;
    let cy = card_y + card_h / 2.0;
    let border_w = (1.15 * s).max(1.0);
    let shadow_blur = (8.0 * s).max(2.0);
    let shadow_off = (3.0 * s).round();
    for y in 0..h {
        for x in 0..w {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let sd_sh = round_rect_sd(
                px,
                py,
                cx,
                cy + shadow_off,
                card_w / 2.0,
                card_h / 2.0,
                radius,
            );
            if sd_sh < shadow_blur {
                let t = (sd_sh.max(0.0) / shadow_blur).clamp(0.0, 1.0);
                let sh = 0.38 * (1.0 - t).powf(1.8);
                if sh > 0.002 {
                    canvas.blend(x, y, 0.0, 0.0, 0.0, sh);
                }
            }
            let sd = round_rect_sd(px, py, cx, cy, card_w / 2.0, card_h / 2.0, radius);
            let cov = (0.5 - sd).clamp(0.0, 1.0);
            if cov > 0.0 {
                let t = ((py - card_y) / card_h).clamp(0.0, 1.0);
                let r = 30.0 * (1.0 - t) + 14.0 * t;
                let g = 38.0 * (1.0 - t) + 19.0 * t;
                let b = 54.0 * (1.0 - t) + 29.0 * t;
                canvas.blend(x, y, r, g, b, 0.94 * cov);
                let inner_cov = (0.5 - (sd + border_w)).clamp(0.0, 1.0);
                let border_cov = (cov - inner_cov).clamp(0.0, 1.0);
                if border_cov > 0.0 {
                    canvas.blend(
                        x,
                        y,
                        border_color.0,
                        border_color.1,
                        border_color.2,
                        border_cov * border_alpha,
                    );
                }
            }
        }
    }
}

// ── 卡片渲染 ──────────────────────────────────────────────────────────────

/// 渲染鼠标上方音量卡片：深色玻璃圆角、阴影、扬声器图标、大号百分比、蓝色进度条。
pub fn render_volume_card(pct: Option<i32>, scale: f32) -> Canvas {
    let s = scale.clamp(0.75, 4.0);
    let pad = (CARD_PAD * s).round().max(1.0) as i32;
    let cw = (CARD_WIDTH * s).round().max(1.0) as i32;
    let ch = (CARD_HEIGHT * s).round().max(1.0) as i32;
    let w = cw + pad * 2;
    let h = ch + pad * 2;
    let mut canvas = Canvas::new(w, h);

    let card_x = pad as f32;
    let card_y = pad as f32;
    let card_w = cw as f32;
    let card_h = ch as f32;
    let radius = (CARD_RADIUS * s).min(card_w / 2.0).min(card_h / 2.0);
    paint_card_shell(
        &mut canvas,
        s,
        card_x,
        card_y,
        card_w,
        card_h,
        radius,
        (135.0, 176.0, 255.0),
        0.38,
    );

    // 底部进度条。
    let bar_x = card_x + 16.0 * s;
    let bar_y = card_y + 50.0 * s;
    let bar_w = card_w - 32.0 * s;
    let bar_h = (4.0 * s).max(2.0);
    let bar_r = bar_h / 2.0;
    let bar_cy = bar_y + bar_h / 2.0;
    let bx0 = (bar_x - 2.0).floor() as i32;
    let bx1 = (bar_x + bar_w + 2.0).ceil() as i32;
    let by0 = (bar_y - 2.0).floor() as i32;
    let by1 = (bar_y + bar_h + 2.0).ceil() as i32;
    for y in by0.max(0)..by1.min(h) {
        for x in bx0.max(0)..bx1.min(w) {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let track = round_rect_coverage(
                px,
                py,
                bar_x + bar_w / 2.0,
                bar_cy,
                bar_w / 2.0,
                bar_h / 2.0,
                bar_r,
            );
            if track > 0.0 {
                canvas.blend(x, y, 255.0, 255.0, 255.0, track * 0.14);
            }
            if let Some(p) = pct {
                let p = p.clamp(0, 100);
                if p > 0 {
                    let fill_w = bar_w * p as f32 / 100.0;
                    let fill = round_rect_coverage(
                        px,
                        py,
                        bar_x + fill_w / 2.0,
                        bar_cy,
                        fill_w / 2.0,
                        bar_h / 2.0,
                        bar_r.min(fill_w / 2.0),
                    );
                    if fill > 0.0 {
                        canvas.blend(x, y, 86.0, 166.0, 255.0, fill * 0.96);
                    }
                }
            }
        }
    }

    // 左侧扬声器图标。
    let active = pct.map_or(false, |p| p > 0);
    let icon_color = if active {
        (126.0, 185.0, 255.0)
    } else {
        (146.0, 158.0, 178.0)
    };
    draw_speaker_icon(
        &mut canvas,
        card_x + 27.0 * s,
        card_y + 25.0 * s,
        s,
        icon_color,
        active,
        false,
    );

    // 中间偏右的大号百分比文字。
    let text = volume_card_text(pct);
    let font_px = (26.0 * s).round() as i32;
    let mw = (100.0 * s).round().max(1.0) as i32;
    let mh = (40.0 * s).round().max(1.0) as i32;
    let mask = render_text_mask(&text, font_px, mw, mh);
    let tx = card_x as i32 + (46.0 * s).round() as i32;
    let ty = card_y as i32 + (5.0 * s).round() as i32;
    let text_color = if pct.is_some() {
        (245.0, 249.0, 255.0)
    } else {
        (178.0, 190.0, 208.0)
    };
    blend_text_mask(&mut canvas, &mask, mw, mh, tx, ty, text_color, 1.0);

    canvas
}

/// 渲染侧键状态卡片：与音量卡片同款深色玻璃，左侧图标 + 状态文案 + 底部亮色条；
/// 绿色系用于静音/取消静音，紫色系用于播放/暂停。
pub fn render_side_card(kind: SideCardKind, scale: f32) -> Canvas {
    let s = scale.clamp(0.75, 4.0);
    let pad = (CARD_PAD * s).round().max(1.0) as i32;
    let cw = (CARD_WIDTH * s).round().max(1.0) as i32;
    let ch = (SIDE_CARD_HEIGHT * s).round().max(1.0) as i32;
    let w = cw + pad * 2;
    let h = ch + pad * 2;
    let mut canvas = Canvas::new(w, h);
    let card_x = pad as f32;
    let card_y = pad as f32;
    let card_w = cw as f32;
    let card_h = ch as f32;
    let radius = (CARD_RADIUS * s).min(card_w / 2.0).min(card_h / 2.0);
    let (accent, border) = match kind.color() {
        HaloColor::Mute => ((108.0, 238.0, 158.0), (122.0, 242.0, 170.0)),
        _ => ((246.0, 184.0, 255.0), (244.0, 186.0, 255.0)),
    };
    paint_card_shell(
        &mut canvas,
        s,
        card_x,
        card_y,
        card_w,
        card_h,
        radius,
        border,
        0.46,
    );

    // 底部状态色条（无百分比，整条点亮）。
    let bar_x = card_x + 16.0 * s;
    let bar_y = card_y + 45.0 * s;
    let bar_w = card_w - 32.0 * s;
    let bar_h = (3.0 * s).max(2.0);
    let bar_r = bar_h / 2.0;
    let bar_cy = bar_y + bar_h / 2.0;
    let bx0 = (bar_x - 2.0).floor() as i32;
    let bx1 = (bar_x + bar_w + 2.0).ceil() as i32;
    let by0 = (bar_y - 2.0).floor() as i32;
    let by1 = (bar_y + bar_h + 2.0).ceil() as i32;
    for y in by0.max(0)..by1.min(h) {
        for x in bx0.max(0)..bx1.min(w) {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let cov = round_rect_coverage(
                px,
                py,
                bar_x + bar_w / 2.0,
                bar_cy,
                bar_w / 2.0,
                bar_h / 2.0,
                bar_r,
            );
            if cov > 0.0 {
                canvas.blend(x, y, accent.0, accent.1, accent.2, cov * 0.96);
            }
        }
    }

    draw_side_icon(
        &mut canvas,
        card_x + 27.0 * s,
        card_y + 24.0 * s,
        s,
        kind,
        accent,
    );

    let text = kind.label();
    let font_px = if text.len() > 6 {
        (18.5 * s).round().max(1.0) as i32
    } else {
        (25.0 * s).round().max(1.0) as i32
    };
    let mw = (100.0 * s).round().max(1.0) as i32;
    let mh = (40.0 * s).round().max(1.0) as i32;
    let mask = render_text_mask(text, font_px, mw, mh);
    let tx = card_x as i32 + (45.0 * s).round() as i32;
    let ty = card_y as i32 + (3.0 * s).round() as i32;
    blend_text_mask(
        &mut canvas,
        &mask,
        mw,
        mh,
        tx,
        ty,
        (245.0, 249.0, 255.0),
        1.0,
    );
    canvas
}

// ── 光圈 / 水波纹 ────────────────────────────────────────────────────────

/// 渲染光标周围的光圈：透明中心 + 柔光外晕 + 亮芯 + 细外环；
/// pulse 1→0 表示刚触发时的短暂脉冲，opacity 用于一次性提示的自然淡出。
pub fn render_halo(pulse: f32, opacity: f32, scale: f32, color: HaloColor) -> Canvas {
    let s = scale.clamp(0.75, 4.0);
    let p = pulse.clamp(0.0, 1.0);
    let fade = opacity.clamp(0.0, 1.0);
    let pal = color.palette();
    let size = (HALO_SIZE * s).round().max(1.0) as i32;
    let mut canvas = Canvas::new(size, size);
    let c = size as f32 / 2.0;
    let radius = (HALO_RADIUS + 2.2 * p) * s;
    let core_half = (1.4 + 0.5 * p) * s;
    let glow_width = (HALO_GLOW + 2.0 * p) * s;
    let outer_radius = radius + 5.5 * s;
    let outer_half = 0.65 * s;

    for y in 0..size {
        for x in 0..size {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let dist = ((px - c).powi(2) + (py - c).powi(2)).sqrt();
            let ring_delta = (dist - radius).abs();

            // 柔和蓝色外晕（内圈也有一层淡光，但光标中心完全透明）
            let t1 = (ring_delta / glow_width).clamp(0.0, 1.0);
            let glow1 = (0.34 + 0.26 * p) * (1.0 - t1).powf(2.4);
            let t2 = (ring_delta / (glow_width * 1.8)).clamp(0.0, 1.0);
            let glow2 = (0.09 + 0.09 * p) * (1.0 - t2).powf(2.2);
            let glow = (glow1 + glow2).clamp(0.0, 0.9) * fade;
            if glow > 0.002 {
                canvas.blend(x, y, pal.glow.0, pal.glow.1, pal.glow.2, glow);
            }

            // 主亮环
            let d_core = (dist - radius).abs() - core_half;
            if d_core <= 0.5 {
                let cov = (0.5 - d_core).clamp(0.0, 1.0);
                canvas.blend(
                    x,
                    y,
                    pal.core.0,
                    pal.core.1,
                    pal.core.2,
                    cov * (0.88 + 0.12 * p) * fade,
                );
            }

            // 外侧细环（增加层次）
            let d_outer = (dist - outer_radius).abs() - outer_half;
            if d_outer <= 0.5 {
                let cov = (0.5 - d_outer).clamp(0.0, 1.0);
                canvas.blend(
                    x,
                    y,
                    pal.outer.0,
                    pal.outer.1,
                    pal.outer.2,
                    cov * (0.28 + 0.14 * p) * fade,
                );
            }
        }
    }

    canvas
}

fn blend_ripple_ring(
    canvas: &mut Canvas,
    x: i32,
    y: i32,
    dist: f32,
    radius: f32,
    core_half: f32,
    glow_width: f32,
    alpha: f32,
    pal: &HaloPalette,
) {
    let fade = alpha.clamp(0.0, 1.0);
    if fade <= 0.0 {
        return;
    }
    let ring_delta = (dist - radius).abs();

    // 柔光外晕
    let t1 = (ring_delta / glow_width).clamp(0.0, 1.0);
    let glow1 = 0.32 * (1.0 - t1).powf(2.2);
    let t2 = (ring_delta / (glow_width * 1.7)).clamp(0.0, 1.0);
    let glow2 = 0.07 * (1.0 - t2).powf(2.2);
    let glow = (glow1 + glow2).clamp(0.0, 0.85) * fade;
    if glow > 0.002 {
        canvas.blend(x, y, pal.glow.0, pal.glow.1, pal.glow.2, glow);
    }

    // 亮芯细环
    let d_core = ring_delta - core_half;
    if d_core <= 0.5 {
        let cov = (0.5 - d_core).clamp(0.0, 1.0);
        canvas.blend(x, y, pal.core.0, pal.core.1, pal.core.2, cov * 0.92 * fade);
    }
}

/// 渲染侧键水波纹：主波纹从光标附近向外扩散并淡出，稍后跟一圈更淡的尾波。
pub fn render_ripple(progress: f32, scale: f32, color: HaloColor) -> Canvas {
    let s = scale.clamp(0.75, 4.0);
    let p = progress.clamp(0.0, 1.0);
    let size = (HALO_SIZE * s).round().max(1.0) as i32;
    let mut canvas = Canvas::new(size, size);
    let c = size as f32 / 2.0;
    let pal = color.palette();

    let ease1 = 1.0 - (1.0 - p).powf(2.0);
    let radius1 = (14.0 + 24.0 * ease1) * s;
    let core1 = (1.8 * (1.0 - 0.45 * p)).max(0.75) * s;
    let glow1 = (9.0 + 3.0 * p) * s;
    let alpha1 = (1.0 - p).powf(1.35);

    let p2 = ((p - 0.16) / 0.84).clamp(0.0, 1.0);
    let has2 = p > 0.16;
    let ease2 = 1.0 - (1.0 - p2).powf(2.0);
    let radius2 = (14.0 + 24.0 * ease2) * s;
    let core2 = (1.5 * (1.0 - 0.45 * p2)).max(0.65) * s;
    let glow2 = (8.0 + 3.0 * p2) * s;
    let alpha2 = ((1.0 - p2).powf(1.5)) * 0.55;

    for y in 0..size {
        for x in 0..size {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let dist = ((px - c).powi(2) + (py - c).powi(2)).sqrt();
            blend_ripple_ring(&mut canvas, x, y, dist, radius1, core1, glow1, alpha1, &pal);
            if has2 {
                blend_ripple_ring(&mut canvas, x, y, dist, radius2, core2, glow2, alpha2, &pal);
            }
        }
    }

    canvas
}

#[cfg(test)]
mod tests {
    use super::*;

    fn max_alpha(c: &Canvas) -> u8 {
        c.px.chunks(4).map(|p| p[3]).max().unwrap_or(0)
    }

    #[test]
    fn pulse_and_ripple_timing() {
        assert_eq!(halo_pulse(0.0), 1.0);
        assert!((halo_pulse(HALO_PULSE_SECS / 2.0) - 0.5).abs() < 1e-5);
        assert_eq!(halo_pulse(HALO_PULSE_SECS), 0.0);
        assert_eq!(halo_pulse(9.0), 0.0);
        assert_eq!(ripple_progress(-0.1), None);
        assert_eq!(ripple_progress(0.0), Some(0.0));
        assert_eq!(ripple_progress(RIPPLE_TOTAL_SECS), None);
        assert!(ripple_progress(0.26).unwrap() > 0.4);
    }

    #[test]
    fn card_alpha_timeline() {
        assert_eq!(card_alpha(0.0, CARD_HOLD_SECS), Some(1.0));
        assert_eq!(card_alpha(CARD_HOLD_SECS, CARD_HOLD_SECS), Some(1.0));
        let mid = card_alpha(CARD_HOLD_SECS + CARD_FADE_SECS / 2.0, CARD_HOLD_SECS).unwrap();
        assert!((mid - 0.5).abs() < 1e-5);
        assert_eq!(
            card_alpha(CARD_HOLD_SECS + CARD_FADE_SECS, CARD_HOLD_SECS),
            None
        );
        assert_eq!(card_alpha(0.1, SIDE_CARD_HOLD_SECS), Some(1.0));
        assert_eq!(card_alpha(2.0, SIDE_CARD_HOLD_SECS), None);
    }

    #[test]
    fn volume_text_and_colors() {
        assert_eq!(volume_card_text(Some(42)), "42%");
        assert_eq!(volume_card_text(Some(150)), "100%");
        assert_eq!(volume_card_text(None), "--%");
        // 三种颜色显著区分：蓝 / 亮绿 / 紫红
        let v = HaloColor::Volume.palette().glow;
        let m = HaloColor::Mute.palette().glow;
        let p = HaloColor::PlayPause.palette().glow;
        assert!(v.2 > v.0 && v.2 > v.1);
        assert!(m.1 > m.0 && m.1 > m.2);
        assert!(p.0 > p.1 && p.2 > p.1);
        assert_eq!(SideCardKind::Mute.color(), HaloColor::Mute);
        assert_eq!(SideCardKind::Play.color(), HaloColor::PlayPause);
        assert_eq!(HaloColor::parse("mute"), Some(HaloColor::Mute));
        assert_eq!(SideCardKind::parse("Play/Pause"), Some(SideCardKind::PlayPause));
    }

    #[test]
    fn card_position_above_flip_and_clamp() {
        let work = (0.0, 0.0, 1920.0, 1080.0);
        // 屏幕中间：卡片在光标上方
        let (x, y) = card_position((960.0, 600.0), 1.0, 180.0, 86.0, work);
        assert_eq!(x, 870.0);
        assert_eq!(y, 600.0 - 52.0 - (86.0 - 12.0));
        // 靠近顶部：翻到光标下方
        let (_, y_top) = card_position((960.0, 20.0), 1.0, 180.0, 86.0, work);
        assert!(y_top > 20.0);
        // 靠左/靠右：钳制在工作区内
        let (x_left, _) = card_position((0.0, 600.0), 1.0, 180.0, 86.0, work);
        assert_eq!(x_left, 4.0);
        let (x_right, _) = card_position((1920.0, 600.0), 1.0, 180.0, 86.0, work);
        assert_eq!(x_right, 1920.0 - 180.0 - 4.0);
        // 缩放 2x 时尺寸与间距一起放大
        let (_, y2) = card_position((1920.0, 1200.0), 2.0, 360.0, 172.0, (0.0, 0.0, 3840.0, 2160.0));
        assert_eq!(y2, 1200.0 - 104.0 - (172.0 - 24.0));
    }

    #[test]
    fn render_tiles_have_alpha() {
        let halo = render_halo(1.0, 1.0, 1.0, HaloColor::Volume);
        assert_eq!((halo.w, halo.h), (112, 112));
        assert!(max_alpha(&halo) > 150);
        // 光标中心保持透明（不遮挡指针）
        let center = ((56 * 112 + 56) * 4) as usize;
        assert!(halo.px[center + 3] < 60);

        let ripple = render_ripple(0.35, 1.0, HaloColor::Mute);
        assert!(max_alpha(&ripple) > 100);

        let card = render_volume_card(Some(40), 1.0);
        assert!(card.w > 150 && card.h > 60);
        assert!(max_alpha(&card) > 200);

        let side = render_side_card(SideCardKind::Play, 1.0);
        assert!(max_alpha(&side) > 200);
    }

    #[test]
    fn blit_and_clear_roundtrip() {
        let mut dst = vec![0u8; 200 * 200 * 4];
        let tile = render_halo(0.0, 1.0, 1.0, HaloColor::Volume);
        blit_tile(&mut dst, 200, 200, &tile, 10, 20, 1.0);
        assert!(dst.chunks(4).any(|p| p[3] > 0));
        clear_rect(&mut dst, 200, 200, (0, 0, 200, 200));
        assert!(dst.chunks(4).all(|p| p[3] == 0));
    }
}
