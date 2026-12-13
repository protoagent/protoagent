#[cfg(test)]
mod tests;

#[cfg(test)]
mod view_bench;

/// Golden screenshots of real screens: no daemon, no window. Renders on tiny-skia so the
/// image does not depend on the GPU. A changed screen fails; the fresh render is left in
/// `target/ui-snapshots/` to look at. To accept it, delete the baseline in
/// `tests/snapshots/` and rerun.
///
/// Data: `tests/fixtures/live.json`, a recording of a real daemon's answers, fed through the
/// same handlers the app uses. Re-record with
/// `cargo test -p protoagent-ui --bin protoagent-ui record_live -- --ignored`.
#[cfg(test)]
mod snapshots;
