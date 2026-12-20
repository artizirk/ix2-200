TARGET := armv5te-unknown-linux-musleabi
CARGO_FLAGS := --offline --target $(TARGET)

.PHONY: all build profiling clean

all: build

build:
	cargo build --release $(CARGO_FLAGS)
	@ls -lh target/$(TARGET)/release/rust-restic-rest

profiling:
	cargo build --profile profiling $(CARGO_FLAGS)
	@ls -lh target/$(TARGET)/profiling/rust-restic-rest

clean:
	cargo clean
