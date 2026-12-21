//! Delta debugging (Zeller and Hildebrandt, "Simplifying and Isolating Failure-Inducing Input", 2002): ddmin finds a
//! 1-minimal subset of a failing sequence that still fails, removing one item from it makes the failure go. `x86sim
//! flow shrink` runs it over a flow's steps (flow.rs); this module knows nothing of phones: the test is a closure, so
//! the unit tests below drive it with made-up failures.
//!
//! Items are indices 0..n into the caller's sequence; a subset keeps their order. The test is asked about each subset
//! once (results are cached by subset), never about the whole sequence (the caller has seen it fail) or the empty one.
use anyhow::Result;
use std::collections::HashMap;

/// What [`ddmin`] found
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shrunk {
    /// the indices of the smallest failing subset found, in order
    pub keep: Vec<usize>,
    /// how many times the test ran (cache hits not counted)
    pub tries: usize,
    /// how many subsets came from the cache instead
    pub cached: usize,
    /// true: `keep` is 1-minimal (every subset with one item fewer that ddmin's last round tried passed); false: the
    /// try limit stopped it first, and `keep` is only the smallest failing subset found so far
    pub minimal: bool,
}

/// The smallest failing subset of `0..n` ddmin finds, `test` answering whether a subset still fails (true) or not
/// (false; an error stops the search and is returned). At most `max_tries` runs of `test`.
pub fn ddmin(n: usize, max_tries: usize, mut test: impl FnMut(&[usize]) -> Result<bool>) -> Result<Shrunk> {
    let mut cache: HashMap<Vec<usize>, bool> = HashMap::new();
    let (mut tries, mut cached) = (0, 0);
    let mut c: Vec<usize> = (0..n).collect();
    let mut parts = 2;
    // asks about one subset: cached, else run (None: out of tries)
    let mut fails = |s: &[usize], tries: &mut usize, cached: &mut usize| -> Result<Option<bool>> {
        if let Some(&f) = cache.get(s) {
            *cached += 1;
            return Ok(Some(f));
        }
        if *tries >= max_tries {
            return Ok(None);
        }
        *tries += 1;
        let f = test(s)?;
        cache.insert(s.to_vec(), f);
        Ok(Some(f))
    };
    while c.len() >= 2 {
        let chunks = split(&c, parts);
        let mut next: Option<(Vec<usize>, usize)> = None;
        // reduce to a subset
        for d in &chunks {
            match fails(d, &mut tries, &mut cached)? {
                Some(true) => {
                    next = Some((d.clone(), 2));
                    break;
                }
                Some(false) => {}
                None => return Ok(Shrunk { keep: c, tries, cached, minimal: false }),
            }
        }
        // reduce to a complement (with two parts, the complements are the subsets just tried)
        if next.is_none() && chunks.len() > 2 {
            for i in 0..chunks.len() {
                let rest: Vec<usize> = chunks.iter().enumerate().filter(|(j, _)| *j != i).flat_map(|(_, d)| d.iter().copied()).collect();
                match fails(&rest, &mut tries, &mut cached)? {
                    Some(true) => {
                        next = Some((rest, (parts - 1).max(2)));
                        break;
                    }
                    Some(false) => {}
                    None => return Ok(Shrunk { keep: c, tries, cached, minimal: false }),
                }
            }
        }
        match next {
            Some((s, p)) => {
                c = s;
                parts = p;
            }
            // finer: twice the parts, at most one item each; at one item each nothing smaller fails: 1-minimal
            None if parts < c.len() => parts = (parts * 2).min(c.len()),
            None => break,
        }
    }
    Ok(Shrunk { keep: c, tries, cached, minimal: true })
}

