/// Shared point-of-control and 70% value-area expansion.

#[derive(Debug, Clone, Copy)]
pub struct ValueArea {
    pub poc_index: usize,
    pub vah_index: usize,
    pub val_index: usize,
    pub covered: f64,
}

/// `levels` must be sorted by price ascending. `weights[i]` is volume or TPO count.
pub fn value_area(weights: &[f64], fraction: f64) -> Option<ValueArea> {
    if weights.is_empty() {
        return None;
    }
    let total: f64 = weights.iter().sum();
    if total <= 0.0 {
        return None;
    }

    let mid = (weights.len() - 1) as f64 / 2.0;
    let mut poc = 0usize;
    for (i, w) in weights.iter().enumerate() {
        if *w > weights[poc] + f64::EPSILON
            || ((*w - weights[poc]).abs() <= f64::EPSILON
                && (i as f64 - mid).abs() < (poc as f64 - mid).abs())
        {
            poc = i;
        }
    }

    let target = total * fraction;
    let mut lo = poc;
    let mut hi = poc;
    let mut covered = weights[poc];

    while covered + f64::EPSILON < target && (lo > 0 || hi + 1 < weights.len()) {
        let up = if hi + 1 < weights.len() {
            weights[hi + 1]
        } else {
            -1.0
        };
        let down = if lo > 0 { weights[lo - 1] } else { -1.0 };
        if up > down {
            hi += 1;
            covered += weights[hi];
        } else if down > up {
            lo -= 1;
            covered += weights[lo];
        } else if up >= 0.0 && down >= 0.0 {
            // Tie: include both adjacent ticks so the area stays symmetric.
            hi += 1;
            lo -= 1;
            covered += weights[hi] + weights[lo];
        } else if up >= 0.0 {
            hi += 1;
            covered += weights[hi];
        } else {
            lo -= 1;
            covered += weights[lo];
        }
    }

    Some(ValueArea {
        poc_index: poc,
        vah_index: hi,
        val_index: lo,
        covered,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poc_and_seventy_percent_value_area() {
        // prices 10..=16
        let weights = [5.0, 10.0, 20.0, 40.0, 15.0, 8.0, 2.0];
        let va = value_area(&weights, 0.70).unwrap();
        assert_eq!(va.poc_index, 3);
        let total: f64 = weights.iter().sum();
        assert!(va.covered + 1e-9 >= total * 0.70);
        assert!(va.val_index <= va.poc_index && va.poc_index <= va.vah_index);
        // Expanding from 40: next up 15 vs down 20 → take down first.
        assert_eq!(va.val_index, 2);
    }

    #[test]
    fn empty_profile_returns_none() {
        assert!(value_area(&[], 0.7).is_none());
        assert!(value_area(&[0.0, 0.0], 0.7).is_none());
    }
}
