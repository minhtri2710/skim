//! Deterministic generation for the generated-sequence tests: a seeded generator, and the seeds a run explores or
//! replays. SKIM_SEED=<n> replays one seed; SKIM_SEEDS=<count> explores more than the default. A failure is shrunk
//! to the actions it needs and saved as a replay artifact; SKIM_REPLAY=<file> runs it again.

/// SplitMix64: every value follows from the seed alone, on any machine.
pub struct Gen(u64);

impl Gen {
    pub fn new(seed: u64) -> Gen {
        Gen(seed)
    }

    fn draw(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in 0..n.
    pub fn below(&mut self, n: usize) -> usize {
        (self.draw() % n as u64) as usize
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }

    pub fn chance(&mut self, percent: u64) -> bool {
        self.draw() % 100 < percent
    }
}

/// The seeds of a run: SKIM_SEED alone when set (a replay), else SKIM_SEEDS (default count) seeds from first.
pub fn seeds(first: u64, count: u64) -> Vec<u64> {
    let var = |name: &str| {
        std::env::var(name).ok().map(|v| {
            v.parse::<u64>()
                .unwrap_or_else(|_| panic!("{name}={v} is not a number"))
        })
    };
    match var("SKIM_SEED") {
        Some(seed) => vec![seed],
        None => (first..first + var("SKIM_SEEDS").unwrap_or(count)).collect(),
    }
}

/// Why a generated run failed: the check that failed (its identity: shrinking and replay keep to it, whatever the
/// message), the action it failed at and what it saw.
#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    pub identity: &'static str,
    pub step: usize,
    pub detail: String,
}

/// What a generated run of some actions found: a failure, or how many checks passed (none: the actions reached no
/// check, so they prove nothing).
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Fail(Failure),
    Pass { checks: usize },
}

/// The identity of an action list that cannot be run as given (e.g. a rename of a file an earlier, removed action
/// made): shrinking never keeps it, because it is not the failure being shrunk.
pub const INVALID: &str = "invalid-actions";

/// The smallest subset of 0..n (in order) whose actions still fail with identity, found by removing chunks while the
/// failure stays the same (delta debugging), within max_trials runs. Returns the kept indices, the runs used and
/// whether it finished (false: the trial bound cut it short; what is kept still fails with identity).
pub fn shrink(
    n: usize,
    identity: &str,
    max_trials: usize,
    mut run: impl FnMut(&[usize]) -> Outcome,
) -> (Vec<usize>, usize, bool) {
    let mut keep: Vec<usize> = (0..n).collect();
    let mut trials = 0;
    let mut chunk = keep.len().div_ceil(2).max(1);
    loop {
        let mut removed = false;
        let mut start = 0;
        while start < keep.len() {
            if trials == max_trials {
                return (keep, trials, false);
            }
            let candidate: Vec<usize> = keep[..start]
                .iter()
                .chain(&keep[(start + chunk).min(keep.len())..])
                .copied()
                .collect();
            trials += 1;
            if matches!(run(&candidate), Outcome::Fail(f) if f.identity == identity) {
                keep = candidate;
                removed = true;
            } else {
                start += chunk;
            }
        }
        if chunk == 1 && !removed {
            return (keep, trials, true);
        }
        if !removed {
            chunk = chunk.div_ceil(2);
        }
    }
}

/// A shrunk failure of one generated test, written as a bounded, checksummed artifact (crate::artifact): the seed,
/// how many actions the seed generates, the indices of the actions kept and the identity they fail with. No message,
/// dump or file content is kept.
#[derive(Clone, Debug, PartialEq)]
pub struct Replay {
    pub test: String,
    pub seed: u64,
    pub actions: usize,
    pub keep: Vec<usize>,
    pub identity: String,
    pub complete: bool,
}

const REPLAY_KEYS: [&str; 6] = ["test", "seed", "actions", "keep", "identity", "shrunk"];
pub const REPLAY_MAX_BYTES: usize = 16 * 1024;
const MAX_ACTIONS: usize = 10_000;

impl Replay {
    pub fn encode(&self) -> String {
        crate::artifact::encode(
            "replay",
            &[
                ("test", self.test.clone()),
                ("seed", self.seed.to_string()),
                ("actions", self.actions.to_string()),
                (
                    "keep",
                    self.keep
                        .iter()
                        .map(|i| i.to_string())
                        .collect::<Vec<_>>()
                        .join(","),
                ),
                ("identity", self.identity.clone()),
                (
                    "shrunk",
                    if self.complete { "complete" } else { "bounded" }.into(),
                ),
            ],
        )
    }

