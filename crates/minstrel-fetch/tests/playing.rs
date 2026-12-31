//! Songs played while they arrive: over HTTP from a server on this machine that behaves badly, and over links of a given
//! speed whose time is only counted.

use std::cell::Cell;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aethergate::Offline;
use minstrel_engine::MinstrelControls;
use minstrel_engine::song::{Ending, open_arriving_song, open_arriving_song_with, open_song_with};
use minstrel_fetch::{Arriving, LEAST, Quality, RETRIES, Ranges, Trouble, quality};
use runepact_reader::{Limits, ReadAt, open_streaming_lazy_with};
use runepact_writer::{Scene, Song, Stay, quiet_ends, write};

const RATE: usize = 48_000;

fn limits() -> Limits {
    Limits {
        decoded_frames: u64::MAX,
        ..Limits::default()
    }
}

/// Three scenes, 78 s of them, with noise so that they are as large as music is.
fn song() -> Vec<u8> {
    let mut noise = 1u32;
    let stay = 96_000..192_000;
    let sounds: Vec<Vec<i16>> = [2_400_000, 720_000, 624_000]
        .iter()
        .map(|&frames| {
            let mut sound: Vec<i16> = (0..frames * 2)
                .map(|n| {
                    noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    ((n * 13) % 12_000) as i16 - 6_000 + (noise >> 24) as i16
                })
                .collect();
            quiet_ends(&mut sound, &stay);
            sound
        })
        .collect();
    let scenes = (sounds.iter().zip(["a", "b", "c"]))
        .map(|(samples, id)| Scene {
            id,
            name: id,
            bpm: 120,
            samples,
        })
        .collect();
    write(&Song {
        id: "a-song",
        scenes,
        order: vec![0, 1, 2],
        joins: vec![],
        stay: Stay {
            place: 0,
            frames: stay,
        },
        final_silence_frames: 12_000,
    })
    .unwrap()
}

/// An empty file that goes away with its handle.
fn store() -> File {
    static NUMBER: AtomicU32 = AtomicU32::new(0);
    let number = NUMBER.fetch_add(1, Ordering::Relaxed);
    let name = format!("minstrel-fetch-{}-{number}", std::process::id());
    let path = std::env::temp_dir().join(name);
    let mut open = File::options();
    let file = open.read(true).write(true).create_new(true).open(&path);
    let _ = std::fs::remove_file(&path);
    file.unwrap()
}

/// What the server does with one request.
#[derive(Clone, Copy)]
enum Act {
    Serve,
    /// Closes the connection after this many bytes of the body.
    CutAfter(usize),
    /// Closes it before any answer.
    Silent,
    Status(u16),
}

/// Serves `bytes` on a port of this machine; `act` says what to do with each request, by its number.
fn serve(bytes: Arc<Vec<u8>>, act: impl Fn(usize) -> Act + Send + 'static) -> SocketAddr {
    let mut ports = 12_400..12_999;
    let listener = ports
        .find_map(|port| TcpListener::bind(("127.0.0.1", port)).ok())
        .unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for (number, connection) in listener.incoming().enumerate() {
            let mut connection = connection.unwrap();
            let (mut range, mut tagged) = (0..0, false);
            for line in BufReader::new(&connection).lines() {
                let line = line.unwrap();
                if let Some(asked) = line.strip_prefix("Range: bytes=") {
                    let (from, last) = asked.split_once('-').unwrap();
                    range = from.parse().unwrap()..last.parse::<usize>().unwrap() + 1;
                }
                tagged |= line == "If-Range: \"the-song\"";
                if line.is_empty() {
                    break;
                }
            }
            assert!(tagged);
            let body = &bytes[range.clone()];
            let (status, body) = match act(number) {
                Act::Silent => continue,
                Act::Serve => (206, body),
                Act::CutAfter(count) => (206, &body[..count.min(body.len())]),
                Act::Status(status) => (status, &b"not the song"[..]),
            };
            let (from, last, len) = (range.start, range.end - 1, bytes.len());
            let head = format!(
                "HTTP/1.1 {status} X\r\nContent-Range: bytes {from}-{last}/{len}\r\nContent-Length: {}\r\n\r\n",
                range.len()
            );
            let _ = connection.write_all(head.as_bytes());
            let _ = connection.write_all(body);
        }
    });
    address
}

/// The least an HTTP client can be. It notes how long it was told to wait, and does not.
struct Http {
    address: SocketAddr,
    waited: Arc<Mutex<Vec<u128>>>,
}

impl Http {
    fn new(address: SocketAddr) -> Http {
        let waited = Arc::default();
        Http { address, waited }
    }
}

