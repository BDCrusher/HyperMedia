//! Native outlines for the photo toolbar.
use gpui_kit::assets::IconName as L;
use gpui_kit::*;

pub(super) fn symbol(icon: L) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let at = |x: f32, y: f32| bounds.origin + point(px(x), px(y));
            let mut path = PathBuilder::stroke(px(1.35));
            let mut line = |points: &[(f32, f32)]| {
                if let Some((&(x, y), rest)) = points.split_first() {
                    path.move_to(at(x, y));
                    for &(x, y) in rest {
                        path.line_to(at(x, y));
                    }
                }
            };
            match icon {
                L::ArrowLeft | L::ArrowRight => {
                    let x = |n| if icon == L::ArrowLeft { n } else { 24. - n };
                    line(&[(x(3.), 12.), (x(21.), 12.)]);
                    line(&[(x(11.), 4.), (x(3.), 12.), (x(11.), 20.)]);
                }
                L::RotateCcw | L::RotateCw | L::RefreshCw => {
                    let mirror = |x| if icon == L::RotateCcw { 24. - x } else { x };
                    let mut arc = [(0., 0.); 21];
                    for (i, pt) in arc.iter_mut().enumerate() {
                        let a = (48. + 274. * i as f32 / 20.).to_radians();
                        *pt = (mirror(12. + 8.6 * a.cos()), 12. + 8.6 * a.sin());
                    }
                    line(&arc);
                    line(&[
                        (mirror(20.3), 3.2),
                        (mirror(20.3), 8.4),
                        (mirror(15.1), 8.4),
                    ]);
                    if icon != L::RefreshCw {
                        line(&[
                            (11.5, 11.5),
                            (12.5, 11.5),
                            (12.5, 12.5),
                            (11.5, 12.5),
                            (11.5, 11.5),
                        ]);
                    }
                }
                L::ArrowLeftRight | L::ArrowUpDown => {
                    let mut draw = |points: &[(f32, f32)]| {
                        let transformed: Vec<_> = points
                            .iter()
                            .map(|&(x, y)| {
                                if icon == L::ArrowUpDown {
                                    (24. - y, x)
                                } else {
                                    (x, y)
                                }
                            })
                            .collect();
                        line(&transformed);
                    };
                    draw(&[(9., 4.), (2.5, 20.), (9., 20.), (9., 4.)]);
                    draw(&[(15., 4.), (21.5, 20.), (15., 20.), (15., 4.)]);
                    for y in [3., 7., 11., 15., 19.] {
                        draw(&[(12., y), (12., y + 1.6)]);
                    }
                }
                L::ZoomIn | L::ZoomOut => {
                    let mut ring = [(0., 0.); 25];
                    for (i, pt) in ring.iter_mut().enumerate() {
                        let a = std::f32::consts::TAU * i as f32 / 24.;
                        *pt = (10. + 6.2 * a.cos(), 10. + 6.2 * a.sin());
                    }
                    line(&ring);
                    line(&[(14.6, 14.6), (21., 21.)]);
                    line(&[(6.8, 10.), (13.2, 10.)]);
                    if icon == L::ZoomIn {
                        line(&[(10., 6.8), (10., 13.2)]);
                    }
                }
                L::Square => {
                    line(&[(4., 4.), (20., 4.), (20., 20.), (4., 20.), (4., 4.)]);
                    line(&[(9., 9.), (11., 7.), (11., 17.)]);
                    line(&[(8.5, 17.), (14., 17.)]);
                }
                L::Maximize2 => {
                    line(&[(8., 3.), (3., 3.), (3., 8.)]);
                    line(&[(16., 3.), (21., 3.), (21., 8.)]);
                    line(&[(3., 16.), (3., 21.), (8., 21.)]);
                    line(&[(16., 21.), (21., 21.), (21., 16.)]);
                    line(&[(7., 8.), (17., 8.), (17., 16.), (7., 16.), (7., 8.)]);
                }
                L::Images => {
                    line(&[(3., 3.), (21., 3.), (21., 15.), (3., 15.), (3., 3.)]);
                    line(&[(5., 12.), (9., 8.), (12., 11.), (15., 7.), (19., 11.)]);
                    for x in [3., 10., 17.] {
                        line(&[(x, 18.), (x + 4., 18.), (x + 4., 21.), (x, 21.), (x, 18.)]);
                    }
                }
                L::Maximize | L::Minimize => {
                    line(&[(3., 10.), (14., 10.), (14., 21.), (3., 21.), (3., 10.)]);
                    line(&[(11., 3.), (21., 3.), (21., 13.)]);
                    line(&[(13., 11.), (21., 3.)]);
                    if icon == L::Minimize {
                        line(&[(10., 11.), (13., 11.), (13., 14.)]);
                    }
                }
                L::FolderOpen => {
                    line(&[
                        (2.5, 20.),
                        (2.5, 6.),
                        (4.5, 4.5),
                        (10., 4.5),
                        (12.5, 7.),
                        (20., 7.),
                        (21., 9.),
                    ]);
                    line(&[(2.5, 20.), (6., 10.), (22., 10.), (18.6, 20.), (2.5, 20.)]);
                }
                L::Crop => {
                    line(&[(6., 2.), (6., 18.), (22., 18.)]);
                    line(&[(2., 6.), (18., 6.), (18., 22.)]);
                }
                L::Crosshair => {
                    line(&[
                        (4., 19.),
                        (6., 15.),
                        (16., 5.),
                        (20., 9.),
                        (10., 19.),
                        (4., 19.),
                    ]);
                    line(&[(13., 7.), (18., 12.)]);
                }
                L::LayoutGrid => {
                    for i in [4., 10., 16.] {
                        for j in [4., 10., 16.] {
                            line(&[(i, j), (i + 4., j), (i + 4., j + 4.), (i, j + 4.), (i, j)]);
                        }
                    }
                }
                L::Monitor => {
                    line(&[(3., 4.), (21., 4.), (21., 17.), (3., 17.), (3., 4.)]);
                    line(&[(10., 7.), (15., 10.5), (10., 14.), (10., 7.)]);
                    line(&[(12., 17.), (12., 21.)]);
                }
                L::Trash => {
                    line(&[(5., 7.), (7., 21.), (17., 21.), (19., 7.)]);
                    line(&[(3., 7.), (21., 7.)]);
                    line(&[(9., 7.), (9., 4.), (15., 4.), (15., 7.)]);
                    line(&[(10., 10.), (10., 18.)]);
                    line(&[(14., 10.), (14., 18.)]);
                }
                L::SkipBack | L::SkipForward => {
                    let x = |n| if icon == L::SkipBack { n } else { 24. - n };
                    line(&[(x(4.), 4.), (x(4.), 20.)]);
                    line(&[(x(18.), 4.), (x(8.), 12.), (x(18.), 20.), (x(18.), 4.)]);
                }
                L::Save | L::FileCheck => {
                    line(&[
                        (4., 3.),
                        (18., 3.),
                        (21., 6.),
                        (21., 21.),
                        (3., 21.),
                        (3., 3.),
                        (4., 3.),
                    ]);
                    line(&[(7., 3.), (7., 10.), (17., 10.), (17., 3.)]);
                    line(&[(7., 21.), (7., 15.), (17., 15.), (17., 21.)]);
                }
                L::PanelTop => {
                    line(&[(3., 4.), (21., 4.), (21., 20.), (3., 20.), (3., 4.)]);
                    line(&[(3., 8.), (21., 8.)]);
                }
                L::Printer => {
                    line(&[(7., 8.), (7., 3.), (17., 3.), (17., 8.)]);
                    line(&[
                        (6., 17.),
                        (3., 17.),
                        (3., 8.),
                        (21., 8.),
                        (21., 17.),
                        (18., 17.),
                    ]);
                    line(&[(7., 21.), (7., 14.), (17., 14.), (17., 21.), (7., 21.)]);
                }
                L::Pencil => {
                    line(&[
                        (4., 20.),
                        (5., 15.),
                        (16., 4.),
                        (20., 8.),
                        (9., 19.),
                        (4., 20.),
                    ]);
                }
                L::Download => {
                    line(&[(12., 3.), (12., 15.)]);
                    line(&[(7., 11.), (12., 16.), (17., 11.)]);
                    line(&[(4., 17.), (4., 21.), (20., 21.), (20., 17.)]);
                }
                L::Menu => {
                    for y in [5., 12., 19.] {
                        line(&[(3., y), (21., y)]);
                    }
                }
                L::X => {
                    line(&[(4., 4.), (20., 20.)]);
                    line(&[(20., 4.), (4., 20.)]);
                }
                _ => {}
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, window.text_style().color);
            }
        },
    )
    .size(px(24.))
}
