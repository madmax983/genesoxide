# genesoxide-esp32s3

Bring-up firmware for the ESP32-S3: runs the `scene` workload ROM through the
core's device path (`CoreOptions::device()`, ROM read from flash, RGB565
scanlines) and prints frame-time statistics over serial every 60 frames.

```text
window 1: frames 60: mean 41.2 ms, min 40.1 ms, max 45.0 ms, 40% of real time, 60 over 16.6 ms, rows 20160, checksum c61816d5
```

Flash and monitor (board on USB):

```sh
cargo xtask xtensa-install && cargo install espflash --locked   # once
. ~/export-esp.sh
rustup run esp cargo build -p genesoxide-esp32s3 --release \
    --target xtensa-esp32s3-none-elf -Zbuild-std=core,alloc
espflash flash --monitor --chip esp32s3 \
    target/xtensa-esp32s3-none-elf/release/genesoxide-esp32s3
```

The same loop runs on the host (`cargo run -p genesoxide-esp32s3 --release`);
its checksums must match the device's. Design and numbers:
[ADR 0018](../../docs/adr/0018-esp32s3-frame-time-firmware.md).