impl Ranges for Http {
    fn get(&mut self, from: u64, to: u64, body: &mut dyn FnMut(&[u8])) -> Result<(), Trouble> {
        let cut = |_| Trouble::Cut;
        let mut connection = TcpStream::connect(self.address).map_err(cut)?;
        let timeout = Some(Duration::from_secs(5));
        connection.set_read_timeout(timeout).map_err(cut)?;
        let last = to - 1;
        let ask = format!(
            "GET /song HTTP/1.1\r\nHost: localhost\r\nRange: bytes={from}-{last}\r\nIf-Range: \"the-song\"\r\n\r\n"
        );
        connection.write_all(ask.as_bytes()).map_err(cut)?;
        let mut answer = BufReader::new(connection);
        let mut line = String::new();
        answer.read_line(&mut line).map_err(cut)?;
        let status = line.split(' ').nth(1).ok_or(Trouble::Cut)?;
        match status.parse().map_err(|_| Trouble::Cut)? {
            206 => {}
            200 => return Err(Trouble::Changed),
            404 | 410 => return Err(Trouble::Gone),
            other => return Err(Trouble::Refused(other)),
        }
        while line != "\r\n" {
            line.clear();
            if answer.read_line(&mut line).map_err(cut)? == 0 {
                return Err(Trouble::Cut);
            }
        }
        let mut piece = [0; 10_000];
        loop {
            match answer.read(&mut piece).map_err(cut)? {
                0 => return Ok(()),
                count => body(&piece[..count]),
            }
        }
    }

    fn wait(&mut self, time: Duration) {
        self.waited.lock().unwrap().push(time.as_millis());
    }
}

const BLOCK: usize = 2_400;

#[test]
fn a_song_plays_over_a_bad_network_as_it_does_from_memory() {
    let bytes = Arc::new(song());
    // Every third answer is cut, and one of them never comes.
    let address = serve(Arc::clone(&bytes), |number| match number {
        4 => Act::Silent,
        n if n % 3 == 1 => Act::CutAfter(20_000),
        _ => Act::Serve,
    });
    let source = Arriving::new(bytes.len() as u64, Http::new(address), store());
    let arriving = open_arriving_song_with(source.clone(), 1 << 20, &limits()).unwrap();
    let opened = source.arrived().bytes;
    let mut played = arriving.into_process(Ending::Stop, Arc::default());
    let mut whole = (open_song_with(&bytes, &limits()).unwrap())
        .start(Ending::Stop, Arc::<MinstrelControls>::default());

    // The app's other thread.
    let ahead = source.clone();
    let reader = std::thread::spawn(move || {
        while ahead.arrived().bytes < ahead.len() {
            if !ahead.read_ahead(512 * 1024).unwrap() {
                std::thread::yield_now();
            }
        }
    });
    let (mut got, mut want) = ([0.0; BLOCK * 2], [0.0; BLOCK * 2]);
    let mut loud = 0;
    for block in 0..80 * RATE / BLOCK {
        played.render_interleaved(BLOCK, 2, &mut got);
        whole.render_interleaved(BLOCK, 2, &mut want);
        assert!(got == want, "block {block}");
        loud += usize::from(got.iter().any(|s| s.abs() > 0.05));
    }
    reader.join().unwrap();
    assert!(loud > 70 * RATE / BLOCK, "{loud}");
    assert!(opened < 2 * LEAST + 1, "{opened}");
    let arrived = source.arrived();
    assert_eq!((arrived.bytes, source.trouble()), (source.len(), None));
    println!(
        "{} bytes, {opened} to open it, {} requests",
        source.len(),
        arrived.requests
    );
}

#[test]
fn trouble_has_a_name_and_ends_the_tries() {
    let bytes = Arc::new(song());
    let len = bytes.len() as u64;
    let mut byte = [0; 1];
    for (status, trouble) in [
        (404, Trouble::Gone),
        (410, Trouble::Gone),
        (200, Trouble::Changed),
        (429, Trouble::Refused(429)),
    ] {
        let served = Arc::clone(&bytes);
        let address = serve(served, move |n| {
            if n == 1 {
                Act::Status(status)
            } else {
                Act::Serve
            }
        });
        let source = Arriving::new(len, Http::new(address), store());
        source.read_exact_at(0, &mut byte).unwrap();
        assert!(source.read_exact_at(1 << 20, &mut byte).is_err());
        assert_eq!(source.trouble(), Some(trouble));
        // Nothing more is asked for until the app has another network, and what is here can still be read.
        assert!(source.read_exact_at(1 << 20, &mut byte).is_err());
        assert_eq!(source.arrived().requests, 2);
        source.read_exact_at(9, &mut byte).unwrap();
        source.replace_network(Http::new(address));
        source.read_exact_at(1 << 20, &mut byte).unwrap();
        assert_eq!((byte[0], source.trouble()), (bytes[1 << 20], None));
    }

    let address = serve(Arc::clone(&bytes), |_| Act::Silent);
    let network = Http::new(address);
    let waited = Arc::clone(&network.waited);
    let source = Arriving::new(len, network, store());
    assert!(source.read_exact_at(0, &mut byte).is_err());
    assert_eq!(source.trouble(), Some(Trouble::Cut));
    assert_eq!(source.arrived().requests, RETRIES + 1);
    assert_eq!(*waited.lock().unwrap(), [250, 500, 1_000, 2_000, 4_000]);
}

