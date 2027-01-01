//! What is heard now, as opposed to what was rendered last.
//!
//! A device plays a block some time after the callback filled it: a few milliseconds on a cable, often 200 over
//! Bluetooth. Lyrics, lights and video belong with what is heard. [`PresentationClock`] says which frame that is, which
//! scene it lies in, and where in the song.
//!
//! The only clock is the count of frames given to the device. No wall clock moves it, and it never goes back: not for
//! a seek, a pause or a change of the device's latency. A seek moves [`PresentationClock::audible_song_frame`], one
//! latency later, when it is heard.

use std::sync::atomic::{AtomicU32, Ordering};

use wayfinder::ThemeId;

const NS_PER_SECOND: u128 = 1_000_000_000;

/// What is heard at the start of the latest audio callback ([`crate::MinstrelControls::presentation`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct PresentationClock {
    /// The device's sample rate; 0 before the first callback.
    pub sample_rate_hz: u32,
    /// Frames given to the device so far, the latest callback's included, and silence while paused.
    pub rendered_frames: u64,
    /// How long after its callback a frame is heard, in frames.
    pub output_latency_frames: u32,
    /// [`Self::output_latency_frames`] in nanoseconds.
    pub output_latency_ns: u64,
    /// Whether the latency is known: the device says it, or the host did
    /// ([`crate::MinstrelControls::set_output_latency_frames`]). If not, it is taken to be 0.
    pub latency_known: bool,
    /// The frame, of all that were given to the device, that is heard as the callback begins. It never goes back.
    pub audible_frame: u64,
    /// Where in the song that frame is, in the unit of [`crate::MinstrelControls::request_seek`].
    pub audible_song_frame: u64,
    /// The scene that frame belongs to; `None` outside interactive mode.
    pub audible_scene: Option<ThemeId>,
    /// [`Self::audible_frame`] as time, in nanoseconds of audio. It runs on through a change of the sample rate.
    pub presentation_time_ns: u64,
    /// When the callback began, in nanoseconds: on the host's monotonic clock (`runecraft_rt::clock`), or in a browser
    /// and on Android the time that the call was given.
    pub host_ns: u64,
    /// The exact place in the song, and how it moves on from there.
    place: Place,
    /// Scene-local beat-grid anchor at the end of the latest rendered block, for beat-locked Rune Charms.
    pub(crate) scene_beat: Option<SceneBeatSync>,
}

/// Scene-local beat-grid anchor at the end of the latest rendered block (`48_000 Hz` song frames).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct SceneBeatSync {
    /// Signed scene-local frame at the end of the latest rendered block (in `48_000 Hz` song frames, where `0.0` is
    /// Bar 1, Beat 1 of the active/incoming scene).
    pub end_scene_frame: f64,
    /// Song frames advanced per host device frame during the latest block (`0.0` while paused or waiting for bytes).
    pub step: f64,
    /// Active scene tempo in milli-BPM (`0` when the song does not specify a tempo for this scene).
    pub milli_bpm: u32,
}

impl PresentationClock {
    /// The same clock at a later moment of [`Self::host_ns`]'s clock, for a screen that draws more often than the
    /// callback comes. It stops at the last frame that was rendered.
    ///
    /// A scene change or a seek that is heard before the next callback shows with that callback.
    #[must_use]
    pub fn at(mut self, now_ns: u64) -> Self {
        let rate = u128::from(self.sample_rate_hz);
        let passed = u128::from(now_ns.saturating_sub(self.host_ns)) * rate / NS_PER_SECOND;
        let room = self.rendered_frames.saturating_sub(self.audible_frame);
        let frames = u64::try_from(passed).unwrap_or(u64::MAX).min(room);
        if frames > 0 {
            self.audible_frame += frames;
            self.presentation_time_ns += frames_to_ns(frames, self.sample_rate_hz);
            self.place = self.place.after(frames);
            self.audible_song_frame = self.place.at as u64;
        }
        self
    }
}

