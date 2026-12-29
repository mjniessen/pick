mod stream;

use clap::{Arg, ArgAction, ArgMatches, command, value_parser};
use rand::{Rng, seq::SliceRandom};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;

const MEMORY_THRESHOLD: u64 = 32 * 1024 * 1024;

fn use_in_memory(is_file: bool, size: u64) -> bool {
    is_file && size <= MEMORY_THRESHOLD
}

fn cli() -> clap::Command {
    command!()
        .author("Maurice-Jörg Nießen <info@mjniessen.com>")
        .arg(
            Arg::new("FILE")
                .value_parser(value_parser!(PathBuf))
                .help("Input file (reads piped stdin when omitted)"),
        )
        .arg(
            Arg::new("COUNT")
                .short('c')
                .long("count")
                .default_value("1")
                .value_parser(value_parser!(u16).range(1..))
                .help("Number of lines to pick (1–65535)"),
        )
        .arg(
            Arg::new("UNIQUE")
                .short('u')
                .long("unique")
                .action(ArgAction::SetTrue)
                .help("Pick up to COUNT distinct line values without replacement"),
        )
}

fn read_lines(reader: impl BufRead) -> io::Result<Vec<String>> {
    reader.lines().collect()
}

/// Pick with replacement by default, or sample distinct line values with `unique`.
/// In unique mode, exhausting the distinct values is successful, even for empty input.
fn pick_lines<'a>(
    lines: &'a [String],
    count: usize,
    unique: bool,
    rng: &mut impl Rng,
) -> io::Result<Vec<&'a str>> {
    if count == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "count must be at least 1",
        ));
    }
    if lines.is_empty() && !unique {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "input contains no lines",
        ));
    }

    if unique {
        let mut seen = HashSet::new();
        let candidates: Vec<&str> = lines
            .iter()
            .map(String::as_str)
            .filter(|line| seen.insert(*line))
            .collect();
        let amount = count.min(candidates.len());
        Ok(candidates.choose_multiple(rng, amount).copied().collect())
    } else {
        Ok((0..count)
            .map(|_| lines[rng.gen_range(0..lines.len())].as_str())
            .collect())
    }
}

fn sample_in_memory(
    reader: impl BufRead,
    count: usize,
    unique: bool,
    rng: &mut impl Rng,
) -> io::Result<Vec<Rc<str>>> {
    let lines = read_lines(reader)?;
    let picked = pick_lines(&lines, count, unique, rng)?;
    // Share repeated selected values rather than copying long lines per pick.
    let mut allocated = HashMap::<&str, Rc<str>>::new();
    Ok(picked
        .into_iter()
        .map(|line| Rc::clone(allocated.entry(line).or_insert_with(|| Rc::from(line))))
        .collect())
}

fn write_lines(mut writer: impl Write, lines: &[impl AsRef<str>]) -> io::Result<()> {
    for line in lines {
        writeln!(writer, "{}", line.as_ref())?;
    }
    writer.flush()
}

fn run(matches: &ArgMatches) -> Result<(), String> {
    // clap guarantees that COUNT exists and is in range.
    let count = usize::from(*matches.get_one::<u16>("COUNT").expect("default count"));
    let unique = matches.get_flag("UNIQUE");

    let mut rng = rand::thread_rng();
    let picked = if let Some(path) = matches.get_one::<PathBuf>("FILE") {
        let file = File::open(path)
            .map_err(|error| format!("cannot open '{}': {error}", path.display()))?;
        let metadata = file
            .metadata()
            .map_err(|error| format!("cannot inspect '{}': {error}", path.display()))?;
        let reader = BufReader::new(file);
        let result = if use_in_memory(metadata.is_file(), metadata.len()) {
            sample_in_memory(reader, count, unique, &mut rng)
        } else {
            stream::sample(reader, count, unique, &mut rng)
        };
        result.map_err(|error| format!("cannot read '{}': {error}", path.display()))?
    } else {
        let stdin = io::stdin();
        if stdin.is_terminal() {
            return Err("provide an input file or pipe lines into stdin (see --help)".into());
        }
        stream::sample(stdin.lock(), count, unique, &mut rng)
            .map_err(|error| format!("cannot read stdin: {error}"))?
    };
    match write_lines(BufWriter::new(io::stdout().lock()), &picked) {
        Ok(()) => Ok(()),
        // Unix-style filters commonly stop reading before the producer finishes.
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(error) => Err(format!("cannot write stdout: {error}")),
    }
}

