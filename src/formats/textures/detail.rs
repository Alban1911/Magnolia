//! How much detail a texture has that half its size cannot show.

use super::decode::decode_top_level;
use rayon::prelude::*;

/// What a texture loses at half its size: how far the pixels of its largest level are from the mean of the
/// two by two pixels they are in, squared, on average over all channels (in 256ths). `None` for a format this
/// module cannot decode.
pub fn detail_lost_by_halving(data: &[u8]) -> Option<u64> {
    let (w, h, px) = decode_top_level(data).ok()?;
    if w < 2 || h < 2 {
        return None;
    }
    let of_rows = |rows: &[u8]| -> u64 {
        let (top, bottom) = rows.split_at(w * 4);
        let squares = top.chunks_exact(8).zip(bottom.chunks_exact(8)).map(|(a, b)| -> u64 {
            (0..4)
                .map(|c| {
                    let v = [a[c], a[c + 4], b[c], b[c + 4]].map(u64::from);
                    // Four times the variance: the sum of the squares less the square of the sum over four.
                    4 * v.iter().map(|x| x * x).sum::<u64>() - v.iter().sum::<u64>().pow(2)
                })
                .sum()
        });
        squares.sum()
    };
    let sum: u64 = px.par_chunks_exact(w * 8).map(of_rows).sum();
    let values = (w / 2) as u64 * (h / 2) as u64 * 16;
    Some(sum * 64 / values)
}
