//! Reads a song from a network while it plays.
//!
//! [`Arriving`] is a [`ReadAt`] over ranged requests: `runepact_reader::open_streaming_lazy_with` opens a song through it with
//! the first and the last bytes of the file, and each chunk of the sound arrives when the reader comes to it. What has
//! arrived is kept in a file, so that a repeat or a jump back asks for nothing again.
//!
//! The requests themselves are the app's: it implements [`Ranges`] with the HTTP client of its platform. This crate opens no
//! connection, and it judges no byte: the song's own checksums do, in the reader.
//!
//! A read waits for the network, and when it is gone, for all tries: 8 seconds and the client's own timeouts. Never make one on an audio thread: read ahead on a
//! thread of your own, and hand the audio thread sound that is ready.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use runepact_reader::{ReadAt, ReadAtError};

/// The fewest bytes of one request, unless less is missing: the song's opening reads are small and side by side.
pub const LEAST: u64 = 64 * 1024;
/// How often a request that brings nothing is made again.
pub const RETRIES: u32 = 5;

/// Why a request brought less than it was asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// The connection was cut, or was silent for too long. It is tried again.
    Cut,
    /// The song is not there any more: 404 or 410.
    Gone,
    /// The file is another one now: 200 to a request with `If-Range`, or another length or tag.
    Changed,
    /// Any other answer, with its status. Whether to wait or to sign in again is the app's to know.
    Refused(u16),
}

impl fmt::Display for Trouble {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Trouble::Cut => f.write_str("NETWORK_STALLED"),
            Trouble::Gone => f.write_str("ARCHIVE_GONE"),
            Trouble::Changed => f.write_str("ARCHIVE_CHANGED"),
            Trouble::Refused(status) => write!(f, "HTTP {status}"),
        }
    }
}

impl std::error::Error for Trouble {}

/// Ranged requests for one file.
pub trait Ranges {
    /// Asks for the bytes `from..to` and hands `body` each piece as it comes, in order.
    ///
    /// Send the file's tag as `If-Range`, and give `Ok` only for a 206 of that file whose `Content-Range` begins at `from`. A
    /// body that ends early is `Ok` or [`Trouble::Cut`]: what came of it is used either way.
    fn get(&mut self, from: u64, to: u64, body: &mut dyn FnMut(&[u8])) -> Result<(), Trouble>;

    /// Waits before the next try.
    fn wait(&mut self, time: Duration) {
        std::thread::sleep(time);
    }
}

/// What has arrived so far, and how fast.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Arrived {
    /// Bytes of the file that are here.
    pub bytes: u64,
    /// Requests made, with those that were made again.
    pub requests: u32,
    /// The time spent on them, waits included.
    pub time: Duration,
}

impl Arrived {
    /// Bytes a second over all requests so far, or `None` before the first has brought some.
    pub fn rate(&self) -> Option<u64> {
        let time = self.time.as_secs_f64();
        (self.bytes > 0 && time > 0.0).then(|| (self.bytes as f64 / time) as u64)
    }
}

#[derive(Default)]
struct State {
    /// The ranges that are in the store: from, to. No two of them touch.
    held: BTreeMap<u64, u64>,
    /// The end of the last read: a song's file is in the order in which it plays.
    read_to: u64,
    arrived: Arrived,
    /// The trouble that no further try can mend, or the one that outlasted all tries.
    trouble: Option<Trouble>,
}

/// The locks are taken in this order, and none but the network's is held during a request.
struct Shared<N> {
    network: Mutex<N>,
    state: Mutex<State>,
    store: Mutex<File>,
}

/// A song's file, of which only what was asked for has arrived. A clone is another handle to the same file: give one to the
/// reader, and keep one to read ahead with and to ask how it goes.
pub struct Arriving<N> {
    len: u64,
    shared: Arc<Shared<N>>,
}

