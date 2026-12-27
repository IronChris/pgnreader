//! Sound cues for board events (move / capture / check).
//!
//! Design: the cue *logic* — [`SoundCue`] classification, the persisted
//! `sound_enabled` preference — is feature-independent and always compiled
//! and tested. Only the real audio output is gated behind the `sound` cargo
//! feature (rodio); with the feature off (the default for `cargo test`, CI
//! and `--selftest`) [`Player`] is a no-op that never touches an audio
//! device. Tests use the recording [`Sink`] to verify cue firing headlessly.

/// One board event that may produce a sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoundCue {
    /// A quiet move.
    Move,
    /// A move that captured a piece.
    Capture,
    /// A move that gave check (and did not capture).
    Check,
}

/// Classify a played move from the position BEFORE and AFTER it. Captures
/// win over checks (a capturing check plays the capture cue); a quiet
/// checking move plays [`SoundCue::Check`].
pub fn cue_for(before_is_capture: bool, after_is_check: bool) -> Option<SoundCue> {
    if before_is_capture {
        Some(SoundCue::Capture)
    } else if after_is_check {
        Some(SoundCue::Check)
    } else {
        Some(SoundCue::Move)
    }
}

/// Something that can play a cue. The real implementation (rodio, behind the
/// `sound` feature) lives at the bottom of this module; tests inject a
/// recording sink.
pub trait Sink {
    fn play(&mut self, cue: SoundCue);
}

/// A sink that records what was played (headless tests).
#[derive(Debug, Default)]
pub struct RecordingSink {
    pub cues: Vec<SoundCue>,
}

impl Sink for RecordingSink {
    fn play(&mut self, cue: SoundCue) {
        self.cues.push(cue);
    }
}

/// Owns the audio output. Without the `sound` feature it is inert: cues are
/// classified but nothing is synthesized or played, and no audio device is
/// touched — which is what keeps `cargo test` / CI device-free.
pub struct Player {
    /// The rodio output sink, plus the output stream that owns its mixer
    /// (the stream must stay alive for the sink to play). `None` when the
    /// `sound` feature is off (the default) or no audio device was available
    /// — cues are then classified but nothing is played.
    #[cfg(feature = "sound")]
    inner: Option<(rodio::OutputStream, rodio::Sink)>,
    muted: bool,
}

impl Player {
    /// Build the player. With the `sound` feature: opens the default output
    /// device and synthesizes the three cues once; returns `None` (muted
    /// player) when no audio device is available — sound is optional polish,
    /// never a startup failure. Without the feature: an inert player.
    pub fn new(muted: bool) -> Option<Player> {
        #[cfg(feature = "sound")]
        {
            // rodio 0.21: open the default output stream and connect a sink
            // to its mixer. No device (headless CI, muted system) => None.
            let stream = rodio::OutputStreamBuilder::open_default_stream().ok()?;
            let sink = rodio::Sink::connect_new(stream.mixer());
            Some(Player {
                inner: Some((stream, sink)),
                muted,
            })
        }
        #[cfg(not(feature = "sound"))]
        {
            let _ = muted;
            Some(Player { muted })
        }
    }

    /// Play a cue unless muted. Returns true when a cue was emitted (false
    /// when muted) — tests assert on this.
    pub fn play(&mut self, cue: SoundCue) -> bool {
        if self.muted {
            return false;
        }
        #[cfg(feature = "sound")]
        if let Some((_stream, sink)) = self.inner.as_mut() {
            // Cue sounds are short and discrete: cut off whatever is still
            // playing rather than queueing up.
            sink.stop();
            sink.append(rodio::buffer::SamplesBuffer::new(
                1,
                SAMPLE_RATE,
                waveform(cue),
            ));
        }
        #[cfg(not(feature = "sound"))]
        let _ = cue;
        true
    }

    /// Mute / unmute at runtime (the toolbar toggle).
    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    pub fn is_muted(&self) -> bool {
        self.muted
    }
}

// -- synthesis (only compiled with the `sound` feature) ---------------------

/// Sample rate of the synthesized cues (mono, 32-bit float samples).
#[cfg(feature = "sound")]
const SAMPLE_RATE: u32 = 44_100;

/// Synthesize the cue's waveform: 32-bit float mono at [`SAMPLE_RATE`].
///
/// - [`SoundCue::Move`]: a short soft "thock" — a decaying low-mid sine.
/// - [`SoundCue::Capture`]: a sharper, slightly louder double click.
/// - [`SoundCue::Check`]: a distinct two-tone alert.
#[cfg(feature = "sound")]
fn waveform(cue: SoundCue) -> Vec<f32> {
    let mut out: Vec<f32> = Vec::new();
    let tone = |freq: f32, seconds: f32, gain: f32, out: &mut Vec<f32>| {
        let n = (SAMPLE_RATE as f32 * seconds) as usize;
        for i in 0..n {
            let t = i as f32 / SAMPLE_RATE as f32;
            // Fast attack, exponential decay.
            let env = (-t * 30.0).exp() * (1.0 - (-t * 2000.0).exp());
            out.push((t * freq * 2.0 * std::f32::consts::PI).sin() * env * gain);
        }
    };
    match cue {
        SoundCue::Move => tone(220.0, 0.09, 0.5, &mut out),
        SoundCue::Capture => {
            tone(330.0, 0.06, 0.6, &mut out);
            tone(180.0, 0.10, 0.7, &mut out);
        }
        SoundCue::Check => {
            tone(660.0, 0.10, 0.5, &mut out);
            tone(880.0, 0.14, 0.5, &mut out);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cue_classification() {
        assert_eq!(cue_for(false, false), Some(SoundCue::Move));
        assert_eq!(cue_for(false, true), Some(SoundCue::Check));
        assert_eq!(cue_for(true, false), Some(SoundCue::Capture));
        // A capturing check plays the capture cue (capture wins).
        assert_eq!(cue_for(true, true), Some(SoundCue::Capture));
    }

    #[test]
    fn recording_sink_records() {
        let mut sink = RecordingSink::default();
        sink.play(SoundCue::Move);
        sink.play(SoundCue::Check);
        assert_eq!(sink.cues, vec![SoundCue::Move, SoundCue::Check]);
    }

    #[test]
    fn player_respects_mute() {
        // No audio device is touched in either case (feature off by default;
        // with the feature on, a missing device just yields NO player —
        // `Player::new` returns None, sound is optional polish, never a
        // startup failure). The old `.expect("player builds")` contradicted
        // that contract and panicked on device-less runners (CI): the fix
        // is to treat None as the valid silent outcome it is.
        let Some(mut muted) = Player::new(true) else {
            // Headless (no audio device): nothing to verify beyond the
            // feature-off path below, which always builds an inert player.
            return;
        };
        assert!(!muted.play(SoundCue::Move), "muted player emits nothing");
        muted.set_muted(false);
        assert!(!muted.is_muted());
        // Unmuted: the cue is emitted (true). Whether a device exists only
        // affects audibility, not the return value.
        let Some(mut live) = Player::new(false) else {
            return;
        };
        assert!(live.play(SoundCue::Capture));
    }
}