pub(crate) fn frames_to_ns(frames: u64, rate: u32) -> u64 {
    (u128::from(frames) * NS_PER_SECOND / u128::from(rate.max(1))) as u64
}

/// A place in the song and how it moves.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Place {
    /// The song's frame.
    pub at: f64,
    /// Song frames for each frame of the device; 0 while the song stands still.
    pub step: f64,
    /// Where the song ends, if it does.
    pub end: Option<f64>,
    /// Whether it begins again there.
    pub repeats: bool,
}

impl Place {
    /// The place `frames` frames of the device later.
    pub fn after(mut self, frames: u64) -> Self {
        self.at += frames as f64 * self.step;
        if let Some(end) = self.end {
            if self.repeats && end > 0.0 {
                self.at %= end;
            } else {
                self.at = self.at.min(end);
            }
        }
        self
    }

    /// Whether the song goes on here as `other` says: no jump, and no other speed or end.
    fn goes_on_as(&self, other: &Self) -> bool {
        // Less than two frames is rounding, not a jump.
        let mut gap = (self.at - other.at).abs();
        if let (true, Some(end)) = (self.repeats, self.end) {
            gap = gap.min((end - gap).abs());
        }
        gap < 2.0
            && self.step == other.step
            && self.end == other.end
            && self.repeats == other.repeats
    }
}

/// From frame `from` on, the device gets `scene`, and the song from `place`.
#[derive(Clone, Copy, Debug, Default)]
struct Anchor {
    from: u64,
    place: Place,
    scene: Option<ThemeId>,
}

/// Anchors kept. A speed that is being changed takes one for each callback, so at 128 frames and 48 kHz this is
/// 0.7 seconds of sound on its way to the ear, and far more of anything else.
const ANCHORS: usize = 256;

/// The audio thread's side of the clock.
#[derive(Clone)]
pub(crate) struct AudioClock {
    rate: u32,
    rendered: u64,
    audible: u64,
    /// A frame and its time; what follows is counted from there at the present rate.
    since: (u64, u64),
    latency: Option<u32>,
    host_ns: u64,
    /// What was rendered, oldest first from `next`, which is overwritten next.
    anchors: Box<[Anchor; ANCHORS]>,
    next: usize,
    kept: usize,
    /// The scene at the end of what was rendered; `None` if the next block has to say it.
    pub scene: Option<Option<ThemeId>>,
    /// Scene-local beat-grid anchor at the end of what was rendered.
    pub scene_beat: Option<SceneBeatSync>,
}

impl AudioClock {
    pub fn new(rate: u32) -> Self {
        Self {
            rate: rate.max(1),
            rendered: 0,
            audible: 0,
            since: (0, 0),
            latency: None,
            host_ns: 0,
            anchors: Box::new([Anchor::default(); ANCHORS]),
            next: 0,
            kept: 0,
            scene: None,
            scene_beat: None,
        }
    }

    pub fn rendered(&self) -> u64 {
        self.rendered
    }

    /// The device runs at `rate` from here on. What an earlier stream still held counts as heard.
    pub fn set_rate(&mut self, rate: u32) {
        let rate = rate.max(1);
        if rate != self.rate {
            self.since = (self.rendered, self.time_of(self.audible));
            self.audible = self.rendered;
            self.rate = rate;
        }
    }

    fn time_of(&self, frame: u64) -> u64 {
        self.since.1 + frames_to_ns(frame.saturating_sub(self.since.0), self.rate)
    }

    /// A callback begins: its first frame is heard `latency` frames from now.
    pub fn begin(&mut self, host_ns: u64, latency: Option<u32>) {
        self.host_ns = host_ns;
        self.latency = latency;
        let heard = self
            .rendered
            .saturating_sub(u64::from(latency.unwrap_or(0)));
        // The latency wanders, and grows when a headset joins. Sound that was heard stays heard.
        self.audible = self.audible.max(heard);
    }

    /// Counts `frames` more as given to the device.
    pub fn rendered_more(&mut self, frames: usize) {
        self.rendered += frames as u64;
    }

