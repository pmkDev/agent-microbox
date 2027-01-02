//! When a step on a box is tried again: a start after the download of its image broke off, and a
//! destroy while the box's process may be ending. Plain data without SDK types; [`crate::sdk`]
//! tells the kinds of failure apart.

use std::time::{Duration, Instant};

use microbox::RuntimeError;

/// The pauses between the attempts to start a box, so there is one attempt more than pauses.
const PAUSES: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(8)];

/// How long a destroy waits for a box that is just ending. The kernel took 0.4 s to free a killed
/// box with 600 MB in use.
pub(crate) const ENDING: Duration = Duration::from_secs(10);
const ENDING_PAUSE: Duration = Duration::from_millis(100);

/// Why one attempt to start a box failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StartError {
    /// The connection broke while the image was downloaded.
    DownloadBrokeOff(RuntimeError),
    /// Anything else. Trying again would not help, or would hide a refusal.
    Final(RuntimeError),
}

impl From<RuntimeError> for StartError {
    fn from(error: RuntimeError) -> Self {
        Self::Final(error)
    }
}

impl StartError {
    /// The failure once the box of the attempt was destroyed, or could not be: no further box is
    /// started next to a leftover, which may hold a secret value (INV-23).
    pub(crate) fn after_cleanup(self, destroyed: Result<(), RuntimeError>) -> Self {
        match (self, destroyed) {
            (Self::DownloadBrokeOff(error), Err(leftover)) => {
                Self::Final(RuntimeError::new(format!("{error}; {leftover}")))
            }
            (error, _) => error,
        }
    }
}

/// Calls `attempt` until it succeeds, fails for good or has broken off as often as [`PAUSES`]
/// allows. No attempt begins after `deadline`; one that runs is not interrupted. `pause` waits.
pub(crate) fn start_with_retries<T>(
    deadline: Option<Instant>,
    mut pause: impl FnMut(Duration),
    mut attempt: impl FnMut() -> Result<T, StartError>,
) -> Result<T, RuntimeError> {
    let mut pauses = PAUSES.into_iter();
    let mut attempts = 0;
    loop {
        attempts += 1;
        let error = match attempt() {
            Ok(started) => return Ok(started),
            Err(StartError::Final(error)) => return Err(error),
            Err(StartError::DownloadBrokeOff(error)) => error,
        };
        let plural = if attempts == 1 { "" } else { "s" };
        let failed = format!("{error} (the image download broke off, {attempts} attempt{plural}");
        let Some(wait) = pauses.next() else {
            return Err(RuntimeError::new(format!("{failed})")));
        };
        if deadline.is_some_and(|deadline| Instant::now() + wait >= deadline) {
            return Err(RuntimeError::new(format!(
                "{failed}, no time for another within the setup limit)"
            )));
        }
        pause(wait);
    }
}

/// Why one attempt to destroy a box failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DestroyError {
    /// The box may only be ending: the runtime cannot tell whether it still runs (its first
    /// thread is gone, but another one holds the box's lock), its own wait for the killed box ran
    /// out, or its endpoint reset the connection.
    MayBeEnding(RuntimeError),
    /// Anything else.
    Final(RuntimeError),
}

impl From<RuntimeError> for DestroyError {
    fn from(error: RuntimeError) -> Self {
        Self::Final(error)
    }
}

