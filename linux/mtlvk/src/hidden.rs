//! The draws of a render pass that nobody can see: a later opaque one paints over every pixel they touch.
//!
//! An app's screen is a stack of full-screen views, and CoreAnimation paints each of them: a dragged Settings list starts
//! with six full-screen fills on top of each other. Apple's GPUs shade no hidden opaque fragment; other GPUs paint them
//! all, a quarter of that frame's GPU time on an Intel laptop. A command buffer comes here whole, so `conn.rs` asks before
//! it encodes a pass which of its draws to leave out.
//!
//! What a draw covers is known only for a pipeline that paints opaque triangles and places them by a matrix
//! (`metal2vulkan::reflection::OpaqueShape`), and only of a rectangle as wide as the target. Every other draw is taken to
//! touch the whole target. Nothing is left out where a draw between may have read what lay below.

use metal2vulkan::reflection::OpaqueShape;

/// How near to a pixel's centre an edge may lie and still be told on which side: more than the GPU's rounding of a
/// position (1/256 of a pixel, and the matrix product's few 1/10000).
const EDGE: f64 = 1.0 / 64.0;

/// Pixel rows of the target: the first, and the one after the last.
type Rows = (u32, u32);

/// What a draw does to the target's pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Paint {
    /// The rows it may touch; `None`: any.
    touches: Option<Rows>,
    /// The rows it paints from edge to edge, opaquely.
    covers: Option<Rows>,
    /// It may read what the target held.
    pub reads: bool,
}

impl Paint {
    /// A draw of which nothing is known.
    pub fn unknown(reads: bool) -> Paint {
        Paint { touches: None, covers: None, reads }
    }
}

/// The viewport and scissor a draw is made with, on a target of `size`.
#[derive(Clone, Copy, Debug)]
pub struct Window {
    pub size: [u32; 2],
    /// x, y, width, height
    pub viewport: [f64; 4],
    pub scissor: [u64; 4],
}

impl Window {
    pub fn whole(size: [u32; 2]) -> Window {
        let [w, h] = size;
        Window { size, viewport: [0.0, 0.0, w.into(), h.into()], scissor: [0, 0, w.into(), h.into()] }
    }
}

/// Four floats from the start of `b`.
fn float4(b: &[u8]) -> Option<[f64; 4]> {
    let mut v = [0.0; 4];
    for (v, c) in v.iter_mut().zip(b.get(..16)?.chunks_exact(4)) {
        *v = f32::from_le_bytes(c.try_into().ok()?).into();
    }
    Some(v)
}

/// The pixel at which `matrix` puts `position`, where it is certain not to be clipped.
fn pixel(matrix: &[[f64; 4]; 4], position: [f64; 4], w: &Window) -> Option<[f64; 2]> {
    let clip = |i: usize| (0..4).map(|j| matrix[j][i] * position[j]).sum::<f64>();
    let [x, y, z, q] = [clip(0), clip(1), clip(2), clip(3)];
    let depth = z / q;
    if !(q > 0.0 && (z == 0.0 || (1e-6..=1.0 - 1e-6).contains(&depth))) {
        return None;
    }
    let [vx, vy, vw, vh] = w.viewport;
    let p = [vx + (x / q + 1.0) / 2.0 * vw, vy + (1.0 - y / q) / 2.0 * vh];
    p.iter().all(|v| v.is_finite()).then_some(p)
}

