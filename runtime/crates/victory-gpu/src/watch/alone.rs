use std::collections::BTreeMap;

/// Keep requests in their original order. Only an earlier *single* request
/// that contains a range can remove it. Adjacent or overlapping requests
/// must not be joined: the kernel can refuse either request independently.
pub(super) fn requests(ranges: impl IntoIterator<Item = (usize, usize)>) -> Vec<(usize, usize)> {
    const SMALL: usize = 128;
    let mut ranges = ranges.into_iter();
    let mut requests = Vec::new();
    for (first, last) in ranges.by_ref() {
        if !requests.iter().any(|&(start, end)| start <= first && last <= end) {
            requests.push((first, last));
            if requests.len() == SMALL {
                break;
            }
        }
    }
    let Some(next) = ranges.next() else {
        return requests;
    };

    // Among previous requests, keep only maximal ranges. Both their starts
    // and ends increase, so a single predecessor answers containment.
    let mut maximal = BTreeMap::new();
    for &(first, last) in &requests {
        insert(&mut maximal, first, last);
    }
    for (first, last) in std::iter::once(next).chain(ranges) {
        if insert(&mut maximal, first, last) {
            requests.push((first, last));
        }
    }
    requests
}

fn insert(maximal: &mut BTreeMap<usize, usize>, first: usize, last: usize) -> bool {
    if maximal.range(..=first).next_back().is_some_and(|(_, &end)| end >= last) {
        return false;
    }
    while let Some((&start, &end)) = maximal.range(first..).next() {
        if end > last {
            break;
        }
        maximal.remove(&start);
    }
    maximal.insert(first, last);
    true
}

#[cfg(test)]
mod tests {
    use super::requests;

    #[test]
    fn keeps_order_and_does_not_join_requests() {
        let input = [(1, 4), (4, 7), (2, 6), (2, 4), (1, 8), (2, 7)];
        assert_eq!(requests(input), [(1, 4), (4, 7), (2, 6), (1, 8)]);
    }

    #[test]
    fn matches_the_original_scan_across_sparse_and_nested_ranges() {
        let mut seed = 371_u64;
        let mut next = |modulus: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 32) as usize % modulus
        };
        for size in [0, 1, 31, 128, 129, 256, 1_000] {
            for distance in [2, 17, 1024] {
                for _ in 0..20 {
                    let input: Vec<_> = (0..size)
                        .map(|_| {
                            let first = next(size + 1) * distance;
                            (first, first + 1 + next(32))
                        })
                        .collect();
                    let mut expected = Vec::new();
                    for &(first, last) in &input {
                        if !expected.iter().any(|&(a, b)| a <= first && last <= b) {
                            expected.push((first, last));
                        }
                    }
                    assert_eq!(requests(input), expected);
                }
            }
        }
    }
}