impl<N> Clone for Arriving<N> {
    fn clone(&self) -> Self {
        Arriving {
            len: self.len,
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<N> fmt::Debug for Arriving<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (f.debug_struct("Arriving").field("len", &self.len)).finish_non_exhaustive()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<N: Ranges> Arriving<N> {
    /// A file of `len` bytes that arrives through `network` into `store`: an empty file of the app's own, open for reading and
    /// writing, that nothing else writes to.
    pub fn new(len: u64, network: N, store: File) -> Arriving<N> {
        let shared = Arc::new(Shared {
            network: Mutex::new(network),
            state: Mutex::default(),
            store: Mutex::new(store),
        });
        Arriving { len, shared }
    }

    /// What has arrived so far.
    pub fn arrived(&self) -> Arrived {
        lock(&self.shared.state).arrived
    }

    /// Why the last request failed, if it was the network's fault. The reader's refusal says only that bytes were missing.
    pub fn trouble(&self) -> Option<Trouble> {
        lock(&self.shared.state).trouble
    }

    /// Takes the network back, to go on with another one: a renewed ticket, or a connection that is there again. What has
    /// arrived stays.
    pub fn replace_network(&self, network: N) -> N {
        let before = std::mem::replace(&mut *lock(&self.shared.network), network);
        lock(&self.shared.state).trouble = None;
        before
    }

    /// Brings the next piece that is missing within `bytes` after the last read, at most [`LEAST`] bytes of it, and says
    /// whether there was one. Call it on a thread of its own until it says no, and again after more has been read. A read of
    /// what is here does not wait for it, and any other read waits for one piece at most.
    pub fn read_ahead(&self, bytes: u64) -> Result<bool, Trouble> {
        let mut network = lock(&self.shared.network);
        let gap = {
            let state = lock(&self.shared.state);
            state.missing(
                state.read_to,
                self.len.min(state.read_to.saturating_add(bytes)),
            )
        };
        let Some((from, to)) = gap else {
            return Ok(false);
        };
        match self.fetch(&mut network, from, to.min(from + LEAST)) {
            Ok(()) => Ok(true),
            Err(_) => Err(self.trouble().unwrap_or(Trouble::Cut)),
        }
    }

    fn fetch(&self, network: &mut N, from: u64, to: u64) -> Result<(), ReadAtError> {
        let (mut at, mut tries) = (from, 0);
        while at < to {
            if let Some(trouble) = self.trouble() {
                return Err(ReadAtError::Custom(trouble.to_string()));
            }
            let begun = Instant::now();
            let (mut came, mut stored) = (0u64, Ok(()));
            let answer = network.get(at, to, &mut |piece| {
                // A server that sends more than it was asked for is not believed.
                let piece = &piece[..piece.len().min((to - at - came) as usize)];
                if stored.is_ok() {
                    let mut store = lock(&self.shared.store);
                    stored = (store.seek(SeekFrom::Start(at + came)))
                        .and_then(|_| store.write_all(piece));
                    came += piece.len() as u64;
                }
            });
            stored?;
            let mut trouble = None;
            if came > 0 {
                tries = 0;
            }
            match answer {
                Ok(()) | Err(Trouble::Cut) if at + came < to => {
                    tries += 1;
                    if tries > RETRIES {
                        trouble = Some(Trouble::Cut);
                    } else {
                        let quarters = 1 << (tries - 1);
                        network.wait(Duration::from_millis(250 * quarters));
                    }
                }
                Err(other) if at + came < to => trouble = Some(other),
                _ => {}
            }
            let mut state = lock(&self.shared.state);
            if came > 0 {
                state.keep(at, at + came);
                at += came;
            }
            state.trouble = trouble;
            state.arrived.requests += 1;
            state.arrived.time += begun.elapsed();
        }
        Ok(())
    }
}

impl State {
    /// The first range in `from..to` that is not here.
    fn missing(&self, from: u64, to: u64) -> Option<(u64, u64)> {
        let from = match self.held.range(..=from).next_back() {
            Some((_, &end)) if end > from => end,
            _ => from,
        };
        let to = (self.held.range(from..).next()).map_or(to, |(&next, _)| next.min(to));
        (from < to).then_some((from, to))
    }

    /// Widens a small gap to [`LEAST`] bytes, forwards and then backwards, over nothing that is here.
    fn widened(&self, from: u64, to: u64, len: u64) -> (u64, u64) {
        let next = (self.held.range(to..).next()).map_or(len, |(&next, _)| next);
        let to = to.max(next.min(from + LEAST));
        let before = (self.held.range(..=from).next_back()).map_or(0, |(_, &end)| end);
        (from.min(before.max(to.saturating_sub(LEAST))), to)
    }

    fn keep(&mut self, from: u64, to: u64) {
        let start = match self.held.range(..=from).next_back() {
            Some((&start, &end)) if end == from => start,
            _ => from,
        };
        let end = self.held.remove(&to).unwrap_or(to);
        self.held.insert(start, end);
        self.arrived.bytes += to - from;
    }
}

impl<N: Ranges> ReadAt for Arriving<N> {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), ReadAtError> {
        let end = (offset.checked_add(buf.len() as u64)).filter(|&end| end <= self.len);
        let Some(end) = end else {
            return Err(ReadAtError::UnexpectedEof {
                offset,
                len: buf.len(),
            });
        };
        let missing = || lock(&self.shared.state).missing(offset, end);
        if missing().is_some() {
            let mut network = lock(&self.shared.network);
            while let Some((from, to)) = missing() {
                let (from, to) = lock(&self.shared.state).widened(from, to, self.len);
                self.fetch(&mut network, from, to)?;
            }
        }
        lock(&self.shared.state).read_to = end;
        ReadAt::read_exact_at(&*lock(&self.shared.store), offset, buf)
    }
}

/// Which of a song's two files to play.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quality {
    /// The song as it was published.
    Full,
    /// Its smaller file, `.sasplay.low`.
    Low,
}

/// How much faster than the music a song has to arrive: the network of a listener on the move is not steady.
const MARGIN: f64 = 1.5;

/// The file to play on a network of `rate` bytes a second, for a song of `seconds`: the full one if it arrives half as
/// fast again as it plays. Ask again when a rate is known, and again after a wait: a scene boundary is a place to change over.
pub fn quality(rate: Option<u64>, full: u64, low: Option<u64>, seconds: f64) -> Quality {
    let needs = full as f64 / seconds.max(1.0) * MARGIN;
    match (rate, low) {
        (Some(rate), Some(low)) if low < full && (rate as f64) < needs => Quality::Low,
        _ => Quality::Full,
    }
}
