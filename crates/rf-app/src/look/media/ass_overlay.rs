//! Native presentation of the bounded ASS syntax model.
use gpui_kit::*;
use gpui_kit::prelude::FluentBuilder as _;

use super::ass::{DrawingOp, Look, RectClip};
use super::subtitles::Cue;

#[path = "ttml_overlay.rs"]
mod ttml_overlay;

fn part(elapsed: f32, start: f32, end: f32) -> f32 {
    if end > start { ((elapsed - start) / (end - start)).clamp(0., 1.) }
    else if elapsed >= start { 1. } else { 0. }
}

fn styled_text(text: &str, look: &Look, primary: u32, secondary: u32, elapsed: f32, layer: Option<u32>) -> StyledText {
    let mut styles = Vec::with_capacity(look.runs.len());
    let mut families = Vec::new();
    for run in &look.runs {
        let run_color = run.primary.filter(|&c| c != look.primary).unwrap_or(primary);
        let dormant = run.secondary.filter(|&c| c != look.secondary).unwrap_or(secondary);
        let (text_color, split) = if let Some((begin, end, sweep)) = run.karaoke {
            let progress = if sweep { part(elapsed, begin, end) } else { part(elapsed, begin, begin) };
            if progress <= 0. { (dormant, None) }
            else if progress >= 1. { (run_color, None) }
            else {
                let bytes = &text[run.bytes.clone()];
                let chars = bytes.chars().count();
                let n = (chars as f32 * progress).ceil() as usize;
                (run_color, bytes.char_indices().nth(n).map(|(i, _)| (run.bytes.start + i, dormant)))
            }
        } else { (run_color, None) };
        let font_weight = run.bold.map(|on| if on { FontWeight::BOLD } else { FontWeight::NORMAL });
        let font_style = run.italic.map(|on| if on { FontStyle::Italic } else { FontStyle::Normal });
        let underlined = run.underline.unwrap_or(look.underline).then_some(UnderlineStyle { thickness: px(1.), color: None, wavy: false });
        let struck = run.strike.unwrap_or(look.strike).then_some(StrikethroughStyle { thickness: px(1.), color: None });
        let style = |color| HighlightStyle { color: Some(rgba(layer.unwrap_or(color)).into()), font_weight, font_style,
            underline: underlined, strikethrough: struck, ..Default::default() };
        if let Some((split, after)) = split.filter(|_| layer.is_none()) {
            styles.push((run.bytes.start..split, style(text_color)));
            styles.push((split..run.bytes.end, style(after)));
        } else {
            styles.push((run.bytes.clone(), style(text_color)));
        }
        if let Some(family) = &run.font {
            families.push((run.bytes.clone(), SharedString::from(family.clone())));
        }
    }
    StyledText::new(SharedString::from(text.to_owned())).with_highlights(styles).with_font_family_overrides(families)
}

#[derive(Clone, Copy)]
struct VectorFx {scale: [f32;2], shear:[f32;2], rotation:f32, origin:Option<(f32,f32)>, baseline:f32}
fn drawing(ops: Vec<DrawingOp>, resolution: (f32, f32), at: Option<(f32, f32)>, primary: u32, outline: u32, border: f32, fx:VectorFx) -> AnyElement {
    canvas(|_, _, _| (), move |bounds, _, window, _| {
        let (dx, dy) = at.unwrap_or((0., 0.));
        let (ox,oy)=fx.origin.unwrap_or((dx,dy));
        let (sin,cos)=fx.rotation.to_radians().sin_cos();
        let (sx, sy) = (f32::from(bounds.size.width) / resolution.0, f32::from(bounds.size.height) / resolution.1);
        let draw = |mut path: PathBuilder, window: &mut Window, color: u32| {
            let p = |a: f32, b: f32| {
                let (a,b)=(a*fx.scale[0],(b+fx.baseline)*fx.scale[1]);
                let x=a+b*fx.shear[0]+dx-ox;
                let y=b+a*fx.shear[1]+dy-oy;
                bounds.origin+point(px((ox+x*cos+y*sin)*sx),px((oy-x*sin+y*cos)*sy))
            };
            for command in &ops {
                match command {
                    DrawingOp::Move(x, y) => path.move_to(p(*x, *y)),
                    DrawingOp::Line(x, y) => path.line_to(p(*x, *y)),
                    DrawingOp::Curve([a, b, c, d, e, f]) => path.cubic_bezier_to(p(*e, *f), p(*a, *b), p(*c, *d)),
                    DrawingOp::Close => path.close(),
                }
            }
            if let Ok(path) = path.build() { window.paint_path(path, rgba(color)); }
        };
        if border > 0. && (outline & 255) > 0 {
            draw(PathBuilder::stroke(px((border * 2.).clamp(0.25, 12.))), window, outline);
        }
        draw(PathBuilder::fill(), window, primary);
    }).absolute().inset_0().into_any_element()
}

