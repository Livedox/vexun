pub fn fit_dimensions(src_w: u32, src_h: u32, max_size: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 || max_size == 0 {
        return (1, 1);
    }
    if src_w <= max_size && src_h <= max_size {
        return (src_w, src_h);
    }
    if src_w >= src_h {
        let dst_w = max_size;
        let dst_h = ((src_h as f64 / src_w as f64) * max_size as f64).round().max(1.0) as u32;
        (dst_w, dst_h)
    } else {
        let dst_h = max_size;
        let dst_w = ((src_w as f64 / src_h as f64) * max_size as f64).round().max(1.0) as u32;
        (dst_w, dst_h)
    }
}

pub fn fit_size(w0: u32, h0: u32, w: u32, h: u32) -> (u32, u32) {
    if w0 == 0 || h0 == 0 { return (w, h); }
    let scale = f64::min(w as f64 / w0 as f64, h as f64 / h0 as f64);
    (
        ((w0 as f64 * scale).round() as u32).max(1),
        ((h0 as f64 * scale).round() as u32).max(1),
    )
}