    /// The replay of test in bytes: refused when it is oversized, cut, edited, of another kind or another test, or
    /// names actions outside the generated ones.
    pub fn decode(test: &str, bytes: &[u8]) -> Result<Replay, String> {
        let v = crate::artifact::decode("replay", bytes, REPLAY_MAX_BYTES, &REPLAY_KEYS)?;
        if v[0] != test {
            return Err(format!("a replay of {}, not of {test}", v[0]));
        }
        let seed = v[1]
            .parse::<u64>()
            .map_err(|_| format!("seed {:?}", v[1]))?;
        let actions = v[2]
            .parse::<usize>()
            .ok()
            .filter(|s| *s <= MAX_ACTIONS)
            .ok_or_else(|| format!("actions {:?}", v[2]))?;
        let keep = if v[3].is_empty() {
            Vec::new()
        } else {
            v[3].split(',')
                .map(|i| i.parse::<usize>().map_err(|_| format!("keep {i:?}")))
                .collect::<Result<Vec<_>, _>>()?
        };
        if keep.windows(2).any(|w| w[0] >= w[1]) || keep.last().is_some_and(|l| *l >= actions) {
            return Err("keep is not increasing indices of the generated actions".into());
        }
        let identity = v[4].clone();
        if identity.is_empty()
            || !identity
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b == b'-')
        {
            return Err(format!("identity {identity:?}"));
        }
        let complete = match v[5].as_str() {
            "complete" => true,
            "bounded" => false,
            other => return Err(format!("shrunk {other:?}")),
        };
        Ok(Replay {
            test: v[0].clone(),
            seed,
            actions,
            keep,
            identity,
            complete,
        })
    }

    /// Writes the replay under dir (created) as <test>-<seed>.replay and returns its path.
    pub fn save(&self, dir: &std::path::Path) -> std::path::PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(format!(
            "{}-{}.replay",
            self.test.replace("::", "-"),
            self.seed
        ));
        crate::fsx::write_atomic(&path, self.encode().as_bytes()).unwrap();
        path
    }
}

/// What replaying a saved failure found.
#[derive(Debug, PartialEq)]
pub enum Replayed {
    /// The same failure: the defect is still there.
    Reproduced(Failure),
    /// Another failure: not the one recorded, so it neither confirms nor clears it.
    Different(Failure),
    /// Every check passed: the recorded failure is gone.
    NotReproduced { checks: usize },
    /// No check ran: the actions do not reach one, so nothing is shown either way.
    Inconclusive,
}

pub fn judge(replay: &Replay, outcome: Outcome) -> Replayed {
    match outcome {
        Outcome::Fail(f) if f.identity == replay.identity => Replayed::Reproduced(f),
        Outcome::Fail(f) => Replayed::Different(f),
        Outcome::Pass { checks: 0 } => Replayed::Inconclusive,
        Outcome::Pass { checks } => Replayed::NotReproduced { checks },
    }
}

/// Runs the kept actions of a saved failure of test and judges what they do. Err when the artifact is refused or the
/// seed now generates another number of actions (the generator changed, so the kept indices name other actions).
pub fn replay(
    test: &str,
    bytes: &[u8],
    actions: impl Fn(u64) -> usize,
    run: impl Fn(u64, &[usize]) -> Outcome,
) -> Result<(Replay, Replayed), String> {
    let replay = Replay::decode(test, bytes)?;
    let now = actions(replay.seed);
    if now != replay.actions {
        return Err(format!(
            "seed {} now generates {now} actions, not {}: the generator changed, so the kept actions are not the recorded ones",
            replay.seed, replay.actions
        ));
    }
    let judged = judge(&replay, run(replay.seed, &replay.keep));
    Ok((replay, judged))
}