pub(super) fn strip_text(cue: &Cue, now: f64) -> Option<AnyElement> {
    let look = cue.look.as_ref()?;
    if let Some(image)=&look.ttml_image {
        let alt=cue.text.clone();
        return Some(div().id("ttml-strip-image").role(Role::Label).aria_label(alt)
            .h(px(60.)).w_full()
            .child(img(image.render.clone()).size_full().object_fit(ObjectFit::Contain))
            .into_any_element());
    }
    if cue.text.is_empty() { return None; }
    Some(div().w_full().text_center().line_clamp(2).text_size(px(16.)).line_height(px(20.))
        .font_family(SharedString::from(look.font.clone()))
        .font_weight(if look.bold { FontWeight::BOLD } else { FontWeight::NORMAL })
        .when(look.italic, |body| body.italic())
        .text_color(rgba(look.primary))
        .child(styled_text(&cue.text, look, look.primary, look.secondary, (now - cue.start).max(0.) as f32, None))
        .into_any_element())
}

// GPUI clips child canvases with rectangular scissors. The ASS parser
// provides bounded non-overlapping bands for irregular and inverse masks.
fn clip_bands(root: impl Fn()->Div, bands:&[[f32;4]], viewport:Size<Pixels>)->Option<AnyElement>{
    if bands.is_empty(){return None;}
    if bands==[[0.,0.,1.,1.]]{return Some(root().into_any_element());}
    let x=|f|viewport.width*f;
    let y=|f|viewport.height*f;
    Some(div().absolute().inset_0().children(bands.iter().map(|&[l,t,r,b]|{
        div().absolute().left(x(l)).top(y(t)).w(x(r-l)).h(y(b-t)).overflow_hidden()
            .child(div().absolute().left(-x(l)).top(-y(t)).w(viewport.width).h(viewport.height).child(root()))
    })).into_any_element())
}

fn clip_root(root: impl Fn() -> Div, clip: Option<RectClip>, resolution: (f32, f32), viewport: Size<Pixels>) -> Option<AnyElement> {
    let Some(RectClip { area: [left, top, right, bottom], inverse }) = clip else { return Some(root().into_any_element()) };
    let (l, t, r, b) = (left / resolution.0, top / resolution.1, right / resolution.0, bottom / resolution.1);
    let (l, t, r, b) = (l.clamp(0., 1.), t.clamp(0., 1.), r.clamp(0., 1.), b.clamp(0., 1.));
    if l >= r || t >= b { return inverse.then(|| root().into_any_element()); }
    if [l, t, r, b] == [0., 0., 1., 1.] { return (!inverse).then(|| root().into_any_element()); }
    let x = |fraction| viewport.width * fraction;
    let y = |fraction| viewport.height * fraction;
    // Keep the child's coordinate space exactly the size of the video. The
    // outer scissor clips text, outlines and vector paths without reflowing them.
    let masked = |[l, t, r, b]: [f32; 4]| div().absolute().left(x(l)).top(y(t)).w(x(r - l)).h(y(b - t)).overflow_hidden()
        .child(div().absolute().left(-x(l)).top(-y(t)).w(viewport.width).h(viewport.height).child(root()));
    if !inverse { return Some(masked([l, t, r, b]).into_any_element()); }
    // Four non-overlapping regions surround the cut-out. Do not paint empty
    // regions (important for inverse clips flush to a viewport edge).
    Some(div().absolute().inset_0().children(
        [[0., 0., 1., t], [0., b, 1., 1.], [0., t, l, b], [r, t, 1., b]]
            .into_iter().filter(|[l, t, r, b]| l < r && t < b).map(masked)
    ).into_any_element())
}