/// What a draw of `shape` over the vertices `triangles` paints: known where they are the two triangles of one upright
/// rectangle. `matrix` and `vertices` are the bytes of its buffers from where they are bound.
pub fn rectangle(shape: &OpaqueShape, matrix: &[u8], vertices: &[u8], triangles: [u32; 6], w: &Window) -> Option<Paint> {
    let matrix = matrix.get(usize::try_from(shape.matrix_offset).ok()?..)?;
    let column = |j: usize| float4(matrix.get(16 * j..)?);
    let matrix = [column(0)?, column(1)?, column(2)?, column(3)?];
    let at = |i: u32| {
        let start = u64::from(i) * u64::from(shape.stride) + u64::from(shape.offset);
        pixel(&matrix, float4(vertices.get(usize::try_from(start).ok()?..)?)?, w)
    };
    let mut p = [[0.0; 2]; 6];
    for (p, i) in p.iter_mut().zip(triangles) {
        *p = at(i)?;
    }
    let edge = |axis: usize, f: fn(f64, f64) -> f64| p.iter().map(|p| p[axis]).fold(p[0][axis], f);
    let (x0, x1, y0, y1) = (edge(0, f64::min), edge(0, f64::max), edge(1, f64::min), edge(1, f64::max));
    // each vertex at a corner (1: right, 2: below), each triangle at three of them, and the two missing ones opposite
    let mut seen = [0u8; 2];
    for (k, p) in p.iter().enumerate() {
        let right = if p[0] == x0 { 0 } else if p[0] == x1 { 1 } else { return None };
        let below = if p[1] == y0 { 0 } else if p[1] == y1 { 2 } else { return None };
        seen[k / 3] |= 1 << (right + below);
    }
    let missing = |s: u8| (s.count_ones() == 3).then(|| (!s & 15).trailing_zeros());
    if x0 >= x1 || y0 >= y1 || missing(seen[0])? + missing(seen[1])? != 3 {
        return None;
    }
    // the rows whose pixel centres lie between two heights
    let h = f64::from(w.size[1]);
    let rows = |top: f64, bottom: f64| ((top - 0.5).ceil().clamp(0.0, h) as u32, ((bottom - 0.5).floor() + 1.0).clamp(0.0, h) as u32);
    let [sx, sy, sw, sh] = w.scissor;
    let width = u64::from(w.size[0]);
    // (nothing is drawn past the viewport)
    let [vx, vy, vw, vh] = w.viewport;
    let wide = x0.max(vx) + EDGE <= 0.5 && x1.min(vx + vw) - EDGE >= width as f64 - 0.5 && sx == 0 && sw >= width;
    let (top, bottom) = rows(y0.max(vy) + EDGE, y1.min(vy + vh) - EDGE);
    let row = |v: u64| u32::try_from(v).unwrap_or(u32::MAX);
    let covers = (top.max(row(sy)), bottom.min(row(sy.saturating_add(sh))));
    Some(Paint { touches: Some(rows(y0 - EDGE, y1 + EDGE)), covers: (wide && covers.0 < covers.1).then_some(covers), reads: false })
}