/// Runs a generated test's seeds, or with SKIM_REPLAY=<file> the saved failure in it. actions(seed) is how many
/// actions the seed generates; run(seed, keep) runs the kept ones in order. A failure is shrunk (at most 400 runs),
/// saved under dir and reported with the command that replays it. A replay is refused when the seed now generates
/// another number of actions (the generator changed), and panics unless every check passes, naming what it found.
pub fn run_generated(
    test: &str,
    command: &str,
    dir: &std::path::Path,
    seeds: &[u64],
    actions: impl Fn(u64) -> usize,
    run: impl Fn(u64, &[usize]) -> Outcome,
) {
    if let Ok(path) = std::env::var("SKIM_REPLAY") {
        let bytes = crate::artifact::read_bounded(std::path::Path::new(&path), REPLAY_MAX_BYTES)
            .unwrap_or_else(|e| panic!("SKIM_REPLAY={path}: {e}"));
        match replay(test, &bytes, actions, run) {
            Ok((_, Replayed::NotReproduced { .. })) => {}
            Ok((r, other)) => panic!("SKIM_REPLAY={path} ({}): {other:?}", r.identity),
            Err(e) => panic!("SKIM_REPLAY={path}: {e}"),
        }
        return;
    }
    for &seed in seeds {
        let n = actions(seed);
        let Outcome::Fail(f) = run(seed, &(0..n).collect::<Vec<_>>()) else {
            continue;
        };
        let (keep, trials, complete) = shrink(n, f.identity, 400, |k| run(seed, k));
        let replay = Replay {
            test: test.into(),
            seed,
            actions: n,
            keep: keep.clone(),
            identity: f.identity.into(),
            complete,
        };
        let path = replay.save(dir);
        let small = match run(seed, &keep) {
            Outcome::Fail(s) => s.detail,
            other => format!("{other:?}"),
        };
        panic!(
            "seed {seed} action {}: {} {}\nshrunk to actions {keep:?} of {n} in {trials} runs ({}): {small}\nreplay: SKIM_REPLAY={} {command}",
            f.step,
            f.identity,
            f.detail,
            if complete {
                "minimal"
            } else {
                "trial bound reached"
            },
            path.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A planted defect: the run fails once action 3 and later action 7 are both in it; a list without action 5 is
    /// not runnable; nothing else is checked unless action 9 (the last check) is in it.
    fn planted(keep: &[usize]) -> Outcome {
        if !keep.contains(&5) && keep.contains(&6) {
            return Outcome::Fail(Failure {
                identity: INVALID,
                step: 6,
                detail: String::new(),
            });
        }
        let three = keep.iter().position(|i| *i == 3);
        let seven = keep.iter().position(|i| *i == 7);
        match (three, seven) {
            (Some(a), Some(b)) if a < b => Outcome::Fail(Failure {
                identity: "seven-after-three",
                step: 7,
                detail: format!("{keep:?}"),
            }),
            _ => Outcome::Pass {
                checks: usize::from(keep.contains(&9)),
            },
        }
    }

    #[test]
    fn a_planted_failure_shrinks_to_the_actions_it_needs_and_keeps_its_identity() {
        let (keep, trials, complete) = shrink(10, "seven-after-three", 400, planted);
        assert_eq!(keep, [3, 7]);
        assert!(complete && trials < 60, "{trials}");
        // bounded: what is kept after the bound still fails the same way
        let (cut, trials, complete) = shrink(10, "seven-after-three", 3, planted);
        assert_eq!((trials, complete), (3, false));
        assert!(matches!(planted(&cut), Outcome::Fail(f) if f.identity == "seven-after-three"));
    }

    #[test]
    fn a_replay_tells_reproduced_from_different_gone_and_inconclusive() {
        let r = Replay {
            test: "t".into(),
            seed: 7,
            actions: 10,
            keep: vec![3, 7],
            identity: "seven-after-three".into(),
            complete: true,
        };
        assert_eq!(Replay::decode("t", r.encode().as_bytes()).unwrap(), r);
        assert!(matches!(
            judge(&r, planted(&r.keep)),
            Replayed::Reproduced(_)
        ));
        assert!(
            matches!(judge(&r, planted(&[6])), Replayed::Different(f) if f.identity == INVALID)
        );
        assert_eq!(
            judge(&r, planted(&[3, 9])),
            Replayed::NotReproduced { checks: 1 }
        );
        assert_eq!(judge(&r, planted(&[3])), Replayed::Inconclusive);
        // through the artifact: the kept actions run; a generator that now makes another number is refused
        let (back, judged) = replay("t", r.encode().as_bytes(), |_| 10, |_, k| planted(k)).unwrap();
        assert_eq!(back, r);
        assert!(matches!(judged, Replayed::Reproduced(_)));
        assert_eq!(
            replay("t", r.encode().as_bytes(), |_| 11, |_, k| planted(k)).unwrap_err(),
            "seed 7 now generates 11 actions, not 10: the generator changed, so the kept actions are not the recorded ones"
        );
    }

    #[test]
    fn a_replay_of_another_test_or_with_bad_fields_is_refused() {
        let ok = Replay {
            test: "t".into(),
            seed: 7,
            actions: 10,
            keep: vec![3, 7],
            identity: "x".into(),
            complete: false,
        };
        assert_eq!(
            Replay::decode("u", ok.encode().as_bytes()).unwrap_err(),
            "a replay of t, not of u"
        );
        for (r, why) in [
            (
                Replay {
                    keep: vec![7, 3],
                    ..ok.clone()
                },
                "keep is not increasing",
            ),
            (
                Replay {
                    keep: vec![3, 10],
                    ..ok.clone()
                },
                "keep is not increasing",
            ),
            (
                Replay {
                    identity: "X Y".into(),
                    ..ok.clone()
                },
                "identity",
            ),
            (
                Replay {
                    actions: MAX_ACTIONS + 1,
                    ..ok.clone()
                },
                "actions",
            ),
        ] {
            let e = Replay::decode("t", r.encode().as_bytes()).unwrap_err();
            assert!(e.starts_with(why), "{why}: {e}");
        }
        let big = format!("{}{}", ok.encode(), "x".repeat(REPLAY_MAX_BYTES));
        assert!(
            Replay::decode("t", big.as_bytes())
                .unwrap_err()
                .starts_with("larger than")
        );
    }
}