pub(super) fn present(cue: &Cue, now: f64, viewport: Size<Pixels>, collision_slot: u8) -> Option<AnyElement> {
    let look = cue.look.as_ref()?;
    let elapsed = ((now - cue.start) as f32).max(0.);
    let length = ((cue.end - cue.start) as f32).max(0.);
    let placement = look.placement.map(|p| {
        let t = part(elapsed, p.start, p.end.unwrap_or(length));
        (p.from.0 + (p.to.0 - p.from.0) * t, p.from.1 + (p.to.1 - p.from.1) * t)
    });
    let paint = look.paint(elapsed,length);
    let [primary,secondary,outline,shadow_color] = paint.colors;
    let (left_fade, right_fade) = look.fade;
    let opacity = if let Some(fade) = look.envelope {
        let [a, b, c] = fade.opacity;
        let [t0, t1, t2, t3] = fade.times;
        if elapsed < t2 { a + (b - a) * part(elapsed, t0, t1) }
        else { b + (c - b) * part(elapsed, t2, t3) }
    } else {
        (if left_fade > 0. { (elapsed / left_fade).min(1.) } else { 1. })
            .min(if right_fade > 0. { ((length - elapsed) / right_fade).clamp(0., 1.) } else { 1. })
    };
    if opacity <= 0. { return None; }
    let (width, height) = (f32::from(viewport.width), f32::from(viewport.height));
    let size = (paint.size * height).clamp(9., 96.);
    let [bx,by] = paint.border.map(|v|(v*height).clamp(0.,7.));
    let border = bx.max(by);
    let [sx,sy] = paint.shadow.map(|v|(v*height).clamp(-12.,12.));
    let blur = (paint.blur * height).clamp(0.,5.);
    let align = look.alignment;
    let centered = align % 3 == 2;
    let right = align % 3 == 0;
    let bottom = align <= 3;
    let middle = (4..=6).contains(&align);
    if let (Some(image),Some(region))=(&look.ttml_image,look.region) {
        let [x,y]=region.origin;
        let [w,h]=region.extent;
        return Some(div().absolute().inset_0()
            .child(div().absolute().left(relative(x)).top(relative(y)).w(relative(w)).h(relative(h))
                .id("ttml-image-caption").role(Role::Label).aria_label(cue.text.clone())
                .when(region.clip, |node|node.overflow_hidden())
                .when_some(region.background, |node,color|node.bg(rgba(color)))
                .child(img(image.render.clone()).size_full().object_fit(ObjectFit::Fill)))
            .into_any_element());
    }
    if let Some(layout)=&look.ttml_layout {
        return ttml_overlay::present(cue,look,layout,viewport,now);
    }
    let root = || {
    let mut root = div().absolute().inset_0().opacity(opacity);
    if !look.drawing.is_empty() {
        root = root.child(drawing(look.drawing.clone(),look.play_res,placement,primary,outline,border,
            VectorFx {scale:paint.scale,shear:paint.shear,rotation:paint.rotation,origin:look.vector_origin,baseline:look.vector_baseline}));
    }
    if cue.text.is_empty() { return root; }
    if let Some(text)=super::ass_text::element(look,&paint,placement,elapsed,collision_slot){
        return root.child(text);
    }
    let lines = cue.text.lines().count().max(1) as f32;
    let text_span = look.region.map_or_else(|| (width * 0.87).max(120.), |r|
        (width * (r.extent[0] - r.padding[1] - r.padding[3])).max(1.));
    let mut text = div().relative().flex_shrink_0().max_w(px(text_span))
        .text_size(px(size)).line_height(px(size * 1.16))
        .font_family(SharedString::from(look.font.clone()))
        .font_weight(if look.bold { FontWeight::BOLD } else { FontWeight::NORMAL })
        .when(look.italic, |body| body.italic())
        .when(centered, |body| body.text_center())
        .when(right, |body| body.text_right())
        .when(look.background & 255 != 0, |body| body.bg(rgba(look.background)).px(px(3.)));
    let underlay = |x: f32, y: f32, color| div().absolute().left(px(x)).top(px(y)).w_full()
        .child(styled_text(&cue.text, look, primary, secondary, elapsed, Some(color)));
    if (sx.abs() > 0.25 || sy.abs() > 0.25) && shadow_color & 255 != 0 {
        text = text.child(underlay(sx, sy, shadow_color));
    }
    // Bounded taps approximate ASS's softened edge. Avoid a full-frame
    // texture or per-video-frame rasterization for the text overlay.
    if blur > 0.25 {
        let edge = if border > 0. { outline } else { primary };
        let glaze = (edge & !255) | ((edge & 255) / 7);
        if glaze & 255 != 0 {
            for (x,y) in [(-bx-blur,0.),(bx+blur,0.),(0.,-by-blur),(0.,by+blur)] {
                text = text.child(underlay(x,y,glaze));
            }
        }
    }
    if border > 0.25 && outline & 255 != 0 {
        let shape = [(-bx,0.),(bx,0.),(0.,-by),(0.,by)];
        for (x,y) in shape.into_iter().filter(|(x,y)|x.abs()+y.abs()>0.25) {
            text = text.child(underlay(x,y,outline));
        }
    }
    text = text.child(div().relative().text_color(rgba(primary)).child(styled_text(&cue.text, look, primary, secondary, elapsed, None)));
    if let Some(region) = look.region {
        let [x, y] = region.origin;
        let [w, h] = region.extent;
        let [top, right_pad, bottom_pad, left] = region.padding;
        let box_ = div().absolute().left(px(x*width)).top(px(y*height))
            .w(px(w*width)).h(px(h*height)).flex().flex_col()
            .pt(px(top*height)).pr(px(right_pad*width)).pb(px(bottom_pad*height)).pl(px(left*width))
            .when(region.clip, |p| p.overflow_hidden())
            .when_some(region.background, |p,c| p.bg(rgba(c)))
            .when(centered, |p| p.items_center()).when(right, |p| p.items_end())
            .when(bottom, |p| p.justify_end()).when(middle, |p| p.justify_center());
        return root.child(box_.child(text));
    }
    if let Some((x, y)) = placement {
        let x = (x / look.play_res.0).clamp(-4., 4.);
        let y = (y / look.play_res.1).clamp(-4., 4.);
        let shift = if centered { -text_span * 0.5 } else if right { -text_span } else { 0. };
        let anchor = div().absolute().left(relative(x)).top(relative(y)).h(px(0.)).w(px(text_span)).ml(px(shift))
            .flex().flex_col()
            .when(centered, |a| a.items_center()).when(right, |a| a.items_end())
            .when(bottom, |a| a.justify_end()).when(middle, |a| a.justify_center());
        return root.child(anchor.child(text));
    }
    let base = (look.margin * height).clamp(1., 180.);
    let line_slot = size * 1.22 * lines.min(3.) * f32::from(collision_slot);
    root.flex().flex_col()
        .pl(px(look.margin_left * width)).pr(px(look.margin_right * width))
        .pt(px(base + if !bottom { line_slot } else { 0. }))
        .pb(px(base + if bottom { line_slot } else { 0. }))
        .when(centered, |a| a.items_center()).when(right, |a| a.items_end())
        .when(bottom, |a| a.justify_end()).when(middle, |a| a.justify_center())
        .child(text)
    };
    if let Some(bands)=&look.vector_clip {return clip_bands(root,bands,viewport);}
    clip_root(root, paint.clip, look.play_res, viewport)
}