/// A link that brings `rate` bytes a second, 100 ms after they are asked for, on a clock of its own.
struct Link {
    bytes: Rc<Vec<u8>>,
    rate: f64,
    clock: Rc<Cell<f64>>,
}

impl Ranges for Link {
    fn get(&mut self, from: u64, to: u64, body: &mut dyn FnMut(&[u8])) -> Result<(), Trouble> {
        self.clock
            .set(self.clock.get() + 0.1 + (to - from) as f64 / self.rate);
        body(&self.bytes[from as usize..to as usize]);
        Ok(())
    }
}

/// Plays the song's first scene over a link with 2 s of sound ahead: when the first sound was there, and how often and for how
/// long it then stopped.
fn play(bytes: &Rc<Vec<u8>>, rate: f64, ahead: u64) -> (f64, u32, f64) {
    let clock = Rc::new(Cell::new(0.0));
    let link = Link {
        bytes: Rc::clone(bytes),
        rate,
        clock: Rc::clone(&clock),
    };
    let source = Arriving::new(bytes.len() as u64, link, store());
    let mut song = open_streaming_lazy_with(source.clone(), 1 << 20, &limits()).unwrap();
    let (mut piece, mut block) = ([0.0; BLOCK * 2], 0u32);
    let (mut first, mut due, mut stops, mut stopped) = (0.0, 0.0, 0, 0.0);
    while song
        .read_audio_frames("clip-a", u64::from(block) * BLOCK as u64, &mut piece)
        .unwrap()
        > 0
    {
        if block == 0 {
            first = clock.get();
            due = first;
        }
        if clock.get() > due + 1e-9 {
            stops += 1;
            stopped += clock.get() - due;
            due = clock.get();
        }
        due += BLOCK as f64 / RATE as f64;
        block += 1;
        // With 2 s of sound ready, the time until more is due goes to what comes next.
        while clock.get() < due - 2.0 {
            if !source.read_ahead(ahead).unwrap() {
                clock.set(due - 2.0);
            }
        }
    }
    (first, stops, stopped)
}

#[test]
fn a_link_a_little_faster_than_the_music_is_enough_when_it_reads_ahead() {
    let bytes = Rc::new(song());
    let music = bytes.len() as f64 / 78.0;
    println!(
        "the song is {} bytes, {:.0} kbit/s",
        bytes.len(),
        music / 125.0
    );
    for times in [1.2, 1.5, 2.0, 4.0, 10.0] {
        let whole = 0.1 + bytes.len() as f64 / (music * times);
        let (first, stops, stopped) = play(&bytes, music * times, 2 << 20);
        let (_, without, silent) = play(&bytes, music * times, 0);
        println!(
            "{times} x the music: first sound after {first:.1} s (whole file {whole:.1} s), {stops} stops of {stopped:.1} s; \
             without reading ahead {without} of {silent:.1} s"
        );
        assert!(first < whole / 3.0);
        if times >= 1.5 {
            assert_eq!(stops, 0, "{times}");
        }
    }
}

#[test]
fn the_smaller_file_is_for_a_link_that_the_full_one_does_not_fit() {
    // 6 MB for a minute: 100,000 bytes a second, and half as much again to be safe.
    let choose = |rate, low| quality(rate, 6_000_000, low, 60.0);
    assert_eq!(choose(Some(151_000), Some(900_000)), Quality::Full);
    assert_eq!(choose(Some(149_000), Some(900_000)), Quality::Low);
    assert_eq!(choose(Some(149_000), None), Quality::Full);
    assert_eq!(choose(Some(149_000), Some(6_000_000)), Quality::Full);
    assert_eq!(choose(None, Some(900_000)), Quality::Full);
}

#[test]
fn a_scene_that_is_asked_for_arrives_before_the_one_it_skips() {
    let bytes = song();
    let (song, mut loader) = open_arriving_song(&bytes[..], &limits()).unwrap();
    let controls = Arc::<MinstrelControls>::default();
    let process = song.start(Ending::Stop, Arc::clone(&controls));
    let mut offline = Offline::new(RATE as u32, 2, 128, Box::new(process));
    let place = |scene| song.theme(song.places().iter().position(|s| *s == scene).unwrap());
    controls.request_theme(place(2).unwrap());
    let mut call = [0.0; 256];
    let mut calls = 0;
    // Until the end of the scene that was asked for. The line is a fifth faster than playback: enough for the first and the
    // third scene, and not for the second between them.
    loader.step().unwrap();
    while controls.current_theme() != place(2) {
        if calls % 26 == 0 {
            loader.step().unwrap();
        }
        offline.render(&mut call);
        calls += 1;
    }
    for calls in calls..calls + 4_000 {
        if calls % 26 == 0 {
            loader.step().unwrap();
        }
        offline.render(&mut call);
    }
    assert_eq!(song.waited(), 0);
    assert!(song.loaded().0 < song.loaded().1, "all of it was here");
}
