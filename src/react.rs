//! Finds what the `react` tool watches for in a picture of the screen.

/// Blue, green, red and an unused byte per pixel, `width` pixels per row.
pub struct Picture {
    pub px: Vec<u8>,
    pub width: usize,
}

impl Picture {
    pub fn colour(&self, x: usize, y: usize) -> Option<[u8; 3]> {
        let p = self.px.get((y * self.width + x) * 4..)?.get(..3)?;
        (x < self.width).then_some([p[2], p[1], p[0]])
    }

    /// The largest patch that is close to `colour`: its size in pixels, and a point inside it near its middle.
    pub fn find(&self, colour: [u8; 3], tolerance: u8) -> Option<(usize, usize, usize)> {
        let w = self.width.max(1);
        let mut open: Vec<bool> = self.px.chunks_exact(4).map(|p| (0..3).all(|i| p[2 - i].abs_diff(colour[i]) <= tolerance)).collect();
        let mut best: Vec<usize> = vec![];
        for start in 0..open.len() {
            if !open[start] {
                continue;
            }
            open[start] = false;
            let (mut patch, mut next) = (vec![start], 0);
            while let Some(&i) = patch.get(next) {
                next += 1;
                let x = i % w;
                for (near, ok) in [(i.wrapping_sub(1), x > 0), (i + 1, x + 1 < w), (i.wrapping_sub(w), i >= w), (i + w, true)] {
                    if ok && open.get(near) == Some(&true) {
                        open[near] = false;
                        patch.push(near);
                    }
                }
            }
            if patch.len() > best.len() {
                best = patch;
            }
        }
        let n = best.len();
        let (sx, sy) = best.iter().fold((0, 0), |(a, b), i| (a + i % w, b + i / w));
        // The middle of a ring is not part of it, so take the nearest spot that is.
        best.iter().map(|i| (i % w, i / w)).min_by_key(|(x, y)| (x * n).abs_diff(sx).pow(2) + (y * n).abs_diff(sy).pow(2)).map(|(x, y)| (n, x, y))
    }

    /// How much of a part (left, top, width, height) is close to `colour`, from 0 to 1.
    pub fn share(&self, colour: [u8; 3], tolerance: u8, [l, t, w, h]: [usize; 4]) -> f32 {
        let near = |x, y| self.colour(x, y).is_some_and(|c| (0..3).all(|i| c[i].abs_diff(colour[i]) <= tolerance));
        let n = (t..t + h).flat_map(|y| (l..l + w).map(move |x| (x, y))).filter(|&(x, y)| near(x, y)).count();
        n as f32 / (w * h).max(1) as f32
    }

    /// True if more than one pixel in fifty looks different.
    pub fn changed(&self, other: &Picture) -> bool {
        let differ = self.px.chunks_exact(4).zip(other.px.chunks_exact(4)).filter(|(p, q)| (0..3).any(|i| p[i].abs_diff(q[i]) > 24)).count();
        self.px.len() != other.px.len() || differ * 4 * 50 > self.px.len()
    }
}

/// Reads a colour such as #ff8800.
pub fn hex(s: &str) -> Option<[u8; 3]> {
    let s = s.trim().trim_start_matches('#');
    let n = u32::from_str_radix(s, 16).ok().filter(|_| s.len() == 6)?;
    Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(width: usize, height: usize, patches: &[(usize, usize, usize, usize)]) -> Picture {
        let mut px = vec![0u8; width * height * 4];
        for &(l, t, r, b) in patches {
            for y in t..b {
                for x in l..r {
                    px[(y * width + x) * 4 + 2] = 250;
                }
            }
        }
        Picture { px, width }
    }

    #[test]
    fn finds_the_largest_patch() {
        // Two targets: it picks one and never the empty space between them.
        let p = picture(100, 50, &[(2, 2, 8, 8), (70, 20, 90, 40)]);
        let (n, x, y) = p.find([255, 0, 0], 20).unwrap();
        assert_eq!(n, 400);
        assert!((78..=81).contains(&x) && (28..=31).contains(&y));
        assert!(p.find([0, 255, 0], 20).is_none());
        assert_eq!(p.colour(80, 30), Some([250, 0, 0]));
        assert_eq!(p.colour(100, 30), None);
        // Patches do not join from the end of one row to the start of the next.
        assert_eq!(picture(10, 4, &[(9, 0, 10, 1), (0, 1, 1, 2)]).find([250, 0, 0], 5).unwrap().0, 1);
    }

    #[test]
    fn notices_changes_and_reads_colours() {
        let (a, b, c) = (picture(100, 50, &[]), picture(100, 50, &[(0, 0, 5, 5)]), picture(100, 50, &[(0, 0, 20, 20)]));
        assert!(!a.changed(&b) && a.changed(&c));
        assert_eq!(hex("#ff8800"), Some([255, 136, 0]));
        assert_eq!(hex("red"), None);
    }
}
