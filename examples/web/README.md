# Minstrel in a Web Browser

Zero-bundler `AudioWorklet` + WebAssembly demo running `wayfinder` (3-theme bar-quantized transitions), `scriptorium-codec` (QOA), `cantrips` (gain + safety limiter + meters), and `aethergate-web`.

From `minstrel-audio-player/`:

```sh
cargo build --release -p minstrel-web --target wasm32-unknown-unknown
cp target/wasm32-unknown-unknown/release/minstrel_web.wasm examples/web/
python3 -m http.server 8080 --bind 127.0.0.1 --directory examples/web
```

Then open <http://127.0.0.1:8080/>.
