//! Reading samples at any speed.

/// Moves on by `step`, going round the loop if there is one.
pub(crate) fn advance(position: f64, step: f64, data: &[i16], loop_start: Option<u32>) -> f64 {
    let position = position + step;
    let end = data.len() as f64;
    match loop_start {
        Some(start) if position >= end => {
            let start = f64::from(start);
            start + (position - end) % (end - start)
        }
        _ => position,
    }
}

/// Sample value in eight-bit units, or `None` past the end.
pub(crate) fn read_at(data: &[i16], loop_start: Option<u32>, reverse: bool, index: i64) -> f32 {
    let length = data.len() as i64;
    let index = match loop_start {
        _ if index < 0 => 0,
        Some(start) if index >= length => i64::from(start) + (index - length) % (length - i64::from(start)),
        None if index >= length => return 0.0,
        _ => index,
    };
    let index = if reverse { length - 1 - index } else { index };
    f32::from(data[index as usize]) / 256.0
}

/// Smooth value between samples, or `None` past the end.
pub(crate) fn cubic(data: &[i16], loop_start: Option<u32>, reverse: bool, position: f64) -> Option<f32> {
    if position >= data.len() as f64 {
        return None;
    }
    let index = position as i64;
    let t = (position - index as f64) as f32;
    let at = |offset| read_at(data, loop_start, reverse, index + offset);
    let (a, b, c, d) = (at(-1), at(0), at(1), at(2));
    let (m0, m1) = ((c - a) / 2.0, (d - b) / 2.0);
    let (t2, t3) = (t * t, t * t * t);
    Some(
        (2.0 * t3 - 3.0 * t2 + 1.0) * b
            + (t3 - 2.0 * t2 + t) * m0
            + (3.0 * t2 - 2.0 * t3) * c
            + (t3 - t2) * m1,
    )
}
