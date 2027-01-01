# minstrel-engine

Plays songs in the open [`.sasplay` format](https://github.com/signalsandsorcery/runepact-contract): their scenes, and the transitions
between them, without a gap. The listener can choose the next scene, stay in one, or finish. It is a `Process` of
[Aethergate](https://crates.io/crates/aethergate): give it to a device, or render it into a buffer as here.

```rust,no_run
use std::{error::Error, sync::Arc};

use aethergate::Offline;
use minstrel_engine::MinstrelControls;
use minstrel_engine::song::{Ending, RATE, open_song};

fn main() -> Result<(), Box<dyn Error>> {
    let bytes = std::fs::read("song.sasplay")?;
    let song = open_song(&bytes)?; // checks and decodes the whole song: not on the audio thread
    for scene in &song.song().scenes {
        println!("{}", scene.name);
    }

    let controls = Arc::new(MinstrelControls::default());
    let player = song.start(Ending::Stop, Arc::clone(&controls));
    let mut out = Offline::new(RATE, 2, 256, Box::new(player));
    let mut block = [0.0_f32; 512]; // 256 frames, left and right
    out.render(&mut block);

    // The listener picks the second scene. It comes where the scene that plays has its transition to it.
    controls.request_theme(song.theme_of_scene(1).expect("the song has two scenes"));
    while !controls.is_finished() {
        out.render(&mut block);
    }
    Ok(())
}
```

`controls` can be called from any thread. Nothing in the callback allocates, locks or waits.

**Status: developer preview.** Its shape still changes. What it does and does not do yet is in the
[repository](https://github.com/signalsandsorcery/minstrel-audio-player#readme).

## Licence

MIT. See [LICENSE](LICENSE).