fn main() -> ExitCode {
    match run(&cli().get_matches()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // Avoid panicking if stderr itself has been closed.
            let _ = writeln!(io::stderr().lock(), "pick: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{SeedableRng, rngs::StdRng};
    use std::io::Cursor;

    fn input(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|line| (*line).to_owned()).collect()
    }

    #[test]
    fn strategy_threshold_includes_exactly_32_mib() {
        assert!(use_in_memory(true, 0));
        assert!(use_in_memory(true, MEMORY_THRESHOLD - 1));
        assert!(use_in_memory(true, MEMORY_THRESHOLD));
        assert!(!use_in_memory(true, MEMORY_THRESHOLD + 1));
        assert!(!use_in_memory(false, 0));
    }

    #[test]
    fn read_preserves_blank_unicode_and_unterminated_lines() {
        let result = read_lines(Cursor::new("a\r\n\r\n日本語\n last ")).unwrap();
        assert_eq!(result, input(&["a", "", "日本語", " last "]));
    }

    #[test]
    fn read_rejects_invalid_utf8() {
        let error = read_lines(Cursor::new(b"valid\n\xff\n")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn repeat_allows_more_picks_than_input() {
        let lines = input(&["one"]);
        let mut rng = StdRng::seed_from_u64(42);
        assert_eq!(
            pick_lines(&lines, 5, false, &mut rng).unwrap(),
            vec!["one"; 5]
        );
    }

    #[test]
    fn repeat_returns_only_input_values() {
        let lines = input(&["red", "green", "blue"]);
        let mut rng = StdRng::seed_from_u64(42);
        let result = pick_lines(&lines, 100, false, &mut rng).unwrap();
        assert_eq!(result.len(), 100);
        assert!(
            result
                .iter()
                .all(|line| ["red", "green", "blue"].contains(line))
        );
    }

    #[test]
    fn unique_deduplicates_exact_values() {
        let lines = input(&["a", "a", "A", "a ", ""]);
        let mut rng = StdRng::seed_from_u64(42);
        let result = pick_lines(&lines, 4, true, &mut rng).unwrap();
        assert_eq!(result.len(), 4);
        assert_eq!(
            result.into_iter().collect::<HashSet<_>>(),
            HashSet::from(["a", "A", "a ", ""])
        );
    }

    #[test]
    fn unique_subset_has_requested_size_and_no_duplicates() {
        let lines = input(&["a", "b", "c", "d", "a"]);
        let mut rng = StdRng::seed_from_u64(42);
        let result = pick_lines(&lines, 2, true, &mut rng).unwrap();
        assert_eq!(result.len(), 2);
        assert_eq!(result.iter().collect::<HashSet<_>>().len(), 2);
        assert!(
            result
                .iter()
                .all(|line| ["a", "b", "c", "d"].contains(line))
        );
    }

    #[test]
    fn unique_stops_when_all_distinct_values_are_exhausted() {
        let lines = input(&["a", "a", "b", "b"]);
        let mut rng = StdRng::seed_from_u64(42);
        let result = pick_lines(&lines, 65535, true, &mut rng).unwrap();
        assert_eq!(result.len(), 2);
        assert_eq!(
            result.into_iter().collect::<HashSet<_>>(),
            HashSet::from(["a", "b"])
        );
    }

    #[test]
    fn unique_with_all_identical_values_returns_one_line() {
        let lines = input(&["a", "a", "a"]);
        let mut rng = StdRng::seed_from_u64(42);
        assert_eq!(pick_lines(&lines, 10, true, &mut rng).unwrap(), vec!["a"]);
    }

    #[test]
    fn empty_input_is_only_an_error_without_unique() {
        let mut rng = StdRng::seed_from_u64(42);
        assert_eq!(
            pick_lines(&[], 1, false, &mut rng).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert!(pick_lines(&[], 1, true, &mut rng).unwrap().is_empty());
    }

    #[test]
    fn zero_count_is_an_error() {
        let lines = input(&["a"]);
        let mut rng = StdRng::seed_from_u64(42);
        assert_eq!(
            pick_lines(&lines, 0, false, &mut rng).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn output_preserves_lines_and_adds_newline() {
        let mut output = Vec::new();
        write_lines(&mut output, &["one", "", "two "]).unwrap();
        assert_eq!(output, b"one\n\ntwo \n");
    }

    #[test]
    fn output_propagates_write_and_flush_errors() {
        struct FailingWriter {
            fail_write: bool,
        }
        impl Write for FailingWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                if self.fail_write {
                    Err(io::ErrorKind::BrokenPipe.into())
                } else {
                    Ok(buf.len())
                }
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::ErrorKind::PermissionDenied.into())
            }
        }
        assert_eq!(
            write_lines(FailingWriter { fail_write: true }, &["one"])
                .unwrap_err()
                .kind(),
            io::ErrorKind::BrokenPipe
        );
        assert_eq!(
            write_lines(FailingWriter { fail_write: false }, &["one"])
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
    }
}
