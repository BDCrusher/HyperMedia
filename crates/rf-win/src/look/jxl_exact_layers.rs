//! Dependency planning for a true crop that retains internal patch coding.
//! Sprite cells not needed by an in-crop placement are replaced with zeros.
use super::source_pixel;
use anyhow::{Context, Result, ensure};
use jxl_frame::data::{BlendingModeInformation, PatchBlendMode, PatchRef, PatchTarget, Patches};
use jxl_oxide::{JxlImage, frame::FrameType};
use jxl_oxide_common::Bundle;
use std::collections::BTreeSet;

type Rect = [usize; 4]; // left, top, right, bottom
const MAX_PATCH_TARGETS: usize = 65_536;
const MAX_SPRITE_CELLS: usize = 32_000_000;

#[derive(Default)]
pub(super) struct Layer {
    pub patches: Vec<PatchRef>,
    sprite: Option<Sprite>,
    reads: Vec<(usize, usize)>, // output patch-ref index and defining frame
}
impl Layer {
    pub fn sprite(&self) -> Option<&Sprite> {
        self.sprite.as_ref()
    }
}

#[derive(Default)]
pub(super) struct Sprite {
    rects: BTreeSet<Rect>,
    pub area: Rect,
    mask: Vec<bool>,
}
impl Sprite {
    pub fn contains(&self, x: usize, y: usize) -> bool {
        let width = self.area[2] - self.area[0];
        self.mask.get(y * width + x).copied().unwrap_or(false)
    }
}

fn map_rect(rect: Rect, orientation: u32, w: usize, h: usize) -> Rect {
    let [l, t, r, b] = rect;
    let a = source_pixel(orientation, l, t, w, h);
    let z = source_pixel(orientation, r - 1, b - 1, w, h);
    [
        a.0.min(z.0),
        a.1.min(z.1),
        a.0.max(z.0) + 1,
        a.1.max(z.1) + 1,
    ]
}

fn display_rect(rect: Rect, orientation: u32, w: usize, h: usize) -> Rect {
    let inverse = [0, 1, 2, 3, 4, 5, 8, 7, 6][orientation as usize];
    let (dw, dh) = if orientation >= 5 { (h, w) } else { (w, h) };
    map_rect(rect, inverse, dw, dh)
}

fn intersect_signed(a: Rect, b: [i64; 4]) -> Option<Rect> {
    let out = [
        (a[0] as i64).max(b[0]),
        (a[1] as i64).max(b[1]),
        (a[2] as i64).min(b[2]),
        (a[3] as i64).min(b[3]),
    ];
    (out[0] < out[2] && out[1] < out[3]).then(|| out.map(|v| v as usize))
}

fn read_patches(frame: &jxl_oxide::Frame) -> Result<Patches> {
    use jxl_frame::data::TocGroupKind;
    let raw = frame
        .data(if frame.toc().is_single_entry() {
            TocGroupKind::All
        } else {
            TocGroupKind::LfGlobal
        })
        .context("Missing JPEG XL patch block")?;
    let mut bits = jxl_bitstream::Bitstream::new(raw);
    Ok(Patches::parse(
        &mut bits,
        (frame.image_header(), frame.header()),
    )?)
}