/// Which of the draws `paints`, in order, of one pass on a target of `height` rows nobody can see.
pub fn hidden(paints: &[Paint], height: u32) -> Vec<bool> {
    let mut hidden = vec![false; paints.len()];
    // the rows the draws behind the one looked at paint over, apart from each other and in order
    let mut covered: Vec<Rows> = Vec::new();
    for (p, hidden) in paints.iter().zip(&mut hidden).rev() {
        let (top, bottom) = p.touches.unwrap_or((0, height));
        *hidden = covered.iter().any(|c| c.0 <= top && bottom <= c.1);
        if *hidden {
            continue;
        }
        if p.reads {
            covered.clear();
        }
        if let Some(mut new) = p.covers {
            covered.retain(|c| {
                let apart = c.1 < new.0 || new.1 < c.0;
                if !apart {
                    new = (new.0.min(c.0), new.1.max(c.1));
                }
                apart
            });
            covered.push(new);
        }
    }
    hidden
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: [u32; 2] = [1206, 2622];
    const SHAPE: OpaqueShape = OpaqueShape { vertices: 1, offset: 0, stride: 48, matrix: 2, matrix_offset: 0 };
    const QUAD: [u32; 6] = [0, 1, 2, 0, 2, 3];

    fn bytes(v: &[f32]) -> Vec<u8> {
        v.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    /// CoreAnimation's matrix for a target of `SIZE`: pixels to clip space.
    fn matrix() -> Vec<u8> {
        bytes(&[2.0 / 1206.0, 0.0, 0.0, 0.0, 0.0, -2.0 / 2622.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, -1.0, 1.0, 0.0, 1.0])
    }

    /// A rectangle's four vertices, clockwise from the top left, 48 bytes each.
    fn quad(x0: f32, y0: f32, x1: f32, y1: f32) -> Vec<u8> {
        [[x0, y0], [x1, y0], [x1, y1], [x0, y1]].iter().flat_map(|p| bytes(&[&[p[0], p[1], 0.0, 1.0][..], &[9.0; 8]].concat())).collect()
    }

    fn fill(x0: f32, y0: f32, x1: f32, y1: f32) -> Option<Paint> {
        rectangle(&SHAPE, &matrix(), &quad(x0, y0, x1, y1), QUAD, &Window::whole(SIZE))
    }

    fn rows(top: f32, bottom: f32) -> Paint {
        fill(0.0, top, 1206.0, bottom).unwrap()
    }

    #[test]
    fn a_full_width_fill_covers_the_rows_whose_centres_it_holds() {
        assert_eq!(rows(0.0, 2622.0).covers, Some((0, 2622)));
        assert_eq!(rows(0.0, 1471.0).covers, Some((0, 1471)));
        assert_eq!(rows(1471.0, 1732.0).covers, Some((1471, 1732)));
        // an edge on a centre: neither covered nor left alone
        let half = rows(10.5, 20.5);
        assert_eq!((half.covers, half.touches), (Some((11, 20)), Some((10, 21))));
        // past the target
        assert_eq!(rows(-500.0, 9000.0).covers, Some((0, 2622)));
        assert_eq!(rows(3000.0, 4000.0).covers, None);
    }

    #[test]
    fn a_narrower_or_clipped_fill_covers_nothing_or_less() {
        assert_eq!(fill(1.0, 0.0, 1206.0, 2622.0).unwrap().covers, None);
        assert_eq!(fill(0.0, 0.0, 1205.4, 2622.0).unwrap().covers, None);
        let scissored = |scissor| rectangle(&SHAPE, &matrix(), &quad(0.0, 0.0, 1206.0, 2622.0), QUAD, &Window { scissor, ..Window::whole(SIZE) });
        assert_eq!(scissored([0, 100, 1206, 50]).unwrap().covers, Some((100, 150)));
        assert_eq!(scissored([4, 0, 1202, 2622]).unwrap().covers, None);
        let small = Window { viewport: [0.0, 0.0, 603.0, 1311.0], ..Window::whole(SIZE) };
        assert_eq!(rectangle(&SHAPE, &matrix(), &quad(0.0, 0.0, 1206.0, 2622.0), QUAD, &small).unwrap().covers, None);
        // reaching past a viewport that is not the whole target
        let past = |viewport| rectangle(&SHAPE, &matrix(), &quad(-9000.0, -9000.0, 9000.0, 9000.0), QUAD, &Window { viewport, ..Window::whole(SIZE) }).unwrap().covers;
        assert_eq!(past([0.0, 0.0, 603.0, 2622.0]), None);
        assert_eq!(past([0.0, 300.0, 1206.0, 700.0]), Some((300, 1000)));
    }

    #[test]
    fn what_is_not_one_upright_rectangle_is_not_followed() {
        let full = quad(0.0, 0.0, 1206.0, 2622.0);
        let draw = |vertices: &[u8], triangles| rectangle(&SHAPE, &matrix(), vertices, triangles, &Window::whole(SIZE));
        assert!(draw(&full, QUAD).is_some());
        // one half twice, two halves that overlap, a triangle without area
        for triangles in [[0, 1, 2, 0, 1, 2], [0, 1, 2, 0, 1, 3], [0, 0, 2, 0, 2, 3]] {
            assert_eq!(draw(&full, triangles), None, "{triangles:?}");
        }
        let mut leaning = full.clone();
        leaning[..4].copy_from_slice(&7.0f32.to_le_bytes());
        assert_eq!(draw(&leaning, QUAD), None);
        // too short, not a number, behind the near plane
        assert_eq!(draw(&full[..150], QUAD), None);
        for (at, v) in [(0, f32::NAN), (8, -0.5)] {
            let (mut broken, mut m) = (full.clone(), matrix());
            broken[at..at + 4].copy_from_slice(&v.to_le_bytes());
            m[40..44].copy_from_slice(&1.0f32.to_le_bytes());
            assert_eq!(rectangle(&SHAPE, &m, &broken, QUAD, &Window::whole(SIZE)), None);
        }
    }

    #[test]
    fn the_stack_of_fills_under_a_screen_is_hidden() {
        // Settings: five full screens and a sixth, then five that tile it, then its rows of text
        let mut paints = vec![rows(0.0, 2622.0); 6];
        paints.extend([rows(0.0, 1471.0), rows(1471.0, 1732.0), rows(1732.0, 2149.0), rows(2149.0, 2566.0), rows(2566.0, 2622.0)]);
        paints.extend([Paint::unknown(false); 3]);
        let expected: Vec<bool> = (0..14).map(|i| i < 6).collect();
        assert_eq!(hidden(&paints, 2622), expected);
    }

    #[test]
    fn a_draw_shows_where_anything_of_it_may() {
        let (all, some) = (Paint::unknown(false), rows(0.0, 2000.0));
        assert_eq!(hidden(&[all, some], 2622), [false, false]);
        assert_eq!(hidden(&[some, rows(0.0, 1999.0)], 2622), [false, false]);
        // a gap of one row between the two
        assert_eq!(hidden(&[all, some, rows(2001.0, 2622.0)], 2622), [false; 3]);
        // blended over, not covered
        assert_eq!(hidden(&[some, all], 2622), [false, false]);
    }

    #[test]
    fn a_draw_that_reads_the_target_keeps_what_lies_below_it() {
        let (full, reads) = (rows(0.0, 2622.0), Paint::unknown(true));
        assert_eq!(hidden(&[full, reads, rows(0.0, 9.0)], 2622), [false; 3]);
        // hidden itself, it reads for nobody
        assert_eq!(hidden(&[full, reads, full], 2622), [true, true, false]);
        assert_eq!(hidden(&[full, full, reads], 2622), [true, false, false]);
    }
}