    /// What the device gets from frame `from` on. Calls come in the order of `from`.
    pub fn note(&mut self, from: u64, place: Place, scene: Option<ThemeId>) {
        self.scene = Some(scene);
        let newest = (self.next + ANCHORS - 1) % ANCHORS;
        if self.kept > 0 {
            let last = &mut self.anchors[newest];
            if last.from == from {
                (last.place, last.scene) = (place, scene);
                return;
            }
            if last.scene == scene && last.place.after(from - last.from).goes_on_as(&place) {
                return;
            }
        }
        self.anchors[self.next] = Anchor { from, place, scene };
        self.next = (self.next + 1) % ANCHORS;
        self.kept = (self.kept + 1).min(ANCHORS);
    }

    /// What the device got at `frame`; the oldest that is known, if that is later.
    fn heard_at(&self, frame: u64) -> (Place, Option<ThemeId>) {
        let mut found = Anchor::default();
        for back in 1..=self.kept {
            found = self.anchors[(self.next + ANCHORS - back) % ANCHORS];
            if found.from <= frame {
                break;
            }
        }
        (
            found.place.after(frame.saturating_sub(found.from)),
            found.scene,
        )
    }

    pub fn now(&self) -> PresentationClock {
        let (place, scene) = self.heard_at(self.audible);
        let latency = self.latency.unwrap_or(0);
        PresentationClock {
            sample_rate_hz: self.rate,
            rendered_frames: self.rendered,
            output_latency_frames: latency,
            output_latency_ns: frames_to_ns(u64::from(latency), self.rate),
            latency_known: self.latency.is_some(),
            audible_frame: self.audible,
            audible_song_frame: place.at as u64,
            audible_scene: scene,
            presentation_time_ns: self.time_of(self.audible),
            host_ns: self.host_ns,
            place,
            scene_beat: self.scene_beat,
        }
    }
}

const WORDS: usize = 27;
const NONE: u32 = u32::MAX;

/// A [`PresentationClock`] for other threads. The audio thread writes and never waits; a reader that comes while it
/// writes reads again. 32-bit words, because not every target has wider atomics.
#[derive(Debug)]
pub(crate) struct Published {
    /// Even while the words are whole, odd while they are written.
    guard: AtomicU32,
    words: [AtomicU32; WORDS],
}

impl Default for Published {
    fn default() -> Self {
        let published = Self {
            guard: AtomicU32::new(0),
            words: [const { AtomicU32::new(0) }; WORDS],
        };
        published.store(&PresentationClock::default());
        published
    }
}

impl Published {
    /// Audio thread only.
    pub fn store(&self, clock: &PresentationClock) {
        let place = clock.place;
        let sb = clock.scene_beat.unwrap_or_default();
        let flags = u32::from(clock.latency_known)
            | u32::from(place.repeats) << 1
            | u32::from(place.end.is_some()) << 2
            | u32::from(clock.scene_beat.is_some()) << 3;
        let mut words = [0; WORDS];
        words[0] = clock.sample_rate_hz;
        words[1] = clock.output_latency_frames;
        words[2] = flags;
        words[3] = clock.audible_scene.map_or(NONE, |scene| scene.0);
        words[4] = sb.milli_bpm;
        let wide = [
            clock.rendered_frames,
            clock.output_latency_ns,
            clock.audible_frame,
            clock.audible_song_frame,
            clock.presentation_time_ns,
            clock.host_ns,
            place.at.to_bits(),
            place.step.to_bits(),
            place.end.unwrap_or(0.0).to_bits(),
            sb.end_scene_frame.to_bits(),
            sb.step.to_bits(),
        ];
        for (pair, value) in words[5..].as_chunks_mut::<2>().0.iter_mut().zip(wide) {
            *pair = [value as u32, (value >> 32) as u32];
        }
        let guard = self.guard.load(Ordering::Relaxed);
        self.guard.store(guard.wrapping_add(1), Ordering::SeqCst);
        for (word, value) in self.words.iter().zip(words) {
            word.store(value, Ordering::SeqCst);
        }
        self.guard.store(guard.wrapping_add(2), Ordering::SeqCst);
    }

