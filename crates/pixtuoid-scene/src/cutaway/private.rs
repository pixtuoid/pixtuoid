//! Ribbed glass with a painting and a bookcase flanking the doorway.
//! Fit the 72 × 84 drawing to the same bounds used by the floor planner.
use crate::{
    layout::Bounds,
    sprite::{Rgb, RgbBuffer},
};

fn fit<const N: usize>(i: u16, scale: u16, art: [u16; N], floor: [u16; N]) -> u16 {
    let k = art.partition_point(|&a| a < i).max(1);
    let offset = u32::from(i - art[k - 1]) * u32::from(floor[k] - floor[k - 1]) * u32::from(scale)
        / u32::from(art[k] - art[k - 1]);
    floor[k - 1] * scale + offset as u16
}

pub(crate) fn paint(buf: &mut RgbBuffer, bounds: Bounds, scale: u16) {
    use crate::layout::private::{GLASS, edges};
    // A host can request a scale past the buffer's coordinate range.
    // Skip a shell that cannot fit before projecting any of its edges.
    let fits = |edge: u16, limit| edge.checked_mul(scale).is_some_and(|v| v <= limit);
    if !fits(bounds.right(), buf.width()) || !fits(bounds.bottom(), buf.height()) {
        return;
    }
    // Map each section separately. A single scale factor can shrink one
    // doorway by a cell or paint a panel across a walkable column.
    let x_edges = edges(bounds.width);
    let x = |i| bounds.x * scale + fit(i, scale, [0, 5, 26, 46, 67, 72], x_edges);
    let y = |i| {
        bounds.y * scale
            + fit(
                i,
                scale,
                [0, 36, 40, 84],
                [0, GLASS, GLASS + 1, bounds.height],
            )
    };
    let mut rect = |u: u16, v: u16, w: u16, h: u16, c: u32| {
        let [_, r, g, b] = c.to_be_bytes();
        for row in y(v)..y(v + h) {
            for col in x(u)..x(u + w) {
                buf.put_checked(col, row, Rgb { r, g, b });
            }
        }
    };
    const INK: u32 = 0x242335;
    const RAIL: u32 = 0x35485a;
    const BRASS: u32 = 0xd59a54;
    const GLINT: u32 = 0xffda8d;
    const WOOD: u32 = 0x85442f;
    // Bound rug and a lit brass sill across the doorway.
    rect(4, 35, 64, 46, INK);
    rect(5, 36, 62, 44, 0x682f43);
    rect(8, 39, 56, 37, BRASS);
    rect(9, 40, 54, 35, 0x873f48);
    for x in (12..60).step_by(6) {
        rect(x, 42, 2, 1, 0xcb7561);
    }
    rect(26, 35, 20, 2, GLINT);
    // Glazed panels on both sides of the door, an open centre.
    for x in [1, 46] {
        rect(x, 2, 25, 38, INK);
        rect(x + 1, 3, 23, 31, RAIL);
        rect(x + 2, 5, 21, 26, 0x537887);
        rect(x + 2, 6, 21, 9, 0x749eab);
        for i in 0..15 {
            rect(x + 3 + i, 21 - i, 2, 1, 0x91bbc0);
        }
        rect(x + 1, 4, 23, 1, 0xafc9c3);
        rect(x + 1, 31, 23, 2, BRASS);
        rect(x + 1, 34, 23, 5, RAIL);
    }
    rect(1, 1, 70, 5, INK);
    rect(2, 2, 68, 2, BRASS);
    rect(2, 2, 68, 1, GLINT);
    rect(26, 6, 20, 2, RAIL);
    for x in [23, 46] {
        rect(x, 6, 3, 34, INK);
        rect(x + 1, 6, 1, 33, BRASS);
    }
    // One framed landscape. One bookcase with uneven spines.
    rect(6, 11, 14, 12, INK);
    rect(7, 12, 12, 10, GLINT);
    rect(8, 13, 10, 8, 0x85bdd0);
    rect(14, 14, 2, 2, 0xffedb2);
    for i in 0..10 {
        let h = 1 + (i % 5).min(5 - i % 5);
        rect(8 + i, 21 - h, 1, h, 0x385f65);
    }
    rect(50, 12, 17, 25, INK);
    rect(51, 13, 15, 23, WOOD);
    for y in [15, 25] {
        rect(52, y, 13, 8, 0x462938);
        for (j, c) in [0xc44e4c, 0xe5b55a, 0x729e9c, 0x549378, 0xc57542, 0x9d7472]
            .into_iter()
            .enumerate()
        {
            let d = (j as u16 + y) % 3;
            rect(53 + j as u16 * 2, y + 1 + d, 1, 7 - d, c);
        }
        rect(51, y + 8, 15, 1, BRASS);
    }
    // Two side walls with narrow panes, cut low towards the viewer.
    for x in [0, 67] {
        rect(x, 3, 5, 81, INK);
        rect(x + 1, 4, 3, 79, RAIL);
        rect(x + 1, 6, 3, 67, 0x668c97);
        rect(x + 1, 4, 1, 68, 0xb9d9d2);
        for y in [14, 36, 58] {
            rect(x + 2, y, 2, 5, 0x96bfbd);
            rect(x, y + 8, 5, 2, RAIL);
        }
        rect(x, 72, 5, 3, BRASS);
        rect(x, 72, 5, 1, GLINT);
        rect(x + 1, 76, 3, 4, 0x4d6270);
    }
}
