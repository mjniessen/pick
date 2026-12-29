//! Single-pass sampling for inputs too large to hold in memory.
use rand::{Rng, seq::SliceRandom};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashSet, hash_map::RandomState};
use std::hash::BuildHasher;
use std::io::{self, BufRead};
use std::rc::Rc;

/// Reuse one buffer, with exactly the same line-ending behavior as BufRead::lines.
fn next_line(reader: &mut impl BufRead, line: &mut String) -> io::Result<bool> {
    line.clear();
    if reader.read_line(line)? == 0 {
        return Ok(false);
    }
    if line.ends_with('\n') {
        line.pop();
        if line.ends_with('\r') {
            line.pop();
        }
    }
    Ok(true)
}

/// Schedule the next replacement of one independent size-one reservoir.
/// After accepting line t, the probability of no replacement through m is t/m.
/// Inverting that survival function gives floor(t/U)+1 for U uniform in (0,1].
/// A 64-bit random fraction and u128 arithmetic avoid floating-point rounding
/// and integer overflow, including for large line indices.
fn next_replacement(t: u64, rng: &mut impl Rng) -> Option<u64> {
    let numerator = u128::from(t) * u128::from(u64::MAX);
    let u = u128::from(rng.gen_range(1..=u64::MAX));
    u64::try_from(numerator / u + 1).ok()
}

fn repeat(mut reader: impl BufRead, count: usize, rng: &mut impl Rng) -> io::Result<Vec<Rc<str>>> {
    let mut line = String::new();
    if !next_line(&mut reader, &mut line)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "input contains no lines",
        ));
    }
    // All slots initially select line 1. Share the allocation when several
    // slots select the same occurrence, even for very long lines.
    let mut slots = vec![Rc::<str>::from(line.as_str()); count];
    let mut scheduled = BinaryHeap::from(
        (0..count)
            .filter_map(|slot| next_replacement(1, rng).map(|next| Reverse((next, slot))))
            .collect::<Vec<_>>(),
    );
    let mut seen = 1u64;
    while next_line(&mut reader, &mut line)? {
        seen = seen
            .checked_add(1)
            .ok_or_else(|| io::Error::other("too many input lines"))?;
        if scheduled
            .peek()
            .is_some_and(|Reverse((next, _))| *next == seen)
        {
            let selected = Rc::<str>::from(line.as_str());
            // Process only scheduled replacements, not every slot on every line.
            while scheduled
                .peek()
                .is_some_and(|Reverse((next, _))| *next == seen)
            {
                let Reverse((_, slot)) = scheduled.pop().expect("peeked replacement");
                slots[slot] = Rc::clone(&selected);
                if let Some(next) = next_replacement(seen, rng) {
                    scheduled.push(Reverse((next, slot)));
                }
            }
        }
    }
    Ok(slots)
}

/// Retain the k lowest content priorities. Repeated content gets the same
/// priority throughout the stream. Once evicted, a value cannot qualify again
/// because the cutoff only decreases. Exact string comparison breaks hash ties
/// and the set holds only the current reservoir (never all seen content).
fn unique_with_priority(
    mut reader: impl BufRead,
    count: usize,
    priority: impl Fn(&str) -> u128,
    rng: &mut impl Rng,
) -> io::Result<Vec<Rc<str>>> {
    let mut heap = BinaryHeap::<(u128, Rc<str>)>::new();
    let mut retained = HashSet::<Rc<str>>::new();
    let mut line = String::new();
    while next_line(&mut reader, &mut line)? {
        let rank = priority(&line);
        if heap.len() == count {
            let (worst_rank, worst_line) = heap.peek().expect("full reservoir");
            if (rank, line.as_str()) >= (*worst_rank, worst_line.as_ref()) {
                continue;
            }
        }
        if retained.contains(line.as_str()) {
            continue;
        }
        if heap.len() == count {
            let (_, evicted) = heap.pop().expect("full reservoir");
            retained.remove(&evicted);
        }
        let value = Rc::<str>::from(line.as_str());
        retained.insert(Rc::clone(&value));
        heap.push((rank, value));
    }
    let mut result: Vec<_> = heap.into_iter().map(|(_, line)| line).collect();
    result.shuffle(rng);
    Ok(result)
}

