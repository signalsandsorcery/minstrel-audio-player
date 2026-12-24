//! Plays a song through the audio process and keeps what was heard.

use std::sync::Arc;

use aethergate::Offline;
use minstrel_engine::MinstrelControls;
use minstrel_engine::song::{Ending, PlayableSong, RATE};

pub struct Listener {
    offline: Offline,
    block: usize,
    pub controls: Arc<MinstrelControls>,
    pub heard: Vec<f32>,
}

impl Listener {
    pub fn new(song: &PlayableSong, ending: Ending, block: usize) -> Self {
        let controls = Arc::new(MinstrelControls::default());
        let process = song.start(ending, Arc::clone(&controls));
        Self {
            offline: Offline::new(RATE, 2, block as u32, Box::new(process)),
            block,
            controls,
            heard: Vec::new(),
        }
    }

    /// Listens until at least `frames` were heard in all.
    pub fn hear_to(&mut self, frames: usize) {
        let mut buffer = vec![0.0; self.block * 2];
        while self.heard.len() < frames * 2 {
            self.offline.render(&mut buffer);
            self.heard.extend_from_slice(&buffer);
        }
    }
}