/// Calls `attempt` until it succeeds or fails for good. No attempt begins once `patience` has
/// passed; one that runs is not interrupted.
pub(crate) fn destroy_once_ended(
    patience: Duration,
    mut attempt: impl FnMut() -> Result<(), DestroyError>,
) -> Result<(), RuntimeError> {
    let give_up = Instant::now() + patience;
    loop {
        match attempt() {
            Ok(()) => return Ok(()),
            Err(DestroyError::Final(error)) => return Err(error),
            Err(DestroyError::MayBeEnding(error)) => {
                if Instant::now() + ENDING_PAUSE >= give_up {
                    return Err(RuntimeError::new(format!(
                        "{error} (tried for {} s; the box may still run)",
                        patience.as_secs()
                    )));
                }
                std::thread::sleep(ENDING_PAUSE);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Destroys a box whose attempts fail with `error` the first `failures` times and take `each`;
    /// returns the outcome and how many attempts ran.
    fn destroy(
        patience: Duration,
        error: &DestroyError,
        failures: usize,
        each: Duration,
    ) -> (Result<(), RuntimeError>, usize) {
        let mut attempts = 0;
        let outcome = destroy_once_ended(patience, || {
            attempts += 1;
            std::thread::sleep(each);
            if attempts > failures {
                Ok(())
            } else {
                Err(error.clone())
            }
        });
        (outcome, attempts)
    }

    fn ending() -> DestroyError {
        DestroyError::MayBeEnding(RuntimeError::new("cannot prove ownership"))
    }

    #[test]
    fn a_box_that_is_ending_is_destroyed_once_it_ended() {
        let destroyed = destroy(ENDING, &ending(), 2, Duration::ZERO);
        assert_eq!(destroyed, (Ok(()), 3));
    }

    #[test]
    fn a_box_that_does_not_end_in_time_is_reported() {
        // The attempts' own time counts: a second one would begin too late.
        let patience = Duration::from_millis(300);
        let (outcome, attempts) = destroy(patience, &ending(), usize::MAX, patience);
        let error = outcome.map_err(|e| e.to_string()).err().unwrap_or_default();
        assert!(error.starts_with("cannot prove ownership"), "{error}");
        assert!(error.contains("may still run"), "{error}");
        assert_eq!(attempts, 1);
    }

    #[test]
    fn any_other_failure_to_destroy_is_reported_at_once() {
        let refused = RuntimeError::new("permission denied");
        let error = DestroyError::Final(refused.clone());
        let failed = destroy(ENDING, &error, 1, Duration::ZERO);
        assert_eq!(failed, (Err(refused), 1));
    }

    fn broke_off() -> StartError {
        StartError::DownloadBrokeOff(RuntimeError::new("connection reset"))
    }

    /// Runs the attempts with `results` in order; returns the outcome, how many ran and the
    /// pauses in between.
    fn run(
        deadline: Option<Instant>,
        results: Vec<Result<(), StartError>>,
    ) -> (Result<(), RuntimeError>, usize, Vec<Duration>) {
        let total = results.len();
        let mut results = results.into_iter();
        let mut paused = Vec::new();
        let outcome = start_with_retries(
            deadline,
            |wait| paused.push(wait),
            || results.next().unwrap_or(Ok(())),
        );
        (outcome, total - results.len(), paused)
    }

    #[test]
    fn a_download_that_breaks_off_is_tried_again_after_a_pause() {
        let (outcome, attempts, paused) = run(None, vec![Err(broke_off()), Ok(())]);
        assert_eq!(outcome, Ok(()));
        assert_eq!(attempts, 2);
        assert_eq!(paused, PAUSES[..1]);
    }

    #[test]
    fn three_broken_downloads_end_the_start_and_the_error_says_so() {
        let (outcome, attempts, paused) = run(None, vec![Err(broke_off()); 5]);
        let error = outcome.map_err(|e| e.to_string());
        assert_eq!(
            error,
            Err("connection reset (the image download broke off, 3 attempts)".to_owned())
        );
        assert_eq!(attempts, 3);
        assert_eq!(paused, PAUSES);
    }

    #[test]
    fn any_other_failure_ends_the_start_at_once() {
        let refused = RuntimeError::new("digest mismatch");
        let (outcome, attempts, paused) =
            run(None, vec![Err(StartError::Final(refused.clone())), Ok(())]);
        assert_eq!(outcome, Err(refused));
        assert_eq!(attempts, 1);
        assert!(paused.is_empty());
    }

    #[test]
    fn a_box_that_cannot_be_destroyed_allows_no_further_attempt() {
        let leftover = Err(RuntimeError::new("cannot destroy box x"));
        let (outcome, attempts, _) =
            run(None, vec![Err(broke_off().after_cleanup(leftover)), Ok(())]);
        assert_eq!(
            outcome.map_err(|e| e.to_string()),
            Err("connection reset; cannot destroy box x".to_owned())
        );
        assert_eq!(attempts, 1);
        assert_eq!(broke_off().after_cleanup(Ok(())), broke_off());
    }

    #[test]
    fn no_attempt_begins_after_the_setup_limit() {
        let soon = Instant::now() + Duration::from_millis(500);
        let (outcome, attempts, paused) = run(Some(soon), vec![Err(broke_off()), Ok(())]);
        let error = outcome.map_err(|e| e.to_string()).err().unwrap_or_default();
        assert!(error.contains("1 attempt,"), "{error}");
        assert!(error.contains("setup limit"), "{error}");
        assert_eq!(attempts, 1);
        assert!(paused.is_empty());
    }
}