pub(crate) fn sample(
    reader: impl BufRead,
    count: usize,
    unique: bool,
    rng: &mut impl Rng,
) -> io::Result<Vec<Rc<str>>> {
    if count == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "count must be at least 1",
        ));
    }
    if unique {
        // Two separately keyed hashes form a 128-bit content priority.
        // Real hash collisions do not merge different strings.
        let first = RandomState::new();
        let second = RandomState::new();
        unique_with_priority(
            reader,
            count,
            |value| (u128::from(first.hash_one(value)) << 64) | u128::from(second.hash_one(value)),
            rng,
        )
    } else {
        repeat(reader, count, rng)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{SeedableRng, rngs::StdRng};
    use std::io::Cursor;

    #[test]
    fn schedule_is_strictly_future_or_past_counter_limit() {
        let mut rng = StdRng::seed_from_u64(42);
        for t in [1, 2, 1_000_000, u64::MAX - 1, u64::MAX] {
            for _ in 0..100 {
                assert!(next_replacement(t, &mut rng).is_none_or(|next| next > t));
            }
        }
    }

    #[test]
    fn repeat_samples_each_occurrence_with_replacement() {
        let mut rng = StdRng::seed_from_u64(11);
        let result = sample(Cursor::new("a\na\nb\n"), 12000, false, &mut rng).unwrap();
        let a = result.iter().filter(|v| v.as_ref() == "a").count();
        assert_eq!(result.len(), 12000);
        assert!(result.iter().all(|v| ["a", "b"].contains(&v.as_ref())));
        // Seeded, generous bounds for the expected 2:1 occurrence weighting.
        assert!((7700..8300).contains(&a), "a={a}");
    }

    #[test]
    fn repeat_two_slots_have_independent_replacements() {
        let mut rng = StdRng::seed_from_u64(17);
        let mut pairs = [0; 4];
        for _ in 0..4000 {
            let result = sample(Cursor::new("a\nb\n"), 2, false, &mut rng).unwrap();
            let index =
                2 * usize::from(result[0].as_ref() == "b") + usize::from(result[1].as_ref() == "b");
            pairs[index] += 1;
        }
        assert!(
            pairs.iter().all(|n| (850..1150).contains(n)),
            "pairs={pairs:?}"
        );
    }

    #[test]
    fn replacement_slots_share_long_line_allocation() {
        let mut rng = StdRng::seed_from_u64(42);
        let line = "x".repeat(10000);
        let result = sample(Cursor::new(&line), 65535, false, &mut rng).unwrap();
        assert_eq!(result.len(), 65535);
        assert_eq!(result[0].as_ref(), line);
        assert!(result.iter().all(|v| Rc::ptr_eq(v, &result[0])));
    }

    #[test]
    fn unique_retains_lowest_content_priorities_even_after_eviction() {
        let mut rng = StdRng::seed_from_u64(42);
        let result = unique_with_priority(
            Cursor::new("z\ny\nb\nz\na\ny\nb\n"),
            2,
            |v| u128::from(v.as_bytes()[0]),
            &mut rng,
        )
        .unwrap();
        assert_eq!(result.len(), 2);
        assert_eq!(
            result.iter().map(AsRef::as_ref).collect::<HashSet<&str>>(),
            HashSet::from(["a", "b"])
        );
    }

    #[test]
    fn unique_hash_ties_do_not_merge_distinct_values() {
        let mut rng = StdRng::seed_from_u64(42);
        let result =
            unique_with_priority(Cursor::new("z\nz\nb\na\nz\na\n"), 2, |_| 0, &mut rng).unwrap();
        assert_eq!(result.len(), 2);
        assert_eq!(
            result.iter().map(AsRef::as_ref).collect::<HashSet<&str>>(),
            HashSet::from(["a", "b"])
        );
    }

    #[test]
    fn unique_exhaustion_preserves_content_and_line_endings() {
        let mut rng = StdRng::seed_from_u64(42);
        let result = sample(
            Cursor::new("a\r\n\r\na\nA\na \n日本語\r"),
            50,
            true,
            &mut rng,
        )
        .unwrap();
        assert_eq!(result.len(), 5);
        assert_eq!(
            result.iter().map(AsRef::as_ref).collect::<HashSet<&str>>(),
            HashSet::from(["a", "", "A", "a ", "日本語\r"])
        );
    }

    #[test]
    fn empty_zero_count_and_invalid_utf8_behave_consistently() {
        let mut rng = StdRng::seed_from_u64(42);
        assert!(
            sample(Cursor::new(""), 2, true, &mut rng)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            sample(Cursor::new(""), 2, false, &mut rng)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        for unique in [false, true] {
            assert_eq!(
                sample(Cursor::new("a"), 0, unique, &mut rng)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
            assert_eq!(
                sample(Cursor::new(b"a\n\xff\n"), 2, unique, &mut rng)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidData
            );
        }
    }
}
