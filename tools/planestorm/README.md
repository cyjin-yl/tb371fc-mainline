# planestorm

A DRM atomic plane-churn stress test, used to hunt the display hang (see `docs/debugging.md`, "planestorm and a DPU bandwidth-check bug").

Build on an x86 host:

    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld \
    RUSTFLAGS="-C linker-flavor=ld.lld" \
    cargo build --release --target aarch64-unknown-linux-musl

Run on the tablet. Stop the compositor first, because planestorm needs DRM master:

    systemctl stop gdm
    planestorm [seconds=300] [max_overlays=6]

It prints frame and rejection counts every 10 s. All fills are fixed dark grey, so the panel does not flash.
