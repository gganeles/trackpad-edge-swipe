# trackpad-edge-swipe

Configurable multi-finger trackpad edge swipe gestures for Linux evdev.

## Example

```toml
[global]
edge_threshold_percent = 10
min_distance_px = 80
time_threshold_ms = 300
cooldown_ms = 500

[[gesture]]
edge = "right"
direction = "in"
fingers = 2
command = "swaync-client"
args = ["-op"]

[[gesture]]
edge = "right"
direction = "out"
fingers = 2
command = "swaync-client"
args = ["-cp"]
```

## Usage

```rust
use edge_swipe::run_with_config_file;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    run_with_config_file("config.toml", |event| {
        println!("{event:?}");
    })?;

    Ok(())
}
```
