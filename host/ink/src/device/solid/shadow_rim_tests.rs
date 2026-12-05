use super::*;
use crate::instance::{Brush, Kind, RoundedClip};

struct Pass {
    scissor: Scissor,
    draws: Vec<Scissor>,
}
impl SolidPass for Pass {
    fn set_solid(&mut self, _: bool) {
        panic!("shadow splitting must retain its pipeline");
    }
    fn set_scissor(&mut self, scissor: Scissor) {
        self.scissor = scissor;
    }
    fn draw(&mut self, start: u32, end: u32) {
        assert_eq!((start, end), (7, 8));
        self.draws.push(self.scissor);
    }
}
fn record(i: Instance, s: Scissor) -> Vec<Scissor> {
    let mut pass = Pass {
        scissor: s,
        draws: Vec::new(),
    };
    draw_shadow(&mut pass, s, 7, &[i]);
    assert_eq!(pass.scissor, s);
    pass.draws
}

#[test]
fn shadow_rim_covers_each_boundary_once_after_viewport_clipping() {
    let mut i = Instance::new(Kind::Shadow, Brush::Solid, [0., 0., 160., 128.]);
    i.param[0] = 9.;
    i.set_clip(
        1,
        RoundedClip {
            rect: [20.25, 10.5, 120., 100.],
            radii: [16.; 4],
        },
    )
    .unwrap();
    for (s, expected_draws) in [
        ([0, 0, 160, 128], 8),
        ([60, 0, 100, 128], 5),
        ([0, 45, 160, 83], 5),
        ([60, 45, 100, 83], 3),
        ([40, 30, 40, 40], 0),
    ] {
        let [x, y, width, height] = s;
        let s = Scissor {
            x,
            y,
            width,
            height,
        };
        let draws = record(i, s);
        assert_eq!(draws.len(), expected_draws);
        for y in s.y..s.y + s.height {
            for x in s.x..s.x + s.width {
                // The inward-rounded horizontal and vertical bands for this fractional box.
                let horizontal = (23..138).contains(&x) && (28..93).contains(&y);
                let vertical = (38..123).contains(&x) && (13..108).contains(&y);
                let hits = draws
                    .iter()
                    .filter(|d| {
                        (d.x..d.x + d.width).contains(&x) && (d.y..d.y + d.height).contains(&y)
                    })
                    .count();
                assert_eq!(
                    hits,
                    usize::from(!horizontal && !vertical),
                    "pixel ({x}, {y}) in {s:?}"
                );
            }
        }
    }
    let full = Scissor {
        x: 0,
        y: 0,
        width: 160,
        height: 128,
    };
    let thin = Scissor {
        x: 0,
        y: 0,
        width: 60,
        height: 40,
    };
    assert_eq!(record(i, thin), vec![thin]);
    let mut extra_clip = i;
    extra_clip.flags |= flags::CLIP0;
    assert_eq!(record(extra_clip, full).len(), 4);
    for sigma in [f32::NAN, f32::INFINITY, 1e-40] {
        i.param[0] = sigma;
        assert_eq!(record(i, full), vec![full]);
    }
}
