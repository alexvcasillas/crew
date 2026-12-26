//! Talking to agents: Hex turns speech into text, macOS reads replies aloud.

pub mod aloud;
pub mod hex;
pub mod names;
pub mod say;
pub mod speech_end;
pub mod talk;

#[cfg(test)]
pub mod fake_hex;