pub(super) fn plan(
    image: &JxlImage,
    selection: Rect,
    orientation: u32,
) -> Result<Option<Vec<Layer>>> {
    let count = image.num_loaded_frames();
    let structure = (0..count).any(|i| {
        image.frame(i).is_some_and(|frame| {
            let f = frame.header();
            f.frame_type == FrameType::ReferenceOnly || f.flags.patches()
        })
    });
    if !structure {
        return Ok(None);
    }
    let hdr = image.image_header();
    ensure!(
        hdr.metadata.ec_info.iter().all(|ec| ec.dim_shift == 0),
        "Exact patch crop cannot preserve the subsampled interpolation phase; use viewport crop"
    );
    let (w, h) = (hdr.size.width as usize, hdr.size.height as usize);
    let raw = map_rect(selection, orientation, w, h);
    let mut slots: [Option<usize>; 4] = [None; 4];
    let mut layers = (0..count).map(|_| Layer::default()).collect::<Vec<_>>();
    let mut retained = 0;
    for i in 0..count {
        let source = image.frame(i).context("Missing JPEG XL patch layer")?;
        let f = source.header();
        ensure!(
            matches!(
                f.frame_type,
                FrameType::RegularFrame | FrameType::ReferenceOnly
            ),
            "Exact JPEG XL patch crop needs regular frames and reference-only sprites"
        );
        if f.frame_type == FrameType::ReferenceOnly {
            ensure!(
                f.save_before_ct && !f.flags.patches(),
                "Exact crop cannot rebase nested or post-color-transform JPEG XL references"
            );
            layers[i].sprite = Some(Sprite::default());
        } else {
            if !f.resets_canvas {
                for blend in std::iter::once(&f.blending_info).chain(&f.ec_blending_info) {
                    if let Some(j) = slots[blend.source as usize] {
                        ensure!(
                            layers[j].sprite.is_none(),
                            "A JPEG XL sprite is also used as a regular blend canvas"
                        );
                    }
                }
            }
            if f.flags.patches() {
                let [x0, y0] = [i64::from(f.x0), i64::from(f.y0)];
                let parent = intersect_signed(
                    raw,
                    [x0, y0, x0 + i64::from(f.width), y0 + i64::from(f.height)],
                );
                if let Some(parent) = parent {
                    let parent_display = display_rect(parent, orientation, w, h);
                    for patch in read_patches(source)?.patches {
                        let slot = patch.ref_idx as usize;
                        let j = slots[slot]
                            .context("JPEG XL patch refers to an empty reference slot")?;
                        let ref_header = image
                            .frame(j)
                            .context("Missing JPEG XL patch sprite")?
                            .header();
                        let (srw, srh) = (ref_header.width as usize, ref_header.height as usize);
                        let [px, py, pw, ph] =
                            [patch.x0, patch.y0, patch.width, patch.height].map(|n| n as usize);
                        ensure!(
                            px + pw <= srw && py + ph <= srh,
                            "Patch geometry is outside its JPEG XL sprite"
                        );
                        for dest in patch.patch_targets {
                            ensure!(
                                dest.x >= 0
                                    && dest.y >= 0
                                    && dest.x as usize + pw <= f.width as usize
                                    && dest.y as usize + ph <= f.height as usize,
                                "JPEG XL patch target is outside its frame"
                            );
                            if dest.blending.iter().all(|b| b.mode == PatchBlendMode::None) {
                                continue;
                            }
                            let [dx, dy] = [x0 + i64::from(dest.x), y0 + i64::from(dest.y)];
                            let Some(kept) =
                                intersect_signed(parent, [dx, dy, dx + pw as i64, dy + ph as i64])
                            else {
                                continue;
                            };
                            retained += 1;
                            ensure!(
                                retained <= MAX_PATCH_TARGETS,
                                "JPEG XL crop has too many retained patch targets"
                            );
                            let sprite = layers[j].sprite.as_mut().context(
                                "Exact crop cannot keep a patch sourced from an off-crop regular frame; use viewport crop",
                            )?;
                            let src = [
                                px + (kept[0] as i64 - dx) as usize,
                                py + (kept[1] as i64 - dy) as usize,
                                px + (kept[2] as i64 - dx) as usize,
                                py + (kept[3] as i64 - dy) as usize,
                            ];
                            let sprite_rect = display_rect(src, orientation, srw, srh);
                            sprite.rects.insert(sprite_rect);
                            let display = display_rect(kept, orientation, w, h);
                            let target = PatchTarget {
                                x: (display[0] - parent_display[0]) as i32,
                                y: (display[1] - parent_display[1]) as i32,
                                blending: dest
                                    .blending
                                    .into_iter()
                                    .map(|b| BlendingModeInformation {
                                        mode: b.mode,
                                        alpha_channel: b.alpha_channel,
                                        clamp: b.clamp,
                                    })
                                    .collect(),
                            };
                            let [sx, sy, ex, ey] = sprite_rect;
                            let layer = &mut layers[i];
                            let shape = (
                                patch.ref_idx,
                                sx as u32,
                                sy as u32,
                                (ex - sx) as u32,
                                (ey - sy) as u32,
                            );
                            if let Some(last) = layer
                                .patches
                                .last_mut()
                                .filter(|p| (p.ref_idx, p.x0, p.y0, p.width, p.height) == shape)
                            {
                                last.patch_targets.push(target);
                            } else {
                                layer.reads.push((layer.patches.len(), j));
                                layer.patches.push(PatchRef {
                                    ref_idx: shape.0,
                                    x0: shape.1,
                                    y0: shape.2,
                                    width: shape.3,
                                    height: shape.4,
                                    patch_targets: vec![target],
                                });
                            }
                        }
                    }
                }
            }
        }
        if f.can_reference() {
            slots[f.save_as_reference as usize] = Some(i);
        }
    }

    let mut budget = MAX_SPRITE_CELLS;
    for layer in &mut layers {
        let Some(sprite) = &mut layer.sprite else {
            continue;
        };
        sprite.area = if sprite.rects.is_empty() {
            [0, 0, 1, 1]
        } else {
            sprite
                .rects
                .iter()
                .fold([usize::MAX, usize::MAX, 0, 0], |a, &b| {
                    [
                        a[0].min(b[0]),
                        a[1].min(b[1]),
                        a[2].max(b[2]),
                        a[3].max(b[3]),
                    ]
                })
        };
        let [left, top, right, bottom] = sprite.area;
        let width = right - left;
        let cells = width * (bottom - top);
        budget = budget
            .checked_sub(cells)
            .context("JPEG XL trimmed sprites exceed crop budget")?;
        sprite.mask.try_reserve_exact(cells)?;
        sprite.mask.resize(cells, false);
        for [l, t, r, b] in std::mem::take(&mut sprite.rects) {
            budget = budget
                .checked_sub((r - l) * (b - t))
                .context("JPEG XL overlapping sprite selections exceed crop budget")?;
            for y in t - top..b - top {
                let start = y * width + l - left;
                sprite.mask[start..start + r - l].fill(true);
            }
        }
    }
    for i in 0..count {
        let (prev, rest) = layers.split_at_mut(i);
        let layer = &mut rest[0];
        for (p, s) in layer.reads.drain(..) {
            let sprite = prev[s]
                .sprite
                .as_ref()
                .context("Unbound JPEG XL patch reference")?;
            layer.patches[p].x0 -= sprite.area[0] as u32;
            layer.patches[p].y0 -= sprite.area[1] as u32;
        }
    }
    Ok(Some(layers))
}
