/// Shared artwork for the window and Windows Explorer.
pub fn pixels() -> Vec<u8> {
    let mut rgba = Vec::with_capacity(64 * 64 * 4);
    for y in 0i32..64 {
        for x in 0i32..64 {
            let peaks = [10, 20, 34, 48, 22, 32, 14];
            let j = (x - 9) / 7;
            let bar = x >= 9
                && (0..7).contains(&j)
                && (x - 9) % 7 < 4
                && (2 * y - 64).abs() < peaks[j as usize];
            let dx = (x - 12).min(51 - x).min(0);
            let dy = (y - 12).min(51 - y).min(0);
            let c = if bar {
                [69, 225, 199, 255]
            } else if dx * dx + dy * dy > 144 {
                [0, 0, 0, 0]
            } else {
                [17, 26, 39, 255]
            };
            rgba.extend(c);
        }
    }
    rgba
}