/// `c` in `parts` runs of nearly equal length (the first ones one longer), in order
fn split(c: &[usize], parts: usize) -> Vec<Vec<usize>> {
    let parts = parts.clamp(1, c.len().max(1));
    let (base, extra) = (c.len() / parts, c.len() % parts);
    let mut out = Vec::with_capacity(parts);
    let mut at = 0;
    for i in 0..parts {
        let len = base + usize::from(i < extra);
        out.push(c[at..at + len].to_vec());
        at += len;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// ddmin with a test that fails when `f` says so, checking that no subset is asked twice, nor the whole or empty set
    fn run(n: usize, max: usize, f: impl Fn(&[usize]) -> bool) -> Shrunk {
        let mut asked: HashSet<Vec<usize>> = HashSet::new();
        ddmin(n, max, |s| {
            assert!(!s.is_empty() && s.len() < n, "asked about {s:?}");
            assert!(s.windows(2).all(|w| w[0] < w[1]), "out of order: {s:?}");
            assert!(asked.insert(s.to_vec()), "asked twice: {s:?}");
            Ok(f(s))
        })
        .unwrap()
    }

    /// Removing any one item of `keep` makes `f` pass
    fn one_minimal(keep: &[usize], f: impl Fn(&[usize]) -> bool) -> bool {
        (0..keep.len()).all(|i| {
            let s: Vec<usize> = keep.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, x)| *x).collect();
            !f(&s)
        })
    }

    #[test]
    fn two_of_ten() {
        let f = |s: &[usize]| s.contains(&3) && s.contains(&7);
        let r = run(10, 1000, f);
        assert_eq!(r.keep, vec![3, 7]);
        assert!(r.minimal && one_minimal(&r.keep, f));
    }

    #[test]
    fn one_item() {
        let r = run(10, 1000, |s| s.contains(&5));
        assert_eq!(r.keep, vec![5]);
        assert!(r.minimal);
    }

    #[test]
    fn every_item_needed() {
        let r = run(5, 1000, |s| s.len() == 5);
        assert_eq!(r.keep, vec![0, 1, 2, 3, 4]);
        assert!(r.minimal);
    }

    #[test]
    fn adjacent_pair_at_the_end() {
        let f = |s: &[usize]| s.contains(&10) && s.contains(&11);
        let r = run(12, 1000, f);
        assert_eq!(r.keep, vec![10, 11]);
    }

    #[test]
    fn either_cause_gives_a_one_minimal_answer() {
        let f = |s: &[usize]| (s.contains(&2) && s.contains(&8)) || s.contains(&4);
        let r = run(10, 1000, f);
        assert!(r.keep == vec![4] || r.keep == vec![2, 8], "{:?}", r.keep);
        assert!(one_minimal(&r.keep, f));
    }

    #[test]
    fn order_dependent_failure() {
        // fails when step 1 runs before step 6 (both kept: subsets keep their order)
        let f = |s: &[usize]| s.iter().position(|x| *x == 1).zip(s.iter().position(|x| *x == 6)).is_some_and(|(a, b)| a < b);
        let r = run(9, 1000, f);
        assert_eq!(r.keep, vec![1, 6]);
    }

    #[test]
    fn three_scattered_of_forty() {
        let f = |s: &[usize]| [0, 19, 39].iter().all(|x| s.contains(x));
        let r = run(40, 1000, f);
        assert_eq!(r.keep, vec![0, 19, 39]);
        assert!(r.minimal);
    }

    #[test]
    fn try_limit_stops_with_the_best_so_far() {
        let f = |s: &[usize]| s.contains(&3) && s.contains(&7);
        let r = run(10, 3, f);
        assert_eq!(r.tries, 3);
        assert!(!r.minimal);
        assert!(f(&r.keep) || r.keep.len() == 10, "{:?} must still fail", r.keep);
    }

    #[test]
    fn cache_answers_repeats() {
        let mut runs = 0;
        let r = ddmin(10, 1000, |s| {
            runs += 1;
            Ok(s.contains(&3) && s.contains(&7))
        })
        .unwrap();
        assert_eq!(r.tries, runs);
    }

    #[test]
    fn an_error_stops_the_search() {
        let e = ddmin(10, 1000, |_| anyhow::bail!("phone gone")).unwrap_err();
        assert_eq!(e.to_string(), "phone gone");
    }

    #[test]
    fn tiny_inputs() {
        assert_eq!(run(1, 10, |_| true).keep, vec![0]);
        assert_eq!(run(0, 10, |_| true).keep, Vec::<usize>::new());
        assert_eq!(run(2, 10, |s| s.contains(&1)).keep, vec![1]);
    }

    #[test]
    fn splits_in_order() {
        assert_eq!(split(&[0, 1, 2, 3, 4], 2), vec![vec![0, 1, 2], vec![3, 4]]);
        assert_eq!(split(&[0, 1, 2], 3), vec![vec![0], vec![1], vec![2]]);
        assert_eq!(split(&[5, 9], 4), vec![vec![5], vec![9]]);
    }
}
