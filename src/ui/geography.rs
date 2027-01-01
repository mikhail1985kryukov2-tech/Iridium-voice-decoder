//! Embedded Natural Earth vectors. Decode once, cull whole chunks before
//! projecting vertices. The UI never requests map tiles or uploads positions.
use super::*;
use std::sync::OnceLock;

type Place = (u8, f32, f32, String);
struct Chunk {
    bounds: Rect,
    river: bool,
    coordinates: &'static [u8],
}
static WATER: OnceLock<Vec<Chunk>> = OnceLock::new();
static PLACES: OnceLock<Vec<Place>> = OnceLock::new();

fn water() -> &'static [Chunk] {
    WATER.get_or_init(|| {
        // See bench/make_map.py. All lengths are confined to compiled data.
        let mut data = &include_bytes!("../../assets/water.dat")[..];
        let mut result = Vec::new();
        while !data.is_empty() {
            let i32_at = |i| i32::from_le_bytes(data[i..i + 4].try_into().unwrap()) as f32 * 0.001;
            let u16_at = |i| u16::from_le_bytes(data[i..i + 2].try_into().unwrap());
            let min = pos2(i32_at(0), i32_at(4));
            let size = vec2(f32::from(u16_at(8)), f32::from(u16_at(10))) * 0.001;
            let word = u16_at(12);
            let (coordinates, tail) = data[14..].split_at(usize::from(word & 0x7fff) * 4);
            result.push(Chunk {
                bounds: Rect::from_min_size(min, size),
                river: word & 0x8000 != 0,
                coordinates,
            });
            data = tail;
        }
        result
    })
}
fn places() -> &'static [Place] {
    PLACES.get_or_init(|| {
        serde_json::from_str(include_str!("../../assets/places.json")).expect("built-in places")
    })
}

pub(super) fn detail(p: &Painter, view: Rect, zoom: u8, project: impl Fn(f32, f32) -> Pos2) {
    for chunk in water() {
        if !chunk.bounds.intersects(view) {
            continue;
        }
        let origin = chunk.bounds.min;
        let points = chunk
            .coordinates
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&[a, b, c, d]| {
                project(
                    origin.x + f32::from(u16::from_le_bytes([a, b])) * 0.001,
                    origin.y + f32::from(u16::from_le_bytes([c, d])) * 0.001,
                )
            })
            .collect();
        let style = if chunk.river {
            Stroke::new(1.0_f32, Color32::from_rgb(50, 96, 134))
        } else {
            Stroke::new(1.4_f32, Color32::from_rgb(92, 147, 178))
        };
        p.add(Shape::line(points, style));
    }
    let area = p.clip_rect().shrink2(vec2(5., 25.));
    let mut occupied: Vec<Rect> = Vec::new();
    for (rank, x, y, name) in places() {
        if *rank > zoom.saturating_add(2) {
            break;
        }
        if !view.contains(pos2(*x, *y)) {
            continue;
        }
        let at = project(*x, *y);
        let label = p.layout_no_wrap(name.clone(), FontId::proportional(12.), DIM);
        let offset = at + vec2(6., -label.size().y * 0.5);
        let rect = Rect::from_min_size(offset, label.size()).expand(3.);
        if !area.contains_rect(rect) || occupied.iter().any(|r| r.intersects(rect)) {
            continue;
        }
        occupied.push(rect.expand(5.));
        p.circle_filled(at, 2., DIM);
        p.rect_filled(rect, 2., BASE.gamma_multiply(0.82));
        p.galley(offset, label, DIM);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn embedded_map_chunks_and_labels() {
        assert!(water().len() > 10_000);
        for c in water() {
            assert!((8..=256).contains(&c.coordinates.len()));
            assert!(c.coordinates.len().is_multiple_of(4));
            assert!(c.bounds.min.x >= -180.01 && c.bounds.max.x <= 180.01);
            assert!(c.bounds.min.y >= -90.01 && c.bounds.max.y <= 90.01);
        }
        assert!(places().len() > 7000 && places().is_sorted_by_key(|r| r.0));
        assert!(places()
            .iter()
            .all(|(_, x, y, name)| x.abs() <= 180. && y.abs() <= 90. && !name.is_empty()));
    }
}