    pub fn load(&self) -> PresentationClock {
        let words = loop {
            let guard = self.guard.load(Ordering::SeqCst);
            let words: [u32; WORDS] =
                core::array::from_fn(|i| self.words[i].load(Ordering::SeqCst));
            if guard & 1 == 0 && self.guard.load(Ordering::SeqCst) == guard {
                break words;
            }
            std::hint::spin_loop();
        };
        let wide = |i: usize| u64::from(words[5 + 2 * i]) | u64::from(words[6 + 2 * i]) << 32;
        PresentationClock {
            sample_rate_hz: words[0],
            output_latency_frames: words[1],
            latency_known: words[2] & 1 != 0,
            audible_scene: (words[3] != NONE).then_some(ThemeId(words[3])),
            rendered_frames: wide(0),
            output_latency_ns: wide(1),
            audible_frame: wide(2),
            audible_song_frame: wide(3),
            presentation_time_ns: wide(4),
            host_ns: wide(5),
            place: Place {
                at: f64::from_bits(wide(6)),
                step: f64::from_bits(wide(7)),
                end: (words[2] & 4 != 0).then_some(f64::from_bits(wide(8))),
                repeats: words[2] & 2 != 0,
            },
            scene_beat: (words[2] & 8 != 0).then_some(SceneBeatSync {
                end_scene_frame: f64::from_bits(wide(9)),
                step: f64::from_bits(wide(10)),
                milli_bpm: words[4],
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn playing(at: f64) -> Place {
        Place {
            at,
            step: 1.0,
            end: None,
            repeats: false,
        }
    }

    /// One callback of `frames` frames that goes on with the song.
    fn block(clock: &mut AudioClock, frames: usize, latency: u32) -> PresentationClock {
        clock.begin(0, Some(latency));
        clock.rendered_more(frames);
        clock.now()
    }

    #[test]
    fn a_latency_that_wanders_or_grows_never_takes_the_clock_back() {
        let mut clock = AudioClock::new(48_000);
        clock.note(0, playing(0.0), None);
        let (mut frame, mut time) = (0, 0);
        for number in 0..4000_u32 {
            // A millisecond either way; then a headset of 250 ms joins, and leaves.
            let headset = if (1000..2500).contains(&number) {
                12_000
            } else {
                0
            };
            let now = block(&mut clock, 128, 480 + headset + number * 7919 % 97);
            assert!(now.audible_frame >= frame && now.presentation_time_ns >= time);
            assert!(now.audible_frame <= now.rendered_frames);
            (frame, time) = (now.audible_frame, now.presentation_time_ns);
        }
        assert!(frame > 128 * 3999 - 600, "it runs again after the headset");
    }

    #[test]
    fn a_change_of_rate_keeps_the_time_and_hours_do_not_drift() {
        let mut clock = AudioClock::new(44_100);
        clock.note(0, playing(0.0), None);
        let mut expected = 0_u128;
        let mut before = 0;
        for rate in [44_100, 48_000, 96_000, 44_100] {
            clock.set_rate(rate);
            let now = block(&mut clock, 0, 0);
            assert!(now.presentation_time_ns.abs_diff(before) < 1_000);
            // Three hours, in callbacks whose length divides no rate.
            let callbacks = u64::from(rate) * 3 * 3600 / 441;
            for _ in 0..callbacks {
                block(&mut clock, 441, 0);
            }
            before = block(&mut clock, 0, 0).presentation_time_ns;
            expected += u128::from(callbacks) * 441 * NS_PER_SECOND / u128::from(rate);
            assert!(u128::from(before).abs_diff(expected) < 1_000);
        }
    }

    #[test]
    fn at_a_new_rate_the_sound_of_the_old_stream_counts_as_heard() {
        let mut clock = AudioClock::new(48_000);
        clock.note(0, playing(0.0), None);
        block(&mut clock, 48_000, 0);
        let now = block(&mut clock, 128, 4800);
        assert_eq!(now.presentation_time_ns, 900_000_000);
        clock.set_rate(48_000);
        assert_eq!(
            clock.now().audible_frame,
            43_200,
            "the same rate is no change"
        );
        clock.set_rate(96_000);
        let now = block(&mut clock, 9600, 0);
        assert_eq!(now.audible_frame, 48_128);
        assert_eq!(now.presentation_time_ns, 900_000_000);
        assert_eq!(block(&mut clock, 0, 0).presentation_time_ns, 1_000_000_000);
    }

    #[test]
    fn between_callbacks_it_moves_with_the_time_but_not_past_what_was_rendered() {
        let mut clock = AudioClock::new(48_000);
        let place = Place {
            at: 90.0,
            step: 0.5,
            end: Some(100.0),
            repeats: true,
        };
        clock.note(0, place, Some(ThemeId(3)));
        clock.begin(7_000_000, Some(0));
        clock.rendered_more(480);
        let now = clock.now();
        assert_eq!(now.at(6_000_000), now);
        let later = now.at(8_000_000);
        assert_eq!(later.audible_frame, 48);
        assert_eq!(later.presentation_time_ns, 1_000_000);
        assert_eq!(later.audible_song_frame, 14, "90 + 24 in a loop of 100");
        assert_eq!(later.audible_scene, Some(ThemeId(3)));
        assert_eq!(now.at(u64::MAX).audible_frame, 480);
        assert_eq!(
            PresentationClock::default().at(5),
            PresentationClock::default()
        );
    }

    #[test]
    fn what_goes_on_as_before_takes_no_anchor_and_old_ones_make_room() {
        let mut clock = AudioClock::new(48_000);
        let looped = |at| Place {
            at,
            step: 1.0,
            end: Some(64.0),
            repeats: true,
        };
        for from in (0..12_800).step_by(128) {
            clock.note(from, looped(0.0), None);
        }
        clock.note(12_800, looped(63.5), None);
        assert_eq!(clock.kept, 1, "a loop is no jump");
        for number in 1..=ANCHORS as u64 + 10 {
            clock.note(12_800 + number, playing(number as f64 * 1000.0), None);
        }
        assert_eq!(clock.kept, ANCHORS);
        let (newest, _) = clock.heard_at(u64::MAX >> 20);
        assert!(newest.at >= 266_000.0);
        assert_eq!(clock.heard_at(0).0.at, 11_000.0, "the oldest that is left");
    }

    #[test]
    fn a_reader_never_sees_two_callbacks_mixed() {
        let published = Published::default();
        let clock = |n: u64| PresentationClock {
            sample_rate_hz: n as u32,
            rendered_frames: n << 32 | n,
            output_latency_frames: n as u32,
            output_latency_ns: n,
            latency_known: n & 1 != 0,
            audible_frame: n,
            audible_song_frame: n,
            audible_scene: (!n.is_multiple_of(3)).then_some(ThemeId(n as u32)),
            presentation_time_ns: n << 33,
            host_ns: n,
            place: Place {
                at: n as f64,
                step: n as f64 / 2.0,
                end: (!n.is_multiple_of(5)).then_some(n as f64),
                repeats: n & 2 != 0,
            },
            scene_beat: (!n.is_multiple_of(4)).then_some(SceneBeatSync {
                end_scene_frame: n as f64 * 1.5,
                step: 1.0,
                milli_bpm: 120_000 + (n as u32 % 40_000),
            }),
        };
        published.store(&clock(0));
        let done = AtomicU32::new(0);
        std::thread::scope(|threads| {
            for _ in 0..3 {
                threads.spawn(|| {
                    let mut last = 0;
                    while done.load(Ordering::Relaxed) == 0 {
                        let read = published.load();
                        assert_eq!(read, clock(read.host_ns));
                        assert!(read.host_ns >= last);
                        last = read.host_ns;
                    }
                });
            }
            for n in 0..300_000 {
                published.store(&clock(n));
            }
            done.store(1, Ordering::Relaxed);
        });
    }
}
