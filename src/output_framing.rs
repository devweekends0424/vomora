//! Shared framing when an output is set to follow the stage.

/// Center the largest viewport with the source aspect ratio inside a fixed
/// output. Do not rescale/stretch the camera's horizontal field of view.
pub(super) fn fit_viewport(source: [u32; 2], target: [u32; 2]) -> Option<([u32; 2], [u32; 2])> {
    let [w, h] = source.map(u64::from);
    let [tw, th] = target.map(u64::from);
    if w == 0 || h == 0 || tw == 0 || th == 0 {
        return None;
    }
    let [fit_w, fit_h] = if tw * h <= th * w {
        [tw, (tw * h).div_euclid(w).clamp(1, th)]
    } else {
        [(th * w).div_euclid(h).clamp(1, tw), th]
    };
    let size = [fit_w as u32, fit_h as u32];
    let offset = [(target[0] - size[0]) / 2, (target[1] - size[1]) / 2];
    Some((offset, size))
}

/// Largest centered crop inside source, not a viewport for letterboxing.
/// Return [kept width, kept height], [left, top], and [right, bottom].
pub(super) fn centered_crop(
    source: [u32; 2],
    ratio: [u32; 2],
) -> Option<([u32; 2], [u32; 2], [u32; 2])> {
    let (before, size) = fit_viewport(ratio, source)?;
    let after = [
        source[0] - size[0] - before[0],
        source[1] - size[1] - before[1],
    ];
    Some((size, before, after))
}

#[cfg(test)]
mod tests {
    use super::fit_viewport;

    #[test]
    fn same_aspect_fills_target_and_invalid_input_is_absent() {
        assert_eq!(
            fit_viewport([1920, 1080], [1280, 720]),
            Some(([0, 0], [1280, 720]))
        );
        assert_eq!(fit_viewport([0, 720], [1280, 720]), None);
        assert_eq!(fit_viewport([1, 1], [0, 720]), None);
    }

    #[test]
    fn v0594_odd_fit_and_crop_bars_never_differ_by_more_than_one_pixel() {
        use super::centered_crop;
        let mut cases = 0;
        for sw in 1..=16 {
            for sh in 1..=16 {
                for tw in 1..=16 {
                    for th in 1..=16 {
                        let source = [sw, sh];
                        let target = [tw, th];
                        let (before, size) = fit_viewport(source, target).unwrap();
                        let (cropped, left, right) = centered_crop(target, source).unwrap();
                        assert_eq!((cropped, left), (size, before));
                        for axis in 0..2 {
                            assert!(size[axis] > 0 && size[axis] <= target[axis]);
                            assert_eq!(before[axis] + size[axis] + right[axis], target[axis]);
                            assert!(before[axis].abs_diff(right[axis]) <= 1);
                            if (target[axis] - size[axis]) % 2 == 0 {
                                assert_eq!(before[axis], right[axis]);
                            }
                        }
                        assert!(size[0] == tw || size[1] == th);
                        cases += 1;
                    }
                }
            }
        }
        assert_eq!(cases, 65_536);
    }

    #[test]
    fn v0595_extreme_ratios_and_zero_dimensions_stay_bounded() {
        use super::centered_crop;
        let max = u32::MAX;
        let pairs = [
            ([max, 1], [1, max]),
            ([1, max], [max, 1]),
            ([max, max], [1, max]),
            ([max, max], [max, 1]),
            ([max, 1], [max, max]),
            ([1, max], [max, max]),
            ([max, max - 1], [max - 1, max]),
            ([2, 999_999], [333, 7]),
            ([8192, 1], [13, 17]),
            ([1, 8192], [33, 2]),
            ([1, 1], [max, max]),
            ([max, max], [1, 1]),
            ([0, 1], [1, max]),
            ([1, 0], [max, 1]),
            ([max, max], [0, 1]),
            ([max, max], [1, 0]),
            ([0, 0], [0, 0]),
        ];
        for (source, target) in pairs {
            let fit = fit_viewport(source, target);
            let crop = centered_crop(target, source);
            if source.contains(&0) || target.contains(&0) {
                assert_eq!((fit, crop), (None, None));
                continue;
            }
            let (offset, size) = fit.unwrap();
            let (kept, before, after) = crop.unwrap();
            assert_eq!((kept, before), (size, offset));
            for axis in 0..2 {
                assert!(size[axis] > 0 && offset[axis] <= target[axis] - size[axis]);
                assert_eq!(before[axis] + size[axis] + after[axis], target[axis]);
                assert!(before[axis].abs_diff(after[axis]) <= 1);
            }
        }
    }

    #[test]
    fn portrait_letterbox_and_wider_stage_never_crop() {
        assert_eq!(
            fit_viewport([720, 1280], [1280, 720]),
            Some(([437, 0], [405, 720]))
        );
        assert_eq!(
            fit_viewport([2560, 1080], [1280, 720]),
            Some(([0, 90], [1280, 540]))
        );
        let max = u32::MAX;
        assert_eq!(
            fit_viewport([max, max], [max, max]),
            Some(([0, 0], [max, max]))
        );
    }
}
