//! 録画の色の変換(BGRA → NV12、BT.709、16〜235)。Windows の録画で使う。
//!
//! ★**OS の変換に任せない。** Media Foundation は RGB のまま渡しても変換を挟むが、
//!   BT.601 か 709 か、色の位置をどこに取るかが、間に入る部品しだいになる。

/// 係数は 16bit の固定小数。色差は R+G+B の和が 0 になるように丸めてある(無彩色に色を付けない)
const Y: [i32; 3] = [11966, 40254, 4064];
const CB: [i32; 3] = [-6596, -22189, 28785];
const CR: [i32; 3] = [28785, -26145, -2640];

/// `bgra`(1行 `stride` バイト)を `out` に書く。幅と高さは偶数。`out` は w*h*3/2 バイト。
///
/// 色差は2行の平均で、横は偶数の列を中心に 1:2:1 で混ぜる(H.264 / HEVC の決まりの
/// 位置。2×2 の平均だと、色が横に 1/4 ドットずれる)
pub fn convert(bgra: &[u8], stride: usize, w: usize, h: usize, out: &mut [u8]) {
    let (luma, chroma) = out[..w * h * 3 / 2].split_at_mut(w * h);
    // 2行ぶんの和。両端は同じ値を1つ足しておき、端の列も同じ式で済ませる
    let mut sum = vec![[0i32; 3]; w + 2];
    for ((y2, uv), rows) in luma.chunks_exact_mut(w * 2)
        .zip(chroma.chunks_exact_mut(w))
        .zip(bgra.chunks(stride * 2))
    {
        let (a, b) = (&rows[..w * 4], &rows[stride..][..w * 4]);
        let (ya, yb) = y2.split_at_mut(w);
        for (row, y) in [(a, ya), (b, yb)] {
            for (p, y) in row.chunks_exact(4).zip(y) {
                let v = Y[0] * p[2] as i32 + Y[1] * p[1] as i32 + Y[2] * p[0] as i32;
                *y = ((v + (16 << 16) + (1 << 15)) >> 16) as u8;
            }
        }
        for ((p, q), s) in a.chunks_exact(4).zip(b.chunks_exact(4)).zip(&mut sum[1..]) {
            *s = [p[2] as i32 + q[2] as i32, p[1] as i32 + q[1] as i32, p[0] as i32 + q[0] as i32];
        }
        sum[0] = sum[1];
        for (x, uv) in uv.chunks_exact_mut(2).enumerate() {
            let s = &sum[x * 2..x * 2 + 3];
            let c = [0, 1, 2].map(|i| s[0][i] + 2 * s[1][i] + s[2][i]); // 8倍
            for (k, uv) in [CB, CR].iter().zip(uv) {
                let v = k[0] * c[0] + k[1] * c[1] + k[2] * c[2];
                *uv = ((v + (128 << 19) + (1 << 18)) >> 19) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(b: u8, g: u8, r: u8) -> [u8; 3] {
        // 行の後ろに余りがあっても読まない
        let (w, h, stride) = (8, 4, 40);
        let mut px = vec![99u8; stride * h];
        for row in px.chunks_exact_mut(stride) {
            for p in row[..w * 4].chunks_exact_mut(4) {
                p.copy_from_slice(&[b, g, r, 255]);
            }
        }
        let mut out = vec![0; w * h * 3 / 2];
        convert(&px, stride, w, h, &mut out);
        assert!(out[..w * h].iter().all(|v| *v == out[0]));
        assert!(out[w * h..].chunks(2).all(|c| c == &out[w * h..][..2]));
        [out[0], out[w * h], out[w * h + 1]]
    }

    /// BT.709 の決まった値(カラーバー)
    #[test]
    fn known_colors() {
        assert_eq!(flat(0, 0, 0), [16, 128, 128]);
        assert_eq!(flat(255, 255, 255), [235, 128, 128]);
        assert_eq!(flat(128, 128, 128), [126, 128, 128]);
        assert_eq!(flat(0, 0, 255), [63, 102, 240]);
        assert_eq!(flat(0, 255, 0), [173, 42, 26]);
        assert_eq!(flat(255, 0, 0), [32, 240, 118]);
    }
}
