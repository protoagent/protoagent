//! The key table (`docs/ui/SYSTEM.md` §8, `docs/components/keys.md`): every app action, where
//! it listens and its chords. Hints, the `?` sheet and Settings print the chord labels; `hit`
//! matches a key press against the same chords. One chord does one thing; an action may have
//! several chords.
//! The letter O is never used: in a monospace font it reads as 0.

mod action;
mod chord;
mod keymap;

pub use action::*;
pub use chord::*;
pub use keymap::*;

#[cfg(test)]
#[path = "keys_table_tests.rs"]
mod tests;
