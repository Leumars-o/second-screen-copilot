//! CR-30: voice-follow for the teleprompter. [`align`] finds the speaker's place in the script
//! from the transcript; [`session`] runs the mic and speech-to-text for it.

pub mod align;
pub mod norm;
pub mod session;
