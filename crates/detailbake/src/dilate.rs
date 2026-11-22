//! Dilation of the baked charts into the empty texels around them.

use super::*;

/// Grows the baked charts outward so mips and filtering never read empty texels.
/// `rm` (RMAOS) is dilated with them when there is one.
pub(crate) fn dilate(alb: &mut [[f32; 4]], nrm: &mut [[f32; 4]], mut rm: Option<&mut [[f32; 4]]>, w: usize, h: usize) {
    let mut valid: Vec<bool> = alb.iter().map(|q| q[3] > 0.0).collect();
    for _ in 0..64 {
        let mut next = valid.clone();
        let mut grew = false;
        for y in 0..h {
            for x in 0..w {
                if valid[y * w + x] {
                    continue;
                }
                let (mut a, mut n, mut c, mut r) = ([0.0f32; 3], Vec3::ZERO, 0.0f32, [0.0f32; 4]);
                for (dx, dy) in [(-1i32, 0i32), (1, 0), (0, -1), (0, 1), (-1, -1), (1, 1), (-1, 1), (1, -1)] {
                    let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                    if nx < 0 || ny < 0 || nx >= w as i32 || ny >= h as i32 {
                        continue;
                    }
                    let j = ny as usize * w + nx as usize;
                    if valid[j] {
                        for k in 0..3 {
                            a[k] += alb[j][k];
                        }
                        n += Vec3::new(nrm[j][0], nrm[j][1], nrm[j][2]);
                        if let Some(rm) = rm.as_deref() {
                            for k in 0..4 {
                                r[k] += rm[j][k];
                            }
                        }
                        c += 1.0;
                    }
                }
                if c > 0.0 {
                    let i = y * w + x;
                    alb[i] = [a[0] / c, a[1] / c, a[2] / c, 1.0];
                    let nn = n.normalize_or(Vec3::Z);
                    nrm[i] = [nn.x, nn.y, nn.z, 1.0];
                    if let Some(rm) = rm.as_deref_mut() {
                        rm[i] = r.map(|v| v / c);
                    }
                    next[i] = true;
                    grew = true;
                }
            }
        }
        valid = next;
        if !grew {
            break;
        }
    }
    // Whatever stays empty (no chart within 64 texels) gets the mean colour and a flat normal.
    let filled: Vec<&[f32; 4]> = alb.iter().zip(&valid).filter(|(_, v)| **v).map(|(q, _)| q).collect();
    let n = filled.len().max(1) as f32;
    let mean = filled.iter().fold([0.0f32; 3], |m, q| [m[0] + q[0] / n, m[1] + q[1] / n, m[2] + q[2] / n]);
    for (i, v) in valid.iter().enumerate() {
        if !v {
            alb[i] = [mean[0], mean[1], mean[2], 1.0];
            nrm[i] = [0.0, 0.0, 1.0, 1.0];
            if let Some(rm) = rm.as_deref_mut() {
                rm[i] = DEFAULT_RMAOS;
            }
        }
    }
}
